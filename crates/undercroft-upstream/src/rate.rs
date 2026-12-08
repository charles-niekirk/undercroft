//! The per-source token bucket, on tokio's clock.

use std::time::Duration;

use governor::clock::Clock;
use governor::middleware::NoOpMiddleware;
use governor::nanos::Nanos;
use governor::state::{InMemoryState, NotKeyed};
use governor::{Quota, RateLimiter};
use tokio::time::{Instant, sleep};

use crate::{RateLimit, UpstreamError, deadline};

/// A governor clock that reads tokio's time, so tests can pause and advance it.
#[derive(Debug, Clone, Copy)]
struct TokioClock {
    origin: Instant,
}

impl Clock for TokioClock {
    type Instant = Nanos;

    fn now(&self) -> Nanos {
        self.origin.elapsed().into()
    }
}

/// A GCRA token bucket from `governor`, waited on with tokio timers.
#[derive(Debug)]
pub(crate) struct TokenBucket {
    clock: TokioClock,
    limiter: RateLimiter<NotKeyed, InMemoryState, TokioClock, NoOpMiddleware<Nanos>>,
}

impl TokenBucket {
    pub(crate) fn new(limit: &RateLimit) -> Self {
        let quota = Quota::with_period(limit.interval())
            .expect("RateLimit guarantees a non-zero interval")
            .allow_burst(limit.burst());
        let clock = TokioClock {
            origin: Instant::now(),
        };
        Self {
            clock,
            limiter: RateLimiter::direct_with_clock(quota, clock),
        }
    }

    /// Takes a token, waiting for one if need be. Fails at once, without
    /// waiting, if the next token comes after `deadline`.
    pub(crate) async fn acquire(&self, deadline: Instant) -> Result<(), UpstreamError> {
        loop {
            let wait: Duration = match self.limiter.check() {
                Ok(()) => return Ok(()),
                Err(not_until) => not_until.wait_time_from(self.clock.now()),
            };
            if !deadline::ends_by(wait, deadline) {
                return Err(UpstreamError::RateLimited {
                    retry_after: Some(wait),
                });
            }
            // Another waiter may take the token first; then we loop and wait again.
            sleep(wait).await;
        }
    }
}

/// A caller's own share of a source's rate limit: a token bucket that is
/// never waited on. A feature that must not crowd out reports, such as the
/// address picker's extra certificate reads, takes a token here before it
/// spends one of the source's, and goes without when there is none.
///
/// Cheap to clone; clones share their tokens.
#[derive(Debug, Clone)]
pub struct Budget(std::sync::Arc<TokenBucket>);

impl Budget {
    pub fn new(limit: &RateLimit) -> Self {
        Self(std::sync::Arc::new(TokenBucket::new(limit)))
    }

    /// Takes a token if there is one now; never waits.
    pub fn try_take(&self) -> bool {
        self.0.limiter.check().is_ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn far() -> Instant {
        Instant::now() + Duration::from_secs(3_600)
    }

    #[tokio::test(start_paused = true)]
    async fn a_burst_is_free_then_tokens_come_at_the_rate() {
        let bucket = TokenBucket::new(&RateLimit::per_second(2));
        let started = Instant::now();

        bucket.acquire(far()).await.unwrap();
        bucket.acquire(far()).await.unwrap();
        assert_eq!(started.elapsed(), Duration::ZERO);

        bucket.acquire(far()).await.unwrap();
        assert_eq!(started.elapsed(), Duration::from_millis(500));
        bucket.acquire(far()).await.unwrap();
        assert_eq!(started.elapsed(), Duration::from_secs(1));
    }

    #[tokio::test(start_paused = true)]
    async fn a_larger_burst_allows_more_up_front() {
        let bucket = TokenBucket::new(&RateLimit::per_second(10).with_burst(30));
        let started = Instant::now();
        for _ in 0..30 {
            bucket.acquire(far()).await.unwrap();
        }
        assert_eq!(started.elapsed(), Duration::ZERO);
        bucket.acquire(far()).await.unwrap();
        assert_eq!(started.elapsed(), Duration::from_millis(100));
    }

    #[tokio::test(start_paused = true)]
    async fn a_budget_never_waits() {
        let budget = Budget::new(&RateLimit::per_second(2).with_burst(3));
        let shared = budget.clone();
        assert!((0..3).all(|_| shared.try_take()));
        assert!(
            !budget.try_take(),
            "the burst is spent, and clones share it"
        );
        tokio::time::advance(Duration::from_millis(500)).await;
        assert!(budget.try_take());
        assert!(!budget.try_take());
    }

    #[tokio::test(start_paused = true)]
    async fn tokens_refill_while_idle() {
        let bucket = TokenBucket::new(&RateLimit::per_minute(1));
        bucket.acquire(far()).await.unwrap();
        tokio::time::advance(Duration::from_secs(60)).await;
        let started = Instant::now();
        bucket.acquire(far()).await.unwrap();
        assert_eq!(started.elapsed(), Duration::ZERO);
    }

    #[tokio::test(start_paused = true)]
    async fn a_token_after_the_deadline_fails_without_waiting() {
        let bucket = TokenBucket::new(&RateLimit::per_minute(1));
        bucket.acquire(far()).await.unwrap();

        let started = Instant::now();
        let error = bucket
            .acquire(started + Duration::from_secs(30))
            .await
            .unwrap_err();

        assert!(
            matches!(error, UpstreamError::RateLimited { retry_after: Some(d) } if d == Duration::from_secs(60)),
            "{error:?}"
        );
        assert_eq!(started.elapsed(), Duration::ZERO);
    }
}
