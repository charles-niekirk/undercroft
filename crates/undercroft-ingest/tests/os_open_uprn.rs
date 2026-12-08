//! OS Open UPRN, loaded from the 1,081-row sample of the 2026-10 release.

mod common;

use common::{append_line, zip_fixture, zip_sample};
use sqlx::PgPool;
use undercroft_core::{Bng, Coordinates, Uprn, Wgs84};
use undercroft_ingest::{
    IngestError, LookupError, Outcome, dataset, load_archive, loaded_dataset, uprn_point,
};

const SAMPLE_ROWS: u64 = 1_081;

fn uprn(value: u64) -> Uprn {
    Uprn::new(value).unwrap()
}

async fn load_sample(pool: &PgPool, dir: &tempfile::TempDir) -> Result<Outcome, IngestError> {
    let archive = dir.path().join("osopenuprn_202610_csv.zip");
    zip_sample("os-open-uprn", &archive);
    load_archive(pool, dataset("os-open-uprn").unwrap(), &archive, false).await
}

async fn row_count(pool: &PgPool) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM os_open_uprn")
        .fetch_one(pool)
        .await
        .unwrap()
}

#[sqlx::test(migrations = "../../migrations")]
async fn loads_the_sample_and_records_the_release(pool: PgPool) {
    let dir = tempfile::tempdir().unwrap();

    let outcome = load_sample(&pool, &dir).await.unwrap();

    assert_eq!(
        outcome,
        Outcome::Loaded {
            version: "2026-10".into(),
            rows: SAMPLE_ROWS
        }
    );
    let record = loaded_dataset(&pool, "os-open-uprn")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(record.version, "2026-10");
    assert_eq!(record.row_count, 1_081);
    assert_eq!(
        record.attribution,
        "Contains OS data © Crown copyright and database right 2026"
    );
    assert_eq!(
        record.licence,
        "OS OpenData, under the Open Government Licence v3.0"
    );
    assert_eq!(row_count(&pool).await, 1_081);
}

#[sqlx::test(migrations = "../../migrations")]
async fn uprn_point_gives_both_coordinate_pairs_as_published(pool: PgPool) {
    let dir = tempfile::tempdir().unwrap();
    load_sample(&pool, &dir).await.unwrap();

    // 43068503,321713.00,198579.00,51.6804982,-3.1337163
    let point = uprn_point(&pool, uprn(43_068_503)).await.unwrap().unwrap();

    assert_eq!(point.uprn, uprn(43_068_503));
    assert_eq!(
        point.coordinates,
        Coordinates {
            wgs84: Wgs84 {
                latitude: 51.680_498_2,
                longitude: -3.133_716_3
            },
            bng: Some(Bng {
                easting: 321_713.0,
                northing: 198_579.0
            }),
        }
    );
}

#[sqlx::test(migrations = "../../migrations")]
async fn uprn_point_is_none_for_an_unlisted_uprn(pool: PgPool) {
    let dir = tempfile::tempdir().unwrap();
    load_sample(&pool, &dir).await.unwrap();

    assert_eq!(uprn_point(&pool, uprn(1)).await.unwrap(), None);
}

#[sqlx::test(migrations = "../../migrations")]
async fn uprn_point_says_when_nothing_is_loaded(pool: PgPool) {
    let error = uprn_point(&pool, uprn(1)).await.unwrap_err();

    assert!(
        matches!(&error, LookupError::NotLoaded { table } if table == "os_open_uprn"),
        "{error:?}"
    );
}

#[sqlx::test(migrations = "../../migrations")]
async fn rerunning_the_same_release_is_a_no_op_unless_forced(pool: PgPool) {
    let dir = tempfile::tempdir().unwrap();
    load_sample(&pool, &dir).await.unwrap();
    let first = loaded_dataset(&pool, "os-open-uprn")
        .await
        .unwrap()
        .unwrap();
    let archive = dir.path().join("osopenuprn_202610_csv.zip");
    let os = dataset("os-open-uprn").unwrap();

    let again = load_archive(&pool, os, &archive, false).await.unwrap();
    assert_eq!(
        again,
        Outcome::AlreadyLoaded {
            version: "2026-10".into()
        }
    );
    assert_eq!(
        loaded_dataset(&pool, "os-open-uprn")
            .await
            .unwrap()
            .unwrap(),
        first
    );

    let forced = load_archive(&pool, os, &archive, true).await.unwrap();
    assert_eq!(
        forced,
        Outcome::Loaded {
            version: "2026-10".into(),
            rows: SAMPLE_ROWS
        }
    );
    assert_eq!(row_count(&pool).await, 1_081);
}

