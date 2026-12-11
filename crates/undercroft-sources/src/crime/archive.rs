//! Reads of data.police.uk's bulk archive, loaded into PostGIS by
//! `undercroft ingest police-archive` (see `undercroft-ingest`'s `police`
//! module for the tables and how gaps and baselines are worked out).
//!
//! The archive holds every street crime of England, Wales and Northern Ireland
//! for 24 months, so the cell's months come from one query instead of one API
//! request each, and every LSOA has a baseline to compare with.

use geo::Point;
use sqlx::PgPool;
use time::{Date, OffsetDateTime};

use super::model::{MonthTally, Tally, YearMonth};

/// The dataset `undercroft ingest` records the archive under.
pub const DATASET: &str = "police-archive";

/// The API's radius, a mile, exactly. Measured on the spheroid, as PostGIS
/// does for `geography`, this matched the API crime for crime around
/// Tewkesbury (see the comparison test below).
const RADIUS: f64 = 1_609.344;

/// The archive release that is loaded.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Release {
    /// Its newest month.
    pub latest: YearMonth,
    /// When it was loaded.
    pub loaded_at: OffsetDateTime,
}

/// What the archive says about one LSOA: its crimes in the archive's two
/// 12-month windows, where it ranks among the LSOAs of England and Wales, and
/// the months its police force left gaps in.
#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
pub struct LsoaBaseline {
    pub lsoa21: String,
    /// The force and district the LSOA's crimes are judged complete against.
    pub force: String,
    pub district: String,
    /// Crimes in the latest 12 months, and in the 12 before.
    pub recent: i32,
    pub previous: i32,
    /// Months in each window when the area's force published well under its
    /// usual number of crimes (or nothing to judge by).
    pub recent_gaps: Vec<Date>,
    pub previous_gaps: Vec<Date>,
    pub recent_from: Date,
    pub recent_to: Date,
    /// The share of complete LSOAs with fewer recent crimes, in whole per cent.
    /// `None` when this LSOA has a gap in its recent window.
    pub percentile: Option<i32>,
    /// How many LSOAs it was compared with.
    pub compared: i32,
    /// The fewest recent crimes that put an LSOA in the top tenth.
    pub top_decile_from: Option<i32>,
}

/// The loaded release, if there is one.
pub async fn release(pool: &PgPool) -> Result<Option<Release>, sqlx::Error> {
    crate::db::release(pool, DATASET)
        .await?
        .map(|(version, loaded_at)| {
            let latest = version
                .parse()
                .map_err(|e| sqlx::Error::Decode(Box::new(e)))?;
            Ok(Release { latest, loaded_at })
        })
        .transpose()
}

/// Every street crime within a mile of `centre` from `from` to `to`, counted
/// by month, category and outcome. Every month of the range is in the answer,
/// oldest first, with no tallies if it had no crimes.
pub async fn months(
    pool: &PgPool,
    centre: Point<f64>,
    from: YearMonth,
    to: YearMonth,
) -> Result<Vec<MonthTally>, sqlx::Error> {
    let rows: Vec<(Date, String, Option<String>, i64)> = sqlx::query_as(
        "SELECT month, category, outcome, count(*) \
         FROM police_crimes \
         WHERE ST_DWithin(geog, ST_SetSRID(ST_MakePoint($1, $2), 4326)::geography, $3) \
           AND month BETWEEN $4 AND $5 \
         GROUP BY 1, 2, 3 \
         ORDER BY 1, 2, 3 NULLS FIRST",
    )
    .bind(centre.x())
    .bind(centre.y())
    .bind(RADIUS)
    .bind(from.first_day())
    .bind(to.first_day())
    .fetch_all(pool)
    .await?;

    let mut months = Vec::new();
    let mut month = from;
    loop {
        months.push(MonthTally {
            month,
            tallies: Vec::new(),
        });
        if month == to {
            break;
        }
        month = month.next();
    }
    for (date, category, outcome, count) in rows {
        let month = YearMonth::of(date);
        let Some(tally) = months.iter_mut().find(|m| m.month == month) else {
            continue;
        };
        tally.tallies.push(Tally {
            category,
            outcome,
            count: u32::try_from(count).unwrap_or(u32::MAX),
        });
    }
    for month in &mut months {
        // The same order `MonthTally::count` gives the API's crimes.
        month
            .tallies
            .sort_by(|a, b| (&a.category, &a.outcome).cmp(&(&b.category, &b.outcome)));
    }
    Ok(months)
}

