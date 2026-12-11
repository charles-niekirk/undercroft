//! Road and rail noise, England only, from Defra's round 4 strategic noise
//! maps (Lden), read from the raster through its WCS.
//!
//! One card, `environment.noise`, rated by the louder of road and rail (see
//! [`classify`]). The dataset is a fixed publication (December 2023, "not
//! planned" to be updated until round 5), so an answer is cached for 90
//! days. Cards carry both `retrieved_at` (when the service was asked) and
//! `data_as_of` (the publication date, which is what the data describes).
//! Each mode is cached on its own, by the point and the reach read.

mod classify;
mod client;
mod model;

use std::time::Duration;

use undercroft_cache::Fetched;
use undercroft_core::{Attribution, CatchCard, Category, Country, SourceId};
use undercroft_engine::{
    Fetcher, ReportContext, Retrieval, Source, SourceError, StandIn, coverage,
};
use undercroft_upstream::{BuildError, ErrorChain, UpstreamConfig, Url};

pub use classify::{
    AMBER_DB, BUILDING_REACH_METRES, CUTOFF_DB, Findings, NO_LEVEL_CAVEAT, NOISE,
    POSTCODE_REACH_METRES, RED_DB, SCOPE, rate,
};
use client::NoiseClient;
pub use client::{DEFAULT_BASE_URL, Mode};
pub use model::{Grid, ModelError, Outcome};

/// How long a read is kept. The maps are a fixed publication, so this only
/// bounds how long a corrected republication would take to show.
pub const TTL: Duration = Duration::from_hours(90 * 24);

/// When round 4's noise maps were published (the datasets' creation and
/// revision date).
pub const PUBLISHED: time::Date = time::macros::date!(2023 - 12 - 08);

/// The attribution the datasets' pages give, verbatim.
pub const ATTRIBUTION: &str = "© Department for Environment, Food & Rural Affairs copyright \
    and/or database right 2023. All rights reserved.";

/// The Open Government Licence v3.0.
const OGL_URL: &str = "https://www.nationalarchives.gov.uk/doc/open-government-licence/version/3/";

/// The noise source.
#[derive(Debug, Clone)]
pub struct DefraNoise {
    /// One client per mode, so one failing service does not stop the other
    /// being asked.
    road: NoiseClient,
    rail: NoiseClient,
    ttl: Duration,
}

impl DefraNoise {
    pub fn new(config: &UpstreamConfig) -> Result<Self, BuildError> {
        Self::build(config, None)
    }

    /// Calls `base_url` instead of [`DEFAULT_BASE_URL`], e.g. a mock server
    /// in tests. The services' paths are appended to it.
    pub fn with_base_url(config: &UpstreamConfig, base_url: &Url) -> Result<Self, BuildError> {
        Self::build(config, Some(base_url))
    }

    fn build(config: &UpstreamConfig, base_url: Option<&Url>) -> Result<Self, BuildError> {
        Ok(Self {
            road: NoiseClient::new(config, base_url)?,
            rail: NoiseClient::new(config, base_url)?,
            ttl: TTL,
        })
    }

    /// Keeps reads for `ttl` instead of [`TTL`] (the cache's own ceilings
    /// still apply). For tests that need entries to expire.
    #[must_use]
    pub fn with_ttl(mut self, ttl: Duration) -> Self {
        self.ttl = ttl;
        self
    }

    async fn read(
        &self,
        fx: &Fetcher,
        mode: Mode,
        easting: f64,
        northing: f64,
        reach: f64,
    ) -> classify::Read {
        let client = match mode {
            Mode::Road => self.road.clone(),
            Mode::Rail => self.rail.clone(),
        };
        // 0.1 m is finer than any input point.
        let key = format!("{}/{reach}/{easting:.1},{northing:.1}", mode.label());
        fx.cached_with_retrieval(&key, self.ttl, move |deadline| async move {
            let outcome = client
                .read(mode, easting, northing, reach, deadline)
                .await?;
            Ok(Fetched::new(outcome).with_data_as_of(PUBLISHED))
        })
        .await
    }
}

impl Source for DefraNoise {
    type Payload = Findings;

    fn id(&self) -> SourceId {
        SourceId::DefraNoise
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
        vec![self.road.breaker_state(), self.rail.breaker_state()]
    }

    fn stand_in(&self) -> StandIn {
        StandIn::new(
            NOISE,
            Category::Environment,
            "Road and rail noise",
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
        // The rasters are on the British National Grid, and Undercroft never
        // converts to it: a property without grid coordinates cannot be
        // placed, which is a failed check, not a quiet one.
        let Some(bng) = ctx.coordinates.bng else {
            return Err(SourceError::NoPropertyMatch);
        };
        let reach = classify::reach_metres(ctx.precision);
        let (road, rail) = futures_util::future::join(
            self.read(fx, Mode::Road, bng.easting, bng.northing, reach),
            self.read(fx, Mode::Rail, bng.easting, bng.northing, reach),
        )
        .await;
        // The engine logs only a source that fails outright, so say which
        // mode failed here, where the other's answer still goes out.
        for (mode, read) in [(Mode::Road, &road), (Mode::Rail, &rail)] {
            if let Err(err) = read {
                tracing::warn!(
                    source = %SourceId::DefraNoise,
                    mode = mode.label(),
                    error = %ErrorChain(err),
                    "noise mode failed",
                );
            }
        }
        let findings = Findings { road, rail };
        // A card rated by one mode while the other could not be read is still
        // a card, but not one a later report should reuse: the other mode
        // may be louder.
        if findings.road.is_err() || findings.rail.is_err() {
            fx.mark_incomplete();
        }
        // Nothing answered: let the engine show its stand-in with the reason.
        if let (Err(err), true) = (&findings.road, findings.rail.is_err()) {
            return Err(err.clone());
        }
        Ok(findings)
    }

    fn classify(
        &self,
        ctx: &ReportContext,
        findings: Findings,
        _retrieval: &Retrieval,
    ) -> Vec<CatchCard> {
        // Nothing was recorded with the engine: the card carries its own
        // reads' retrievals, so the date it shows is the publication's.
        vec![classify::card(ctx, &findings)]
    }
}
