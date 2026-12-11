//! The crime source reading the police archive from PostGIS, end to end
//! through the engine: the archive sample in `fixtures/ingest/police-archive`
//! (every street crime within 1.7 km of the middle of Tewkesbury's grid cell,
//! November 2024 to October 2026) loaded by `undercroft-ingest`, and wiremock
//! for the API months newer than it.

use std::fs::{self, File};
use std::io::Write;
use std::path::Path;

use serde_json::{Value, json};
use sqlx::PgPool;
use time::OffsetDateTime;
use undercroft_cache::Cache;
use undercroft_core::{
    CatchCard, Coordinates, Country, Freshness, Precision, PropertyReport, ReportQuery, Severity,
    Wgs84,
};
use undercroft_engine::{Engine, ReportContext};
use undercroft_ingest::{dataset, load_archive};
use undercroft_sources::crime::{
    AREA_CAVEAT, BASELINE_CAVEAT, NO_BASELINE_CAVEAT, PoliceUk, UNCOVERED_CAVEAT, UNRATED_CAVEAT,
};
use undercroft_upstream::{Instant as UpstreamInstant, RateLimit, UpstreamConfig, Url};
use wiremock::matchers::{method, path, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};
use zip::ZipWriter;
use zip::write::SimpleFileOptions;

const DATES_PATH: &str = "/api/crimes-street-dates";
const CRIME_PATH: &str = "/api/crimes-street/all-crime";

/// Tewkesbury (GL20 5SL), in LSOA Tewkesbury 002D.
fn tewkesbury(lsoa21: Option<&str>) -> ReportContext {
    let mut ctx = ReportContext::new(
        ReportQuery {
            postcode: "GL20 5SL".parse().unwrap(),
            uprn: None,
        },
        Precision::PostcodeCentroidOnly,
        Coordinates {
            wgs84: Wgs84 {
                latitude: 51.991_9,
                longitude: -2.159_4,
            },
            bng: None,
        },
        Country::England,
    );
    ctx.lsoa21 = lsoa21.map(str::to_owned);
    ctx
}

/// Zips the archive sample as the real release is laid out, and loads it.
async fn load(pool: &PgPool) {
    let root = Path::new(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../fixtures/ingest/police-archive"
    ));
    let dir = tempfile::tempdir().unwrap();
    let archive = dir.path().join("2026-10.zip");
    let mut zip = ZipWriter::new(File::create(&archive).unwrap());
    let mut months: Vec<_> = fs::read_dir(root)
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
            let name = file.strip_prefix(root).unwrap().to_str().unwrap();
            zip.start_file(name, SimpleFileOptions::default()).unwrap();
            zip.write_all(&fs::read(&file).unwrap()).unwrap();
        }
    }
    zip.finish().unwrap();
    load_archive(pool, dataset("police-archive").unwrap(), &archive, false)
        .await
        .unwrap();
}

fn engine(server: &MockServer, pool: &PgPool) -> Engine {
    let source = PoliceUk::with_base_url_and_rate_limit(
        &UpstreamConfig::default(),
        &Url::parse(&server.uri()).unwrap(),
        RateLimit::per_second(1_000),
    )
    .unwrap()
    .with_archive(Some(pool.clone()));
    Engine::builder(Cache::builder().build())
        .source(source)
        .build()
        .unwrap()
}

/// `crimes-street-dates` listing every month from `latest` back 24.
async fn serve_dates(server: &MockServer, latest: &str) {
    let (year, month) = latest.split_once('-').unwrap();
    let (mut year, mut month): (i32, u32) = (year.parse().unwrap(), month.parse().unwrap());
    let mut dates = Vec::new();
    for _ in 0..24 {
        dates.push(json!({ "date": format!("{year:04}-{month:02}"), "stop-and-search": [] }));
        if month == 1 {
            year -= 1;
            month = 12;
        } else {
            month -= 1;
        }
    }
    Mock::given(method("GET"))
        .and(path(DATES_PATH))
        .respond_with(ResponseTemplate::new(200).set_body_json(Value::Array(dates)))
        .mount(server)
        .await;
}

