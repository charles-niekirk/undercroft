//! Environment Agency environmental extras, England only: historic landfill
//! sites within 250 m, reservoir flood extents, and the National Coastal
//! Erosion Risk Mapping (NCERM).
//!
//! Landfill and erosion are OGC API Features collections queried with a small
//! box around the property's point, as for long-term flood risk
//! (`flood_risk`): the upstream's box filter matches feature envelopes, so
//! [`model`] measures every feature itself, and a truncated or paged read is
//! an error, never "none found". Reservoir extents are national polygons of
//! up to 12 MB each, which the OGC API cannot leave out of the answer, so
//! they are asked of the same server's WFS with only the properties
//! requested (see [`client`]).
//!
//! Each dataset is cached on its own for 30 days and becomes its own card
//! (`environment.landfill`, `environment.reservoir-flood`,
//! `environment.coastal-erosion`). When one fails and the others answer, the
//! failed one is shown as its own `UNAVAILABLE` card; when all fail, the
//! engine shows the landfill stand-in.

mod classify;
mod client;
mod model;

use std::future::Future;
use std::time::Duration;

use futures_util::future::join4;
use geo::Point;
use serde::Serialize;
use serde::de::DeserializeOwned;
use undercroft_cache::Fetched;
use undercroft_core::{Attribution, CatchCard, Category, Country, SourceId, SourceRef};
use undercroft_engine::{
    Fetcher, ReportContext, Retrieval, Source, SourceError, StandIn, coverage,
};
use undercroft_upstream::{BuildError, ErrorChain, Instant, UpstreamConfig, UpstreamError, Url};

pub use classify::{
    EROSION, EROSION_SCOPE, Erosion, Findings, LANDFILL, LANDFILL_LICENCE, LANDFILL_SCOPE,
    RESERVOIR, RESERVOIR_SCOPE, ReservoirReads,
};
pub use client::{DEFAULT_BASE_URL, LANDFILL_RADIUS_METRES};
use client::{EaClient, LANDFILL as LANDFILL_COLLECTION, erosion_collection};
pub use model::{Epoch, ErosionZone, Extent, FeatureError, LandfillSite, Reservoir, Scenario};

/// How long each dataset's matches for a point are kept. Landfill is
/// updated about every six months, reservoir extents quarterly and NCERM
/// yearly.
pub const TTL: Duration = Duration::from_hours(30 * 24);

/// The attribution the reservoir and erosion datasets' pages give, verbatim.
pub const ATTRIBUTION: &str =
    "© Environment Agency copyright and/or database right 2025. All rights reserved.";

/// The attribution the historic landfill dataset's page gives, verbatim.
pub const LANDFILL_ATTRIBUTION: &str = "© Environment Agency copyright and/or database right \
    2024. All rights reserved. Contains information © Local Authorities";

/// The Open Government Licence v3.0.
const OGL_URL: &str = "https://www.nationalarchives.gov.uk/doc/open-government-licence/version/3/";

/// The Environment Agency Conditional Licence the landfill dataset is under.
const CONDITIONAL_LICENCE_URL: &str = "https://www.gov.uk/government/publications/environment-agency-conditional-licence/environment-agency-conditional-licence";

/// The EA environmental extras source.
#[derive(Debug, Clone)]
pub struct EaEnvironment {
    /// One client per service, so one failing service does not stop the
    /// others being asked.
    landfill: EaClient,
    reservoirs: EaClient,
    erosion: EaClient,
    ttl: Duration,
}

impl EaEnvironment {
    pub fn new(config: &UpstreamConfig) -> Result<Self, BuildError> {
        Self::build(config, None)
    }

    /// Calls `base_url` instead of [`DEFAULT_BASE_URL`], e.g. a mock server
    /// in tests. The dataset paths are appended to it.
    pub fn with_base_url(config: &UpstreamConfig, base_url: &Url) -> Result<Self, BuildError> {
        Self::build(config, Some(base_url))
    }

