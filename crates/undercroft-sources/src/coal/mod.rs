//! Coal mining legacy, from the Coal Authority's (since November 2024 the
//! Mining Remediation Authority's) open reporting-area layers: the
//! Development High Risk Area, and the Development Low Risk Area, which
//! together make the coal mining reporting area.
//!
//! Each layer is a hosted `ArcGIS` feature service, asked which polygons
//! contain the property's point. The two answers make one card,
//! `ground.coal-mining`: AMBER in a high risk area, INFO in a low risk area,
//! and CLEAR (with the open-data caveat) only when both layers answered and
//! neither holds the point. See [`classify`] for what a failed layer means.

mod classify;
mod client;
mod model;

use std::time::Duration;

use futures_util::future::join;
use undercroft_cache::Fetched;
use undercroft_core::{Attribution, CatchCard, Category, Country, SourceId};
use undercroft_engine::{
    Fetcher, ReportContext, Retrieval, Source, SourceError, StandIn, coverage,
};
use undercroft_upstream::{BuildError, ErrorChain, UpstreamConfig, Url};

pub use classify::{AREA_CAVEAT, COAL_MINING, Findings, POSTCODE_SEARCH_METRES};
pub use client::DEFAULT_BASE_URL;
use client::{CoalClient, HIGH_RISK, LOW_RISK};
pub use model::Hit;

/// How long each layer's answer for a point is kept. The layers are
/// republished as the Coal Authority's records change, a few times a year.
pub const TTL: Duration = Duration::from_hours(30 * 24);

/// The attribution the Coal Authority's data asks for: the Open Government
/// Licence's own.
pub const ATTRIBUTION: &str = "Contains public sector information licensed under the Open \
    Government Licence v3.0. Source: Coal Authority (Mining Remediation Authority).";

/// The Open Government Licence v3.0.
const OGL_URL: &str = "https://www.nationalarchives.gov.uk/doc/open-government-licence/version/3/";

/// The coal mining source.
#[derive(Debug, Clone)]
pub struct CoalMining {
    high_risk: CoalClient,
    low_risk: CoalClient,
    ttl: Duration,
}

impl CoalMining {
    pub fn new(config: &UpstreamConfig) -> Result<Self, BuildError> {
        Self::build(config, DEFAULT_BASE_URL)
    }

    /// Calls `base_url` instead of [`DEFAULT_BASE_URL`], e.g. a mock server
    /// in tests. `/<service>/FeatureServer/0/query` is appended to it.
    pub fn with_base_url(config: &UpstreamConfig, base_url: &Url) -> Result<Self, BuildError> {
        Self::build(config, base_url.as_str())
    }

    fn build(config: &UpstreamConfig, base_url: &str) -> Result<Self, BuildError> {
        Ok(Self {
            high_risk: CoalClient::new(config, base_url, HIGH_RISK)?,
            low_risk: CoalClient::new(config, base_url, LOW_RISK)?,
            ttl: TTL,
        })
    }

    /// Keeps answers for `ttl` instead of [`TTL`] (the cache's own ceilings
    /// still apply). For tests that need entries to expire.
    #[must_use]
    pub fn with_ttl(mut self, ttl: Duration) -> Self {
        self.ttl = ttl;
        self
    }

    /// One layer's hits for the point, through the cache.
    async fn read(
        &self,
        fx: &Fetcher,
        client: &CoalClient,
        longitude: f64,
        latitude: f64,
        within_metres: Option<u32>,
    ) -> Result<Vec<Hit>, SourceError> {
        let client = client.clone();
        // 6 decimal places is about 0.1 m, finer than any input point.
        let key = format!(
            "{}/{longitude:.6},{latitude:.6}/{}",
            client.layer().service,
            within_metres.unwrap_or(0)
        );
        fx.cached(&key, move |deadline| async move {
            let hits = client
                .containing(longitude, latitude, within_metres, deadline)
                .await?;
            Ok(Fetched::new(hits))
        })
        .await
    }
}

impl Source for CoalMining {
    type Payload = Findings;

    fn id(&self) -> SourceId {
        SourceId::CoalAuthority
    }

    fn jurisdictions(&self) -> &'static [Country] {
        // The coalfields of England, Wales and Scotland.
        coverage::GREAT_BRITAIN
    }

    fn ttl(&self) -> Duration {
        self.ttl
    }

    fn timeout(&self) -> Duration {
        Duration::from_secs(5)
    }

    fn breakers(&self) -> Vec<undercroft_upstream::BreakerState> {
        vec![
            self.high_risk.breaker_state(),
            self.low_risk.breaker_state(),
        ]
    }

    fn stand_in(&self) -> StandIn {
        StandIn::new(
            COAL_MINING,
            Category::Ground,
            "Coal mining legacy",
            classify::source(),
        )
    }

    fn attributions(&self) -> Vec<Attribution> {
        vec![Attribution {
            text: ATTRIBUTION.into(),
            url: Some(OGL_URL.into()),
        }]
    }

    async fn fetch(&self, ctx: &ReportContext, fx: &Fetcher) -> Result<Findings, SourceError> {
        let wgs84 = ctx.coordinates.wgs84;
        // A postcode's centre is only near the property, and the high risk
        // polygons are small: look around it, not just at it.
        let within = classify::search_metres(ctx.precision);
        let (high_risk, low_risk) = join(
            self.read(fx, &self.high_risk, wgs84.longitude, wgs84.latitude, within),
            self.read(fx, &self.low_risk, wgs84.longitude, wgs84.latitude, within),
        )
        .await;
        // The engine logs only a source that fails outright, so say which
        // layer failed here, where the other's answer may still count.
        for (layer, result) in [
            (HIGH_RISK.service, high_risk.as_ref().err()),
            (LOW_RISK.service, low_risk.as_ref().err()),
        ] {
            if let Some(err) = result {
                tracing::warn!(
                    source = %SourceId::CoalAuthority,
                    layer,
                    error = %ErrorChain(err),
                    "coal mining layer failed",
                );
            }
        }
        // Nothing answered: let the engine show its stand-in with the reason.
        if let (Err(err), Err(_)) = (&high_risk, &low_risk) {
            return Err(err.clone());
        }
        Ok(Findings {
            high_risk,
            low_risk,
            within_metres: within,
        })
    }

    fn classify(
        &self,
        _ctx: &ReportContext,
        findings: Findings,
        retrieval: &Retrieval,
    ) -> Vec<CatchCard> {
        vec![classify::card(&findings, retrieval)]
    }
}
