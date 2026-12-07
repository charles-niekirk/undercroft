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
}

impl Default for SourcePolicy {
    fn default() -> Self {
        Self {
            connect_timeout: Duration::from_secs(3),
            timeout: Duration::from_secs(5),
        }
    }
}
