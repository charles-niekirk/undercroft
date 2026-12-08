//! ONSUD, loaded from the 1,081-row sample of the September 2026 release
//! (epoch 128): Bath (BA1 1), Cardiff (CF10 1) and Edinburgh (EH1 1), plus one
//! postcode from each of the other eight regions.

mod common;

use std::path::PathBuf;

use common::{append_line, zip_fixture, zip_sample};
use sqlx::PgPool;
use undercroft_core::{Bng, Coordinates, Postcode, Uprn, Wgs84};
use undercroft_ingest::{
    IngestError, LookupError, Outcome, dataset, load_archive, loaded_dataset, postcode_uprns,
};

const VERSION: &str = "2026-09 (epoch 128)";

fn postcode(value: &str) -> Postcode {
    value.parse().unwrap()
}

async fn load(
    pool: &PgPool,
    name: &str,
    archive: &std::path::Path,
) -> Result<Outcome, IngestError> {
    load_archive(pool, dataset(name).unwrap(), archive, false).await
}

async fn load_both(pool: &PgPool, dir: &tempfile::TempDir) {
    let onsud = dir.path().join("onsud.zip");
    zip_sample("onsud", &onsud);
    load(pool, "onsud", &onsud).await.unwrap();
    let uprn = dir.path().join("uprn.zip");
    zip_sample("os-open-uprn", &uprn);
    load(pool, "os-open-uprn", &uprn).await.unwrap();
}

#[sqlx::test(migrations = "../../migrations")]
async fn loads_every_region_file_and_records_the_release(pool: PgPool) {
    let dir = tempfile::tempdir().unwrap();
    let archive = dir.path().join("onsud.zip");
    zip_sample("onsud", &archive);

    let outcome = load(&pool, "onsud", &archive).await.unwrap();

    assert_eq!(
        outcome,
        Outcome::Loaded {
            version: VERSION.into(),
            rows: 1_081
        }
    );
    let record = loaded_dataset(&pool, "onsud").await.unwrap().unwrap();
    assert_eq!(record.version, VERSION);
    assert_eq!(record.row_count, 1_081);
    assert_eq!(record.licence, "Open Government Licence v3.0");
    assert!(record.attribution.starts_with(
        "Contains OS data © Crown copyright and database right 2026; \
         Contains Royal Mail data © Royal Mail copyright and database right 2026; \
         Contains GeoPlace data"
    ));
    assert!(
        record
            .attribution
            .ends_with("Open Government Licence v.3.0")
    );

    let no_postcode: i64 = sqlx::query_scalar("SELECT count(*) FROM onsud WHERE postcode IS NULL")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(no_postcode, 5);
}

#[sqlx::test(migrations = "../../migrations")]
async fn postcode_uprns_lists_each_uprn_with_its_lsoa_and_point(pool: PgPool) {
    let dir = tempfile::tempdir().unwrap();
    load_both(&pool, &dir).await;

    let uprns = postcode_uprns(&pool, &postcode("BA1 1LN")).await.unwrap();

    assert_eq!(uprns.len(), 27);
    assert!(uprns.windows(2).all(|pair| pair[0].uprn < pair[1].uprn));
    // A postcode can straddle LSOAs, so each UPRN carries its own.
    let in_lsoa = |code: &str| {
        uprns
            .iter()
            .filter(|u| u.lsoa21.as_deref() == Some(code))
            .count()
    };
    assert_eq!((in_lsoa("E01014370"), in_lsoa("E01014371")), (23, 4));
    assert!(uprns.iter().all(|u| u.coordinates.is_some()));
    assert_eq!(uprns[0].uprn, Uprn::new(10_001_125_699).unwrap());
}

#[sqlx::test(migrations = "../../migrations")]
async fn postcode_uprns_covers_wales_and_scotland(pool: PgPool) {
    let dir = tempfile::tempdir().unwrap();
    load_both(&pool, &dir).await;

    let cardiff = postcode_uprns(&pool, &postcode("CF10 1AA")).await.unwrap();
    let edinburgh = postcode_uprns(&pool, &postcode("EH1 1BB")).await.unwrap();

    assert_eq!(cardiff.len(), 26);
    assert!(
        cardiff
            .iter()
            .all(|u| u.lsoa21.as_deref().is_some_and(|c| c.starts_with("W01")))
    );
    assert_eq!(edinburgh.len(), 27);
    // ONSUD puts Scotland's 2022 data zones in its LSOA21 column.
    assert!(
        edinburgh
            .iter()
            .all(|u| u.lsoa21.as_deref().is_some_and(|c| c.starts_with("S01")))
    );
}