async fn serve_month(server: &MockServer, month: &str, response: ResponseTemplate) {
    Mock::given(method("GET"))
        .and(path(CRIME_PATH))
        .and(query_param("date", month))
        .respond_with(response)
        .mount(server)
        .await;
}

fn burglaries(month: &str, n: usize) -> Value {
    let crime = json!({
        "category": "burglary",
        "location": { "latitude": "51.99", "longitude": "-2.16", "street": { "id": 1, "name": "On or near High Street" } },
        "month": month,
        "outcome_status": null,
    });
    Value::Array(vec![crime; n])
}

async fn requests(server: &MockServer, path_: &str) -> usize {
    server
        .received_requests()
        .await
        .unwrap()
        .iter()
        .filter(|request| request.url.path() == path_)
        .count()
}

fn crime_card(report: &PropertyReport) -> &CatchCard {
    assert_eq!(report.cards.len(), 1, "{:#?}", report.cards);
    &report.cards[0]
}

fn total(card: &CatchCard) -> u64 {
    card.details().unwrap()["total"].as_u64().unwrap()
}

#[sqlx::test(migrations = "../../migrations")]
async fn the_archive_answers_when_it_has_the_api_s_latest_month(pool: PgPool) {
    load(&pool).await;
    let server = MockServer::start().await;
    serve_dates(&server, "2026-10").await;

    let report = engine(&server, &pool)
        .report(tewkesbury(Some("E01022459")))
        .await;

    let card = crime_card(&report);
    assert_eq!(card.unavailable_reason(), None, "{card:#?}");
    let details = card.details().unwrap();
    assert_eq!(details["period"]["from"], "2025-11");
    assert_eq!(details["period"]["to"], "2026-10");
    assert_eq!(details["period"]["months_covered"], 12);
    assert_eq!(details["archive"]["through"], "2026-10");
    // Gloucestershire's thin months in the real data are named.
    assert_eq!(
        details["archive"]["months_with_gaps"],
        json!(["2026-03", "2026-04", "2026-09"])
    );
    assert!(
        card.caveats()
            .iter()
            .any(|c| c.starts_with("In Mar 2026, Apr 2026 and Sep 2026 the police published"))
    );
    // The LSOA has the same gaps, so it is not ranked, and not called low.
    let neighbourhood = &details["neighbourhood"];
    assert_eq!(neighbourhood["lsoa21"], "E01022459");
    assert!(neighbourhood["percentile"].is_null());
    assert!(
        card.summary().contains("so it is not ranked"),
        "{}",
        card.summary()
    );
    assert!(card.caveats().contains(&AREA_CAVEAT.to_owned()));
    assert!(card.caveats().contains(&BASELINE_CAVEAT.to_owned()));
    assert!(!card.caveats().contains(&UNRATED_CAVEAT.to_owned()));

    let provenance = card.provenance().unwrap();
    assert_eq!(provenance.freshness, Freshness::Cached);
    assert_eq!(provenance.data_as_of.unwrap().to_string(), "2026-10-01");
    assert_eq!(requests(&server, CRIME_PATH).await, 0);
}

#[sqlx::test(migrations = "../../migrations")]
async fn a_month_newer_than_the_archive_comes_from_the_api(pool: PgPool) {
    load(&pool).await;
    let server = MockServer::start().await;
    serve_dates(&server, "2026-11").await;
    serve_month(
        &server,
        "2026-11",
        ResponseTemplate::new(200).set_body_json(burglaries("2026-11", 3)),
    )
    .await;

    let report = engine(&server, &pool)
        .report(tewkesbury(Some("E01022459")))
        .await;

    let card = crime_card(&report);
    let details = card.details().unwrap();
    assert_eq!(details["period"]["from"], "2025-12");
    assert_eq!(details["period"]["to"], "2026-11");
    assert_eq!(
        details["by_month"][11],
        json!({ "month": "2026-11", "count": 3 })
    );
    assert_eq!(details["archive"]["months_not_counted"], json!([]));
    assert_eq!(
        card.provenance().unwrap().data_as_of.unwrap().to_string(),
        "2026-11-01"
    );
    assert_eq!(requests(&server, CRIME_PATH).await, 1);
}

