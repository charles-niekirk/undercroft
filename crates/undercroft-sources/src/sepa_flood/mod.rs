//! SEPA flood maps, Scotland only: the Flood Maps `ArcGIS` service
//! (`Open/Flood_Maps`).
//!
//! SEPA publishes each hazard (rivers, coastal, surface water and small
//! watercourses) as three layers, one per likelihood: High (a 10 year return
//! period, a 10% chance each year), Medium (200 years, 0.5%) and Low (1,000
//! years, 0.1%). Each is asked whether it holds the property's point. Rivers
//! and the coast make one card (`flood.rivers-sea`) and surface water the
//! other (`flood.surface-water`), the same ids and the same severity mapping
//! as the Environment Agency's long-term flood risk cards: High is `RED`,
//! Medium `AMBER`, Low and unmapped `CLEAR`.
//!
//! The bands are SEPA's own, not the EA's: SEPA's High is a 1 in 10 year
//! flood, where the EA's is 1 in 30, and SEPA's Medium (1 in 200) is the
//! planning-relevant extent. Each card says which chance it means. The
//! climate change layers are not read. Each layer is cached on its own for 30
//! days.

mod client;
mod model;

use std::time::Duration;

use futures_util::future::{join, join_all};
use geo::Point;
use undercroft_cache::Fetched;
use undercroft_core::{Attribution, CatchCard, Category, Country, OGL_V3, SourceId, SourceRef};
use undercroft_engine::{
    Fetcher, ReportContext, Retrieval, Source, SourceError, StandIn, coverage,
};
use undercroft_upstream::{BuildError, ErrorChain, UpstreamConfig, Url};

use crate::devolved_flood::{self, Agency, Band, Findings, Hazard, Layer, LayerRead, ZONE};
pub use client::DEFAULT_BASE_URL;
use client::{RIVERS_AND_SEA, SURFACE_WATER, SepaClient, SepaLayer};

/// How long each layer's matches for a point are kept. SEPA revised the maps
/// on 25 February 2025.
pub const TTL: Duration = Duration::from_hours(30 * 24);

/// The attribution the service states: "Any use of these products must fully
/// acknowledge the sources of the data." SEPA's longer per-dataset statements
/// are in a PDF that no longer exists at the URL the service gives (see
/// `docs/SOURCES.md`).
pub const ATTRIBUTION: &str =
    "©SEPA 2025; this SEPA product is licensed under the Open Government Licence version 3.0";

/// What SEPA's flood map terms say about individual properties.
pub const INDIVIDUAL_PROPERTY_CAVEAT: &str = "SEPA's terms for its flood maps say they are \
    indicative and of a strategic nature, and that it is inappropriate to use them to assess \
    flood risk to an individual property.";

/// Said on every card: what a clear result does and does not mean.
const COVERAGE_CAVEAT: &str = "SEPA's maps leave out areas where it has too little confidence in \
    the data or has none, so an area with no mapped flood extent can still flood.";

const OGL_URL: &str = "https://www.nationalarchives.gov.uk/doc/open-government-licence/version/3/";
const SERVICE_URL: &str = "https://map.sepa.org.uk/server/rest/services/Open/Flood_Maps/MapServer";

fn dataset(hazard: Hazard) -> SourceRef {
    let name = match hazard {
        Hazard::RiversAndSea => "SEPA Flood Maps: river and coastal flooding, present day",
        Hazard::SurfaceWater => {
            "SEPA Flood Maps: surface water and small watercourses flooding, present day"
        }
    };
    SourceRef::new(SourceId::SepaFlood, name, SERVICE_URL, OGL_V3)
}

/// What a band means, from the service's own descriptions: High is a 10 year
/// return period, Medium 200 years, Low 1,000 years, for every layer.
fn chance(_layer: Layer, band: Band) -> &'static str {
    match band {
        Band::High => "the extent of a flood with a 10% (1 in 10) chance each year",
        Band::Medium => "the extent of a flood with a 0.5% (1 in 200) chance each year",
        Band::Low => "the extent of a flood with a 0.1% (1 in 1,000) chance each year",
    }
}

