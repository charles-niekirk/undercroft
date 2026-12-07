//! Which failures are retried, and how long to wait before the next attempt.

use std::time::Duration;

use reqwest::{Method, StatusCode};

use crate::{RetryPolicy, UpstreamError};

/// A failed attempt, and whether another attempt could succeed.
#[derive(Debug)]
pub(crate) struct Failed {
    pub(crate) error: UpstreamError,
    pub(crate) retryable: bool,
}

impl Failed {
    /// A failure another attempt might not repeat: a timeout, a dropped
    /// connection, a 429 or a 5xx that signals overload.
    pub(crate) fn transient(error: UpstreamError) -> Self {
        Self {
            error,
            retryable: true,
        }
    }

    /// A failure that retrying would only repeat.
    pub(crate) fn permanent(error: UpstreamError) -> Self {
        Self {
            error,
            retryable: false,
        }
    }
}

/// Only requests that are safe to send twice are retried.
pub(crate) fn is_idempotent(method: &Method) -> bool {
    *method == Method::GET || *method == Method::HEAD
}

/// 5xx statuses that usually clear up on their own.
pub(crate) fn is_transient_status(status: StatusCode) -> bool {
    matches!(
        status,
        StatusCode::INTERNAL_SERVER_ERROR
            | StatusCode::BAD_GATEWAY
            | StatusCode::SERVICE_UNAVAILABLE
            | StatusCode::GATEWAY_TIMEOUT
    )
}

/// The wait before retry number `retry + 1`: the exponential step for `retry`,
/// capped at `max_backoff`, then jittered to between half and all of it.
pub(crate) fn backoff(policy: &RetryPolicy, retry: u32, rng: &mut fastrand::Rng) -> Duration {
    let step = policy
        .base_backoff
        .saturating_mul(2u32.saturating_pow(retry))
        .min(policy.max_backoff);
    let half = step / 2;
    half + half.mul_f64(rng.f64())
}

#[cfg(test)]
mod tests {
    use super::*;

    const POLICY: RetryPolicy = RetryPolicy {
        max_retries: 10,
        base_backoff: Duration::from_millis(100),
        max_backoff: Duration::from_millis(1_000),
    };

    #[test]
    fn backoff_doubles_within_jitter_bounds_up_to_the_cap() {
        let mut rng = fastrand::Rng::with_seed(7);
        let steps = [100, 200, 400, 800, 1_000, 1_000, 1_000];
        for (retry, step) in (0..).zip(steps) {
            for _ in 0..100 {
                let wait = backoff(&POLICY, retry, &mut rng);
                let step = Duration::from_millis(step);
                assert!(wait >= step / 2 && wait <= step, "retry {retry}: {wait:?}");
            }
        }
    }

    #[test]
    fn backoff_survives_huge_retry_counts() {
        let mut rng = fastrand::Rng::with_seed(7);
        assert!(backoff(&POLICY, u32::MAX, &mut rng) <= POLICY.max_backoff);
    }

    #[test]
    fn only_gets_and_heads_are_retried() {
        assert!(is_idempotent(&Method::GET));
        assert!(is_idempotent(&Method::HEAD));
        assert!(!is_idempotent(&Method::POST));
    }

    #[test]
    fn not_implemented_is_not_transient() {
        assert!(is_transient_status(StatusCode::SERVICE_UNAVAILABLE));
        assert!(!is_transient_status(StatusCode::NOT_IMPLEMENTED));
    }
}