#[sqlx::test(migrations = "../../migrations")]
async fn a_newer_month_that_fails_leaves_the_archive_s_year_not_a_short_one(pool: PgPool) {
    load(&pool).await;
    let server = MockServer::start().await;
    serve_dates(&server, "2026-11").await;
    serve_month(&server, "2026-11", ResponseTemplate::new(503)).await;

    let engine = engine(&server, &pool);
    let report = engine.report(tewkesbury(Some("E01022459"))).await;
    let card = crime_card(&report);
    assert_eq!(card.unavailable_reason(), None, "{card:#?}");
    let details = card.details().unwrap();
    assert_eq!(details["period"]["to"], "2026-10");
    assert_eq!(details["period"]["months_covered"], 12);
    assert_eq!(details["archive"]["months_not_counted"], json!(["2026-11"]));
    assert!(card.caveats().iter().any(|c| c.starts_with(
        "data.police.uk also has Nov 2026, but it could not be counted in time, so this covers \
         the 12 months to Oct 2026"
    )));

    // Without the list of months, the archive still answers, and says so.
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path(DATES_PATH))
        .respond_with(ResponseTemplate::new(500))
        .mount(&server)
        .await;
    let report = self::engine(&server, &pool)
        .report(tewkesbury(Some("E01022459")))
        .await;
    let card = crime_card(&report);
    assert_eq!(card.unavailable_reason(), None, "{card:#?}");
    assert_eq!(card.details().unwrap()["archive"]["newer_unknown"], true);
    assert!(
        card.caveats()
            .iter()
            .any(|c| c.contains("could not be asked for months newer"))
    );
}

#[sqlx::test(migrations = "../../migrations")]
async fn the_archive_count_matches_the_api_s_for_the_same_months(pool: PgPool) {
    load(&pool).await;
    let server = MockServer::start().await;
    serve_dates(&server, "2026-10").await;

    let report = engine(&server, &pool).report(tewkesbury(None)).await;
    let card = crime_card(&report);
    // The sample's crimes within a mile of the cell's centre in the window.
    let by_month = card.details().unwrap()["by_month"]
        .as_array()
        .unwrap()
        .clone();
    let summed: u64 = by_month.iter().map(|m| m["count"].as_u64().unwrap()).sum();
    assert_eq!(summed, total(card));
    // March 2026 as data.police.uk's API gave it (57 crimes, recorded on
    // 11 December 2026; compared category by category in the module's unit
    // test).
    assert_eq!(by_month[4], json!({ "month": "2026-03", "count": 57 }));
}

#[sqlx::test(migrations = "../../migrations")]
async fn without_an_lsoa_the_card_is_not_rated(pool: PgPool) {
    load(&pool).await;
    let server = MockServer::start().await;
    serve_dates(&server, "2026-10").await;

    let report = engine(&server, &pool).report(tewkesbury(None)).await;
    let card = crime_card(&report);
    assert_eq!(card.severity(), Severity::Info);
    assert!(card.details().unwrap()["neighbourhood"].is_null());
    assert!(card.caveats().contains(&NO_BASELINE_CAVEAT.to_owned()));
    assert!(!card.caveats().contains(&BASELINE_CAVEAT.to_owned()));
}

