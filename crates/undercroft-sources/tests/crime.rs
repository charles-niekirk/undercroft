//! The data.police.uk crime source, end to end through the engine and the
//! upstream client: wiremock for the monthly fan-out, failures, limits and
//! caching, and replayed fixtures recorded from data.police.uk
//! (`fixtures/police_uk/`) for the shapes it really sends.
//!
//! To re-record the fixtures, run the `recorded_*` tests with
//! `UNDERCROFT_FIXTURES=record` (by hand, never in CI), then trim the files.

use std::time::{Duration, Instant};

use geo::Point;
use serde_json::{Value, json};
use undercroft_cache::Cache;
use undercroft_core::{
    CatchCard, Coordinates, Country, Freshness, MatchType, OPEN_DATA_CAVEAT, Precision,
    PropertyReport, ReportQuery, Severity, UnavailableReason, Wgs84,
};
use undercroft_engine::{Engine, ReportContext};
use undercroft_geo::grid::grid_key;
use undercroft_sources::crime::{AREA_CAVEAT, PoliceUk, RADIUS_METRES, UNRATED_CAVEAT};
use undercroft_upstream::{
    FixtureMode, Instant as UpstreamInstant, RateLimit, UpstreamConfig, Url,
};
use wiremock::matchers::{method, path, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

const DATES_PATH: &str = "/api/crimes-street-dates";
const CRIME_PATH: &str = "/api/crimes-street/all-crime";

/// The newest month the mock serves; the card covers 2025-10 to 2026-09.
const LATEST: &str = "2026-09";
const WINDOW: [&str; 12] = [
    "2025-10", "2025-11", "2025-12", "2026-01", "2026-02", "2026-03", "2026-04", "2026-05",
    "2026-06", "2026-07", "2026-08", "2026-09",
];

fn ctx(postcode: &str, longitude: f64, latitude: f64, country: Country) -> ReportContext {
    ReportContext::new(
        ReportQuery {
            postcode: postcode.parse().unwrap(),
            uprn: None,
        },
        Precision::PostcodeCentroidOnly,
        Coordinates {
            wgs84: Wgs84 {
                latitude,
                longitude,
            },
            bng: None,
        },
        country,
    )
}

/// Bath Abbey (postcodes.io centroid, December 2026).
fn bath() -> ReportContext {
    ctx("BA1 1LN", -2.359_001, 51.381_134, Country::England)
}

/// A different property in the same 250 m grid cell as [`bath`].
fn bath_next_door() -> ReportContext {
    ctx("BA1 1LN", -2.358_5, 51.381_5, Country::England)
}

/// Bath railway station: another cell.
fn bath_station() -> ReportContext {
    ctx("BA1 1SX", -2.356_8, 51.377_6, Country::England)
}

/// Belfast city centre: PSNI data.
fn belfast() -> ReportContext {
    ctx("BT1 5GS", -5.930_1, 54.597_3, Country::NorthernIreland)
}

fn engine(source: PoliceUk) -> Engine {
    Engine::builder(Cache::builder().build())
        .source(source)
        .build()
        .unwrap()
}

fn against(server: &MockServer) -> Engine {
    engine(source(server))
}

/// Against a mock server with the pacing out of the way, so a cold report
/// takes milliseconds, not the 4 s the real limit gives it.
fn source(server: &MockServer) -> PoliceUk {
    PoliceUk::with_base_url_and_rate_limit(
        &UpstreamConfig::default(),
        &Url::parse(&server.uri()).unwrap(),
        RateLimit::per_second(1_000),
    )
    .unwrap()
}

fn replaying() -> Engine {
    let mut upstream = UpstreamConfig::from_env().unwrap();
    if upstream.fixtures == FixtureMode::Off {
        upstream.fixtures = FixtureMode::Replay;
    }
    engine(PoliceUk::new(&upstream).unwrap())
}

fn crime_card(report: &PropertyReport) -> &CatchCard {
    let cards: Vec<&CatchCard> = report
        .cards
        .iter()
        .filter(|card| card.id().as_str() == "crime.street")
        .collect();
    assert_eq!(cards.len(), 1, "{:#?}", report.cards);
    assert_eq!(report.cards.len(), 1, "{:#?}", report.cards);
    cards[0]
}

fn unavailable(report: &PropertyReport) -> Option<UnavailableReason> {
    crime_card(report).unavailable_reason()
}

// --- mock data -----------------------------------------------------------------

fn json_body(body: &Value) -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_json(body)
}

