//! The EPC register's API (England and Wales): a typed client for the
//! address list and the certificates behind it.
//!
//! This is a client, not a source: it makes no Catch Cards and is not
//! registered. The address picker (3.3) and the energy and fabric catches
//! (3.4) are built on it, each as the [`Source`](undercroft_engine::Source) it
//! needs, and call it with the [`Fetcher`] the engine gives them.
//!
//! | Call | Request | Cache key | TTL |
//! | --- | --- | --- | --- |
//! | [`Epc::search_postcode`] | `GET /api/domestic/search?postcode=` | the postcode | 30 days |
//! | [`Epc::search_uprn`] | `GET /api/domestic/search?uprn=` | the UPRN | 30 days |
//! | [`Epc::certificate`] | `GET /api/certificate?certificate_number=` | the certificate number | 30 days |
//!
//! Everything is keyed by `certificateNumber`, which replaced the retired
//! `LMK_KEY` (March 2026); the two cannot be mapped to each other.
//!
//! # Not configured
//!
//! Without `UNDERCROFT_EPC_TOKEN` the client is built but every call returns
//! [`SourceError::NotConfigured`] without touching the network, and
//! [`Epc::requirements`] tells the engine so, so that a source built on it is
//! `UNAVAILABLE` / `NOT_CONFIGURED` and startup carries on.
//!
//! # Limits
//!
//! The API allows 6,000 requests per 5 minutes per IP and token (429 above
//! that). The client paces itself at 5,000 per 5 minutes, bursts of 50, so
//! that the limit is never reached (see [`DEFAULT_RATE_LIMIT`]).
//!
//! # Licence and personal data
//!
//! The address and postcode fields are licensed for energy-efficiency
//! purposes only, and the data is personal data under UK GDPR. They live in
//! [`Address`], which cannot be serialised, displayed or logged, and every
//! payload is cached for [`TTL`] and no longer (the cache's own ceiling for
//! EPC is 30 days, whatever TTL a caller asks for).

mod client;
mod model;
mod token;

use std::time::Duration;

use undercroft_cache::Fetched;
use undercroft_core::{Postcode, Uprn};
use undercroft_engine::{Fetcher, Requirements, SourceError};
use undercroft_upstream::{BreakerState, Url};

pub use client::{DEFAULT_BASE_URL, DEFAULT_RATE_LIMIT};
pub use model::{
    Address, Certificate, CertificateNumber, CertificateSummary, Element, EnergyBand,
    InvalidCertificateNumber, UprnConfidence, UprnSource, latest_per_uprn,
};
use model::{RawCertificate, RawSummary};
pub use token::{EpcToken, InvalidToken};

use crate::{SourcesConfig, SourcesError};

/// The environment variable the token is read from.
pub const TOKEN_ENV: &str = "UNDERCROFT_EPC_TOKEN";

/// How long a search or a certificate is kept: the 30 days that SOURCES.md
/// allows for EPC data, which is also the cache's ceiling for it. Certificates
/// are valid for 10 years, but the data is personal, so retention is the TTL.
pub const TTL: Duration = Duration::from_hours(30 * 24);

/// The EPC client. Cheap to clone; share one.
#[derive(Debug, Clone)]
pub struct Epc {
    /// `None` without a token.
    client: Option<client::EpcClient>,
    ttl: Duration,
}

impl Epc {
    /// A client for the real API, with the token in `config` if it has one.
    pub fn new(config: &SourcesConfig) -> Result<Self, SourcesError> {
        Self::build(config, None, DEFAULT_RATE_LIMIT)
    }

    /// Calls `base_url` instead of the real API, e.g. a mock server in tests.
    /// Uses the token in `config`, so there is still none without one.
    pub fn with_base_url(config: &SourcesConfig, base_url: &Url) -> Result<Self, SourcesError> {
        Self::build(config, Some(base_url), DEFAULT_RATE_LIMIT)
    }

    /// Like [`with_base_url`](Self::with_base_url), with its own rate limit.
    pub fn with_base_url_and_rate_limit(
        config: &SourcesConfig,
        base_url: &Url,
        rate_limit: undercroft_upstream::RateLimit,
    ) -> Result<Self, SourcesError> {
        Self::build(config, Some(base_url), rate_limit)
    }

    fn build(
        config: &SourcesConfig,
        base_url: Option<&Url>,
        rate_limit: undercroft_upstream::RateLimit,
    ) -> Result<Self, SourcesError> {
        let client = config
            .epc_token
            .clone()
            .map(|token| client::EpcClient::new(&config.upstream, base_url, token, rate_limit))
            .transpose()?;
        Ok(Self { client, ttl: TTL })
    }