#[sqlx::test(migrations = "../../migrations")]
async fn a_database_without_the_archive_asks_the_api_for_every_month(pool: PgPool) {
    let server = MockServer::start().await;
    serve_dates(&server, "2026-10").await;
    let months = [
        "2025-11", "2025-12", "2026-01", "2026-02", "2026-03", "2026-04", "2026-05", "2026-06",
        "2026-07", "2026-08", "2026-09", "2026-10",
    ];
    for month in months {
        serve_month(
            &server,
            month,
            ResponseTemplate::new(200).set_body_json(burglaries(month, 2)),
        )
        .await;
    }

    let report = engine(&server, &pool)
        .report(tewkesbury(Some("E01022459")))
        .await;
    let card = crime_card(&report);
    assert_eq!(total(card), 24);
    assert!(card.details().unwrap().get("archive").is_none());
    assert!(card.caveats().contains(&UNRATED_CAVEAT.to_owned()));
    assert_eq!(requests(&server, CRIME_PATH).await, 12);
}

/// The report's TTL runs from when the archive was read, not loaded: an
/// archive loaded long ago (nothing reloads it on a schedule) must not leave
/// every report uncached.
#[sqlx::test(migrations = "../../migrations")]
async fn an_archive_loaded_long_ago_still_lets_the_report_be_cached(pool: PgPool) {
    load(&pool).await;
    sqlx::query("UPDATE datasets SET loaded_at = now() - interval '400 days'")
        .execute(&pool)
        .await
        .unwrap();
    let server = MockServer::start().await;
    serve_dates(&server, "2026-10").await;

    let engine = engine(&server, &pool);
    let run = engine
        .run_until(
            tewkesbury(Some("E01022459")),
            UpstreamInstant::now() + engine.deadline(),
        )
        .await;
    assert!(run.cache_for.is_some(), "{:#?}", run.report.cards);
    let provenance = crime_card(&run.report).provenance().unwrap().clone();
    let age = OffsetDateTime::now_utc() - provenance.retrieved_at;
    assert!(age < time::Duration::minutes(1), "{age}");
    assert_eq!(provenance.data_as_of.unwrap().to_string(), "2026-10-01");
}

/// Greater Manchester Police publishes no street-level crime, so an LSOA it
/// polices has no archive row, and the circle around it may hold no crimes
/// and so no gap. Its card must say the data is missing, never "0 crimes".
#[sqlx::test(migrations = "../../migrations")]
async fn a_neighbourhood_whose_force_publishes_nothing_is_missing_not_zero(pool: PgPool) {
    load(&pool).await;
    let server = MockServer::start().await;
    serve_dates(&server, "2026-10").await;

    // BL4 8JL (Bolton 014B): nothing in the sample is within a mile.
    let mut bolton = ReportContext::new(
        ReportQuery {
            postcode: "BL4 8JL".parse().unwrap(),
            uprn: None,
        },
        Precision::PostcodeCentroidOnly,
        Coordinates {
            wgs84: Wgs84 {
                latitude: 53.547,
                longitude: -2.398,
            },
            bng: None,
        },
        Country::England,
    );
    bolton.lsoa21 = Some("E01004909".into());
    let report = engine(&server, &pool).report(bolton).await;

    let card = crime_card(&report);
    assert_eq!(card.severity(), Severity::Info, "{card:#?}");
    assert_eq!(total(card), 0);
    assert!(
        card.summary().starts_with(
            "There is no usable police data for this property's neighbourhood (LSOA E01004909)"
        ),
        "{}",
        card.summary()
    );
    assert!(card.summary().contains("missing from the data, not zero"));
    assert!(card.caveats().contains(&UNCOVERED_CAVEAT.to_owned()));
    assert!(card.caveats().contains(&NO_BASELINE_CAVEAT.to_owned()));
    assert_eq!(
        card.details().unwrap()["archive"]["neighbourhood_uncovered"],
        true
    );

    // A neighbourhood whose force published every month is covered.
    let report = engine(&server, &pool)
        .report(tewkesbury(Some("E01022459")))
        .await;
    let card = crime_card(&report);
    assert_eq!(
        card.details().unwrap()["archive"]["neighbourhood_uncovered"],
        false
    );
    assert!(!card.caveats().contains(&UNCOVERED_CAVEAT.to_owned()));
}