/// `crimes-street-dates`: `count` months ending at [`LATEST`], newest first.
fn dates(count: usize) -> Value {
    let all = [
        "2026-09", "2026-08", "2026-07", "2026-06", "2026-05", "2026-04",
    ]
    .into_iter()
    .chain([
        "2026-03", "2026-02", "2026-01", "2025-12", "2025-11", "2025-10",
    ])
    .chain(["2025-09", "2025-08", "2025-07"]);
    Value::Array(
        all.take(count)
            .map(|date| json!({ "date": date, "stop-and-search": ["avon-and-somerset"] }))
            .collect(),
    )
}

fn crime(category: &str, month: &str, outcome: Option<&str>) -> Value {
    json!({
        "category": category,
        "location_type": "Force",
        "location": { "latitude": "51.387573", "street": { "id": 1, "name": "On or near Guinea Lane" }, "longitude": "-2.360659" },
        "context": "",
        "outcome_status": outcome.map(|category| json!({ "category": category, "date": month })),
        "persistent_id": "",
        "id": 1,
        "location_subtype": "",
        "month": month,
    })
}

/// `n` burglaries in `month`, none with an outcome.
fn burglaries(month: &str, n: usize) -> Value {
    Value::Array((0..n).map(|_| crime("burglary", month, None)).collect())
}

async fn serve_dates(server: &MockServer, count: usize) {
    Mock::given(method("GET"))
        .and(path(DATES_PATH))
        .respond_with(json_body(&dates(count)))
        .mount(server)
        .await;
}

/// One month's answer, which must be asked for exactly `times` times.
async fn serve_month(server: &MockServer, month: &str, response: ResponseTemplate, times: u64) {
    Mock::given(method("GET"))
        .and(path(CRIME_PATH))
        .and(query_param("date", month))
        .respond_with(response)
        .expect(times)
        .mount(server)
        .await;
}

/// Every month of [`WINDOW`] has `per_month` burglaries, asked for once.
async fn serve_year(server: &MockServer, per_month: usize) {
    serve_dates(server, 14).await;
    for month in WINDOW {
        serve_month(server, month, json_body(&burglaries(month, per_month)), 1).await;
    }
}