    /// Keeps entries for `ttl` instead of [`TTL`], when that is shorter (the
    /// cache's ceiling would clamp a longer one). For tests that need entries
    /// to expire.
    #[must_use]
    pub fn with_ttl(mut self, ttl: Duration) -> Self {
        self.ttl = ttl.min(TTL);
        self
    }

    /// Whether there is a token to call the API with.
    pub fn is_configured(&self) -> bool {
        self.client.is_some()
    }

    /// What a source built on this client declares in
    /// [`Source::requires`](undercroft_engine::Source::requires): the token.
    pub fn requirements(&self) -> Requirements {
        Requirements::coordinates().key(TOKEN_ENV, self.is_configured())
    }

    /// Where the API's circuit breaker is, for
    /// [`Source::breakers`](undercroft_engine::Source::breakers). Empty without
    /// a token.
    pub fn breakers(&self) -> Vec<BreakerState> {
        self.client
            .iter()
            .map(client::EpcClient::breaker_state)
            .collect()
    }

    fn client(&self) -> Result<&client::EpcClient, SourceError> {
        self.client.as_ref().ok_or(SourceError::NotConfigured)
    }

    /// Every certificate registered for the postcode, newest first. Old
    /// certificates are included: use [`latest_per_uprn`] to keep one for each
    /// property. Empty when the register has none.
    pub async fn search_postcode(
        &self,
        fx: &Fetcher,
        postcode: &Postcode,
    ) -> Result<Vec<CertificateSummary>, SourceError> {
        let client = self.client()?.clone();
        let postcode = postcode.as_str().to_owned();
        let key = format!("search/postcode/v1/{postcode}");
        let found: Vec<RawSummary> = fx
            .cached_for(&key, self.ttl, move |deadline| async move {
                let query = client::Query::Postcode(&postcode);
                Ok(Fetched::new(client.search(query, deadline).await?))
            })
            .await?;
        Ok(summaries(found))
    }

    /// Every certificate registered for the UPRN, newest first. Empty when the
    /// register has none.
    pub async fn search_uprn(
        &self,
        fx: &Fetcher,
        uprn: Uprn,
    ) -> Result<Vec<CertificateSummary>, SourceError> {
        let client = self.client()?.clone();
        let padded = uprn.zero_padded();
        let key = format!("search/uprn/v1/{padded}");
        let found: Vec<RawSummary> = fx
            .cached_for(&key, self.ttl, move |deadline| async move {
                let query = client::Query::Uprn(&padded);
                Ok(Fetched::new(client.search(query, deadline).await?))
            })
            .await?;
        Ok(summaries(found))
    }

    /// The full certificate, or `None` if the register has no such number.
    pub async fn certificate(
        &self,
        fx: &Fetcher,
        number: &CertificateNumber,
    ) -> Result<Option<Certificate>, SourceError> {
        let client = self.client()?.clone();
        let key = format!("certificate/v1/{number}");
        let fetching = number.clone();
        let raw: Option<RawCertificate> = fx
            .cached_for(&key, self.ttl, move |deadline| async move {
                Ok(Fetched::new(client.certificate(&fetching, deadline).await?))
            })
            .await?;
        Ok(raw.map(|raw| Certificate::new(number.clone(), raw)))
    }
}

fn summaries(found: Vec<RawSummary>) -> Vec<CertificateSummary> {
    let mut summaries: Vec<CertificateSummary> = found.into_iter().map(Into::into).collect();
    model::newest_first(&mut summaries);
    summaries
}

#[cfg(test)]
mod tests {
    use undercroft_cache::DEFAULT_MAX_TTLS;
    use undercroft_core::SourceId;

    use super::*;

    #[test]
    fn the_ttl_is_within_the_caches_ceiling_for_epc() {
        let ceiling = DEFAULT_MAX_TTLS
            .iter()
            .find(|(source, _)| *source == SourceId::Epc)
            .map(|(_, ceiling)| *ceiling)
            .expect("EPC has a ceiling");
        assert!(TTL <= ceiling);
    }

    #[test]
    fn without_a_token_it_is_not_configured() {
        let epc = Epc::new(&SourcesConfig::default()).unwrap();
        assert!(!epc.is_configured());
        assert_eq!(epc.breakers().len(), 0);
    }

    #[test]
    fn a_longer_ttl_than_the_default_is_refused() {
        let epc = Epc::new(&SourcesConfig::default())
            .unwrap()
            .with_ttl(Duration::from_hours(24 * 90));
        assert_eq!(epc.ttl, TTL);
    }
}
