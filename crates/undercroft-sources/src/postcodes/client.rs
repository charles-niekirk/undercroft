//! The postcodes.io requests.

use std::time::Duration;

use undercroft_core::{Postcode, SourceId};
use undercroft_upstream::{
    BuildError, Instant, SourcePolicy, StatusCode, UpstreamClient, UpstreamError, UpstreamResponse,
    Url,
};

use super::model::{Envelope, Raw, Record, Terminated};

/// The public instance, used unless `UNDERCROFT_POSTCODES_URL` names a
/// self-hosted one.
pub const DEFAULT_BASE_URL: &str = "https://api.postcodes.io";

/// What postcodes.io knows about a postcode.
#[derive(Debug, Clone, PartialEq)]
pub(super) enum Lookup {
    Found(Record),
    /// It exists in the terminated postcodes table.
    Terminated(Terminated),
    NotFound,
}

#[derive(Debug, Clone)]
pub(super) struct PostcodesClient {
    http: UpstreamClient,
    /// Without a trailing slash.
    base: String,
}

impl PostcodesClient {
    /// Where this client's circuit breaker is.
    pub(super) fn breaker_state(&self) -> undercroft_upstream::BreakerState {
        self.http.breaker_state()
    }

    pub fn new(
        config: &undercroft_upstream::UpstreamConfig,
        base_url: Option<&Url>,
    ) -> Result<Self, BuildError> {
        let policy = SourcePolicy {
            // The report deadline is 6 s and geocoding comes first.
            timeout: Duration::from_secs(3),
            ..SourcePolicy::default()
        };
        Ok(Self {
            http: UpstreamClient::new(SourceId::PostcodesIo, policy, config)?,
            base: base_url
                .map_or(DEFAULT_BASE_URL, Url::as_str)
                .trim_end_matches('/')
                .to_owned(),
        })
    }

    /// `GET /postcodes/{pc}`. On a 404, a postcode that has been terminated
    /// is told apart from one that never existed: the 404 body carries the
    /// `terminated` record on api.postcodes.io, and where it does not (older
    /// self-hosted versions), `GET /terminated_postcodes/{pc}` answers.
    pub async fn lookup(
        &self,
        postcode: &Postcode,
        deadline: Instant,
    ) -> Result<Lookup, UpstreamError> {
        let response = self.get("postcodes", postcode, deadline).await?;
        if response.status() == StatusCode::NOT_FOUND {
            let envelope = not_found_envelope(&response)?;
            if let Some(terminated) = envelope.terminated {
                return Ok(Lookup::Terminated(terminated));
            }
            return self.lookup_terminated(postcode, deadline).await;
        }
        let envelope: Envelope<Raw> = response.error_for_status()?.json()?;
        let raw = envelope
            .result
            .ok_or_else(|| UpstreamError::decode("a 200 response has no `result`"))?;
        Ok(Lookup::Found(raw.into()))
    }

    async fn lookup_terminated(
        &self,
        postcode: &Postcode,
        deadline: Instant,
    ) -> Result<Lookup, UpstreamError> {
        let response = self.get("terminated_postcodes", postcode, deadline).await?;
        if response.status() == StatusCode::NOT_FOUND {
            not_found_envelope(&response)?;
            return Ok(Lookup::NotFound);
        }
        let envelope: Envelope<Terminated> = response.error_for_status()?.json()?;
        let terminated = envelope
            .result
            .ok_or_else(|| UpstreamError::decode("a 200 response has no `result`"))?;
        Ok(Lookup::Terminated(terminated))
    }

    async fn get(
        &self,
        table: &str,
        postcode: &Postcode,
        deadline: Instant,
    ) -> Result<UpstreamResponse, UpstreamError> {
        // A postcode is `[A-Z0-9 ]` only, so without its space it is URL-safe.
        let compact: String = postcode.as_str().split(' ').collect();
        self.http
            .get(format!("{}/{table}/{compact}", self.base))
            .send(deadline)
            .await
    }
}

/// A 404 only means "no such postcode" when it is postcodes.io's own JSON
/// 404. Anything else (a proxy's or load balancer's HTML 404, a wrong base
/// URL) says nothing about the postcode and must not be reported as that.
fn not_found_envelope(
    response: &UpstreamResponse,
) -> Result<Envelope<serde::de::IgnoredAny>, UpstreamError> {
    match response.json::<Envelope<serde::de::IgnoredAny>>() {
        Ok(envelope) if envelope.status == StatusCode::NOT_FOUND.as_u16() => Ok(envelope),
        _ => Err(UpstreamError::Status {
            status: StatusCode::NOT_FOUND,
        }),
    }
}