/// The months from `from` to `to` when a police force covering the circle
/// around `centre` published well under its usual number of crimes, so the
/// circle's count for them is too low.
///
/// The forces are those of the LSOAs the circle's crimes fall in, each judged
/// in the district it polices them in. A force missing from a month entirely
/// still covers the circle through its other months.
pub async fn gaps(
    pool: &PgPool,
    centre: Point<f64>,
    from: YearMonth,
    to: YearMonth,
) -> Result<Vec<YearMonth>, sqlx::Error> {
    let rows: Vec<(Date,)> = sqlx::query_as(
        "WITH lsoas AS ( \
             SELECT DISTINCT lsoa21 FROM police_crimes \
             WHERE ST_DWithin(geog, ST_SetSRID(ST_MakePoint($1, $2), 4326)::geography, $3) \
               AND lsoa21 IS NOT NULL), \
         areas AS (SELECT DISTINCT b.force, b.district \
                   FROM police_lsoa_crime b JOIN lsoas USING (lsoa21)) \
         SELECT DISTINCT a.month FROM police_area_months a JOIN areas USING (force, district) \
         WHERE NOT a.complete AND a.month BETWEEN $4 AND $5 \
         ORDER BY 1",
    )
    .bind(centre.x())
    .bind(centre.y())
    .bind(RADIUS)
    .bind(from.first_day())
    .bind(to.first_day())
    .fetch_all(pool)
    .await?;
    Ok(rows
        .into_iter()
        .map(|(date,)| YearMonth::of(date))
        .collect())
}

/// Whether `lsoa21` is an LSOA of England or Wales: one the archive ranks,
/// and one with no crime in it only when its force published none.
pub fn in_england_or_wales(lsoa21: &str) -> bool {
    lsoa21.len() == 9
        && (lsoa21.starts_with("E01") || lsoa21.starts_with("W01"))
        && lsoa21[3..].bytes().all(|b| b.is_ascii_digit())
}

/// The baseline for `lsoa21`, if the archive has crimes in it.
pub async fn baseline(pool: &PgPool, lsoa21: &str) -> Result<Option<LsoaBaseline>, sqlx::Error> {
    sqlx::query_as(
        "SELECT lsoa21, force, district, recent, previous, recent_gaps, previous_gaps, \
                recent_from, recent_to, percentile, compared, top_decile_from \
         FROM police_lsoa_crime WHERE lsoa21 = $1",
    )
    .bind(lsoa21)
    .fetch_optional(pool)
    .await
}

#[cfg(test)]
mod tests {
    //! The archive sample in `fixtures/ingest/police-archive` holds every
    //! street crime within 1.7 km of the middle of Tewkesbury's grid cell, cut
    //! from the October 2026 archive.

    use std::fs::{self, File};
    use std::io::Write;
    use std::path::Path;

    use serde_json::Value;
    use time::Month;
    use undercroft_ingest::{dataset, load_archive};
    use zip::ZipWriter;
    use zip::write::SimpleFileOptions;

    use super::super::model::Crime;
    use super::*;

    /// The middle of GL20 5SL's 250 m grid cell.
    fn tewkesbury() -> Point<f64> {
        Point::new(-2.159_388, 51.991_875)
    }

