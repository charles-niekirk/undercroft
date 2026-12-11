//! Deprivation: where the property's neighbourhood (its LSOA) ranks in its
//! own nation's index, read from the tables `undercroft ingest imd` and
//! `undercroft ingest wimd` load.
//!
//! One card, `deprivation.index`, always `INFO`:
//!
//! - **England:** the English Indices of Deprivation 2025 (File 7, as
//!   corrected on 17 November 2025), 33,755 LSOAs.
//! - **Wales:** the Welsh Index of Multiple Deprivation 2025, 1,917 LSOAs.
//!
//! The LSOA is the one postcodes.io gives for the postcode. Ranks are never
//! compared across nations: the card names its index and how many LSOAs it
//! ranks, and says so. Scotland (SIMD) and Northern Ireland (NIMDM) are not
//! loaded, so they are out of jurisdiction.
//!
//! Without a database the source is `NOT_CONFIGURED`; with one where the
//! nation's index is not loaded, `NOT_CONFIGURED` too. An LSOA the index does
//! not have (or no LSOA) is `NO_PROPERTY_MATCH`.

mod classify;
mod model;

use std::time::Duration;

use sqlx::PgPool;
use time::Date;
use undercroft_core::{
    Attribution, CardId, CatchCard, Category, Country, OGL_V3, SourceId, SourceRef,
};
use undercroft_engine::{
    Fetcher, ReportContext, Requirements, Retrieval, Source, SourceError, StandIn, coverage,
};

pub use classify::{AREA_CAVEAT, NATIONS_CAVEAT};
pub use model::{Deprivation, Domain, Index};

/// The card this source produces, and the one that stands in for it.
pub const DEPRIVATION_CARD: CardId = CardId::from_static("deprivation.index");

const CARD_TITLE: &str = "Neighbourhood deprivation";

/// The setting the source needs: a database with the indices loaded.
pub const DATABASE_ENV: &str = "UNDERCROFT_DATABASE_URL";

const IMD_URL: &str =
    "https://www.gov.uk/government/statistics/english-indices-of-deprivation-2025";
const WIMD_URL: &str = "https://www.gov.wales/welsh-index-multiple-deprivation-2025";
const OGL_URL: &str = "https://www.nationalarchives.gov.uk/doc/open-government-licence/version/3/";

/// The deprivation source.
#[derive(Debug, Clone)]
pub struct Deprivations {
    db: Option<PgPool>,
}

impl Deprivations {
    /// Reads the indices from `db`. `None` is `NOT_CONFIGURED`.
    pub fn new(db: Option<PgPool>) -> Self {
        Self { db }
    }
}

impl Source for Deprivations {
    type Payload = Deprivation;

    fn id(&self) -> SourceId {
        SourceId::Deprivation
    }

    fn jurisdictions(&self) -> &'static [Country] {
        coverage::ENGLAND_AND_WALES
    }

    fn requires(&self) -> Requirements {
        Requirements::coordinates().key(DATABASE_ENV, self.db.is_some())
    }

    /// The indices change every few years; a report is cached for its own
    /// TTL anyway, and a new release is loaded in one swap.
    fn ttl(&self) -> Duration {
        Duration::from_hours(30 * 24)
    }

    fn timeout(&self) -> Duration {
        Duration::from_secs(2)
    }

    /// No upstream client: the database has no breaker of its own.
    fn breakers(&self) -> Vec<undercroft_upstream::BreakerState> {
        Vec::new()
    }

    fn stand_in(&self) -> StandIn {
        StandIn::new(
            DEPRIVATION_CARD,
            Category::Neighbourhood,
            CARD_TITLE,
            source_ref(None),
        )
    }

    fn attributions(&self) -> Vec<Attribution> {
        vec![
            Attribution {
                text: "Contains public sector information licensed under the Open Government \
                       Licence v3.0: English Indices of Deprivation 2025, Ministry of Housing, \
                       Communities and Local Government."
                    .into(),
                url: Some(OGL_URL.into()),
            },
            Attribution {
                text: "Contains public sector information licensed under the Open Government \
                       Licence v3.0: Welsh Index of Multiple Deprivation 2025, Welsh Government."
                    .into(),
                url: Some(OGL_URL.into()),
            },
        ]
    }

    async fn fetch(&self, ctx: &ReportContext, fx: &Fetcher) -> Result<Deprivation, SourceError> {
        let pool = self.db.as_ref().ok_or(SourceError::NotConfigured)?;
        let lsoa21 = ctx.lsoa21.as_deref().ok_or(SourceError::NoPropertyMatch)?;
        let index = Index::of(lsoa21).ok_or(SourceError::NoPropertyMatch)?;
        let (version, _loaded_at) =
            crate::db::within(fx, crate::db::release(pool, index.dataset()))
                .await?
                .ok_or(SourceError::NotConfigured)?;
        let found = crate::db::within(fx, model::read(pool, index, lsoa21))
            .await?
            .ok_or(SourceError::NoPropertyMatch)?;
        fx.record(crate::db::retrieval(fx, release_date(&version)?));
        Ok(found)
    }

    fn classify(
        &self,
        _ctx: &ReportContext,
        found: Deprivation,
        retrieval: &Retrieval,
    ) -> Vec<CatchCard> {
        classify::classify(&found, retrieval)
    }
}

/// A release `YYYY-MM` as its first day.
fn release_date(version: &str) -> Result<Date, SourceError> {
    let bad = || undercroft_upstream::UpstreamError::decode(format!("release {version:?}"));
    let (year, month) = version.split_once('-').ok_or_else(bad)?;
    let year: i32 = year.parse().map_err(|_| bad())?;
    let month: u8 = month.parse().map_err(|_| bad())?;
    let month = time::Month::try_from(month).map_err(|_| bad())?;
    Ok(Date::from_calendar_date(year, month, 1).map_err(|_| bad())?)
}

fn source_ref(index: Option<Index>) -> SourceRef {
    match index {
        Some(Index::England) => SourceRef::new(
            SourceId::Deprivation,
            "English Indices of Deprivation 2025 (MHCLG)",
            IMD_URL,
            OGL_V3,
        ),
        Some(Index::Wales) => SourceRef::new(
            SourceId::Deprivation,
            "Welsh Index of Multiple Deprivation 2025 (Welsh Government)",
            WIMD_URL,
            OGL_V3,
        ),
        None => SourceRef::new(
            SourceId::Deprivation,
            "English and Welsh indices of deprivation 2025",
            IMD_URL,
            OGL_V3,
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_release_is_dated_by_its_month() {
        assert_eq!(
            release_date("2025-11").unwrap(),
            time::macros::date!(2025 - 11 - 01)
        );
        assert!(release_date("2025").is_err());
        assert!(release_date("2025-13").is_err());
    }

    #[test]
    fn without_a_database_it_is_not_configured() {
        assert_eq!(
            Deprivations::new(None).requires(),
            Requirements::coordinates().key(DATABASE_ENV, false)
        );
    }
}
