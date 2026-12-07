//! Per-source limits: timeouts, retries, rate limits and the circuit breaker.

use std::time::Duration;

/// How the client treats one upstream source.
///
/// Each source module builds one of these from the limits in `docs/SOURCES.md`.
/// Start from [`SourcePolicy::default`] and override what the source needs:
///
/// ```
/// # use std::time::Duration;
/// # use undercroft_upstream::SourcePolicy;
/// let policy = SourcePolicy {
///     timeout: Duration::from_secs(3),
///     ..SourcePolicy::default()
/// };
/// ```
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourcePolicy {
    /// How long to wait for a TCP and TLS connection.
    pub connect_timeout: Duration,
    /// How long one attempt may take, from sending the request to reading the
    /// whole body. The caller's deadline still wins when it is sooner.
    pub timeout: Duration,
    /// How failed `GET`s are retried.
    pub retry: RetryPolicy,
}

impl Default for SourcePolicy {
    fn default() -> Self {
        Self {
            connect_timeout: Duration::from_secs(3),
            timeout: Duration::from_secs(5),
            retry: RetryPolicy::default(),
        }
    }
}

/// How failed requests are retried.
///
/// Only `GET` and `HEAD` requests are retried, and only after a timeout, a
/// transport error, a 429, or a 500, 502, 503 or 504. Waits double from
/// `base_backoff` up to `max_backoff`, each jittered to between half and all of
/// the step. A 429's `Retry-After` replaces the backoff. A retry whose wait would
/// end past the caller's deadline is not made: the last error is returned instead.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RetryPolicy {
    /// Retries after the first attempt. Zero disables retries.
    pub max_retries: u32,
    /// The step before the first retry.
    pub base_backoff: Duration,
    /// The largest step.
    pub max_backoff: Duration,
}

impl RetryPolicy {
    /// No retries.
    pub const NONE: Self = Self {
        max_retries: 0,
        base_backoff: Duration::ZERO,
        max_backoff: Duration::ZERO,
    };
}

impl Default for RetryPolicy {
    fn default() -> Self {
        Self {
            max_retries: 2,
            base_backoff: Duration::from_millis(200),
            max_backoff: Duration::from_secs(2),
        }
    }
}
