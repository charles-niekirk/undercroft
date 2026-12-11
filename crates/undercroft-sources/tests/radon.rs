//! The radon source, end to end: the atlas loaded by `undercroft ingest` from
//! the sample in `fixtures/ingest/radon/` (76 real squares of the GB v3
//! release: central Bath, a few of each class, and isolated squares), read
//! through the engine.

use std::fs::{self, File};
use std::io::Write;
use std::path::Path;

use sqlx::PgPool;
use undercroft_cache::Cache;
use undercroft_core::{
    Bng, CatchCard, Coordinates, Country, Freshness, OPEN_DATA_CAVEAT, Precision, PropertyReport,
    ReportQuery, Severity, UnavailableReason, Wgs84,
};
use undercroft_engine::{Engine, ReportContext};
use undercroft_sources::SourcesConfig;
use undercroft_sources::radon::{INDICATIVE_CAVEAT, Radon};
use zip::ZipWriter;
use zip::write::SimpleFileOptions;

/// Loads the radon sample, as `undercroft ingest radon` would the release.
async fn load_sample(pool: &PgPool) {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/ingest/radon");
    let dir = tempfile::tempdir().unwrap();
    let archive = dir.path().join("radon.zip");
    let mut zip = ZipWriter::new(File::create(&archive).unwrap());
    for entry in fs::read_dir(&root).unwrap() {
        let path = entry.unwrap().path();
        zip.start_file(
            path.file_name().unwrap().to_str().unwrap(),
            SimpleFileOptions::default(),
        )
        .unwrap();
        zip.write_all(&fs::read(&path).unwrap()).unwrap();
    }
    zip.finish().unwrap();
    undercroft_ingest::load_archive(
        pool,
        undercroft_ingest::dataset("radon").unwrap(),
        &archive,
        false,
    )
    .await
    .unwrap();
}

fn ctx(precision: Precision, easting: f64, northing: f64, country: Country) -> ReportContext {
    ReportContext::new(
        ReportQuery {
            postcode: "BA1 1LN".parse().unwrap(),
            uprn: None,
        },
        precision,
        Coordinates {
            wgs84: Wgs84 {
                latitude: 51.38,
                longitude: -2.36,
            },
            bng: Some(Bng { easting, northing }),
        },
        country,
    )
}

fn at(easting: f64, northing: f64) -> ReportContext {
    ctx(Precision::BuildingUprn, easting, northing, Country::England)
}

fn engine(source: Radon) -> Engine {
    Engine::builder(Cache::builder().build())
        .source(source)
        .build()
        .unwrap()
}

fn the_card(report: &PropertyReport) -> &CatchCard {
    assert_eq!(report.cards.len(), 1, "{:#?}", report.cards);
    &report.cards[0]
}

#[sqlx::test(migrations = "../../migrations")]
async fn central_bath_is_amber_with_the_atlas_dated_by_its_release(pool: PgPool) {
    load_sample(&pool).await;

    let report = engine(Radon::with_pool(pool))
        .report(at(375_500.0, 165_500.0))
        .await;

    let card = the_card(&report);
    assert_eq!(card.id().as_str(), "ground.radon");
    assert_eq!(card.severity(), Severity::Amber, "{card:#?}");
    let details = card.details().unwrap();
    assert_eq!(details["grid_square_km"], serde_json::json!([375, 165]));
    assert_eq!(details["potential"], "10% to less than 30%");
    assert!(card.caveats().iter().any(|c| c == INDICATIVE_CAVEAT));
    // Read from our own copy of the atlas just now, dated by its release.
    let provenance = card.provenance().unwrap();
    assert_eq!(provenance.freshness, Freshness::Cached);
    assert!(
        (time::OffsetDateTime::now_utc() - provenance.retrieved_at).whole_minutes() < 5,
        "{provenance:?}"
    );
    assert_eq!(
        provenance.data_as_of,
        Some(time::macros::date!(2022 - 12 - 01))
    );
    assert!(
        report
            .attributions
            .iter()
            .any(|a| a.text == undercroft_ingest::radon_attribution()
                && a.text.contains("© UKRI 2022")),
        "{:?}",
        report.attributions
    );
}

#[sqlx::test(migrations = "../../migrations")]
async fn an_old_load_does_not_stop_reports_being_cached(pool: PgPool) {
    load_sample(&pool).await;
    // Loaded a year ago: more than the source's 30-day TTL.
    sqlx::query("UPDATE datasets SET loaded_at = now() - interval '400 days' WHERE name = 'radon'")
        .execute(&pool)
        .await
        .unwrap();
    let engine = engine(Radon::with_pool(pool));

    let deadline = tokio::time::Instant::now() + engine.deadline();
    let run = engine.run_until(at(375_500.0, 165_500.0), deadline).await;

    assert_eq!(the_card(&run.report).severity(), Severity::Amber);
    // The age of the load is not the age of the answer: it was read now.
    let cache_for = run.cache_for.expect("an old load must not stop caching");
    assert!(
        cache_for > std::time::Duration::from_secs(60),
        "{cache_for:?}"
    );
}