/// How many times `month` was asked for.
async fn asked_for(server: &MockServer, month: &str) -> usize {
    let needle = format!("date={month}");
    server
        .received_requests()
        .await
        .unwrap()
        .iter()
        .filter(|r| r.url.query().is_some_and(|q| q.contains(&needle)))
        .count()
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

// --- the card --------------------------------------------------------------------

#[tokio::test]
async fn a_year_of_months_makes_one_info_card() {
    let server = MockServer::start().await;
    serve_dates(&server, 14).await;
    // Each month has one more crime than the one before: 1, 2, … 12.
    for (i, month) in WINDOW.into_iter().enumerate() {
        serve_month(&server, month, json_body(&burglaries(month, i + 1)), 1).await;
    }
    // Months before the window are listed but not asked for.
    for month in ["2025-09", "2025-08"] {
        serve_month(&server, month, json_body(&json!([])), 0).await;
    }

    let report = against(&server).report(bath()).await;

    let card = crime_card(&report);
    assert_eq!(card.severity(), Severity::Info, "{card:#?}");
    let details = card.details().unwrap();
    assert_eq!(details["total"], 78);
    assert_eq!(details["period"]["from"], "2025-10");
    assert_eq!(details["period"]["to"], "2026-09");
    assert_eq!(details["period"]["months_covered"], 12);
    assert_eq!(
        details["by_month"][0],
        json!({ "month": "2025-10", "count": 1 })
    );
    assert_eq!(
        details["by_month"][11],
        json!({ "month": "2026-09", "count": 12 })
    );
    assert_eq!(details["by_category"][0]["count"], 78);
    assert!(
        card.summary().starts_with("78 crimes recorded"),
        "{}",
        card.summary()
    );

    let provenance = card.provenance().unwrap();
    assert_eq!(provenance.match_type, MatchType::AreaStatistic);
    assert_eq!(provenance.freshness, Freshness::Live);
    assert_eq!(provenance.data_as_of.unwrap().to_string(), "2026-09-01");
    assert_eq!(provenance.source.licence, "OGL-UK-3.0");
    assert!(card.caveats().contains(&AREA_CAVEAT.to_owned()));
    assert!(card.caveats().contains(&UNRATED_CAVEAT.to_owned()));
    assert_eq!(details["area"]["radius_metres"], RADIUS_METRES);
    assert!(
        report
            .attributions
            .iter()
            .any(|a| a.text.contains("data.police.uk"))
    );
    assert_eq!(requests(&server, DATES_PATH).await, 1);
    assert_eq!(requests(&server, CRIME_PATH).await, 12);
}

#[tokio::test]
async fn each_month_is_asked_at_the_centre_of_the_grid_cell() {
    let server = MockServer::start().await;
    let centre = grid_key(Point::new(-2.359_001, 51.381_134))
        .unwrap()
        .centre();
    serve_dates(&server, 12).await;
    for month in WINDOW {
        Mock::given(method("GET"))
            .and(path(CRIME_PATH))
            .and(query_param("date", month))
            .and(query_param("lat", format!("{:.6}", centre.y())))
            .and(query_param("lng", format!("{:.6}", centre.x())))
            .respond_with(json_body(&json!([])))
            .expect(1)
            .mount(&server)
            .await;
    }

    let report = against(&server).report(bath()).await;

    assert_eq!(crime_card(&report).severity(), Severity::Info);
}

#[tokio::test]
async fn no_crimes_in_a_year_is_info_with_the_open_data_caveat() {
    let server = MockServer::start().await;
    serve_dates(&server, 12).await;
    for month in WINDOW {
        serve_month(&server, month, json_body(&json!([])), 1).await;
    }

    let report = against(&server).report(bath()).await;

    let card = crime_card(&report);
    assert_eq!(card.severity(), Severity::Info);
    assert_eq!(card.details().unwrap()["total"], 0);
    assert!(card.caveats().contains(&OPEN_DATA_CAVEAT.to_owned()));
    assert!(card.caveats().contains(&AREA_CAVEAT.to_owned()));
}

#[tokio::test]
async fn an_empty_month_among_busy_ones_is_flagged() {
    let server = MockServer::start().await;
    serve_dates(&server, 12).await;
    for month in WINDOW {
        let body = if month == "2026-02" {
            json!([])
        } else {
            burglaries(month, 5)
        };
        serve_month(&server, month, json_body(&body), 1).await;
    }

    let report = against(&server).report(bath()).await;

    let card = crime_card(&report);
    assert_eq!(card.details().unwrap()["total"], 55);
    assert!(
        card.caveats()
            .iter()
            .any(|c| c.starts_with("Feb 2026 shows no crimes") && c.contains("too low")),
        "{:#?}",
        card.caveats()
    );
}

// --- partial failure never gives a lower total --------------------------------

#[tokio::test]
async fn one_failed_month_fails_the_source_and_the_rest_stay_cached() {
    let server = MockServer::start().await;
    serve_dates(&server, 12).await;
    // The API's answer to too many crimes (and to an outage): 503, no body.
    Mock::given(method("GET"))
        .and(path(CRIME_PATH))
        .and(query_param("date", "2026-03"))
        // Slow to fail, so the other eleven finish first and are cached.
        .respond_with(ResponseTemplate::new(503).set_delay(Duration::from_millis(600)))
        .up_to_n_times(1)
        .with_priority(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path(CRIME_PATH))
        .and(query_param("date", "2026-03"))
        .respond_with(json_body(&burglaries("2026-03", 5)))
        .mount(&server)
        .await;
    for month in WINDOW.into_iter().filter(|m| *m != "2026-03") {
        // Each of the others is fetched once, by the first report: what it
        // counted is kept.
        Mock::given(method("GET"))
            .and(path(CRIME_PATH))
            .and(query_param("date", month))
            .respond_with(json_body(&burglaries(month, 5)))
            .expect(1)
            .mount(&server)
            .await;
    }
    let engine = against(&server);

    let failed = engine.report(bath()).await;

    // Not a card with eleven months' total, and not one that says zero.
    assert_eq!(unavailable(&failed), Some(UnavailableReason::UpstreamError));
    assert_eq!(crime_card(&failed).severity(), Severity::Unavailable);
    assert!(crime_card(&failed).details().is_none());
    // A 503 is not retried: asking again cannot fix too many crimes, and a
    // retry spends a rate-limit token the report's other months need.
    assert_eq!(asked_for(&server, "2026-03").await, 1);

    // The failure was not cached: the next report asks 2026-03 again, takes
    // the other months from cache and counts all twelve.
    let fixed = engine.report(bath()).await;
    assert_eq!(asked_for(&server, "2026-03").await, 2);
    let card = crime_card(&fixed);
    assert_eq!(card.severity(), Severity::Info);
    assert_eq!(card.details().unwrap()["total"], 60);
    assert_eq!(card.details().unwrap()["period"]["months_covered"], 12);
}

#[tokio::test]
async fn every_month_over_the_limit_is_unavailable_never_zero() {
    let server = MockServer::start().await;
    serve_dates(&server, 12).await;
    Mock::given(method("GET"))
        .and(path(CRIME_PATH))
        .respond_with(ResponseTemplate::new(503))
        .mount(&server)
        .await;

    let report = against(&server).report(bath()).await;

    assert_eq!(unavailable(&report), Some(UnavailableReason::UpstreamError));
}

#[tokio::test]
async fn a_failing_month_ends_the_work_early() {
    let server = MockServer::start().await;
    serve_dates(&server, 12).await;
    Mock::given(method("GET"))
        .and(path(CRIME_PATH))
        .respond_with(ResponseTemplate::new(503))
        .mount(&server)
        .await;

    against(&server).report(bath()).await;

    // Three in flight at most (a report's own bound) when the first failure
    // comes back; the rest of the twelve are never sent. (It stops the breaker opening for everyone
    // on one dense cell, too.)
    let asked = requests(&server, CRIME_PATH).await;
    assert!((1..=3).contains(&asked), "{asked} month requests");
}

#[tokio::test]
async fn a_month_the_api_says_it_lacks_is_an_error_not_zero() {
    let server = MockServer::start().await;
    serve_dates(&server, 12).await;
    for month in WINDOW {
        let response = if month == "2025-12" {
            ResponseTemplate::new(404)
        } else {
            json_body(&burglaries(month, 1))
        };
        Mock::given(method("GET"))
            .and(path(CRIME_PATH))
            .and(query_param("date", month))
            .respond_with(response)
            .mount(&server)
            .await;
    }

    let report = against(&server).report(bath()).await;

    assert_eq!(unavailable(&report), Some(UnavailableReason::UpstreamError));
}

#[tokio::test]
async fn a_truncated_or_misshapen_month_is_an_error_and_is_not_cached() {
    let bad_bodies = [
        // Cut off mid-list.
        ResponseTemplate::new(200)
            .set_body_string(r#"[{"category":"burglary","month":"2026-09"},{"cat"#),
        // An error object where the list should be.
        json_body(&json!({ "error": "rate limited" })),
        // A crime without a month.
        json_body(&json!([{ "category": "burglary" }])),
        // Another month's crimes: the trend would be wrong.
        json_body(&burglaries("2026-08", 3)),
        // A 204 is not "no crimes".
        ResponseTemplate::new(204),
    ];
    for bad in bad_bodies {
        let server = MockServer::start().await;
        serve_dates(&server, 12).await;
        Mock::given(method("GET"))
            .and(path(CRIME_PATH))
            .and(query_param("date", LATEST))
            .respond_with(bad)
            .up_to_n_times(1)
            .with_priority(1)
            .mount(&server)
            .await;
        for month in WINDOW {
            Mock::given(method("GET"))
                .and(path(CRIME_PATH))
                .and(query_param("date", month))
                .respond_with(json_body(&burglaries(month, 2)))
                .mount(&server)
                .await;
        }
        let engine = against(&server);

        let report = engine.report(bath()).await;
        assert_eq!(unavailable(&report), Some(UnavailableReason::UpstreamError));

        let again = engine.report(bath()).await;
        assert_eq!(crime_card(&again).details().unwrap()["total"], 24);
    }
}

#[tokio::test]
async fn a_month_at_the_upstream_limit_may_be_cut_short_so_it_is_an_error() {
    let server = MockServer::start().await;
    serve_dates(&server, 12).await;
    for month in WINDOW {
        let n = if month == LATEST { 10_000 } else { 3 };
        Mock::given(method("GET"))
            .and(path(CRIME_PATH))
            .and(query_param("date", month))
            .respond_with(json_body(&burglaries(month, n)))
            .mount(&server)
            .await;
    }

    let report = against(&server).report(bath()).await;

    assert_eq!(unavailable(&report), Some(UnavailableReason::UpstreamError));
}

#[tokio::test]
async fn an_empty_list_of_months_is_an_error_not_no_data() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path(DATES_PATH))
        .respond_with(json_body(&json!([])))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path(CRIME_PATH))
        .respond_with(json_body(&json!([])))
        .expect(0)
        .mount(&server)
        .await;

    let report = against(&server).report(bath()).await;

    assert_eq!(unavailable(&report), Some(UnavailableReason::UpstreamError));
}