    fn build(config: &UpstreamConfig, base_url: Option<&Url>) -> Result<Self, BuildError> {
        Ok(Self {
            landfill: EaClient::new(config, base_url)?,
            reservoirs: EaClient::new(config, base_url)?,
            erosion: EaClient::new(config, base_url)?,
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

    /// One read through the cache, with how it was retrieved. Not recorded
    /// with the engine: each card is stamped with its own dataset's
    /// retrieval.
    async fn read<T, F, Fut>(
        &self,
        fx: &Fetcher,
        key: String,
        fetch: F,
    ) -> Result<(T, Retrieval), SourceError>
    where
        T: Serialize + DeserializeOwned + Clone + Send + Sync + 'static,
        F: FnOnce(Instant) -> Fut + Send + 'static,
        Fut: Future<Output = Result<T, UpstreamError>> + Send + 'static,
    {
        fx.cached_with_retrieval(&key, self.ttl, move |deadline| async move {
            Ok(Fetched::new(fetch(deadline).await?))
        })
        .await
    }

    async fn reservoir_extent(
        &self,
        fx: &Fetcher,
        extent: Extent,
        point: Point<f64>,
    ) -> Result<(Vec<Reservoir>, Retrieval), SourceError> {
        let client = self.reservoirs.clone();
        let key = cache_key(extent.type_name(), point);
        self.read(fx, key, move |deadline| async move {
            client.reservoirs(extent, point, deadline).await
        })
        .await
    }

    async fn erosion(
        &self,
        fx: &Fetcher,
        scenario: Scenario,
        epoch: Epoch,
        point: Point<f64>,
    ) -> Result<(Vec<ErosionZone>, Retrieval), SourceError> {
        let client = self.erosion.clone();
        let key = cache_key(erosion_collection(scenario, epoch).id, point);
        self.read(fx, key, move |deadline| async move {
            client.erosion(scenario, epoch, point, deadline).await
        })
        .await
    }
}

/// 6 decimal places is about 0.1 m, finer than any input point.
fn cache_key(id: &str, point: Point<f64>) -> String {
    format!("{id}/{:.6},{:.6}", point.x(), point.y())
}

impl Source for EaEnvironment {
    type Payload = Findings;

    fn id(&self) -> SourceId {
        SourceId::EaEnvironment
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
        vec![
            self.landfill.breaker_state(),
            self.reservoirs.breaker_state(),
            self.erosion.breaker_state(),
        ]
    }

    fn stand_in(&self) -> StandIn {
        StandIn::new(
            LANDFILL,
            Category::Environment,
            "Historic landfill",
            SourceRef {
                dataset: "Environment Agency historic landfill, reservoir flood extents and \
                          coastal erosion"
                    .into(),
                ..classify::landfill_source()
            },
        )
    }

    fn attributions(&self) -> Vec<Attribution> {
        vec![
            Attribution {
                text: ATTRIBUTION.into(),
                url: Some(OGL_URL.into()),
            },
            Attribution {
                text: LANDFILL_ATTRIBUTION.into(),
                url: Some(CONDITIONAL_LICENCE_URL.into()),
            },
        ]
    }

    async fn fetch(&self, ctx: &ReportContext, fx: &Fetcher) -> Result<Findings, SourceError> {
        let wgs84 = ctx.coordinates.wgs84;
        let point = Point::new(wgs84.longitude, wgs84.latitude);

        let landfill = {
            let client = self.landfill.clone();
            self.read(
                fx,
                cache_key(LANDFILL_COLLECTION.id, point),
                move |deadline| async move { client.landfill(point, deadline).await },
            )
        };
        let reservoirs = async {
            let (wet_day, dry_day) = futures_util::future::join(
                self.reservoir_extent(fx, Extent::WetDay, point),
                self.reservoir_extent(fx, Extent::DryDay, point),
            )
            .await;
            ReservoirReads { wet_day, dry_day }
        };
        let erosion = async {
            let (plan_2055, plan_2105, no_intervention_2055, no_intervention_2105) = join4(
                self.erosion(fx, Scenario::Plan, Epoch::By2055, point),
                self.erosion(fx, Scenario::Plan, Epoch::By2105, point),
                self.erosion(fx, Scenario::NoIntervention, Epoch::By2055, point),
                self.erosion(fx, Scenario::NoIntervention, Epoch::By2105, point),
            )
            .await;
            Erosion {
                plan_2055,
                plan_2105,
                no_intervention_2055,
                no_intervention_2105,
            }
        };
        let (landfill, reservoirs, erosion) =
            futures_util::future::join3(landfill, reservoirs, erosion).await;

        // The engine logs only a source that fails outright, so say which
        // dataset failed here, where the others' cards still go out.
        let failures = [
            ("landfill", landfill.as_ref().err()),
            ("reservoirs/wet-day", reservoirs.wet_day.as_ref().err()),
            ("reservoirs/dry-day", reservoirs.dry_day.as_ref().err()),
            ("erosion/plan/2055", erosion.plan_2055.as_ref().err()),
            ("erosion/plan/2105", erosion.plan_2105.as_ref().err()),
            (
                "erosion/nfi/2055",
                erosion.no_intervention_2055.as_ref().err(),
            ),
            (
                "erosion/nfi/2105",
                erosion.no_intervention_2105.as_ref().err(),
            ),
        ];
        for (dataset, err) in failures {
            if let Some(err) = err {
                tracing::warn!(
                    source = %SourceId::EaEnvironment,
                    dataset,
                    error = %ErrorChain(err),
                    "environment dataset failed",
                );
            }
        }
        // Nothing answered: let the engine show its stand-in with the reason.
        if let (Err(err), true, true) = (&landfill, reservoirs.all_failed(), erosion.all_failed()) {
            return Err(err.clone());
        }
        Ok(Findings {
            landfill,
            reservoirs,
            erosion,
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