#[sqlx::test(migrations = "../../migrations")]
async fn an_isolated_class_one_square_is_clear_only_in_its_middle(pool: PgPool) {
    load_sample(&pool).await;
    let engine = engine(Radon::with_pool(pool));

    // Square (64, 866) is class 1 and has no neighbours in the atlas.
    let middle = engine.report(at(64_500.0, 866_500.0)).await;
    let edge = engine.report(at(64_950.0, 866_500.0)).await;

    let middle = the_card(&middle);
    assert_eq!(middle.severity(), Severity::Clear, "{middle:#?}");
    assert!(middle.caveats().iter().any(|c| c == OPEN_DATA_CAVEAT));
    // 50 m from the east edge, with no square to the east: not confirmed.
    let edge = the_card(&edge);
    assert_eq!(edge.severity(), Severity::Info, "{edge:#?}");
    assert_eq!(edge.details().unwrap()["squares_missing"], 1);
}

#[sqlx::test(migrations = "../../migrations")]
async fn a_square_the_atlas_lacks_is_no_finding_and_never_clear(pool: PgPool) {
    load_sample(&pool).await;

    let report = engine(Radon::with_pool(pool))
        .report(at(200_500.0, 500_500.0))
        .await;

    let card = the_card(&report);
    assert_eq!(
        card.unavailable_reason(),
        Some(UnavailableReason::NoPropertyMatch),
        "{card:#?}"
    );
}

#[sqlx::test(migrations = "../../migrations")]
async fn a_missing_own_square_does_not_hide_a_high_neighbour_beside_it(pool: PgPool) {
    load_sample(&pool).await;

    // Square (379, 165) is not in the sample, 50 m east of (378, 165), class 6.
    let report = engine(Radon::with_pool(pool))
        .report(at(379_050.0, 165_500.0))
        .await;

    let card = the_card(&report);
    assert_eq!(card.severity(), Severity::Amber, "{card:#?}");
    assert!(card.summary().contains("no grid square"), "{card:#?}");
    assert_eq!(
        card.details().unwrap()["radon_class"],
        serde_json::Value::Null
    );
}

#[sqlx::test(migrations = "../../migrations")]
async fn a_postcode_centre_looks_further_than_a_building(pool: PgPool) {
    load_sample(&pool).await;
    let engine = engine(Radon::with_pool(pool));
    // In square (376, 166), class 3; the square to the west, (375, 166), is
    // class 5, and its edge is 150 m away.
    let (easting, northing) = (376_150.0, 166_500.0);

    let building = engine.report(at(easting, northing)).await;
    let postcode = engine
        .report(ctx(
            Precision::PostcodeCentroidOnly,
            easting,
            northing,
            Country::England,
        ))
        .await;

    assert_eq!(the_card(&building).severity(), Severity::Info);
    let postcode = the_card(&postcode);
    assert_eq!(postcode.severity(), Severity::Amber, "{postcode:#?}");
    assert_eq!(postcode.details().unwrap()["radon_class"], 3);
    assert_eq!(postcode.details().unwrap()["highest_class_nearby"], 5);
}

#[sqlx::test(migrations = "../../migrations")]
async fn before_the_first_ingest_the_card_says_it_is_not_set_up(pool: PgPool) {
    let report = engine(Radon::with_pool(pool))
        .report(at(375_500.0, 165_500.0))
        .await;

    assert_eq!(
        the_card(&report).unavailable_reason(),
        Some(UnavailableReason::NotConfigured)
    );
}

#[tokio::test]
async fn without_a_database_the_card_says_it_is_not_set_up() {
    let source = Radon::new(&SourcesConfig::default());

    let report = engine(source).report(at(375_500.0, 165_500.0)).await;

    assert_eq!(
        the_card(&report).unavailable_reason(),
        Some(UnavailableReason::NotConfigured)
    );
}

#[sqlx::test(migrations = "../../migrations")]
async fn a_property_without_grid_coordinates_cannot_be_placed(pool: PgPool) {
    load_sample(&pool).await;
    let mut context = at(375_500.0, 165_500.0);
    context.coordinates.bng = None;

    let report = engine(Radon::with_pool(pool)).report(context).await;

    let card = the_card(&report);
    assert_eq!(
        card.unavailable_reason(),
        Some(UnavailableReason::NoPropertyMatch)
    );
    assert_ne!(card.severity(), Severity::Clear);
}

#[sqlx::test(migrations = "../../migrations")]
async fn northern_ireland_is_out_of_jurisdiction(pool: PgPool) {
    load_sample(&pool).await;

    let report = engine(Radon::with_pool(pool))
        .report(ctx(
            Precision::BuildingUprn,
            375_500.0,
            165_500.0,
            Country::NorthernIreland,
        ))
        .await;

    assert_eq!(
        the_card(&report).unavailable_reason(),
        Some(UnavailableReason::OutOfJurisdiction)
    );
}
