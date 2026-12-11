//! The radon atlas, loaded from a 76-square sample of the real release (GB v3):
//! the squares around central Bath, a few of each class, a square with no
//! neighbours, and a class 6 square beside a class 1 one.

mod common;

use std::path::Path;

use common::{zip_fixture, zip_sample};
use sqlx::PgPool;
use undercroft_ingest::{
    IngestError, LookupError, Outcome, dataset, load_archive, loaded_dataset, radon_squares,
};

const SHP: &str = "Radon_Indicative_Atlas_v3.shp";
const DBF: &str = "Radon_Indicative_Atlas_v3.dbf";

async fn load(pool: &PgPool, archive: &Path) -> Result<Outcome, IngestError> {
    load_archive(pool, dataset("radon").unwrap(), archive, false).await
}

/// Loads the sample with `edit` applied to each of its files.
async fn load_edited(
    pool: &PgPool,
    edit: impl Fn(&str, Vec<u8>) -> Option<(String, Vec<u8>)>,
) -> Result<Outcome, IngestError> {
    let dir = tempfile::tempdir().unwrap();
    let archive = dir.path().join("radon.zip");
    zip_fixture("radon", &archive, edit);
    load(pool, &archive).await
}

/// `bytes` with `f` applied, for the file called `target` only.
fn change(
    target: &'static str,
    f: impl Fn(&mut Vec<u8>) + 'static,
) -> impl Fn(&str, Vec<u8>) -> Option<(String, Vec<u8>)> {
    move |name, mut bytes| {
        if name == target {
            f(&mut bytes);
        }
        Some((name.to_owned(), bytes))
    }
}

fn header_len(dbf: &[u8]) -> usize {
    usize::from(u16::from_le_bytes([dbf[8], dbf[9]]))
}

#[sqlx::test(migrations = "../../migrations")]
async fn loads_every_square_and_records_the_release(pool: PgPool) {
    let dir = tempfile::tempdir().unwrap();
    let archive = dir.path().join("radon.zip");
    zip_sample("radon", &archive);

    let outcome = load(&pool, &archive).await.unwrap();

    assert_eq!(
        outcome,
        Outcome::Loaded {
            version: "GB v3".into(),
            rows: 76
        }
    );
    let record = loaded_dataset(&pool, "radon").await.unwrap().unwrap();
    assert_eq!(record.row_count, 76);
    assert_eq!(record.licence, "Open Government Licence v3.0");
    assert_eq!(
        record.attribution,
        "Contains British Geological Survey materials © UKRI 2022. Radon Potential \
         classification UK Health Security Agency © Crown copyright 2022"
    );
}

#[sqlx::test(migrations = "../../migrations")]
async fn finds_squares_by_their_corner_and_omits_the_missing(pool: PgPool) {
    let dir = tempfile::tempdir().unwrap();
    let archive = dir.path().join("radon.zip");
    zip_sample("radon", &archive);
    load(&pool, &archive).await.unwrap();

    // Central Bath (ST7565) and its neighbours: nine squares in the sample.
    let around = radon_squares(&pool, 374..=376, 164..=166).await.unwrap();
    assert_eq!(around.len(), 9);
    let bath = around
        .iter()
        .find(|s| (s.easting_km, s.northing_km) == (375, 165))
        .unwrap();
    assert!((1..=6).contains(&bath.class_max));

    // A range with no squares gives none, not an error: the caller decides
    // what a missing square means.
    let none = radon_squares(&pool, 0..=1, 0..=1).await.unwrap();
    assert_eq!(none.len(), 0);
}

#[sqlx::test(migrations = "../../migrations")]
async fn a_lookup_before_the_first_load_says_so(pool: PgPool) {
    let error = radon_squares(&pool, 375..=375, 165..=165)
        .await
        .unwrap_err();

    assert!(
        matches!(&error, LookupError::NotLoaded { table } if table == "radon_grid"),
        "{error:?}"
    );
}

#[sqlx::test(migrations = "../../migrations")]
async fn a_second_load_of_the_same_release_changes_nothing(pool: PgPool) {
    let dir = tempfile::tempdir().unwrap();
    let archive = dir.path().join("radon.zip");
    zip_sample("radon", &archive);
    load(&pool, &archive).await.unwrap();

    let again = load(&pool, &archive).await.unwrap();

    assert_eq!(
        again,
        Outcome::AlreadyLoaded {
            version: "GB v3".into()
        }
    );
}