#[tokio::test]
async fn months_the_api_does_not_list_are_named_not_counted_as_zero() {
    let server = MockServer::start().await;
    // Only the last ten months are published.
    serve_dates(&server, 10).await;
    for month in &WINDOW[2..] {
        serve_month(&server, month, json_body(&burglaries(month, 4)), 1).await;
    }
    for month in &WINDOW[..2] {
        serve_month(&server, month, json_body(&json!([])), 0).await;
    }

    let report = against(&server).report(bath()).await;

    let card = crime_card(&report);
    assert_eq!(card.severity(), Severity::Info);
    let details = card.details().unwrap();
    assert_eq!(details["total"], 40);
    assert_eq!(details["period"]["months_covered"], 10);
    assert_eq!(
        details["period"]["months_unpublished"],
        json!(["2025-10", "2025-11"])
    );
    assert!(
        card.summary()
            .contains("in 10 of the 12 months to Sep 2026.")
    );
    assert!(
        card.caveats()
            .iter()
            .any(|c| c.starts_with("Oct 2025 and Nov 2025 are not published")
                && c.contains("10 of the last 12"))
    );
}

// --- limits and deadlines ------------------------------------------------------

/// An engine with a short report deadline, over the mock server.
fn hurried(server: &MockServer) -> Engine {
    Engine::builder(Cache::builder().build())
        .deadline(Duration::from_secs(2))
        .source(source(server))
        .build()
        .unwrap()
}

