//! Ofcom's broadband coverage API on one [`UpstreamClient`]: one rate limit,
//! one circuit breaker, shared by every report.

use std::time::Duration;

use serde::Deserialize;
use undercroft_core::{Postcode, SourceId};
use undercroft_upstream::{
    BuildError, Instant, RateLimit, SourcePolicy, StatusCode, UpstreamClient, UpstreamConfig,
    UpstreamError, Url,
    header::{HeaderName, HeaderValue},
};

use super::key::OfcomKey;
use super::model::{Coverage, RawCoverage};

/// The API's host. (Its developer portal, where keys are issued, is
/// `api.ofcom.org.uk`.)
pub const DEFAULT_BASE_URL: &str = "https://api-proxy.ofcom.org.uk";

/// Ofcom's basic tier allows 100 calls a minute (and 50,000 in a rolling 28
/// days). The limiter is a GCRA: over any 60 seconds it lets through the
/// rate's 90 calls plus the burst of 10, so 100 at most, and never the 110 that
/// `per_minute(100).with_burst(10)` would.
pub const DEFAULT_RATE_LIMIT: RateLimit = RateLimit::per_minute(90).with_burst(10);

/// What Ofcom says, in a 404, of a postcode it has no rows for.
const NOT_FOUND: &str = "Post code not found";

#[derive(Debug, Clone)]
pub(super) struct BroadbandClient {
    http: UpstreamClient,
    base: String,
    key: OfcomKey,
}

/// The body of Ofcom's own 404.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "PascalCase")]
struct ErrorBody {
    error: String,
}

impl BroadbandClient {
    pub fn new(
        config: &UpstreamConfig,
        base_url: Option<&Url>,
        key: OfcomKey,
        rate_limit: RateLimit,
    ) -> Result<Self, BuildError> {
        let policy = SourcePolicy {
            // A postcode answers in well under a second; the report's
            // deadline is 6 s.
            timeout: Duration::from_secs(4),
            rate_limit: Some(rate_limit),
            ..SourcePolicy::default()
        };
        let base = base_url
            .map_or(DEFAULT_BASE_URL, Url::as_str)
            .trim_end_matches('/')
            .to_owned();
        Ok(Self {
            http: UpstreamClient::new(SourceId::OfcomBroadband, policy, config)?,
            base,
            key,
        })
    }

    pub fn breaker_state(&self) -> undercroft_upstream::BreakerState {
        self.http.breaker_state()
    }

    /// The request URL: Ofcom wants the postcode without its space (with one
    /// it answers 404 "Post code not found").
    pub(super) fn url(&self, postcode: &Postcode) -> String {
        format!(
            "{}/broadband/coverage/{}",
            self.base,
            postcode.as_str().replace(' ', "")
        )
    }

    /// Every row Ofcom has for `postcode`.
    ///
    /// Ofcom's own "post code not found" 404 is an empty [`Coverage`] (which
    /// the source never reads as "has broadband"). Every other non-200 status
    /// is an error, so that a rejected key or a moved route is never cached as
    /// an empty postcode.
    pub async fn coverage(
        &self,
        postcode: &Postcode,
        deadline: Instant,
    ) -> Result<Coverage, UpstreamError> {
        // The value is marked sensitive, so that no debug output shows it.
        let mut key =
            HeaderValue::from_str(self.key.expose()).map_err(|_| UpstreamError::decode("key"))?;
        key.set_sensitive(true);
        let response = self
            .http
            .get(self.url(postcode))
            .header(HeaderName::from_static("ocp-apim-subscription-key"), key)
            .send(deadline)
            .await?;
        let status = response.status();
        if matches!(status.as_u16(), 401 | 403) {
            tracing::warn!(
                status = status.as_u16(),
                "Ofcom key rejected: check {} (the key may be wrong or expired, or the \
                 28-day quota may be used up)",
                super::KEY_ENV
            );
        }
        if status == StatusCode::NOT_FOUND
            && response
                .json::<ErrorBody>()
                .is_ok_and(|body| body.error.trim() == NOT_FOUND)
        {
            return Ok(Coverage::default());
        }
        if status != StatusCode::OK {
            return Err(UpstreamError::Status { status });
        }
        response.json::<RawCoverage>()?.into_coverage()
    }
}