    fn fixtures() -> &'static Path {
        Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/../../fixtures"))
    }

    /// Zips the archive sample as the real release is laid out, and loads it.
    async fn load(pool: &PgPool) {
        let root = fixtures().join("ingest/police-archive");
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("2026-10.zip");
        let mut zip = ZipWriter::new(File::create(&path).unwrap());
        let mut months: Vec<_> = fs::read_dir(&root)
            .unwrap()
            .map(|e| e.unwrap().path())
            .filter(|p| p.is_dir())
            .collect();
        months.sort();
        for month in months {
            let mut files: Vec<_> = fs::read_dir(&month)
                .unwrap()
                .map(|e| e.unwrap().path())
                .collect();
            files.sort();
            for file in files {
                let name = file.strip_prefix(&root).unwrap().to_str().unwrap();
                zip.start_file(name, SimpleFileOptions::default()).unwrap();
                zip.write_all(&fs::read(&file).unwrap()).unwrap();
            }
        }
        zip.finish().unwrap();
        load_archive(pool, dataset(DATASET).unwrap(), &path, false)
            .await
            .unwrap();
    }

    /// March 2026 as data.police.uk's API gave it for the same point, recorded
    /// on 11 December 2026.
    fn api_march() -> MonthTally {
        let path = fixtures()
            .join("police_uk/get-data-police-uk-api-crimes-street-all-crime-ad537dbdaa6a.json");
        let recorded: Value = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
        assert!(
            recorded["key"]
                .as_str()
                .unwrap()
                .ends_with("date=2026-03&lat=51.991875&lng=-2.159388")
        );
        let crimes: Vec<Crime> =
            serde_json::from_value(recorded["response"]["body"]["json"].clone()).unwrap();
        MonthTally::count(YearMonth::new(2026, Month::March), &crimes).unwrap()
    }

    #[sqlx::test(migrations = "../../migrations")]
    async fn the_archive_counts_a_month_as_the_api_does(pool: PgPool) {
        load(&pool).await;
        let march = YearMonth::new(2026, Month::March);
        let archive = months(&pool, tewkesbury(), march, march).await.unwrap();

        let api = api_march();
        assert_eq!(api.total(), 57);
        assert_eq!(archive, vec![api]);
    }

    #[sqlx::test(migrations = "../../migrations")]
    async fn the_release_and_every_month_of_the_window_are_read(pool: PgPool) {
        assert_eq!(release(&pool).await.unwrap(), None);
        load(&pool).await;

        let release = release(&pool).await.unwrap().unwrap();
        assert_eq!(release.latest, YearMonth::new(2026, Month::October));

        let year = months(
            &pool,
            tewkesbury(),
            YearMonth::new(2025, Month::November),
            release.latest,
        )
        .await
        .unwrap();
        assert_eq!(year.len(), 12);
        assert_eq!(year[0].month, YearMonth::new(2025, Month::November));
        assert_eq!(year[11].month, release.latest);
        assert!(year.iter().all(|m| m.total() > 0));

        // Far from the sample: every month is there, with nothing in it.
        let empty = months(
            &pool,
            Point::new(-1.0, 53.0),
            YearMonth::new(2026, Month::September),
            release.latest,
        )
        .await
        .unwrap();
        assert_eq!(empty.len(), 2);
        assert!(empty.iter().all(|m| m.tallies.is_empty()));
    }

    #[sqlx::test(migrations = "../../migrations")]
    async fn gaps_and_baselines_come_from_the_derived_tables(pool: PgPool) {
        load(&pool).await;
        let gaps = gaps(
            &pool,
            tewkesbury(),
            YearMonth::new(2025, Month::November),
            YearMonth::new(2026, Month::October),
        )
        .await
        .unwrap();
        // Gloucestershire's thin Tewkesbury months in the real data.
        assert_eq!(
            gaps,
            vec![
                YearMonth::new(2026, Month::March),
                YearMonth::new(2026, Month::April),
                YearMonth::new(2026, Month::September),
            ]
        );

        let found = baseline(&pool, "E01022459").await.unwrap().unwrap();
        assert_eq!(found.force, "gloucestershire");
        assert_eq!(found.district, "Tewkesbury");
        assert_eq!(found.recent_gaps.len(), 3);
        assert_eq!(found.percentile, None);
        assert_eq!(baseline(&pool, "E01999999").await.unwrap(), None);
    }
}
