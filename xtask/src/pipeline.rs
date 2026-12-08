//! The report pipeline as `serve` runs it, without the HTTP layer or the
//! report cache: the geocoder, then every registered source through the
//! engine.

use std::time::Duration;

use anyhow::Context as _;
use undercroft_cache::Cache;
use undercroft_core::{PropertyReport, ReportQuery};
use undercroft_engine::Engine;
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

    /// The report for `postcode`, once every fetch it started has landed
    /// (fetches outlive a report that stops waiting for them).
    pub async fn report(
        &self,
        postcode: &str,
    ) -> anyhow::Result<Result<PropertyReport, GeocodeError>> {
        let query = ReportQuery {
            postcode: postcode
                .parse()
                .with_context(|| format!("postcode {postcode}"))?,
            uprn: None,
        };
        let deadline = Instant::now() + DEADLINE;
        let ctx = match self.geocoder.geocode(query, deadline).await {
            Ok(ctx) => ctx,
            Err(err) => return Ok(Err(err)),
        };
        let run = self.engine.run_until(ctx, deadline).await;
        self.cache.drain(DEADLINE).await;
        Ok(Ok(run.report))
    }
}