#[sqlx::test(migrations = "../../migrations")]
async fn postcode_uprns_matches_the_normalised_postcode(pool: PgPool) {
    let dir = tempfile::tempdir().unwrap();
    load_both(&pool, &dir).await;

    let uprns = postcode_uprns(&pool, &postcode("ba11ln")).await.unwrap();

    assert_eq!(uprns.len(), 27);
}

#[sqlx::test(migrations = "../../migrations")]
async fn postcode_uprns_is_empty_for_an_unknown_postcode(pool: PgPool) {
    let dir = tempfile::tempdir().unwrap();
    load_both(&pool, &dir).await;

    assert_eq!(
        postcode_uprns(&pool, &postcode("SW1A 2AA")).await.unwrap(),
        vec![]
    );
}

#[sqlx::test(migrations = "../../migrations")]
async fn postcode_uprns_points_come_from_os_open_uprn(pool: PgPool) {
    let dir = tempfile::tempdir().unwrap();
    load_both(&pool, &dir).await;
    let first = postcode_uprns(&pool, &postcode("BA1 1LN")).await.unwrap()[0].clone();

    let point = undercroft_ingest::uprn_point(&pool, first.uprn)
        .await
        .unwrap()
        .unwrap();

    assert_eq!(first.coordinates, Some(point.coordinates));
    assert!(matches!(
        first.coordinates,
        Some(Coordinates {
            wgs84: Wgs84 { .. },
            bng: Some(Bng { .. })
        })
    ));
}

#[sqlx::test(migrations = "../../migrations")]
async fn postcode_uprns_needs_both_datasets(pool: PgPool) {
    let dir = tempfile::tempdir().unwrap();
    let archive = dir.path().join("onsud.zip");
    zip_sample("onsud", &archive);

    let before = postcode_uprns(&pool, &postcode("BA1 1LN"))
        .await
        .unwrap_err();
    load(&pool, "onsud", &archive).await.unwrap();
    let without_points = postcode_uprns(&pool, &postcode("BA1 1LN"))
        .await
        .unwrap_err();

    assert!(
        matches!(&before, LookupError::NotLoaded { table } if table == "onsud"),
        "{before:?}"
    );
    assert!(
        matches!(&without_points, LookupError::NotLoaded { table } if table == "os_open_uprn"),
        "{without_points:?}"
    );
}

/// The sample with one region file edited.
fn edited(
    dir: &tempfile::TempDir,
    edit: impl Fn(&str, Vec<u8>) -> Option<(String, Vec<u8>)>,
) -> PathBuf {
    let archive = dir.path().join("edited.zip");
    zip_fixture("onsud", &archive, edit);
    archive
}

#[sqlx::test(migrations = "../../migrations")]
async fn a_bad_postcode_fails_the_load_and_keeps_the_old_release(pool: PgPool) {
    let dir = tempfile::tempdir().unwrap();
    load_both(&pool, &dir).await;
    let archive = edited(&dir, |name, bytes| {
        Some(if name.ends_with("_WA.csv") {
            let row = "100,1,1,NOT A POSTCODE,,,,,,,,,,,,,,,W01001419,,,,,,,,,,,";
            (name.to_owned(), append_line(bytes, row))
        } else {
            (name.to_owned(), bytes)
        })
    });

    let error = load_archive(&pool, dataset("onsud").unwrap(), &archive, true)
        .await
        .unwrap_err();

    match error {
        IngestError::Row { file, line, reason } => {
            assert_eq!(file, "Data/ONSUD_E128_SEP_2026_WA.csv");
            assert_eq!(line, 332);
            assert!(reason.contains("PCDS"), "{reason}");
        }
        other => panic!("unexpected {other:?}"),
    }
    assert_eq!(
        postcode_uprns(&pool, &postcode("BA1 1LN"))
            .await
            .unwrap()
            .len(),
        27
    );
    let record = loaded_dataset(&pool, "onsud").await.unwrap().unwrap();
    assert_eq!(
        (record.version.as_str(), record.row_count),
        (VERSION, 1_081)
    );
}