/// How long the slow month below takes: past the hurried report's 2 s
/// deadline, inside the source's own 6 s timeout, which bounds the flight.
const SLOW_MONTH: Duration = Duration::from_secs(3);

/// Waits until the slow month's flight, which the first report left running,
/// has landed in the cache.
async fn let_the_slow_month_land() {
    tokio::time::sleep(SLOW_MONTH).await;
}

/// A cold cell warms up across reports: the month still in flight at the
/// first report's deadline is named as missing there, finishes on its own,
/// and is counted by the next report without being asked for again.
#[tokio::test]
async fn a_month_still_in_flight_at_the_deadline_is_named_then_warms_the_next_report() {
    let server = MockServer::start().await;
    serve_dates(&server, 12).await;
    // The oldest month is slow; every month, it included, is asked once
    // across both reports.
    for month in WINDOW {
        let response = json_body(&burglaries(month, 5));
        let response = if month == "2025-10" {
            response.set_delay(SLOW_MONTH)
        } else {
            response
        };
        serve_month(&server, month, response, 1).await;
    }
    let engine = hurried(&server);

    let started = Instant::now();
    let run = engine
        .run_until(bath(), UpstreamInstant::now() + engine.deadline())
        .await;
    // A report with a month missing is not cached: the next one can count it.
    assert_eq!(run.cache_for, None);
    let first = run.report;

    assert!(
        started.elapsed() < Duration::from_secs(3),
        "{:?}",
        started.elapsed()
    );
    let card = crime_card(&first);
    assert_eq!(card.severity(), Severity::Info, "{card:#?}");
    let details = card.details().unwrap();
    assert_eq!(details["total"], 55);
    assert_eq!(details["period"]["months_covered"], 11);
    assert_eq!(details["period"]["months_missing"], json!(["2025-10"]));
    // Never reads as the 12-month figure it is not.
    assert!(
        card.summary()
            .contains("in 11 of the 12 months to Sep 2026."),
        "{}",
        card.summary()
    );
    assert!(card.summary().contains("less than a full year's total"));
    assert!(
        card.caveats().iter().any(
            |c| c.starts_with("1 of 12 months could not be fetched in time")
                && c.contains("covers only 11 months")
        ),
        "{:#?}",
        card.caveats()
    );

    let_the_slow_month_land().await;
    let run = engine
        .run_until(bath(), UpstreamInstant::now() + engine.deadline())
        .await;
    assert!(run.cache_for.is_some());
    let second = run.report;
    let card = crime_card(&second);
    assert_eq!(card.details().unwrap()["total"], 60);
    assert_eq!(card.details().unwrap()["period"]["months_covered"], 12);
    assert_eq!(asked_for(&server, "2025-10").await, 1);
}

