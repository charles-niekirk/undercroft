//! Per-source limits: timeouts, retries, rate limits and the circuit breaker.

use std::num::NonZeroU32;
use std::time::Duration;

/// How the client treats one upstream source.
///
/// Each source module builds one of these from the limits in `docs/SOURCES.md`.
/// Start from [`SourcePolicy::default`] and override what the source needs:
///
/// ```
/// # use std::time::Duration;
/// # use undercroft_upstream::{RateLimit, SourcePolicy};
/// let police = SourcePolicy {
///     timeout: Duration::from_secs(3),
///     rate_limit: Some(RateLimit::per_second(10)),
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
    /// Our own limit on request rate, kept below the upstream's published one.
    /// `None` for sources that publish no limit.
    pub rate_limit: Option<RateLimit>,
    /// The most requests in flight to this source at once.
    pub max_concurrency: usize,
    /// The largest response body read, in bytes. A larger body fails with
    /// `BodyTooLarge` as soon as it passes the limit.
    pub max_body_bytes: usize,
    /// When to stop calling a failing upstream for a while.
    pub breaker: BreakerPolicy,
}

impl Default for SourcePolicy {
    fn default() -> Self {
        Self {
            connect_timeout: Duration::from_secs(3),
            timeout: Duration::from_secs(5),
            retry: RetryPolicy::default(),
            rate_limit: None,
            max_concurrency: 8,
            max_body_bytes: 25 * 1024 * 1024,
            breaker: BreakerPolicy::default(),
        }
    }
}

/// When the circuit breaker opens, and for how long.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BreakerPolicy {
    /// Consecutive failed attempts (timeouts, transport errors, 5xx) that open
    /// the breaker. Zero is treated as one.
    pub failure_threshold: u32,
    /// How long it stays open before letting a probe through.
    pub open_for: Duration,
    /// When the caller's deadline, not the source's own timeout, cuts an attempt
    /// short, the timeout still counts as a failure if the attempt had run for
    /// this long, or for half the source's timeout if that is shorter. An attempt
    /// cancelled sooner says nothing about the upstream.
    pub fair_window: Duration,
}

impl Default for BreakerPolicy {
    fn default() -> Self {
        Self {
            failure_threshold: 5,
            open_for: Duration::from_secs(30),
            fair_window: Duration::from_secs(1),
        }
    }
}

/// A token bucket: `requests` per `period`, with bursts of up to `burst`.
///
/// Every attempt, retries included, takes a token. When none is free, the
/// request waits for one, unless the next token comes after the caller's
/// deadline, in which case it fails at once with `RateLimited`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RateLimit {
    requests: NonZeroU32,
    period: Duration,
    burst: NonZeroU32,
}

impl RateLimit {
    /// `requests` per `period`, with a burst of `requests`.
    ///
    /// # Panics
    ///
    /// If `requests` is zero or `period` is shorter than `requests` nanoseconds.
    pub const fn new(requests: u32, period: Duration) -> Self {
        let Some(requests) = NonZeroU32::new(requests) else {
            panic!("a rate limit needs at least one request");
        };
        assert!(
            period.as_nanos() >= requests.get() as u128,
            "a rate limit's period must be at least a nanosecond per request"
        );
        Self {
            requests,
            period,
            burst: requests,
        }
    }

    /// `requests` per second, e.g. 10 for data.police.uk.
    pub const fn per_second(requests: u32) -> Self {
        Self::new(requests, Duration::from_secs(1))
    }

    /// `requests` per minute, e.g. 100 for Ofcom.
    pub const fn per_minute(requests: u32) -> Self {
        Self::new(requests, Duration::from_secs(60))
    }

    /// Allows bursts of up to `burst` requests.
    ///
    /// # Panics
    ///
    /// If `burst` is zero.
    #[must_use]
    pub const fn with_burst(self, burst: u32) -> Self {
        let Some(burst) = NonZeroU32::new(burst) else {
            panic!("a rate limit's burst must be at least one");
        };
        Self { burst, ..self }
    }

    /// Requests per period.
    pub const fn requests(&self) -> NonZeroU32 {
        self.requests
    }

    /// The period.
    pub const fn period(&self) -> Duration {
        self.period
    }

    /// The largest burst.
    pub const fn burst(&self) -> NonZeroU32 {
        self.burst
    }

    /// The time between tokens.
    pub(crate) fn interval(&self) -> Duration {
        self.period / self.requests.get()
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