#[sqlx::test(migrations = "../../migrations")]
async fn files_from_two_releases_are_rejected(pool: PgPool) {
    let dir = tempfile::tempdir().unwrap();
    let archive = edited(&dir, |name, bytes| {
        Some((name.replace("E128_SEP_2026_SC", "E129_NOV_2026_SC"), bytes))
    });

    let error = load(&pool, "onsud", &archive).await.unwrap_err();

    assert!(
        matches!(&error, IngestError::Layout { reason, .. } if reason.contains("two releases")),
        "{error:?}"
    );
}

#[sqlx::test(migrations = "../../migrations")]
async fn a_missing_column_is_rejected(pool: PgPool) {
    let dir = tempfile::tempdir().unwrap();
    let archive = edited(&dir, |name, bytes| {
        let text = String::from_utf8(bytes).unwrap();
        Some((
            name.to_owned(),
            text.replacen(",LSOA21CD,", ",LSOA31CD,", 1).into_bytes(),
        ))
    });

    let error = load(&pool, "onsud", &archive).await.unwrap_err();

    assert!(
        matches!(&error, IngestError::Layout { reason, .. } if reason.contains("LSOA21CD")),
        "{error:?}"
    );
    assert!(loaded_dataset(&pool, "onsud").await.unwrap().is_none());
}

#[sqlx::test(migrations = "../../migrations")]
async fn an_archive_without_data_files_is_rejected(pool: PgPool) {
    let dir = tempfile::tempdir().unwrap();
    let archive = edited(&dir, |_, _| None);

    let error = load(&pool, "onsud", &archive).await.unwrap_err();

    assert!(matches!(error, IngestError::Layout { .. }), "{error:?}");
}

#[sqlx::test(migrations = "../../migrations")]
async fn a_missing_region_is_rejected(pool: PgPool) {
    let dir = tempfile::tempdir().unwrap();
    let archive = edited(&dir, |name, bytes| {
        (!name.ends_with("_LN.csv")).then(|| (name.to_owned(), bytes))
    });

    let error = load(&pool, "onsud", &archive).await.unwrap_err();

    assert!(
        matches!(&error, IngestError::Layout { reason, .. } if reason.contains("[\"LN\"]")),
        "{error:?}"
    );
    assert!(loaded_dataset(&pool, "onsud").await.unwrap().is_none());
}

#[sqlx::test(migrations = "../../migrations")]
async fn a_far_smaller_release_is_refused_unless_forced(pool: PgPool) {
    let dir = tempfile::tempdir().unwrap();
    load_both(&pool, &dir).await;
    // The next release, with Bath, Cardiff and Edinburgh emptied: 33 rows.
    let archive = edited(&dir, |name, bytes| {
        let name = name.replace("E128_SEP_2026", "E129_NOV_2026");
        let big = ["_SW.csv", "_WA.csv", "_SC.csv"]
            .iter()
            .any(|region| name.ends_with(region));
        let bytes = if big {
            let header = bytes.iter().position(|&b| b == b'\n').unwrap();
            bytes[..=header].to_vec()
        } else {
            bytes
        };
        Some((name, bytes))
    });
    let onsud = dataset("onsud").unwrap();

    let error = load_archive(&pool, onsud, &archive, false)
        .await
        .unwrap_err();
    assert!(
        matches!(
            error,
            IngestError::TooFewRows {
                rows: 33,
                live: 1_081,
                min: 973
            }
        ),
        "{error:?}"
    );
    assert_eq!(
        postcode_uprns(&pool, &postcode("BA1 1LN"))
            .await
            .unwrap()
            .len(),
        27
    );

    let forced = load_archive(&pool, onsud, &archive, true).await.unwrap();
    assert_eq!(
        forced,
        Outcome::Loaded {
            version: "2026-11 (epoch 129)".into(),
            rows: 33
        }
    );
    assert_eq!(
        postcode_uprns(&pool, &postcode("SW1A 1BA"))
            .await
            .unwrap()
            .len(),
        8
    );
}