#[tokio::test]
async fn a_latest_month_that_misses_the_deadline_fails_the_source_then_warms_the_next() {
    let server = MockServer::start().await;
    serve_dates(&server, 12).await;
    for month in WINDOW {
        let response = json_body(&burglaries(month, 5));
        let response = if month == LATEST {
            response.set_delay(SLOW_MONTH)
        } else {
            response
        };
        serve_month(&server, month, response, 1).await;
    }
    let engine = hurried(&server);

    // Without the month the card is dated by, there is nothing to show.
    let first = engine.report(bath()).await;
    assert_eq!(unavailable(&first), Some(UnavailableReason::Timeout));

    // Every month the first report started was kept, the slow one included.
    let_the_slow_month_land().await;
    let second = engine.report(bath()).await;
    let card = crime_card(&second);
    assert_eq!(card.details().unwrap()["total"], 60);
    assert_eq!(asked_for(&server, LATEST).await, 1);
}

#[tokio::test]
async fn a_429_is_honoured_by_every_report_until_its_retry_after() {
    let server = MockServer::start().await;
    serve_dates(&server, 12).await;
    Mock::given(method("GET"))
        .and(path(CRIME_PATH))
        .and(query_param("date", "2026-03"))
        .respond_with(
            ResponseTemplate::new(429)
                .insert_header("retry-after", "30")
                .set_body_json(json!({ "error": "too_many_requests", "retry_after": 30 })),
        )
        .mount(&server)
        .await;
    for month in WINDOW.into_iter().filter(|m| *m != "2026-03") {
        Mock::given(method("GET"))
            .and(path(CRIME_PATH))
            .and(query_param("date", month))
            .respond_with(json_body(&burglaries(month, 2)))
            .mount(&server)
            .await;
    }
    let engine = against(&server);

    // Months already counted are shown; the 429's month and those not yet
    // started are named, and the summary says how many months it is.
    let first = engine.report(bath()).await;
    let card = crime_card(&first);
    assert_eq!(card.severity(), Severity::Info, "{card:#?}");
    let period = &card.details().unwrap()["period"];
    let covered = period["months_covered"].as_u64().unwrap();
    assert!((1..12).contains(&covered), "{period}");
    assert!(
        period["months_missing"]
            .as_array()
            .unwrap()
            .contains(&json!("2026-03"))
    );
    assert!(
        card.summary()
            .contains(&format!("in {covered} of the 12 months"))
    );
    assert!(
        card.caveats()
            .iter()
            .any(|c| c.contains("could not be fetched in time"))
    );

    // Nobody else goes into the penalty: a different property's report (its
    // own cell, so nothing cached) sends nothing at all until the 30 s are up.
    let sent = requests(&server, CRIME_PATH).await;
    let other = engine.report(bath_station()).await;
    assert_eq!(requests(&server, CRIME_PATH).await, sent);
    assert_eq!(unavailable(&other), Some(UnavailableReason::RateLimited));
}

#[tokio::test]
async fn a_429_on_the_latest_month_is_rate_limited_and_asks_nothing_more() {
    let server = MockServer::start().await;
    serve_dates(&server, 12).await;
    Mock::given(method("GET"))
        .and(path(CRIME_PATH))
        .respond_with(ResponseTemplate::new(429).insert_header("retry-after", "30"))
        .mount(&server)
        .await;
    let engine = against(&server);

    let first = engine.report(bath()).await;
    assert_eq!(unavailable(&first), Some(UnavailableReason::RateLimited));
    let sent = requests(&server, CRIME_PATH).await;
    assert!((1..=3).contains(&sent), "{sent}");

    let second = engine.report(bath()).await;
    assert_eq!(unavailable(&second), Some(UnavailableReason::RateLimited));
    assert_eq!(requests(&server, CRIME_PATH).await, sent);
}

