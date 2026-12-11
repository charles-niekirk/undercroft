//! Natural Resources Wales flood risk, Wales only: Flood Risk Assessment
//! Wales (FRAW), read from the `DataMapWales` WFS.
//!
//! Three polygon layers (rivers, the sea, surface water and small
//! watercourses), each holding High, Medium and Low risk polygons, are asked
//! whether they hold the property's point. Rivers and the sea make one card
//! (`flood.rivers-sea`) and surface water the other (`flood.surface-water`),
//! the same ids and the same severity mapping as the Environment Agency's
//! long-term flood risk cards, so a client reads one shape in either country.
//! Each layer is cached on its own for 30 days.
//!
//! This is FRAW, the present-day defended risk map, which NRW says has no
//! official status for planning. The Flood Map for Planning (TAN 15) is
//! not used: its coming into force is suspended (see `docs/SOURCES.md`).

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
use client::{NrwClient, NrwLayer, RIVERS, SEA, SURFACE_WATER};

/// How long each layer's matches for a point are kept. NRW republishes the
/// Wales Flood Map twice a year, in May and November.
pub const TTL: Duration = Duration::from_hours(30 * 24);

/// NRW's attribution statement for Flood Risk Assessment Wales. It is NRW's
/// wording except for the year after "Wallingford HydroSolutions Limited",
/// which NRW's page carries as the current year (2026 in December 2026): it
/// would only go stale here.
pub const ATTRIBUTION: &str = "Contains Natural Resources Wales information © Natural Resources \
    Body for Wales and database right. All rights reserved. Flood flow estimates are based \
    upon FEH methodology and data, © and database right UKCEH 2015*, using WinFap FEH and/or \
    the Revitalised Flood Hydrograph Modelling Tool © Wallingford HydroSolutions Limited \
    or its licensors. Catchment descriptors or other extracts from the FEH Web-Service, if \
    supplied, are © and database right UKCEH 2015*. All rights reserved. *UKCEH 2015. The Flood \
    Estimation Handbook (FEH) Online Service, UK Centre for Ecology & Hydrology, Wallingford, \
    Oxon, UK. Contains Ordnance Survey Data. Ordnance Survey Licence number AC0000849444. \
    Crown Copyright and Database Right.";

/// NRW's own warning, from the dataset's metadata, on every card.
pub const INDIVIDUAL_PROPERTY_CAVEAT: &str = "Natural Resources Wales says its flood mapping \
    is based on areas at risk of flooding and is not specific to individual properties.";

/// Said on every card: FRAW is not the planning map.
pub const NOT_FOR_PLANNING_CAVEAT: &str = "This is NRW's Flood Risk Assessment Wales map of \
    present-day flood risk, which has no official status for planning. Planning flood zones \
    (TAN 15) are set by the local planning authority.";

/// Said on every card: what a clear result does and does not mean.
const COVERAGE_CAVEAT: &str = "Flood risk can exist where no flood extent is mapped, for \
    example from watercourses or drains the national models do not include.";

const DATASET_URL: &str =
    "https://datamap.gov.wales/layergroups/inspire-nrw:FloodRiskAssessmentWales";
const OGL_URL: &str = "https://www.nationalarchives.gov.uk/doc/open-government-licence/version/3/";

fn dataset(hazard: Hazard) -> SourceRef {
    let name = match hazard {
        Hazard::RiversAndSea => {
            "Flood Risk Assessment Wales: Flood Risk from Rivers and Flood Risk from the Sea"
        }
        Hazard::SurfaceWater => {
            "Flood Risk Assessment Wales: Flood Risk from Surface Water and Small Watercourses"
        }
    };
    SourceRef::new(SourceId::NrwFlood, name, DATASET_URL, OGL_V3)
}

/// What a band means, from NRW's metadata: the sea's Medium and Low bands
/// start at 1 in 200, not 1 in 100.
fn chance(layer: Layer, band: Band) -> &'static str {
    match (layer, band) {
        (_, Band::High) => "a chance of flooding each year of greater than 1 in 30 (3.3%)",
        (Layer::Sea, Band::Medium) => {
            "a chance of flooding each year of between 1 in 200 (0.5%) and 1 in 30 (3.3%)"
        }
        (_, Band::Medium) => {
            "a chance of flooding each year of between 1 in 100 (1%) and 1 in 30 (3.3%)"
        }
        (Layer::Sea, Band::Low) => {
            "a chance of flooding each year of between 1 in 1,000 (0.1%) and 1 in 200 (0.5%)"
        }
        (_, Band::Low) => {
            "a chance of flooding each year of between 1 in 1,000 (0.1%) and 1 in 100 (1%)"
        }
    }
}

const AGENCY: Agency = Agency {
    name: "Natural Resources Wales",
    short: "NRW",
    map: "Flood Risk Assessment Wales map",
    noun: "risk",
    caveats: &[
        INDIVIDUAL_PROPERTY_CAVEAT,
        NOT_FOR_PLANNING_CAVEAT,
        COVERAGE_CAVEAT,
    ],
    defences: Some(", taking flood defences into account where NRW has information"),
    dataset,
    chance,
};

/// The NRW flood risk source.
#[derive(Debug, Clone)]
pub struct NrwFlood {
    client: NrwClient,
    ttl: Duration,
}

impl NrwFlood {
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
            client: NrwClient::new(config, base_url)?,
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
    async fn read(&self, fx: &Fetcher, layer: NrwLayer, point: Point<f64>) -> LayerRead {
        let client = self.client.clone();
        // 6 decimal places is about 0.1 m, finer than any input point.
        let key = format!("{}/{:.6},{:.6}", layer.type_name, point.x(), point.y());
        fx.cached_with_retrieval(&key, self.ttl, move |deadline| async move {
            let (matches, published) = client.contained(layer, point, deadline).await?;
            Ok(match published {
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
        layers: &[NrwLayer],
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
                        source = %SourceId::NrwFlood,
                        layer = layer.type_name,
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

impl Source for NrwFlood {
    type Payload = Findings;

    fn id(&self) -> SourceId {
        SourceId::NrwFlood
    }

    fn jurisdictions(&self) -> &'static [Country] {
        coverage::WALES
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
            self.hazard(fx, &[RIVERS, SEA], point),
            self.hazard(fx, &[SURFACE_WATER], point),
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
