//! Why an upstream call failed, and what that means for a Catch Card.

use std::error::Error as StdError;
use std::fmt;
use std::time::Duration;

use reqwest::StatusCode;
use undercroft_core::UnavailableReason;

/// An upstream call that did not produce a usable response.
///
/// Every variant maps onto an [`UnavailableReason`] with
/// [`UpstreamError::unavailable_reason`], so a source module can turn any failure
/// into an `UNAVAILABLE` card without matching on it.
#[derive(Debug, thiserror::Error)]
pub enum UpstreamError {
    /// The upstream did not answer before the attempt timeout or the caller's
    /// deadline.
    #[error("the upstream did not answer in time")]
    Timeout,

    /// The upstream answered 429, or our own rate limit for it could not grant a
    /// request before the deadline.
    #[error("rate limited{}", retry_after_suffix(*.retry_after))]
    RateLimited {
        /// How long the upstream (or our limiter) asked us to wait, if it said.
        retry_after: Option<Duration>,
    },

    /// The upstream answered with an error status: a 5xx after any retries, or a
    /// 4xx passed through [`UpstreamResponse::error_for_status`].
    ///
    /// [`UpstreamResponse::error_for_status`]: crate::UpstreamResponse::error_for_status
    #[error("the upstream answered HTTP {status}")]
    Status {
        /// The status the upstream sent.
        status: StatusCode,
    },

    /// The request could not be sent or the response could not be read, e.g. a
    /// refused connection, a DNS failure or a reset.
    #[error("could not reach the upstream")]
    Transport(#[source] reqwest::Error),

    /// The response body was larger than the source's `max_body_bytes`.
    #[error("the upstream response is larger than {limit} bytes")]
    BodyTooLarge {
        /// The limit it passed.
        limit: usize,
    },

    /// The response arrived but its body could not be decoded.
    #[error("could not decode the upstream response")]
    Decode(#[source] Box<dyn StdError + Send + Sync>),

    /// The source's circuit breaker is open after repeated failures, so the
    /// request was not sent.
    #[error("the circuit breaker is open after repeated upstream failures")]
    CircuitOpen,

    /// Replay mode found no fixture for the request. The key is what to record.
    #[error(
        "no fixture for `{key}` (expected at {}); record it by running the test \
         with UNDERCROFT_FIXTURES=record",
        path.display()
    )]
    FixtureMiss {
        /// The normalised request key: method, redacted URL and body hash.
        key: String,
        /// Where the fixture would be.
        path: std::path::PathBuf,
    },

    /// A fixture could not be read, written or used.
    #[error("fixture {} could not be used", path.display())]
    Fixture {
        /// The fixture file.
        path: std::path::PathBuf,
        /// What went wrong.
        #[source]
        error: Box<dyn StdError + Send + Sync>,
    },

    /// The request could not be built, e.g. an invalid URL or header.
    #[error("invalid upstream request")]
    InvalidRequest(#[source] reqwest::Error),
}

impl UpstreamError {
    /// Wraps a decoding error, for source modules that parse bodies themselves
    /// (SPARQL results, WKT, `ArcGIS` JSON).
    pub fn decode(error: impl Into<Box<dyn StdError + Send + Sync>>) -> Self {
        Self::Decode(error.into())
    }

    /// The reason to put on the `UNAVAILABLE` card that stands in for this call.
    pub fn unavailable_reason(&self) -> UnavailableReason {
        match self {
            Self::Timeout => UnavailableReason::Timeout,
            Self::RateLimited { .. } => UnavailableReason::RateLimited,
            Self::Status { .. }
            | Self::CircuitOpen
            | Self::BodyTooLarge { .. }
            | Self::FixtureMiss { .. }
            | Self::Fixture { .. }
            | Self::Transport(_)
            | Self::Decode(_)
            | Self::InvalidRequest(_) => UnavailableReason::UpstreamError,
        }
    }
}

impl UpstreamError {
    /// A short, fixed label for metrics: which way the call failed. A small
    /// closed set, so it is safe as a metric label.
    pub fn metric_outcome(&self) -> &'static str {
        match self {
            Self::Timeout => "timeout",
            Self::RateLimited { .. } => "rate_limited",
            Self::Status { .. } => "status",
            Self::Transport(_) => "transport",
            Self::BodyTooLarge { .. } => "body_too_large",
            Self::Decode(_) => "decode",
            Self::CircuitOpen => "circuit_open",
            Self::FixtureMiss { .. } | Self::Fixture { .. } => "fixture",
            Self::InvalidRequest(_) => "invalid_request",
        }
    }
}

fn retry_after_suffix(retry_after: Option<Duration>) -> String {
    retry_after.map_or_else(String::new, |d| {
        format!("; retry after {:.1}s", d.as_secs_f64())
    })
}

/// An error and every cause under it, `: `-joined, for logs: an
/// [`UpstreamError::Decode`] alone says only that the response did not
/// decode, and its cause says which field.
pub struct ErrorChain<'a>(pub &'a (dyn StdError + 'static));

impl fmt::Display for ErrorChain<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)?;
        let mut cause = self.0.source();
        while let Some(error) = cause {
            write!(f, ": {error}")?;
            cause = error.source();
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_chain_names_every_cause() {
        let serde = serde_json::from_str::<u32>("\"x\"").unwrap_err();
        let error = UpstreamError::decode(serde);

        let chain = ErrorChain(&error).to_string();

        assert!(
            chain.starts_with("could not decode the upstream response: invalid type"),
            "{chain}"
        );
        assert_eq!(
            ErrorChain(&UpstreamError::Timeout).to_string(),
            "the upstream did not answer in time"
        );
    }

    #[test]
    fn maps_onto_unavailable_reasons() {
        let cases = [
            (UpstreamError::Timeout, UnavailableReason::Timeout),
            (
                UpstreamError::RateLimited { retry_after: None },
                UnavailableReason::RateLimited,
            ),
            (
                UpstreamError::Status {
                    status: StatusCode::BAD_GATEWAY,
                },
                UnavailableReason::UpstreamError,
            ),
            (UpstreamError::CircuitOpen, UnavailableReason::UpstreamError),
            (
                UpstreamError::decode("bad json"),
                UnavailableReason::UpstreamError,
            ),
        ];
        for (error, reason) in cases {
            assert_eq!(error.unavailable_reason(), reason, "{error}");
        }
    }

    #[test]
    fn rate_limited_message_mentions_retry_after() {
        let error = UpstreamError::RateLimited {
            retry_after: Some(Duration::from_secs(30)),
        };
        assert_eq!(error.to_string(), "rate limited; retry after 30.0s");
    }
}