#[sqlx::test(migrations = "../../migrations")]
async fn refuses_a_release_whose_acknowledgement_is_not_known(pool: PgPool) {
    let error = load_edited(
        &pool,
        change(DBF, |dbf| {
            // `v3` becomes `v4` in every record's VERSION field.
            let pattern = b"GB v3";
            let start = header_len(dbf);
            for at in start..dbf.len() - pattern.len() {
                if &dbf[at..at + pattern.len()] == pattern {
                    dbf[at + 4] = b'4';
                }
            }
        }),
    )
    .await
    .unwrap_err();

    assert!(error.to_string().contains("unknown release"), "{error}");
    assert!(loaded_dataset(&pool, "radon").await.unwrap().is_none());
}

#[sqlx::test(migrations = "../../migrations")]
async fn refuses_a_tile_that_is_not_the_square_its_polygon_covers(pool: PgPool) {
    let error = load_edited(
        &pool,
        change(DBF, |dbf| {
            // The first record's tile, one square east.
            let at = header_len(dbf) + 1;
            dbf[at + 5] += 1;
        }),
    )
    .await
    .unwrap_err();

    assert!(error.to_string().contains("is not the square"), "{error}");
}

#[sqlx::test(migrations = "../../migrations")]
async fn refuses_a_polygon_that_is_not_a_grid_square(pool: PgPool) {
    let error = load_edited(
        &pool,
        change(SHP, |shp| {
            // The first record's maximum easting (offset 100 + 8 header + 20),
            // 100 m short: a square clipped at the coast.
            let at = 100 + 8 + 20;
            let east = f64::from_le_bytes(shp[at..at + 8].try_into().unwrap());
            shp[at..at + 8].copy_from_slice(&(east - 100.0).to_le_bytes());
        }),
    )
    .await
    .unwrap_err();

    assert!(error.to_string().contains("not a 1 km square"), "{error}");
}

#[sqlx::test(migrations = "../../migrations")]
async fn refuses_a_class_outside_one_to_six(pool: PgPool) {
    let error = load_edited(
        &pool,
        change(DBF, |dbf| {
            // CLASS_MAX is the 10 characters after the 6 of TILE.
            let at = header_len(dbf) + 1 + 6;
            dbf[at + 9] = b'7';
        }),
    )
    .await
    .unwrap_err();

    assert!(error.to_string().contains("not a radon class"), "{error}");
}

#[sqlx::test(migrations = "../../migrations")]
async fn refuses_files_with_different_numbers_of_records(pool: PgPool) {
    let error = load_edited(
        &pool,
        change(SHP, |shp| {
            // Drop the last record: 8 + 128 bytes.
            shp.truncate(shp.len() - 136);
        }),
    )
    .await
    .unwrap_err();

    assert!(error.to_string().contains("fewer records"), "{error}");
}

#[sqlx::test(migrations = "../../migrations")]
async fn refuses_an_archive_without_the_shapefile(pool: PgPool) {
    let error = load_edited(&pool, |name, bytes| {
        (name != SHP).then(|| (name.to_owned(), bytes))
    })
    .await
    .unwrap_err();

    assert!(error.to_string().contains("expected one .shp"), "{error}");
}

#[sqlx::test(migrations = "../../migrations")]
async fn a_failed_load_leaves_the_live_table_alone(pool: PgPool) {
    let dir = tempfile::tempdir().unwrap();
    let good = dir.path().join("good.zip");
    zip_sample("radon", &good);
    load(&pool, &good).await.unwrap();

    // A newer-looking file that fails halfway: a bad class in the last record.
    let error = load_edited(
        &pool,
        change(DBF, |dbf| {
            let record_len = usize::from(u16::from_le_bytes([dbf[10], dbf[11]]));
            let last = header_len(dbf) + 75 * record_len;
            dbf[last + 1 + 6 + 9] = b'0';
        }),
    )
    .await
    .unwrap_err();

    assert!(error.to_string().contains("not a radon class"), "{error}");
    let rows: i64 = sqlx::query_scalar("SELECT count(*) FROM radon_grid")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(rows, 76);
}
