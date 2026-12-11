//! data.police.uk's archive, loaded from the sample cut from the October 2026
//! archive: every street crime within 1.7 km of the middle of Tewkesbury's
//! 250 m grid cell (GL20 5SL) from November 2024 to October 2026, plus a
//! little of October 2024 and of the other file kinds, which are not loaded.

mod common;

use std::path::Path;

use common::{zip_fixture, zip_sample};
use sqlx::PgPool;
use time::Date;
use time::macros::date;
use undercroft_ingest::{IngestError, Outcome, dataset, load_archive, loaded_dataset};

/// Street crimes in the sample's 24 months.
const ROWS: u64 = 1_917;

async fn load(pool: &PgPool, archive: &Path) -> Result<Outcome, IngestError> {
    load_archive(pool, dataset("police-archive").unwrap(), archive, false).await
}

async fn load_with(
    pool: &PgPool,
    edit: impl Fn(&str, Vec<u8>) -> Option<(String, Vec<u8>)>,
) -> Result<Outcome, IngestError> {
    let dir = tempfile::tempdir().unwrap();
    let archive = dir.path().join("2026-10.zip");
    zip_fixture("police-archive", &archive, edit);
    load(pool, &archive).await
}

async fn load_sample(pool: &PgPool) {
    load_with(pool, |name, bytes| Some((name.to_owned(), bytes)))
        .await
        .unwrap();
}

/// Gloucestershire's Tewkesbury months that are well below its usual in the
/// real data: fewer than two thirds of its upper-quartile month.
const REAL_GAPS: [Date; 3] = [
    date!(2026 - 03 - 01),
    date!(2026 - 04 - 01),
    date!(2026 - 09 - 01),
];

/// Each Gloucestershire file's crimes repeated until it has at least 80, as
/// if the force had published its usual number every month, so the sample
/// has no gap.
fn without_gaps(name: &str, bytes: Vec<u8>) -> (String, Vec<u8>) {
    let bytes = if name.ends_with("-gloucestershire-street.csv") {
        let text = String::from_utf8(bytes).unwrap();
        let (header, body) = text.split_once('\n').unwrap();
        let rows: Vec<&str> = body.split_inclusive('\n').collect();
        let padded: String = rows
            .iter()
            .cycle()
            .take(rows.len().max(80))
            .copied()
            .collect();
        format!("{header}\n{padded}").into_bytes()
    } else {
        bytes
    };
    (name.to_owned(), bytes)
}

/// Keeps only the header and the first `keep` rows of a CSV.
fn truncate(bytes: &[u8], keep: usize) -> Vec<u8> {
    let text = std::str::from_utf8(bytes).unwrap();
    let lines: Vec<&str> = text.split_inclusive('\n').take(keep + 1).collect();
    lines.concat().into_bytes()
}

#[derive(Debug, sqlx::FromRow)]
struct LsoaCrime {
    force: String,
    district: String,
    recent: i32,
    previous: i32,
    recent_gaps: Vec<Date>,
    previous_gaps: Vec<Date>,
    recent_from: Date,
    recent_to: Date,
    percentile: Option<i32>,
    compared: i32,
    top_decile_from: Option<i32>,
}

async fn lsoa(pool: &PgPool, code: &str) -> LsoaCrime {
    sqlx::query_as(
        "SELECT force, district, recent, previous, recent_gaps, previous_gaps, recent_from, \
         recent_to, percentile, compared, top_decile_from FROM police_lsoa_crime WHERE lsoa21 = $1",
    )
    .bind(code)
    .fetch_one(pool)
    .await
    .unwrap()
}

async fn area_month(pool: &PgPool, force: &str, district: &str, month: Date) -> (i32, bool) {
    sqlx::query_as(
        "SELECT crimes, complete FROM police_area_months \
         WHERE force = $1 AND district = $2 AND month = $3",
    )
    .bind(force)
    .bind(district)
    .bind(month)
    .fetch_one(pool)
    .await
    .unwrap()
}

#[sqlx::test(migrations = "../../migrations")]
async fn loads_the_latest_24_months_of_street_crimes(pool: PgPool) {
    let dir = tempfile::tempdir().unwrap();
    let archive = dir.path().join("2026-10.zip");
    zip_sample("police-archive", &archive);

    let outcome = load(&pool, &archive).await.unwrap();

    assert_eq!(
        outcome,
        Outcome::Loaded {
            version: "2026-10".into(),
            rows: ROWS,
        }
    );
    let record = loaded_dataset(&pool, "police-archive")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(record.version, "2026-10");
    assert_eq!(
        record.attribution,
        "Contains public sector information from data.police.uk licensed under the Open \
         Government Licence v3.0."
    );
    let (first, last): (Date, Date) =
        sqlx::query_as("SELECT min(month), max(month) FROM police_crimes")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(
        (first, last),
        (date!(2024 - 11 - 01), date!(2026 - 10 - 01))
    );
}

