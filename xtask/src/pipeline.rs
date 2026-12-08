//! The report pipeline as `serve` runs it, without the HTTP layer or the
//! report cache: the geocoder, then every registered source through the
//! engine.

use std::time::Duration;

use anyhow::Context as _;
use undercroft_cache::Cache;
use undercroft_core::{Precision, ReportQuery, Uprn};
use undercroft_engine::{Engine, Run};
use undercroft_sources::{
    SourcesConfig,
    postcodes::{GeocodeError, Geocoder},
    register,
};
use undercroft_upstream::Instant;

/// Long enough for a cold report at the police's pace (13 requests at 3 a
/// second) with dense months' slow answers. Neither recording nor the smoke
/// check is testing speed.
pub const DEADLINE: Duration = Duration::from_secs(60);

pub struct Pipeline {
    cache: Cache,
    engine: Engine,
    geocoder: Geocoder,
}

impl Pipeline {
    pub fn new(config: &SourcesConfig) -> anyhow::Result<Self> {
        let cache = Cache::builder().build();
        let engine =
            register(Engine::builder(cache.clone()).deadline(DEADLINE), config)?.build()?;
        let geocoder = Geocoder::new(cache.clone(), config)?;
        Ok(Self {
            cache,
            engine,
            geocoder,
        })
    }

    /// The report for `postcode` and how long it may be cached (not at all
    /// if anything on it failed, was stale or is incomplete), once every
    /// fetch it started has landed (fetches outlive a report that stops
    /// waiting for them).
    pub async fn report(&self, postcode: &str) -> anyhow::Result<Result<Run, GeocodeError>> {
        self.report_at(postcode, None).await
    }

    /// [`report`](Self::report), or with `pinned`, the report for that UPRN
    /// as if OS Open UPRN put it at the postcode's centre: building
    /// precision, at the same point. There is no database here, so this is
    /// how a scenario records a UPRN report: the point-based sources make
    /// the very requests the postcode's report makes, and the UPRN-keyed
    /// ones (EPC) are recorded for the UPRN. The scenario test loads the
    /// same made-up UPRN at that point.
    pub async fn report_at(
        &self,
        postcode: &str,
        pinned: Option<u64>,
    ) -> anyhow::Result<Result<Run, GeocodeError>> {
        let uprn = pinned
            .map(|uprn| Uprn::new(uprn).with_context(|| format!("UPRN {uprn}")))
            .transpose()?;
        let query = ReportQuery {
            postcode: postcode
                .parse()
                .with_context(|| format!("postcode {postcode}"))?,
            uprn,
        };
        let deadline = Instant::now() + DEADLINE;
        let mut ctx = match self.geocoder.geocode(query, deadline).await {
            Ok(ctx) => ctx,
            Err(err) => return Ok(Err(err)),
        };
        if uprn.is_some() {
            ctx.precision = Precision::BuildingUprn;
            ctx.uprn = uprn;
        }
        let run = self.engine.run_until(ctx, deadline).await;
        self.cache.drain(DEADLINE).await;
        Ok(Ok(run))
    }
}