/// The sample with its data file renamed to the next release and `line`
/// appended.
fn next_release_with(dir: &tempfile::TempDir, line: &'static str) -> std::path::PathBuf {
    let archive = dir.path().join("osopenuprn_202611_csv.zip");
    zip_fixture("os-open-uprn", &archive, |name, bytes| {
        Some(if name == "osopenuprn_202610.csv" {
            ("osopenuprn_202611.csv".to_owned(), append_line(bytes, line))
        } else {
            (name.to_owned(), bytes)
        })
    });
    archive
}

async fn assert_2026_10_live(pool: &PgPool) {
    assert_eq!(row_count(pool).await, 1_081);
    let record = loaded_dataset(pool, "os-open-uprn").await.unwrap().unwrap();
    assert_eq!(
        (record.version.as_str(), record.row_count),
        ("2026-10", 1_081)
    );
}

#[sqlx::test(migrations = "../../migrations")]
async fn a_bad_row_fails_the_load_and_keeps_the_old_release(pool: PgPool) {
    let dir = tempfile::tempdir().unwrap();
    load_sample(&pool, &dir).await.unwrap();
    let archive = next_release_with(&dir, "100,358260.99,not-a-number,51.4526038,-2.6020703");

    let error = load_archive(&pool, dataset("os-open-uprn").unwrap(), &archive, false)
        .await
        .unwrap_err();

    match error {
        IngestError::Row { file, line, reason } => {
            assert_eq!(file, "osopenuprn_202611.csv");
            assert_eq!(line, 1_083);
            assert!(reason.contains("Y_COORDINATE"), "{reason}");
        }
        other => panic!("unexpected {other:?}"),
    }
    assert_2026_10_live(&pool).await;
}

#[sqlx::test(migrations = "../../migrations")]
async fn swapped_coordinates_are_rejected(pool: PgPool) {
    let dir = tempfile::tempdir().unwrap();
    load_sample(&pool, &dir).await.unwrap();
    // Latitude and longitude the wrong way round.
    let archive = next_release_with(&dir, "100,358260.99,172796.83,-2.6020703,51.4526038");

    let error = load_archive(&pool, dataset("os-open-uprn").unwrap(), &archive, false)
        .await
        .unwrap_err();

    assert!(matches!(error, IngestError::Row { .. }), "{error:?}");
    assert_2026_10_live(&pool).await;
}

#[sqlx::test(migrations = "../../migrations")]
async fn a_duplicate_uprn_fails_the_load_and_keeps_the_old_release(pool: PgPool) {
    let dir = tempfile::tempdir().unwrap();
    load_sample(&pool, &dir).await.unwrap();
    let archive = next_release_with(&dir, "43068503,321713.00,198579.00,51.6804982,-3.1337163");

    let error = load_archive(&pool, dataset("os-open-uprn").unwrap(), &archive, false)
        .await
        .unwrap_err();

    assert!(matches!(error, IngestError::Database(_)), "{error:?}");
    assert_2026_10_live(&pool).await;
}

#[sqlx::test(migrations = "../../migrations")]
async fn an_unexpected_header_is_rejected_before_loading(pool: PgPool) {
    let dir = tempfile::tempdir().unwrap();
    let archive = dir.path().join("renamed.zip");
    zip_fixture("os-open-uprn", &archive, |name, bytes| {
        let text = String::from_utf8(bytes).unwrap();
        Some((
            name.to_owned(),
            text.replacen("LATITUDE,LONGITUDE", "LONGITUDE,LATITUDE", 1)
                .into_bytes(),
        ))
    });

    let error = load_archive(&pool, dataset("os-open-uprn").unwrap(), &archive, false)
        .await
        .unwrap_err();

    assert!(matches!(error, IngestError::Layout { .. }), "{error:?}");
    assert!(
        loaded_dataset(&pool, "os-open-uprn")
            .await
            .unwrap()
            .is_none()
    );
}