#[tokio::test]
async fn a_slow_dense_area_does_not_starve_another_reports_months() {
    let server = MockServer::start().await;
    serve_dates(&server, 12).await;
    let slow_cell = grid_key(Point::new(-2.359_001, 51.381_134))
        .unwrap()
        .centre();
    // Every month of the first property's cell hangs, as central London's
    // can for seconds each; every other cell answers at once.
    Mock::given(method("GET"))
        .and(path(CRIME_PATH))
        .and(query_param("lat", format!("{:.6}", slow_cell.y())))
        .respond_with(json_body(&json!([])).set_delay(Duration::from_secs(30)))
        .with_priority(1)
        .mount(&server)
        .await;
    for month in WINDOW {
        Mock::given(method("GET"))
            .and(path(CRIME_PATH))
            .and(query_param("date", month))
            .respond_with(json_body(&burglaries(month, 1)))
            .mount(&server)
            .await;
    }
    let engine = hurried(&server);

    let (slow, quick) = tokio::join!(engine.report(bath()), engine.report(bath_station()));

    // The first holds its three slots until the deadline; the second still
    // gets its own, and all twelve of its months.
    assert_eq!(unavailable(&slow), Some(UnavailableReason::Timeout));
    let card = crime_card(&quick);
    assert_eq!(card.severity(), Severity::Info, "{card:#?}");
    assert_eq!(card.details().unwrap()["period"]["months_covered"], 12);
}

#[tokio::test]
async fn two_cold_reports_at_the_real_rate_limit_each_show_what_they_counted() {
    let server = MockServer::start().await;
    serve_dates(&server, 12).await;
    for month in WINDOW {
        Mock::given(method("GET"))
            .and(path(CRIME_PATH))
            .and(query_param("date", month))
            .respond_with(json_body(&burglaries(month, 1)))
            .mount(&server)
            .await;
    }
    // The real limit: 3 a second, so 24 months and the list want about 8 s of
    // tokens, and the report deadline is 6 s.
    let engine = engine(
        PoliceUk::with_base_url(
            &UpstreamConfig::default(),
            &Url::parse(&server.uri()).unwrap(),
        )
        .unwrap(),
    );

    let (a, b) = tokio::join!(engine.report(bath()), engine.report(bath_station()));

    for report in [&a, &b] {
        let card = crime_card(report);
        // Not a hard failure, and not a year it did not count.
        assert_eq!(card.severity(), Severity::Info, "{card:#?}");
        let period = &card.details().unwrap()["period"];
        let covered = period["months_covered"].as_u64().unwrap();
        assert!((1..=12).contains(&covered), "{period}");
        if covered < 12 {
            assert!(!card.summary().contains("in the 12 months"));
            assert!(
                card.caveats()
                    .iter()
                    .any(|c| c.contains("could not be fetched in time"))
            );
        }
    }
}

#[tokio::test]
async fn a_report_is_paced_by_the_shared_rate_limit() {
    let server = MockServer::start().await;
    serve_year(&server, 1).await;
    // The real limit, not the test one.
    let engine = engine(
        PoliceUk::with_base_url(
            &UpstreamConfig::default(),
            &Url::parse(&server.uri()).unwrap(),
        )
        .unwrap(),
    );

    let started = Instant::now();
    let report = engine.report(bath()).await;

    assert_eq!(crime_card(&report).severity(), Severity::Info);
    // 13 requests at 3 a second with no burst: the last cannot go out before
    // 4 s. (It can only be slower.)
    assert!(
        started.elapsed() >= Duration::from_millis(3_900),
        "{:?}",
        started.elapsed()
    );
}

// --- caching ------------------------------------------------------------------

#[tokio::test]
async fn months_are_cached_per_grid_cell() {
    let server = MockServer::start().await;
    // The first property's twelve months and the list are asked for once
    // between the first two reports; the station in another cell asks the
    // twelve months again, but not the list.
    serve_dates(&server, 12).await;
    for month in WINDOW {
        serve_month(&server, month, json_body(&burglaries(month, 1)), 2).await;
    }
    let engine = against(&server);

    let first = engine.report(bath()).await;
    let next_door = engine.report(bath_next_door()).await;
    let station = engine.report(bath_station()).await;

    assert_eq!(
        grid_key(Point::new(-2.359_001, 51.381_134)).unwrap(),
        grid_key(Point::new(-2.358_5, 51.381_5)).unwrap(),
        "the two Bath properties share a cell"
    );
    assert_ne!(
        grid_key(Point::new(-2.359_001, 51.381_134)).unwrap(),
        grid_key(Point::new(-2.356_8, 51.377_6)).unwrap(),
    );
    let freshness = |report: &PropertyReport| crime_card(report).provenance().unwrap().freshness;
    assert_eq!(freshness(&first), Freshness::Live);
    assert_eq!(freshness(&next_door), Freshness::Cached);
    // The station's months were fetched for it, but the list was cached.
    assert_eq!(freshness(&station), Freshness::Cached);
    assert_eq!(requests(&server, DATES_PATH).await, 1);
    assert_eq!(requests(&server, CRIME_PATH).await, 24);
}

