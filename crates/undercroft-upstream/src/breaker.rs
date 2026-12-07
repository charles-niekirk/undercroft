//! A per-source circuit breaker: closed → open → half-open.

use std::sync::{Mutex, MutexGuard};

use tokio::time::Instant;

use crate::{BreakerPolicy, deadline};

/// Where a breaker is in its cycle.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BreakerState {
    /// Requests flow; consecutive failures are counted.
    Closed,
    /// Requests fail at once until the open period ends.
    Open,
    /// The open period has ended; one probe request decides whether to close.
    HalfOpen,
}

#[derive(Debug, Clone, Copy)]
enum State {
    Closed { failures: u32 },
    Open { until: Instant },
    HalfOpen { probing: bool },
}

/// Stops the client from pounding an upstream that keeps failing.
///
/// After `failure_threshold` consecutive failures (timeouts, transport errors
/// and 5xx; see [`BreakerPolicy::fair_window`] for timeouts the caller's
/// deadline caused) it opens for `open_for`. Then it lets one probe through: success
/// closes it, failure opens it again. Responses that show the upstream is up,
/// any status below 500 except 429, reset the count. A 429 counts neither way.
#[derive(Debug)]
pub(crate) struct CircuitBreaker {
    policy: BreakerPolicy,
    state: Mutex<State>,
}

impl CircuitBreaker {
    pub(crate) fn new(policy: BreakerPolicy) -> Self {
        Self {
            policy,
            state: Mutex::new(State::Closed { failures: 0 }),
        }
    }

    pub(crate) fn state(&self) -> BreakerState {
        match *self.lock() {
            State::Closed { .. } => BreakerState::Closed,
            State::Open { until } if Instant::now() < until => BreakerState::Open,
            State::Open { .. } | State::HalfOpen { .. } => BreakerState::HalfOpen,
        }
    }

    /// Asks to send a request. `None` while the breaker is open, or while it is
    /// half-open and another request is already probing.
    pub(crate) fn try_acquire(&self) -> Option<Permit<'_>> {
        let mut state = self.lock();
        let probe = match *state {
            State::Closed { .. } => false,
            State::Open { until } if Instant::now() < until => return None,
            State::Open { .. } | State::HalfOpen { probing: false } => true,
            State::HalfOpen { probing: true } => return None,
        };
        if probe {
            *state = State::HalfOpen { probing: true };
        }
        Some(Permit {
            breaker: self,
            probe,
            settled: false,
        })
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        // The state is a plain value, valid even if a holder panicked.
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn open(&self, state: &mut State) {
        *state = State::Open {
            until: deadline::after(self.policy.open_for),
        };
    }
}

/// Leave to send one request. Report how it went with [`Permit::success`] or
/// [`Permit::failure`]; dropping it unreported counts neither way.
#[derive(Debug)]
pub(crate) struct Permit<'a> {
    breaker: &'a CircuitBreaker,
    probe: bool,
    settled: bool,
}

impl Permit<'_> {
    /// The upstream answered: close the breaker or reset its count.
    pub(crate) fn success(mut self) {
        self.settled = true;
        let mut state = self.breaker.lock();
        match *state {
            State::Closed { .. } => *state = State::Closed { failures: 0 },
            State::HalfOpen { .. } if self.probe => *state = State::Closed { failures: 0 },
            // A request that started before the breaker opened says nothing
            // about the upstream now.
            State::Open { .. } | State::HalfOpen { .. } => {}
        }
    }

    /// The upstream failed: count it, and open the breaker at the threshold.
    pub(crate) fn failure(mut self) {
        self.settled = true;
        let mut state = self.breaker.lock();
        match *state {
            State::Closed { failures } => {
                let failures = failures.saturating_add(1);
                if failures >= self.breaker.policy.failure_threshold.max(1) {
                    tracing::warn!(failures, "upstream circuit breaker opened");
                    self.breaker.open(&mut state);
                } else {
                    *state = State::Closed { failures };
                }
            }
            State::HalfOpen { .. } if self.probe => self.breaker.open(&mut state),
            State::Open { .. } | State::HalfOpen { .. } => {}
        }
    }
}

impl Drop for Permit<'_> {
    fn drop(&mut self) {
        if !self.settled && self.probe {
            // The probe never reached the upstream (or got a 429): let another
            // request probe instead.
            let mut state = self.breaker.lock();
            if let State::HalfOpen { probing: true } = *state {
                *state = State::HalfOpen { probing: false };
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use tokio::time::advance;

    use super::*;

    const POLICY: BreakerPolicy = BreakerPolicy {
        failure_threshold: 3,
        open_for: Duration::from_secs(30),
        fair_window: Duration::from_secs(1),
    };

    fn fail(breaker: &CircuitBreaker, times: u32) {
        for _ in 0..times {
            breaker.try_acquire().unwrap().failure();
        }
    }

    #[tokio::test(start_paused = true)]
    async fn opens_after_consecutive_failures() {
        let breaker = CircuitBreaker::new(POLICY);
        fail(&breaker, 2);
        assert_eq!(breaker.state(), BreakerState::Closed);
        fail(&breaker, 1);
        assert_eq!(breaker.state(), BreakerState::Open);
        assert!(breaker.try_acquire().is_none());
    }

    #[tokio::test(start_paused = true)]
    async fn a_success_resets_the_count() {
        let breaker = CircuitBreaker::new(POLICY);
        fail(&breaker, 2);
        breaker.try_acquire().unwrap().success();
        fail(&breaker, 2);
        assert_eq!(breaker.state(), BreakerState::Closed);
    }

    #[tokio::test(start_paused = true)]
    async fn half_opens_after_the_open_period_and_lets_one_probe_through() {
        let breaker = CircuitBreaker::new(POLICY);
        fail(&breaker, 3);
        advance(Duration::from_secs(29)).await;
        assert!(breaker.try_acquire().is_none());
        advance(Duration::from_secs(1)).await;
        assert_eq!(breaker.state(), BreakerState::HalfOpen);

        let probe = breaker.try_acquire().unwrap();
        assert!(breaker.try_acquire().is_none(), "only one probe at a time");
        probe.success();
        assert_eq!(breaker.state(), BreakerState::Closed);
        assert!(breaker.try_acquire().is_some());
    }

    #[tokio::test(start_paused = true)]
    async fn a_failed_probe_opens_it_again() {
        let breaker = CircuitBreaker::new(POLICY);
        fail(&breaker, 3);
        advance(Duration::from_secs(30)).await;
        breaker.try_acquire().unwrap().failure();
        assert_eq!(breaker.state(), BreakerState::Open);
        advance(Duration::from_secs(29)).await;
        assert!(breaker.try_acquire().is_none());
        advance(Duration::from_secs(1)).await;
        assert!(breaker.try_acquire().is_some());
    }

    #[tokio::test(start_paused = true)]
    async fn an_unreported_probe_frees_the_slot() {
        let breaker = CircuitBreaker::new(POLICY);
        fail(&breaker, 3);
        advance(Duration::from_secs(30)).await;
        drop(breaker.try_acquire().unwrap());
        assert_eq!(breaker.state(), BreakerState::HalfOpen);
        assert!(breaker.try_acquire().is_some());
    }

    #[tokio::test(start_paused = true)]
    async fn late_results_from_before_it_opened_are_ignored() {
        let breaker = CircuitBreaker::new(POLICY);
        let late = breaker.try_acquire().unwrap();
        fail(&breaker, 3);
        late.success();
        assert_eq!(breaker.state(), BreakerState::Open);
    }
}