#[sqlx::test(migrations = "../../migrations")]
async fn crimes_keep_the_api_category_outcome_lsoa_and_exact_point(pool: PgPool) {
    load_sample(&pool).await;

    // The first crime of the March 2026 Gloucestershire file.
    let row: (
        String,
        String,
        Option<String>,
        Option<String>,
        Option<String>,
        String,
    ) = sqlx::query_as(
        "SELECT force, category, outcome, lsoa21, district, ST_AsText(geog) \
             FROM police_crimes WHERE month = '2026-03-01' AND force = 'gloucestershire' \
             AND category = 'other-theft' AND lsoa21 = 'E01022455' LIMIT 1",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        row,
        (
            "gloucestershire".into(),
            "other-theft".into(),
            Some("Investigation complete; no suspect identified".into()),
            Some("E01022455".into()),
            Some("Tewkesbury".into()),
            "POINT(-2.146851 51.995022)".into(),
        )
    );
    let categories: Vec<String> =
        sqlx::query_scalar("SELECT DISTINCT category FROM police_crimes ORDER BY 1")
            .fetch_all(&pool)
            .await
            .unwrap();
    assert!(
        categories.contains(&"violent-crime".to_owned()),
        "{categories:?}"
    );
    assert!(categories.contains(&"anti-social-behaviour".to_owned()));
    assert!(
        categories.iter().all(|c| !c.contains(' ')),
        "{categories:?}"
    );
    // Anti-social behaviour never has an outcome.
    let asb_outcomes: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM police_crimes \
         WHERE category = 'anti-social-behaviour' AND outcome IS NOT NULL",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(asb_outcomes, 0);
}

#[sqlx::test(migrations = "../../migrations")]
async fn a_month_missing_from_the_window_is_refused(pool: PgPool) {
    let error = load_with(&pool, |name, bytes| {
        (!name.starts_with("2025-06/")).then(|| (name.to_owned(), bytes))
    })
    .await
    .unwrap_err();

    assert!(
        matches!(&error, IngestError::Layout { reason, .. } if reason.contains("2025-06")),
        "{error:?}"
    );
}

#[sqlx::test(migrations = "../../migrations")]
async fn a_month_without_a_single_crime_is_refused(pool: PgPool) {
    // October's only file, emptied: a month no force published is not one
    // to rank against.
    let error = load_with(&pool, |name, bytes| {
        let bytes = if name == "2026-10/2026-10-gloucestershire-street.csv" {
            truncate(&bytes, 0)
        } else {
            bytes
        };
        Some((name.to_owned(), bytes))
    })
    .await
    .unwrap_err();

    assert!(
        matches!(&error, IngestError::Layout { reason, .. } if reason.contains("2026-10")),
        "{error:?}"
    );
}

#[sqlx::test(migrations = "../../migrations")]
async fn a_crime_from_another_month_is_refused(pool: PgPool) {
    let error = load_with(&pool, |name, bytes| {
        let bytes = if name == "2026-03/2026-03-gloucestershire-street.csv" {
            String::from_utf8(bytes)
                .unwrap()
                .replacen(",2026-03,", ",2026-02,", 1)
                .into_bytes()
        } else {
            bytes
        };
        Some((name.to_owned(), bytes))
    })
    .await
    .unwrap_err();

    assert!(
        matches!(&error, IngestError::Row { reason, .. } if reason.contains("2026-02")),
        "{error:?}"
    );
}

#[sqlx::test(migrations = "../../migrations")]
async fn the_real_low_months_are_gaps_and_leave_tewkesbury_unranked(pool: PgPool) {
    load_sample(&pool).await;

    let lsoa = lsoa(&pool, "E01022455").await;
    assert_eq!(lsoa.recent_gaps, REAL_GAPS);
    assert_eq!(lsoa.previous_gaps, []);
    assert_eq!(lsoa.percentile, None);
    // No LSOA in the sample is complete, so none is ranked and there is no
    // top decile to reach.
    assert_eq!((lsoa.compared, lsoa.top_decile_from), (0, None));
    let (crimes, complete) = area_month(
        &pool,
        "gloucestershire",
        "Tewkesbury",
        date!(2026 - 03 - 01),
    )
    .await;
    assert_eq!((crimes, complete), (57, false));
}

#[sqlx::test(migrations = "../../migrations")]
async fn lsoa_counts_cover_both_windows_with_a_percentile(pool: PgPool) {
    load_with(&pool, |name, bytes| Some(without_gaps(name, bytes)))
        .await
        .unwrap();

    let lsoa = lsoa(&pool, "E01022455").await;
    assert_eq!(lsoa.force, "gloucestershire");
    assert_eq!(lsoa.district, "Tewkesbury");
    assert_eq!(
        (lsoa.recent_from, lsoa.recent_to),
        (date!(2025 - 11 - 01), date!(2026 - 10 - 01))
    );
    let (recent, previous): (i64, i64) = sqlx::query_as(
        "SELECT count(*) FILTER (WHERE month >= '2025-11-01'), \
                count(*) FILTER (WHERE month < '2025-11-01') \
         FROM police_crimes WHERE lsoa21 = 'E01022455' AND force <> 'btp'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        (i64::from(lsoa.recent), i64::from(lsoa.previous)),
        (recent, previous)
    );
    assert_eq!(lsoa.recent_gaps, []);
    assert_eq!(lsoa.previous_gaps, []);
    // Compared only with the sample's other complete LSOAs, but compared.
    assert!(lsoa.compared > 1);
    assert!(lsoa.percentile.is_some_and(|p| (0..100).contains(&p)));
    let top = lsoa.top_decile_from.unwrap();
    assert_eq!(
        lsoa.percentile.unwrap() >= 90,
        lsoa.recent >= top,
        "the percentile and the top-decile count agree"
    );
}