#[sqlx::test(migrations = "../../migrations")]
async fn a_truncated_archive_is_rejected(pool: PgPool) {
    let dir = tempfile::tempdir().unwrap();
    let archive = dir.path().join("osopenuprn_202610_csv.zip");
    zip_sample("os-open-uprn", &archive);
    let bytes = std::fs::read(&archive).unwrap();
    std::fs::write(&archive, &bytes[..bytes.len() / 2]).unwrap();

    let error = load_archive(&pool, dataset("os-open-uprn").unwrap(), &archive, false)
        .await
        .unwrap_err();

    assert!(matches!(error, IngestError::Archive { .. }), "{error:?}");
}

/// The sample's first `rows` rows, as release `stamp` (`YYYYMM`).
fn release_of_rows(dir: &tempfile::TempDir, stamp: &str, rows: usize) -> std::path::PathBuf {
    let archive = dir.path().join(format!("osopenuprn_{stamp}_csv.zip"));
    let stamp = stamp.to_owned();
    zip_fixture("os-open-uprn", &archive, move |name, bytes| {
        Some(if name == "osopenuprn_202610.csv" {
            let kept: Vec<u8> = bytes
                .split_inclusive(|&b| b == b'\n')
                .take(rows + 1)
                .flatten()
                .copied()
                .collect();
            (format!("osopenuprn_{stamp}.csv"), kept)
        } else {
            (name.to_owned(), bytes)
        })
    });
    archive
}

#[sqlx::test(migrations = "../../migrations")]
async fn a_far_smaller_release_is_refused_unless_forced(pool: PgPool) {
    let dir = tempfile::tempdir().unwrap();
    load_sample(&pool, &dir).await.unwrap();
    let archive = release_of_rows(&dir, "202611", 900);
    let os = dataset("os-open-uprn").unwrap();

    let error = load_archive(&pool, os, &archive, false).await.unwrap_err();
    assert!(
        matches!(
            error,
            IngestError::TooFewRows {
                rows: 900,
                live: 1_081,
                min: 973
            }
        ),
        "{error:?}"
    );
    assert_2026_10_live(&pool).await;

    let forced = load_archive(&pool, os, &archive, true).await.unwrap();
    assert_eq!(
        forced,
        Outcome::Loaded {
            version: "2026-11".into(),
            rows: 900
        }
    );
}

#[sqlx::test(migrations = "../../migrations")]
async fn a_release_just_inside_the_threshold_loads(pool: PgPool) {
    let dir = tempfile::tempdir().unwrap();
    load_sample(&pool, &dir).await.unwrap();
    let archive = release_of_rows(&dir, "202611", 973);

    let outcome = load_archive(&pool, dataset("os-open-uprn").unwrap(), &archive, false)
        .await
        .unwrap();

    assert!(
        matches!(outcome, Outcome::Loaded { rows: 973, .. }),
        "{outcome:?}"
    );
}

#[sqlx::test(migrations = "../../migrations")]
async fn an_older_release_is_refused_unless_forced(pool: PgPool) {
    let dir = tempfile::tempdir().unwrap();
    load_sample(&pool, &dir).await.unwrap();
    let archive = release_of_rows(&dir, "202609", 1_081);
    let os = dataset("os-open-uprn").unwrap();

    let error = load_archive(&pool, os, &archive, false).await.unwrap_err();
    assert!(
        matches!(&error, IngestError::OlderRelease { version, live } if version == "2026-09" && live == "2026-10"),
        "{error:?}"
    );
    assert_2026_10_live(&pool).await;

    let forced = load_archive(&pool, os, &archive, true).await.unwrap();
    assert!(
        matches!(&forced, Outcome::Loaded { version, .. } if version == "2026-09"),
        "{forced:?}"
    );
}
