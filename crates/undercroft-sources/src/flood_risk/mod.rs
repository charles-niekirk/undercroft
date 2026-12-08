//! Environment Agency long-term flood risk, England only: the Flood Map for
//! Planning's Flood Zones 2 and 3, and the 2025 national flood risk
//! assessment (NaFRA2) for rivers and the sea and for surface water.
//!
//! Each dataset is one OGC API Features collection, queried with a small box
//! around the property's point. The upstream's box filter matches feature
//! envelopes, so [`model`] tests real containment and keeps only the
//! features that hold the point. Each dataset is cached on its own for 30
//! days and becomes its own card (`flood.zone`, `flood.rivers-sea`,
//! `flood.surface-water`). When one dataset fails and the others answer, the
//! failed one is shown as its own `UNAVAILABLE` card; when all three fail, the
//! engine shows the `flood.zone` stand-in.

mod classify;
mod client;
mod model;

use std::time::Duration;

use futures_util::future::join3;
use geo::Point;
use serde::Serialize;
use serde::de::DeserializeOwned;
use undercroft_cache::Fetched;
use undercroft_core::{Attribution, CatchCard, Category, Country, SourceId, SourceRef};
use undercroft_engine::{
    Fetcher, ReportContext, Retrieval, Source, SourceError, StandIn, coverage,
};
use undercroft_upstream::{BuildError, ErrorChain, UpstreamConfig, Url};

pub use classify::{
    Findings, INDIVIDUAL_PROPERTY_CAVEAT, RIVERS_AND_SEA, SURFACE_WATER, ZONE,
    ZONES_IGNORE_DEFENCES,
};
pub use client::DEFAULT_BASE_URL;
use client::{FLOOD_ZONES, FloodRiskClient, RIVERS_AND_SEA as ROFRS, SURFACE_WATER as ROFSW};
use model::Matched;
pub use model::{BandMatch, FeatureError, FloodZone, RiskBand, ZoneMatch};

/// How long each dataset's matches for a point are kept. The datasets are
/// republished every few months.
pub const TTL: Duration = Duration::from_hours(30 * 24);

/// The attribution the datasets' licence pages give, verbatim.
pub const ATTRIBUTION: &str =
    "© Environment Agency copyright and/or database right 2025. All rights reserved.";

/// The Open Government Licence v3.0.
const OGL_URL: &str = "https://www.nationalarchives.gov.uk/doc/open-government-licence/version/3/";

/// The EA flood risk source.
#[derive(Debug, Clone)]
pub struct FloodRisk {
    zones: FloodRiskClient,
    rivers_and_sea: FloodRiskClient,
    surface_water: FloodRiskClient,
    ttl: Duration,
}

impl FloodRisk {
    pub fn new(config: &UpstreamConfig) -> Result<Self, BuildError> {
        Self::build(config, None)
    }

    /// Calls `base_url` instead of [`DEFAULT_BASE_URL`], e.g. a mock server
    /// in tests. The collection paths are appended to it.
    pub fn with_base_url(config: &UpstreamConfig, base_url: &Url) -> Result<Self, BuildError> {
        Self::build(config, Some(base_url))
    }

    fn build(config: &UpstreamConfig, base_url: Option<&Url>) -> Result<Self, BuildError> {
        Ok(Self {
            zones: FloodRiskClient::new(config, base_url, FLOOD_ZONES)?,
            rivers_and_sea: FloodRiskClient::new(config, base_url, ROFRS)?,
            surface_water: FloodRiskClient::new(config, base_url, ROFSW)?,
            ttl: TTL,
        })
    }

    /// Keeps matches for `ttl` instead of [`TTL`] (the cache's own ceilings
    /// still apply). For tests that need entries to expire.
    #[must_use]
    pub fn with_ttl(mut self, ttl: Duration) -> Self {
        self.ttl = ttl;
        self
    }

    /// One dataset's matches for `point`, through the cache, with how they
    /// were retrieved. Not recorded with the engine: each card is stamped
    /// with its own dataset's retrieval.
    async fn read<M>(
        &self,
        fx: &Fetcher,
        client: &FloodRiskClient,
        point: Point<f64>,
    ) -> Result<(Vec<M>, Retrieval), SourceError>
    where
        M: Matched + Serialize + DeserializeOwned + Clone + Send + Sync + 'static,
    {
        let client = client.clone();
        // 6 decimal places is about 0.1 m, finer than any input point.
        let key = format!(
            "{}/{:.6},{:.6}",
            client.collection().id,
            point.x(),
            point.y()
        );
        fx.cached_with_retrieval(&key, self.ttl, move |deadline| async move {
            let matches = client.contained::<M>(point, deadline).await?;
            Ok(Fetched::new(matches))
        })
        .await
    }
}

impl Source for FloodRisk {
    type Payload = Findings;

    fn id(&self) -> SourceId {
        SourceId::EaFloodRisk
    }

    fn jurisdictions(&self) -> &'static [Country] {
        coverage::ENGLAND
    }

    fn ttl(&self) -> Duration {
        self.ttl
    }

    fn timeout(&self) -> Duration {
        Duration::from_secs(5)
    }

    fn breakers(&self) -> Vec<undercroft_upstream::BreakerState> {
        // One breaker per dataset, so one failing layer does not stop the
        // others; the engine shows the worst.
        vec![
            self.zones.breaker_state(),
            self.rivers_and_sea.breaker_state(),
            self.surface_water.breaker_state(),
        ]
    }

    fn stand_in(&self) -> StandIn {
        StandIn::new(
            ZONE,
            Category::FloodRisk,
            "Long-term flood risk",
            SourceRef {
                dataset: "Flood Map for Planning and NaFRA2 (rivers and sea, surface water)".into(),
                ..classify::zones_source()
            },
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
        let point = Point::new(wgs84.longitude, wgs84.latitude);
        let (zones, rivers_and_sea, surface_water) = join3(
            self.read::<ZoneMatch>(fx, &self.zones, point),
            self.read::<BandMatch>(fx, &self.rivers_and_sea, point),
            self.read::<BandMatch>(fx, &self.surface_water, point),
        )
        .await;
        // The engine logs only a source that fails outright, so say which
        // collection failed here, where the others' cards still go out.
        for (collection, result) in [
            (FLOOD_ZONES.id, zones.as_ref().err()),
            (ROFRS.id, rivers_and_sea.as_ref().err()),
            (ROFSW.id, surface_water.as_ref().err()),
        ] {
            if let Some(err) = result {
                tracing::warn!(
                    source = %SourceId::EaFloodRisk,
                    collection,
                    error = %ErrorChain(err),
                    "flood risk collection failed",
                );
            }
        }
        // Nothing answered: let the engine show its stand-in with the reason.
        if let (Err(err), Err(_), Err(_)) = (&zones, &rivers_and_sea, &surface_water) {
            return Err(err.clone());
        }
        Ok(Findings {
            zones,
            rivers_and_sea,
            surface_water,
        })
    }

    fn classify(
        &self,
        ctx: &ReportContext,
        findings: Findings,
        _retrieval: &Retrieval,
    ) -> Vec<CatchCard> {
        // Nothing was recorded with the engine: each card carries its own
        // dataset's retrieval (see `read`).
        classify::cards(ctx, &findings)
    }
}
