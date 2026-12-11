//! Radon potential, from the BGS/UKHSA Indicative Atlas of Radon for Great
//! Britain (1 km grid), loaded into `PostGIS` by `undercroft ingest radon`.
//!
//! The source reads `radon_grid` through the database pool in
//! [`SourcesConfig::database`](crate::SourcesConfig::database). Without one it
//! is `NOT_CONFIGURED`, as it is before the first ingest. See [`classify`]
//! for how the atlas's squares are read: conservatively near an edge, and a
//! missing square is never "low".

mod classify;

use std::time::Duration;

use sqlx::PgPool;
use time::OffsetDateTime;
use undercroft_core::{Attribution, CatchCard, Category, Country, Freshness, SourceId};
use undercroft_engine::{
    Fetcher, ReportContext, Requirements, Retrieval, Source, SourceError, StandIn, coverage,
};
use undercroft_ingest::{
    LookupError, loaded_dataset, radon_attribution, radon_release_date, radon_squares,
};
use undercroft_upstream::UpstreamError;

use crate::SourcesConfig;

pub use classify::{
    BUILDING_MARGIN_METRES, Findings, INDICATIVE_CAVEAT, POSTCODE_MARGIN_METRES, RADON,
};

/// The name `undercroft ingest` loads the atlas under, and the setting a
/// deployment needs for it.
const DATABASE_ENV: &str = "UNDERCROFT_DATABASE_URL";

/// The Open Government Licence v3.0.
const OGL_URL: &str = "https://www.nationalarchives.gov.uk/doc/open-government-licence/version/3/";

/// The radon source.
#[derive(Debug, Clone)]
pub struct Radon {
    pool: Option<PgPool>,
}

impl Radon {
    /// Reads the atlas through the deployment's database, if it has one.
    pub fn new(config: &SourcesConfig) -> Self {
        Self {
            pool: config.database.as_ref().map(|db| db.pool().clone()),
        }
    }

    /// Reads the atlas through `pool`.
    pub fn with_pool(pool: PgPool) -> Self {
        Self { pool: Some(pool) }
    }
}

/// A failed read, as the error the engine turns into an `UNAVAILABLE` card.
fn unavailable(error: LookupError) -> SourceError {
    match error {
        // Nothing loaded yet: the deployment is not set up for this source.
        LookupError::NotLoaded { .. } => SourceError::NotConfigured,
        LookupError::Database(error) => {
            tracing::warn!(source = %SourceId::Radon, %error, "radon lookup failed");
            SourceError::from(UpstreamError::decode("the radon grid could not be read"))
        }
    }
}

impl Source for Radon {
    type Payload = Findings;

    fn id(&self) -> SourceId {
        SourceId::Radon
    }

    fn jurisdictions(&self) -> &'static [Country] {
        coverage::GREAT_BRITAIN
    }

    fn requires(&self) -> Requirements {
        Requirements::coordinates().key(DATABASE_ENV, self.pool.is_some())
    }

    fn ttl(&self) -> Duration {
        // A bulk dataset, remade every few years: nothing here is cached, so
        // this only bounds how long a report that used it is kept.
        Duration::from_hours(30 * 24)
    }

    fn timeout(&self) -> Duration {
        Duration::from_secs(3)
    }

    fn breakers(&self) -> Vec<undercroft_upstream::BreakerState> {
        // No upstream is called.
        Vec::new()
    }

    fn stand_in(&self) -> StandIn {
        StandIn::new(
            RADON,
            Category::Ground,
            "Radon potential",
            classify::source(),
        )
    }

    fn attributions(&self) -> Vec<Attribution> {
        vec![Attribution {
            text: radon_attribution(),
            url: Some(OGL_URL.into()),
        }]
    }

    async fn fetch(&self, ctx: &ReportContext, fx: &Fetcher) -> Result<Findings, SourceError> {
        let Some(pool) = &self.pool else {
            return Err(SourceError::NotConfigured);
        };
        // The atlas is on the British National Grid. Undercroft never
        // converts from WGS84 itself, so a property without grid coordinates
        // cannot be placed: that is a failed check, not a low one.
        let Some(bng) = ctx.coordinates.bng else {
            return Err(SourceError::NoPropertyMatch);
        };
        let margin = classify::margin_metres(ctx.precision);
        let (east, north) = classify::wanted(bng.easting, bng.northing, margin);
        let squares = radon_squares(pool, east, north)
            .await
            .map_err(unavailable)?;
        let release = loaded_dataset(pool, "radon")
            .await
            .map_err(|error| unavailable(LookupError::from(error)))?
            // Squares but no release row: not a load that finished.
            .ok_or(SourceError::NotConfigured)?;
        // Read from our own copy, now. It is the release, not the load, that
        // dates the data: a load's age must not count against how long a
        // report that used it may be cached.
        fx.record(Retrieval {
            retrieved_at: OffsetDateTime::now_utc(),
            freshness: Freshness::Cached,
            data_as_of: radon_release_date(&release.version),
        });
        Ok(Findings {
            easting: bng.easting,
            northing: bng.northing,
            margin_metres: margin,
            squares,
        })
    }

    fn classify(
        &self,
        ctx: &ReportContext,
        findings: Findings,
        retrieval: &Retrieval,
    ) -> Vec<CatchCard> {
        vec![classify::card(ctx, &findings, retrieval)]
    }
}