#[sqlx::test(migrations = "../../migrations")]
async fn a_month_far_below_the_areas_usual_is_a_gap_and_its_lsoas_are_not_ranked(pool: PgPool) {
    // March 2026 as a force that published only 3 crimes for it.
    load_with(&pool, |name, bytes| {
        let (name, bytes) = without_gaps(name, bytes);
        let bytes = if name == "2026-03/2026-03-gloucestershire-street.csv" {
            truncate(&bytes, 3)
        } else {
            bytes
        };
        Some((name, bytes))
    })
    .await
    .unwrap();

    let (crimes, complete) = area_month(
        &pool,
        "gloucestershire",
        "Tewkesbury",
        date!(2026 - 03 - 01),
    )
    .await;
    assert_eq!((crimes, complete), (3, false));
    let (_, april) = area_month(
        &pool,
        "gloucestershire",
        "Tewkesbury",
        date!(2026 - 04 - 01),
    )
    .await;
    assert!(april);

    let lsoa = lsoa(&pool, "E01022455").await;
    assert_eq!(lsoa.recent_gaps, [date!(2026 - 03 - 01)]);
    assert_eq!(lsoa.percentile, None, "a gappy LSOA is not ranked");
    // Every Tewkesbury LSOA shares the gap, and none is ranked.
    let ranked: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM police_lsoa_crime \
         WHERE district = 'Tewkesbury' AND percentile IS NOT NULL",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(ranked, 0);
}

#[sqlx::test(migrations = "../../migrations")]
async fn a_force_that_published_nothing_for_a_month_leaves_a_gap(pool: PgPool) {
    // An empty file, beside West Mercia's for the same month.
    load_with(&pool, |name, bytes| {
        let (name, bytes) = without_gaps(name, bytes);
        let bytes = if name == "2026-07/2026-07-gloucestershire-street.csv" {
            truncate(&bytes, 0)
        } else {
            bytes
        };
        Some((name, bytes))
    })
    .await
    .unwrap();

    let (crimes, complete) = area_month(
        &pool,
        "gloucestershire",
        "Tewkesbury",
        date!(2026 - 07 - 01),
    )
    .await;
    assert_eq!((crimes, complete), (0, false));
    assert_eq!(
        lsoa(&pool, "E01022455").await.recent_gaps,
        [date!(2026 - 07 - 01)]
    );
}

#[sqlx::test(migrations = "../../migrations")]
async fn a_gap_in_the_earlier_window_leaves_the_latest_ranked(pool: PgPool) {
    load_with(&pool, |name, bytes| {
        let (name, bytes) = without_gaps(name, bytes);
        let bytes = if name == "2025-04/2025-04-gloucestershire-street.csv" {
            truncate(&bytes, 0)
        } else {
            bytes
        };
        Some((name, bytes))
    })
    .await
    .unwrap();

    let lsoa = lsoa(&pool, "E01022455").await;
    assert_eq!(lsoa.previous_gaps, [date!(2025 - 04 - 01)]);
    assert_eq!(lsoa.recent_gaps, []);
    assert!(lsoa.percentile.is_some());
}

#[sqlx::test(migrations = "../../migrations")]
async fn an_lsoa_seen_only_through_another_forces_few_crimes_is_not_ranked(pool: PgPool) {
    // As Greater Manchester's LSOAs are: their own force publishes nothing,
    // and other forces place a few crimes there. Here Gloucestershire's
    // crimes in E01022462 go, leaving West Mercia's two.
    load_with(&pool, |name, bytes| {
        let (name, bytes) = without_gaps(name, bytes);
        let bytes = if name.ends_with("-gloucestershire-street.csv") {
            let text = String::from_utf8(bytes).unwrap();
            text.split_inclusive('\n')
                .filter(|line| !line.contains(",E01022462,"))
                .collect::<String>()
                .into_bytes()
        } else {
            bytes
        };
        Some((name, bytes))
    })
    .await
    .unwrap();

    let lsoa = lsoa(&pool, "E01022462").await;
    assert_eq!(
        (lsoa.force.as_str(), lsoa.recent + lsoa.previous),
        ("west-mercia", 2)
    );
    assert_eq!(lsoa.percentile, None);
    assert_eq!(
        lsoa.recent_gaps.len(),
        12,
        "every month of a tiny area is a gap"
    );
    // Its neighbours, policed by Gloucestershire, are still ranked.
    assert!(self::lsoa(&pool, "E01022459").await.percentile.is_some());
}