#[tokio::test]
async fn an_expired_month_whose_refresh_fails_is_served_stale_and_marked() {
    let server = MockServer::start().await;
    serve_dates(&server, 12).await;
    for month in WINDOW {
        Mock::given(method("GET"))
            .and(path(CRIME_PATH))
            .and(query_param("date", month))
            .respond_with(json_body(&burglaries(month, 2)))
            .up_to_n_times(1)
            .with_priority(1)
            .mount(&server)
            .await;
    }
    Mock::given(method("GET"))
        .and(path(CRIME_PATH))
        .respond_with(ResponseTemplate::new(503))
        .mount(&server)
        .await;
    // Entries expire at once, so the second report refetches every month.
    let engine = engine(source(&server).with_ttl(Duration::ZERO));

    let first = engine.report(bath()).await;
    assert_eq!(crime_card(&first).severity(), Severity::Info);

    let second = engine.report(bath()).await;

    let card = crime_card(&second);
    assert_eq!(card.severity(), Severity::Info);
    assert_eq!(card.details().unwrap()["total"], 24);
    assert_eq!(card.provenance().unwrap().freshness, Freshness::Stale);
}

// --- coverage -----------------------------------------------------------------

#[tokio::test]
async fn scotland_is_out_of_jurisdiction_and_nothing_is_asked() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(json_body(&json!([])))
        .expect(0)
        .mount(&server)
        .await;

    let report = against(&server)
        .report(ctx("EH1 1YZ", -3.188_3, 55.953_3, Country::Scotland))
        .await;

    assert_eq!(
        unavailable(&report),
        Some(UnavailableReason::OutOfJurisdiction)
    );
}

#[tokio::test]
async fn wales_and_northern_ireland_are_covered() {
    for context in [ctx("CF10 1EP", -3.18, 51.48, Country::Wales), belfast()] {
        let server = MockServer::start().await;
        serve_year(&server, 1).await;

        let report = against(&server).report(context).await;

        assert_eq!(crime_card(&report).severity(), Severity::Info);
    }
}

// --- recorded responses ---------------------------------------------------------

#[tokio::test]
async fn recorded_bath_is_one_info_card() {
    let report = replaying().report(bath()).await;

    let card = crime_card(&report);
    assert_eq!(card.severity(), Severity::Info, "{card:#?}");
    let details = card.details().unwrap();
    assert_eq!(details["period"]["to"], "2026-09");
    assert_eq!(details["period"]["months_covered"], 12);
    assert!(details["total"].as_u64().unwrap() > 0);
    let by_category = details["by_category"].as_array().unwrap();
    assert!(by_category.iter().any(|c| c["category"] == "violent-crime"));
    let counted: u64 = by_category
        .iter()
        .map(|c| c["count"].as_u64().unwrap())
        .sum();
    assert_eq!(counted, details["total"].as_u64().unwrap());
    let trend: u64 = details["by_month"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m["count"].as_u64().unwrap())
        .sum();
    assert_eq!(trend, details["total"].as_u64().unwrap());
    // The recording has outcomes the force did not send ("Status update
    // unavailable"): they are reported, and left out of the share.
    let outcomes = &details["outcomes"];
    let (recorded, unknown, concluded, nfa) = (
        outcomes["recorded"].as_u64().unwrap(),
        outcomes["unknown"].as_u64().unwrap(),
        outcomes["concluded"].as_u64().unwrap(),
        outcomes["no_further_action"].as_u64().unwrap(),
    );
    assert!(unknown > 0, "{outcomes}");
    assert!(
        concluded + unknown < recorded,
        "in-progress cases are left out too"
    );
    #[allow(clippy::cast_precision_loss)]
    let share = nfa as f64 / concluded as f64;
    assert!((outcomes["no_further_action_share"].as_f64().unwrap() - share).abs() < 1e-9);
    let provenance = card.provenance().unwrap();
    assert_eq!(provenance.match_type, MatchType::AreaStatistic);
    assert_eq!(provenance.data_as_of.unwrap().to_string(), "2026-09-01");
}

#[tokio::test]
async fn recorded_belfast_is_covered_by_psni_data() {
    let report = replaying().report(belfast()).await;

    let card = crime_card(&report);
    assert_eq!(card.severity(), Severity::Info, "{card:#?}");
    assert!(card.details().unwrap()["total"].as_u64().unwrap() > 0);
}