const AGENCY: Agency = Agency {
    name: "SEPA",
    short: "SEPA",
    map: "flood maps",
    noun: "likelihood",
    caveats: &[INDIVIDUAL_PROPERTY_CAVEAT, COVERAGE_CAVEAT],
    defences: None,
    dataset,
    chance,
};

/// The SEPA flood maps source.
#[derive(Debug, Clone)]
pub struct SepaFlood {
    client: SepaClient,
    ttl: Duration,
}

impl SepaFlood {
    pub fn new(config: &UpstreamConfig) -> Result<Self, BuildError> {
        Self::build(config, None)
    }

    /// Calls `base_url` instead of [`DEFAULT_BASE_URL`], e.g. a mock server
    /// in tests.
    pub fn with_base_url(config: &UpstreamConfig, base_url: &Url) -> Result<Self, BuildError> {
        Self::build(config, Some(base_url))
    }

    fn build(config: &UpstreamConfig, base_url: Option<&Url>) -> Result<Self, BuildError> {
        Ok(Self {
            client: SepaClient::new(config, base_url)?,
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

    /// One layer's matches for `point`, through the cache, with how they
    /// were retrieved. Not recorded with the engine: each card is stamped
    /// from its own layers.
    async fn read(&self, fx: &Fetcher, layer: SepaLayer, point: Point<f64>) -> LayerRead {
        let client = self.client.clone();
        // 6 decimal places is about 0.1 m, finer than any input point.
        let key = format!("{}/{:.6},{:.6}", layer.id, point.x(), point.y());
        fx.cached_with_retrieval(&key, self.ttl, move |deadline| async move {
            let (matches, issued) = client.contained(layer, point, deadline).await?;
            Ok(match issued {
                Some(date) => Fetched::new(matches).with_data_as_of(date),
                None => Fetched::new(matches),
            })
        })
        .await
    }

    /// One hazard: every layer of it, read together.
    async fn hazard(
        &self,
        fx: &Fetcher,
        layers: &[SepaLayer],
        point: Point<f64>,
    ) -> Result<devolved_flood::Read, SourceError> {
        let reads = join_all(layers.iter().map(|&layer| self.read(fx, layer, point))).await;
        let reads: Vec<(Layer, LayerRead)> = layers
            .iter()
            .zip(reads)
            .map(|(layer, read)| {
                if let Err(err) = &read {
                    // The engine logs only a source that fails outright.
                    tracing::warn!(
                        source = %SourceId::SepaFlood,
                        layer = layer.id,
                        error = %ErrorChain(err),
                        "flood layer failed",
                    );
                }
                (layer.layer, read)
            })
            .collect();
        devolved_flood::combine(reads)
    }
}

impl Source for SepaFlood {
    type Payload = Findings;

    fn id(&self) -> SourceId {
        SourceId::SepaFlood
    }

    fn jurisdictions(&self) -> &'static [Country] {
        coverage::SCOTLAND
    }

    fn ttl(&self) -> Duration {
        self.ttl
    }

    fn timeout(&self) -> Duration {
        Duration::from_secs(5)
    }

    fn breakers(&self) -> Vec<undercroft_upstream::BreakerState> {
        vec![self.client.breaker_state()]
    }

    fn stand_in(&self) -> StandIn {
        StandIn::new(
            ZONE,
            Category::FloodRisk,
            "Long-term flood risk",
            dataset(Hazard::RiversAndSea),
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
        let (rivers_and_sea, surface_water) = join(
            self.hazard(fx, &RIVERS_AND_SEA, point),
            self.hazard(fx, &SURFACE_WATER, point),
        )
        .await;
        // Nothing answered: let the engine show its stand-in with the reason.
        if let (Err(err), Err(_)) = (&rivers_and_sea, &surface_water) {
            return Err(err.clone());
        }
        // A card rated from some layers while another could not be read is
        // not final: do not cache the report.
        if [&rivers_and_sea, &surface_water]
            .into_iter()
            .any(|read| read.as_ref().is_ok_and(|read| !read.unchecked.is_empty()))
        {
            fx.mark_incomplete();
        }
        Ok(Findings {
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
        // layers' retrieval (see `read`).
        devolved_flood::cards(ctx, &AGENCY, &findings)
    }
}
