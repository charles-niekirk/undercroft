//! The nearby planning applications source, end to end through the engine and
//! the upstream clients: wiremock for what PlanIt and the London Planning
//! Datahub send (and fail to send), and replayed fixtures
//! (`fixtures/planit/`, `fixtures/london_planning_datahub/`) for the shapes
//! they really use, with fictional values throughout.
//!
//! Applications carry addresses and descriptions, so every fixture value that
//! could identify a place is checked against an allow-list of made-up ones
//! (see the last test).

use std::path::Path;
use std::time::Duration;

use serde_json::{Value, json};
use time::macros::date;
use undercroft_cache::Cache;
use undercroft_core::{
    CatchCard, Coordinates, Country, Freshness, MatchType, OPEN_DATA_CAVEAT, Precision,
    PropertyReport, ReportQuery, Severity, UnavailableReason, Wgs84,
};
use undercroft_engine::{Engine, ReportContext};
use undercroft_sources::planning_applications::{
    DatahubClient, PlanitClient, PlanningApplications,
};
use undercroft_upstream::{FixtureMode, RateLimit, UpstreamConfig, Url};
use wiremock::matchers::{method, path, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

const PLANIT_PATH: &str = "/api/applics/json";
const DATAHUB_PATH: &str = "/api-guest/applications/_search";

/// Exampleton: a made-up place at a point in London, so that the Datahub,
/// which covers London only, is asked about it.
const LATITUDE: f64 = 51.5;
const LONGITUDE: f64 = -0.1;

/// Metres per degree of latitude, and of longitude at this latitude.
const METRES_PER_DEGREE_LATITUDE: f64 = 111_195.0;
const METRES_PER_DEGREE_LONGITUDE: f64 = 69_220.0;

/// The day the tests' searches end at.
const TODAY: time::Date = date!(2026 - 12 - 11);

fn ctx_at(precision: Precision, latitude: f64, longitude: f64) -> ReportContext {
    ReportContext::new(
        ReportQuery {
            postcode: "ZZ1 1ZZ".parse().unwrap(),
            uprn: None,
        },
        precision,
        Coordinates {
            wgs84: Wgs84 {
                latitude,
                longitude,
            },
            bng: None,
        },
        Country::England,
    )
}

fn exampleton() -> ReportContext {
    ctx_at(Precision::PostcodeCentroidOnly, LATITUDE, LONGITUDE)
}

/// A property in the Midlands, outside the Datahub's London.
fn elsewhere() -> ReportContext {
    ctx_at(Precision::PostcodeCentroidOnly, 52.5, -1.5)
}

/// A longitude and latitude `north` and `east` metres from Exampleton.
fn offset(north: f64, east: f64) -> (f64, f64) {
    (
        LONGITUDE + east / METRES_PER_DEGREE_LONGITUDE,
        LATITUDE + north / METRES_PER_DEGREE_LATITUDE,
    )
}

// --- the mock upstreams ------------------------------------------------------

fn planit_record(uid: &str, north: f64, size: &str, state: &str) -> Value {
    let (lng, lat) = offset(north, 0.0);
    json!({
        "uid": uid,
        "area_name": "Exampleton",
        "address": "1 Example Street Exampleton ZZ1 1ZZ",
        "description": "Erection of a rear extension",
        "app_size": size,
        "app_state": state,
        "start_date": "2026-06-01",
        "decided_date": if state == "Undecided" { Value::Null } else { json!("2026-09-01") },
        "location": {"type": "Point", "coordinates": [lng, lat]},
        "url": format!("https://council.example/applications/{uid}"),
        "link": format!("https://planit.example/planapplic/{uid}/"),
    })
}

fn planit_page(total: u64, records: &[Value]) -> ResponseTemplate {
    json_response(&json!({
        "from": 0,
        "to": records.len().saturating_sub(1),
        "total": total,
        "secs_taken": 0.1,
        "records": records,
    }))
}

#[allow(clippy::needless_pass_by_value)]
fn datahub_hit(app_no: &str, north: f64, development_type: Value, decision: Value) -> Value {
    let (lng, lat) = offset(north, 0.0);
    json!({"_source": {
        "lpa_app_no": app_no,
        "lpa_name": "Exampleton",
        "borough": "London Borough of Exampleton",
        "description": "Erection of a rear extension",
        "decision": decision,
        "status": decision,
        "valid_date": "01/06/2026",
        "decision_date": if decision.is_null() { Value::Null } else { json!("01/09/2026") },
        "development_type": development_type,
        "site_number": "1",
        "street_name": "Example Street",
        "postcode": "ZZ1 1ZZ",
        "url_planning_app": null,
        // The Datahub writes coordinates as strings.
        "centroid": {"lat": format!("{lat:.7}"), "lon": format!("{lng:.7}")},
    }})
}

fn datahub_answer(total: u64, hits: &[Value]) -> ResponseTemplate {
    json_response(&json!({
        "took": 3, "timed_out": false,
        "_shards": {"total": 1, "successful": 1, "skipped": 0, "failed": 0},
        "hits": {"total": {"value": total, "relation": "eq"}, "max_score": null, "hits": hits},
    }))
}

fn json_response(body: &Value) -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_raw(body.to_string(), "application/json")
}

async fn planit_answers(server: &MockServer, response: ResponseTemplate) {
    Mock::given(method("GET"))
        .and(path(PLANIT_PATH))
        .respond_with(response)
        .mount(server)
        .await;
}

async fn datahub_answers(server: &MockServer, response: ResponseTemplate) {
    Mock::given(method("POST"))
        .and(path(DATAHUB_PATH))
        .respond_with(response)
        .mount(server)
        .await;
}

fn url(server: &MockServer) -> Url {
    Url::parse(&server.uri()).unwrap()
}

fn planit(server: &MockServer) -> PlanitClient {
    PlanitClient::with_base_url_and_rate_limit(
        &UpstreamConfig::default(),
        &url(server),
        // The real pace is a request a minute.
        RateLimit::per_second(100_000),
    )
    .unwrap()
}

fn datahub(server: &MockServer) -> DatahubClient {
    DatahubClient::with_base_url(&UpstreamConfig::default(), &url(server)).unwrap()
}

fn engine(source: PlanningApplications) -> Engine {
    Engine::builder(Cache::builder().build())
        .source(source.with_today(TODAY))
        .build()
        .unwrap()
}

/// An engine over PlanIt alone, on `server`.
fn planit_only(server: &MockServer) -> Engine {
    engine(PlanningApplications::from_clients(
        Some(planit(server)),
        None,
    ))
}

/// An engine over both, PlanIt on `planit_server` and the Datahub on
/// `datahub_server`.
fn both(planit_server: &MockServer, datahub_server: &MockServer) -> Engine {
    engine(PlanningApplications::from_clients(
        Some(planit(planit_server)),
        Some(datahub(datahub_server)),
    ))
}

fn the_card(report: &PropertyReport) -> &CatchCard {
    assert_eq!(report.cards.len(), 1, "{:#?}", report.cards);
    let card = &report.cards[0];
    assert_eq!(card.id().as_str(), "development.applications");
    card
}

async fn requests_to(server: &MockServer, request_path: &str) -> Vec<wiremock::Request> {
    server
        .received_requests()
        .await
        .unwrap()
        .into_iter()
        .filter(|request| request.url.path() == request_path)
        .collect()
}

fn listed(card: &CatchCard) -> Vec<Value> {
    card.details().unwrap()["applications"]
        .as_array()
        .unwrap()
        .clone()
}

fn caveat_containing(card: &CatchCard, text: &str) -> bool {
    card.caveats().iter().any(|c| c.contains(text))
}

// --- severity ----------------------------------------------------------------

#[tokio::test]
async fn a_major_application_pending_within_250_m_is_amber() {
    let server = MockServer::start().await;
    planit_answers(
        &server,
        planit_page(
            2,
            &[
                planit_record("26/00001/FUL", 80.0, "Small", "Permitted"),
                planit_record("26/00002/MAJ", 180.0, "Large", "Undecided"),
            ],
        ),
    )
    .await;

    let report = planit_only(&server).report(exampleton()).await;

    let card = the_card(&report);
    assert_eq!(card.severity(), Severity::Amber, "{card:#?}");
    assert!(
        card.summary()
            .contains("major planning application (pending)")
    );
    assert!(
        card.summary().contains("26/00002/MAJ"),
        "{}",
        card.summary()
    );
    let provenance = card.provenance().unwrap();
    assert_eq!(provenance.match_type, MatchType::ProximityMetres);
    // Measured from the postcode's centre to the major application, not the
    // nearest of them.
    assert!((provenance.distance_metres.unwrap() - 180.0).abs() < 3.0);
    assert_eq!(provenance.freshness, Freshness::Live);
    assert_eq!(provenance.source.id.as_str(), "PLANIT");
    assert_eq!(
        card.details().unwrap()["major_applications"][0]["reference"],
        "26/00002/MAJ"
    );
    // The two are listed, nearest first.
    let applications = listed(card);
    assert_eq!(applications[0]["reference"], "26/00001/FUL");
    assert_eq!(applications[1]["reference"], "26/00002/MAJ");
    assert!(caveat_containing(card, "Open planning data is incomplete"));
    assert!(caveat_containing(card, "postcode's centre"));
    assert!(
        report
            .attributions
            .iter()
            .any(|a| a.text.contains("UK PlanIt"))
    );
}

#[tokio::test]
async fn a_major_application_approved_within_250_m_is_amber() {
    let server = MockServer::start().await;
    planit_answers(
        &server,
        planit_page(
            1,
            &[planit_record("26/00003/MAJ", 240.0, "Large", "Permitted")],
        ),
    )
    .await;

    let report = planit_only(&server).report(exampleton()).await;

    let card = the_card(&report);
    assert_eq!(card.severity(), Severity::Amber, "{card:#?}");
    assert!(
        card.summary()
            .contains("major planning application (approved)")
    );
}

#[tokio::test]
async fn a_major_application_beyond_250_m_is_info_listing_it() {
    let server = MockServer::start().await;
    planit_answers(
        &server,
        planit_page(
            1,
            &[planit_record("26/00004/MAJ", 320.0, "Large", "Permitted")],
        ),
    )
    .await;

    let report = planit_only(&server).report(exampleton()).await;

    let card = the_card(&report);
    assert_eq!(card.severity(), Severity::Info, "{card:#?}");
    assert_eq!(listed(card).len(), 1);
    assert!(
        card.summary()
            .contains("None within 250 m is recorded as a major")
    );
}

#[tokio::test]
async fn a_refused_or_withdrawn_major_application_does_not_make_it_amber() {
    let server = MockServer::start().await;
    planit_answers(
        &server,
        planit_page(
            2,
            &[
                planit_record("26/00005/MAJ", 100.0, "Large", "Rejected"),
                planit_record("26/00006/MAJ", 150.0, "Large", "Withdrawn"),
            ],
        ),
    )
    .await;

    let report = planit_only(&server).report(exampleton()).await;

    let card = the_card(&report);
    assert_eq!(card.severity(), Severity::Info, "{card:#?}");
    assert_eq!(listed(card).len(), 2);
}

#[tokio::test]
async fn an_unrecognised_status_never_hides_a_major_application() {
    let server = MockServer::start().await;
    planit_answers(
        &server,
        planit_page(1, &[planit_record("26/00007/MAJ", 100.0, "Large", "Other")]),
    )
    .await;

    let report = planit_only(&server).report(exampleton()).await;

    assert_eq!(the_card(&report).severity(), Severity::Amber);
}

#[tokio::test]
async fn the_nearest_ten_are_listed_with_their_distances() {
    let server = MockServer::start().await;
    let records: Vec<Value> = (1..=12)
        .map(|n| {
            planit_record(
                &format!("26/{n:05}/HOU"),
                f64::from(n) * 30.0,
                "Small",
                "Permitted",
            )
        })
        .collect();
    planit_answers(&server, planit_page(12, &records)).await;

    let report = planit_only(&server).report(exampleton()).await;

    let card = the_card(&report);
    assert_eq!(card.severity(), Severity::Info, "{card:#?}");
    let applications = listed(card);
    assert_eq!(applications.len(), 10);
    assert_eq!(card.details().unwrap()["count"], 12);
    assert_eq!(card.details().unwrap()["count_is_minimum"], false);
    let distances: Vec<f64> = applications
        .iter()
        .map(|a| a["distance_metres"].as_f64().unwrap())
        .collect();
    assert!(distances.windows(2).all(|w| w[0] <= w[1]), "{distances:?}");
    assert!((distances[0] - 30.0).abs() < 3.0, "{distances:?}");
    assert_eq!(applications[0]["reference"], "26/00001/HOU");
    assert!(
        card.summary().starts_with("12 planning applications"),
        "{}",
        card.summary()
    );
}

#[tokio::test]
async fn an_application_beyond_500_m_is_not_counted() {
    let server = MockServer::start().await;
    // Inside the margin the upstream is asked about, outside the card's.
    planit_answers(
        &server,
        planit_page(
            2,
            &[
                planit_record("26/00008/HOU", 100.0, "Small", "Permitted"),
                planit_record("26/00009/HOU", 508.0, "Small", "Permitted"),
            ],
        ),
    )
    .await;

    let report = planit_only(&server).report(exampleton()).await;

    assert_eq!(listed(the_card(&report)).len(), 1);
}

// --- never falsely reassuring --------------------------------------------------

#[tokio::test]
async fn none_found_is_clear_only_with_the_open_data_and_coverage_caveats() {
    let server = MockServer::start().await;
    planit_answers(&server, planit_page(0, &[])).await;

    let report = planit_only(&server).report(exampleton()).await;

    let card = the_card(&report);
    assert_eq!(card.severity(), Severity::Clear, "{card:#?}");
    assert!(card.caveats().iter().any(|c| c == OPEN_DATA_CAVEAT));
    assert!(caveat_containing(card, "Open planning data is incomplete"));
    assert!(card.summary().contains("does not mean there are none"));
    let provenance = card.provenance().unwrap();
    assert_eq!(provenance.match_type, MatchType::ProximityMetres);
    assert_eq!(provenance.distance_metres, Some(500.0));
    // London, with the Datahub off: said.
    assert!(caveat_containing(
        card,
        "London Planning Datahub is not turned on"
    ));
}

#[tokio::test]
async fn a_failed_planit_with_nothing_found_is_unavailable_not_clear() {
    let server = MockServer::start().await;
    planit_answers(&server, ResponseTemplate::new(500)).await;

    let report = planit_only(&server).report(exampleton()).await;

    let card = the_card(&report);
    assert_eq!(card.severity(), Severity::Unavailable, "{card:#?}");
    assert_eq!(
        card.unavailable_reason(),
        Some(UnavailableReason::UpstreamError)
    );
}

#[tokio::test]
async fn a_cut_off_page_that_reached_past_250_m_is_info_saying_it_is_incomplete() {
    let server = MockServer::start().await;
    // 100 of 400 matches, from 3 m to 300 m: past the 250 m of the
    // major-development search, but not everything within 500 m.
    let records: Vec<Value> = (1..=100)
        .map(|n| {
            planit_record(
                &format!("26/{n:05}/HOU"),
                f64::from(n) * 3.0,
                "Small",
                "Permitted",
            )
        })
        .collect();
    planit_answers(&server, planit_page(400, &records)).await;

    let report = planit_only(&server).report(exampleton()).await;

    let card = the_card(&report);
    assert_eq!(card.severity(), Severity::Info, "{card:#?}");
    assert!(
        card.summary().starts_with("At least 100"),
        "{}",
        card.summary()
    );
    assert_eq!(card.details().unwrap()["count_is_minimum"], true);
    assert!(caveat_containing(card, "only the nearest of its matches"));
    // Everything within 250 m was in the page, so no second request.
    assert_eq!(requests_to(&server, PLANIT_PATH).await.len(), 1);
}

#[tokio::test]
async fn a_page_cut_off_before_250_m_asks_for_the_major_developments_on_their_own() {
    let server = MockServer::start().await;
    // 100 of 900 matches, all within 100 m: a major application at 220 m
    // is not among them.
    let records: Vec<Value> = (1..=100)
        .map(|n| {
            planit_record(
                &format!("26/{n:05}/HOU"),
                f64::from(n),
                "Small",
                "Permitted",
            )
        })
        .collect();
    Mock::given(method("GET"))
        .and(path(PLANIT_PATH))
        .and(query_param("app_size", "Large"))
        .respond_with(planit_page(
            1,
            &[planit_record("26/90001/MAJ", 220.0, "Large", "Undecided")],
        ))
        .with_priority(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path(PLANIT_PATH))
        .respond_with(planit_page(900, &records))
        .mount(&server)
        .await;

    let report = planit_only(&server).report(exampleton()).await;

    let card = the_card(&report);
    assert_eq!(card.severity(), Severity::Amber, "{card:#?}");
    assert!(card.summary().contains("26/90001/MAJ"));
    let asked = requests_to(&server, PLANIT_PATH).await;
    assert_eq!(asked.len(), 2);
    let majors = asked
        .iter()
        .find(|r| r.url.query().unwrap_or("").contains("app_size=Large"))
        .unwrap();
    // 250 m and the margin.
    assert!(majors.url.query().unwrap().contains("krad=0.265"));
    // The list is still not complete, and says so.
    assert!(caveat_containing(card, "only the nearest of its matches"));
}

#[tokio::test]
async fn a_failed_major_search_leaves_a_caveat_and_never_a_clear_or_a_none_major() {
    let server = MockServer::start().await;
    let records: Vec<Value> = (1..=100)
        .map(|n| {
            planit_record(
                &format!("26/{n:05}/HOU"),
                f64::from(n),
                "Small",
                "Permitted",
            )
        })
        .collect();
    Mock::given(method("GET"))
        .and(path(PLANIT_PATH))
        .and(query_param("app_size", "Large"))
        .respond_with(ResponseTemplate::new(500))
        .with_priority(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path(PLANIT_PATH))
        .respond_with(planit_page(900, &records))
        .mount(&server)
        .await;

    let report = planit_only(&server).report(exampleton()).await;

    let card = the_card(&report);
    assert_eq!(card.severity(), Severity::Info, "{card:#?}");
    assert!(caveat_containing(
        card,
        "search for major developments within 250 m did not finish"
    ));
    assert!(
        !card.summary().contains("None within 250 m"),
        "{}",
        card.summary()
    );
}

#[tokio::test]
async fn an_unreadable_record_is_counted_and_never_makes_a_clear() {
    let server = MockServer::start().await;
    let mut no_location = planit_record("26/00010/HOU", 50.0, "Small", "Permitted");
    no_location["location"] = Value::Null;
    planit_answers(&server, planit_page(1, &[no_location.clone()])).await;

    let report = planit_only(&server).report(exampleton()).await;

    // The only record could not be placed: not "none nearby".
    let card = the_card(&report);
    assert_eq!(card.severity(), Severity::Unavailable, "{card:#?}");

    let other = MockServer::start().await;
    // The search for major developments, which an unreadable record calls
    // for, finds nothing.
    Mock::given(method("GET"))
        .and(path(PLANIT_PATH))
        .and(query_param("app_size", "Large"))
        .respond_with(planit_page(0, &[]))
        .with_priority(1)
        .mount(&other)
        .await;
    planit_answers(
        &other,
        planit_page(
            2,
            &[
                no_location,
                planit_record("26/00011/HOU", 60.0, "Small", "Permitted"),
            ],
        ),
    )
    .await;
    let report = planit_only(&other).report(exampleton()).await;
    let card = the_card(&report);
    assert_eq!(card.severity(), Severity::Info, "{card:#?}");
    assert!(
        caveat_containing(card, "could not be read, or had no usable location"),
        "{card:#?}"
    );
    assert_eq!(card.details().unwrap()["count_is_minimum"], true);
}

#[tokio::test]
async fn a_cut_off_answer_that_is_not_nearest_first_is_an_error() {
    let server = MockServer::start().await;
    planit_answers(
        &server,
        planit_page(
            50,
            &[
                planit_record("26/00012/HOU", 200.0, "Small", "Permitted"),
                planit_record("26/00013/HOU", 20.0, "Small", "Permitted"),
            ],
        ),
    )
    .await;

    let report = planit_only(&server).report(exampleton()).await;

    assert_eq!(the_card(&report).severity(), Severity::Unavailable);
}

#[tokio::test]
async fn an_answer_that_does_not_decode_is_unavailable() {
    let server = MockServer::start().await;
    planit_answers(
        &server,
        ResponseTemplate::new(200).set_body_raw("{\"error\": \"bad query\"}", "application/json"),
    )
    .await;

    let report = planit_only(&server).report(exampleton()).await;

    let card = the_card(&report);
    assert_eq!(card.severity(), Severity::Unavailable, "{card:#?}");
    assert_eq!(
        card.unavailable_reason(),
        Some(UnavailableReason::UpstreamError)
    );
}

// --- being polite to PlanIt ------------------------------------------------------

#[tokio::test]
async fn planit_is_asked_for_only_what_the_card_needs() {
    let server = MockServer::start().await;
    planit_answers(&server, planit_page(0, &[])).await;
    // A point that rounds to Exampleton: a neighbour shares the read.
    let near = ctx_at(
        Precision::BuildingUprn,
        LATITUDE + 0.000_03,
        LONGITUDE - 0.000_03,
    );
    let engine = planit_only(&server);

    engine.report(exampleton()).await;
    engine.report(near).await;

    let asked = requests_to(&server, PLANIT_PATH).await;
    assert_eq!(
        asked.len(),
        1,
        "the second report is answered from the cache"
    );
    let request = &asked[0];
    let query: std::collections::HashMap<_, _> = request.url.query_pairs().collect();
    assert_eq!(query["lat"], "51.50000");
    assert_eq!(query["lng"], "-0.10000");
    // 500 m, and 15 m to spare for the rounded point.
    assert_eq!(query["krad"], "0.515");
    assert_eq!(query["recent"], "1095");
    assert_eq!(query["pg_sz"], "100");
    assert_eq!(query["sort"], "distance");
    assert_eq!(query["compress"], "on");
    // No applicant or agent fields, and not the whole record.
    let select = &query["select"];
    for field in ["other_fields", "applicant", "agent", "case_officer"] {
        assert!(!select.contains(field), "{select}");
    }
    assert!(select.contains("uid") && select.contains("location"));
    assert!(
        request.headers["user-agent"]
            .to_str()
            .unwrap()
            .starts_with("undercroft/")
    );
}

#[tokio::test]
async fn a_429_is_honoured_and_planit_is_not_asked_again_until_it_says_so() {
    let server = MockServer::start().await;
    planit_answers(
        &server,
        ResponseTemplate::new(429).insert_header("Retry-After", "600"),
    )
    .await;
    let engine = planit_only(&server);

    let first = engine.report(exampleton()).await;
    // Another property, so the cache cannot answer.
    let second = engine
        .report(ctx_at(Precision::PostcodeCentroidOnly, 52.5, -1.5))
        .await;

    for report in [&first, &second] {
        let card = the_card(report);
        assert_eq!(card.severity(), Severity::Unavailable, "{card:#?}");
        assert_eq!(
            card.unavailable_reason(),
            Some(UnavailableReason::RateLimited)
        );
    }
    // One request: not retried, and nothing after the 429 until 600 s pass.
    assert_eq!(requests_to(&server, PLANIT_PATH).await.len(), 1);
}

#[tokio::test]
async fn planit_is_asked_again_once_the_retry_after_has_passed() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path(PLANIT_PATH))
        .respond_with(ResponseTemplate::new(429).insert_header("Retry-After", "1"))
        .up_to_n_times(1)
        .mount(&server)
        .await;
    planit_answers(&server, planit_page(0, &[])).await;
    let engine = planit_only(&server);

    let first = engine.report(exampleton()).await;
    assert_eq!(the_card(&first).severity(), Severity::Unavailable);
    // Within the second it asked for: nothing is sent.
    let again = engine.report(exampleton()).await;
    assert_eq!(the_card(&again).severity(), Severity::Unavailable);
    assert_eq!(requests_to(&server, PLANIT_PATH).await.len(), 1);

    tokio::time::sleep(Duration::from_millis(1_100)).await;
    let later = engine.report(exampleton()).await;

    assert_eq!(the_card(&later).severity(), Severity::Clear);
    assert_eq!(requests_to(&server, PLANIT_PATH).await.len(), 2);
}

#[tokio::test]
async fn a_403_stops_the_requests_for_a_while() {
    let server = MockServer::start().await;
    planit_answers(&server, ResponseTemplate::new(403)).await;
    let engine = planit_only(&server);

    let first = engine.report(exampleton()).await;
    let second = engine
        .report(ctx_at(Precision::PostcodeCentroidOnly, 52.5, -1.5))
        .await;

    assert_eq!(the_card(&first).severity(), Severity::Unavailable);
    assert_eq!(the_card(&second).severity(), Severity::Unavailable);
    assert_eq!(requests_to(&server, PLANIT_PATH).await.len(), 1);
}

#[tokio::test]
async fn requests_come_no_faster_than_the_limit() {
    let server = MockServer::start().await;
    planit_answers(&server, planit_page(0, &[])).await;
    // The real pace: a request a minute.
    let slow = PlanitClient::with_base_url(&UpstreamConfig::default(), &url(&server)).unwrap();
    let engine = engine(PlanningApplications::from_clients(Some(slow), None));

    let first = engine.report(exampleton()).await;
    let second = engine
        .report(ctx_at(Precision::PostcodeCentroidOnly, 52.5, -1.5))
        .await;

    assert_eq!(the_card(&first).severity(), Severity::Clear);
    let card = the_card(&second);
    assert_eq!(card.severity(), Severity::Unavailable, "{card:#?}");
    assert_eq!(
        card.unavailable_reason(),
        Some(UnavailableReason::RateLimited)
    );
    assert_eq!(requests_to(&server, PLANIT_PATH).await.len(), 1);
}

#[tokio::test]
async fn a_read_is_served_from_the_cache_the_next_time() {
    let server = MockServer::start().await;
    planit_answers(
        &server,
        planit_page(
            1,
            &[planit_record("26/00014/HOU", 90.0, "Small", "Permitted")],
        ),
    )
    .await;
    let engine = planit_only(&server);

    let first = engine.report(exampleton()).await;
    let second = engine.report(exampleton()).await;

    assert_eq!(requests_to(&server, PLANIT_PATH).await.len(), 1);
    assert_eq!(
        the_card(&first).provenance().unwrap().freshness,
        Freshness::Live
    );
    assert_eq!(
        the_card(&second).provenance().unwrap().freshness,
        Freshness::Cached
    );
}

// --- the London Planning Datahub ----------------------------------------------------

#[tokio::test]
async fn the_datahub_is_asked_a_bounded_query_for_no_personal_fields() {
    let planit_server = MockServer::start().await;
    let datahub_server = MockServer::start().await;
    planit_answers(&planit_server, planit_page(0, &[])).await;
    datahub_answers(&datahub_server, datahub_answer(0, &[])).await;

    let report = both(&planit_server, &datahub_server)
        .report(exampleton())
        .await;

    assert_eq!(the_card(&report).severity(), Severity::Clear);
    let asked = requests_to(&datahub_server, DATAHUB_PATH).await;
    assert_eq!(asked.len(), 1);
    let body: Value = serde_json::from_slice(&asked[0].body).unwrap();
    assert_eq!(body["size"], 100);
    assert_eq!(body["track_total_hits"], true);
    let filter = &body["query"]["bool"]["filter"];
    assert_eq!(filter[0]["geo_distance"]["distance"], "515m");
    assert_eq!(filter[0]["geo_distance"]["centroid"]["lat"], 51.5);
    assert_eq!(filter[0]["geo_distance"]["centroid"]["lon"], -0.1);
    // Three years back from the day the report was made.
    assert_eq!(
        filter[1]["bool"]["should"][0]["range"]["valid_date"]["gte"],
        "12/12/2023"
    );
    assert_eq!(body["sort"][0]["_geo_distance"]["order"], "asc");
    let fields = body["_source"].to_string();
    for field in [
        "applicant",
        "agent",
        "case_officer",
        "polygon",
        "title_number",
    ] {
        assert!(!fields.contains(field), "{fields}");
    }
    assert!(fields.contains("centroid"));
}

#[tokio::test]
async fn an_application_both_upstreams_hold_is_counted_once() {
    let planit_server = MockServer::start().await;
    let datahub_server = MockServer::start().await;
    planit_answers(
        &planit_server,
        planit_page(
            2,
            &[
                planit_record("26/00020/FUL", 60.0, "Small", "Permitted"),
                planit_record("26/00021/MAJ", 190.0, "Large", "Undecided"),
            ],
        ),
    )
    .await;
    // The Datahub holds the same two (one in lower case, as boroughs do) and
    // a third; it does not say which is major, PlanIt does.
    datahub_answers(
        &datahub_server,
        datahub_answer(
            3,
            &[
                datahub_hit("26/00020/ful", 62.0, Value::Null, json!("Approved")),
                datahub_hit("26/00021/MAJ", 192.0, Value::Null, Value::Null),
                datahub_hit(
                    "26/00022/FUL",
                    250.0,
                    json!("Minor dwellings"),
                    json!("Approved"),
                ),
            ],
        ),
    )
    .await;

    let report = both(&planit_server, &datahub_server)
        .report(exampleton())
        .await;

    let card = the_card(&report);
    assert_eq!(card.severity(), Severity::Amber, "{card:#?}");
    assert_eq!(card.details().unwrap()["count"], 3);
    let applications = listed(card);
    assert_eq!(applications.len(), 3);
    let references: Vec<&str> = applications
        .iter()
        .map(|a| a["reference"].as_str().unwrap())
        .collect();
    assert_eq!(references, ["26/00020/FUL", "26/00021/MAJ", "26/00022/FUL"]);
    assert_eq!(
        applications[0]["sources"],
        json!(["PLANIT", "LONDON_PLANNING_DATAHUB"])
    );
    assert_eq!(
        applications[2]["sources"],
        json!(["LONDON_PLANNING_DATAHUB"])
    );
    assert_eq!(
        card.details().unwrap()["major_applications"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert!(
        report
            .attributions
            .iter()
            .any(|a| a.text.contains("Datahub"))
    );
    assert_eq!(
        card.provenance().unwrap().source.dataset,
        "PlanIt and London Planning Datahub planning applications"
    );
}

#[tokio::test]
async fn the_same_reference_at_another_council_is_not_a_duplicate() {
    let planit_server = MockServer::start().await;
    let datahub_server = MockServer::start().await;
    planit_answers(
        &planit_server,
        planit_page(
            1,
            &[planit_record("26/00030/FUL", 60.0, "Small", "Permitted")],
        ),
    )
    .await;
    let mut other = datahub_hit("26/00030/FUL", 70.0, Value::Null, json!("Approved"));
    other["_source"]["lpa_name"] = json!("Elsewhere");
    datahub_answers(&datahub_server, datahub_answer(1, &[other])).await;

    let report = both(&planit_server, &datahub_server)
        .report(exampleton())
        .await;

    assert_eq!(the_card(&report).details().unwrap()["count"], 2);
}

#[tokio::test]
async fn the_datahub_alone_finds_a_major_application_by_its_development_type() {
    let planit_server = MockServer::start().await;
    let datahub_server = MockServer::start().await;
    planit_answers(&planit_server, ResponseTemplate::new(503)).await;
    datahub_answers(
        &datahub_server,
        datahub_answer(
            1,
            &[datahub_hit(
                "26/00040/MAJ",
                140.0,
                json!("Major dwellings"),
                Value::Null,
            )],
        ),
    )
    .await;

    let report = both(&planit_server, &datahub_server)
        .report(exampleton())
        .await;

    let card = the_card(&report);
    assert_eq!(card.severity(), Severity::Amber, "{card:#?}");
    assert!(card.summary().contains("(pending)"));
    assert_eq!(
        card.provenance().unwrap().source.dataset,
        "PlanIt and London Planning Datahub planning applications"
    );
}

#[tokio::test]
async fn when_one_source_fails_what_the_other_found_is_shown_with_a_caveat() {
    let planit_server = MockServer::start().await;
    let datahub_server = MockServer::start().await;
    planit_answers(&planit_server, ResponseTemplate::new(503)).await;
    datahub_answers(
        &datahub_server,
        datahub_answer(
            1,
            &[datahub_hit(
                "26/00050/FUL",
                100.0,
                json!("Other house holder developments"),
                json!("Approved"),
            )],
        ),
    )
    .await;

    let report = both(&planit_server, &datahub_server)
        .report(exampleton())
        .await;

    let card = the_card(&report);
    assert_eq!(card.severity(), Severity::Info, "{card:#?}");
    assert_eq!(listed(card).len(), 1);
    assert!(caveat_containing(card, "PlanIt could not be read"));
    assert_eq!(card.details().unwrap()["count_is_minimum"], true);
    assert_eq!(
        card.details().unwrap()["sources"]["planit"]["status"],
        "unavailable"
    );
}

#[tokio::test]
async fn when_one_source_fails_and_the_other_finds_nothing_the_card_is_never_clear() {
    let planit_server = MockServer::start().await;
    let datahub_server = MockServer::start().await;
    planit_answers(&planit_server, planit_page(0, &[])).await;
    datahub_answers(&datahub_server, ResponseTemplate::new(500)).await;

    let report = both(&planit_server, &datahub_server)
        .report(exampleton())
        .await;

    let card = the_card(&report);
    assert_eq!(card.severity(), Severity::Unavailable, "{card:#?}");
    assert!(
        card.summary()
            .contains("London Planning Datahub could not be read")
    );
    assert!(!card.summary().to_lowercase().contains("clear"));
}

#[tokio::test]
async fn both_failing_is_the_stand_in_with_the_reason() {
    let planit_server = MockServer::start().await;
    let datahub_server = MockServer::start().await;
    planit_answers(
        &planit_server,
        ResponseTemplate::new(429).insert_header("Retry-After", "30"),
    )
    .await;
    datahub_answers(&datahub_server, ResponseTemplate::new(500)).await;

    let report = both(&planit_server, &datahub_server)
        .report(exampleton())
        .await;

    let card = the_card(&report);
    assert_eq!(card.severity(), Severity::Unavailable, "{card:#?}");
    assert_eq!(
        card.unavailable_reason(),
        Some(UnavailableReason::RateLimited)
    );
}

#[tokio::test]
async fn a_datahub_search_that_timed_out_is_partial_and_so_an_error() {
    let datahub_server = MockServer::start().await;
    datahub_answers(
        &datahub_server,
        json_response(&json!({
            "took": 30000, "timed_out": true,
            "hits": {"total": {"value": 0, "relation": "eq"}, "hits": []},
        })),
    )
    .await;
    let engine = engine(PlanningApplications::from_clients(
        None,
        Some(datahub(&datahub_server)),
    ));

    let report = engine.report(exampleton()).await;

    let card = the_card(&report);
    assert_eq!(card.severity(), Severity::Unavailable, "{card:#?}");
    assert_eq!(
        card.unavailable_reason(),
        Some(UnavailableReason::UpstreamError)
    );
}

#[tokio::test]
async fn a_datahub_count_that_stopped_at_a_limit_is_not_a_full_list() {
    let datahub_server = MockServer::start().await;
    datahub_answers(
        &datahub_server,
        json_response(&json!({
            "timed_out": false,
            "hits": {"total": {"value": 1, "relation": "gte"}, "hits": [
                datahub_hit("26/00060/FUL", 90.0, Value::Null, json!("Approved")),
            ]},
        })),
    )
    .await;
    let engine = engine(PlanningApplications::from_clients(
        None,
        Some(datahub(&datahub_server)),
    ));

    let report = engine.report(exampleton()).await;

    let card = the_card(&report);
    assert_eq!(
        card.details().unwrap()["count_is_minimum"],
        true,
        "{card:#?}"
    );
}

#[tokio::test]
async fn the_datahub_is_not_asked_about_a_property_outside_london() {
    let planit_server = MockServer::start().await;
    let datahub_server = MockServer::start().await;
    planit_answers(&planit_server, planit_page(0, &[])).await;
    datahub_answers(&datahub_server, datahub_answer(0, &[])).await;

    let report = both(&planit_server, &datahub_server)
        .report(elsewhere())
        .await;

    let card = the_card(&report);
    assert_eq!(card.severity(), Severity::Clear, "{card:#?}");
    assert!(requests_to(&datahub_server, DATAHUB_PATH).await.is_empty());
    assert_eq!(
        card.details().unwrap()["sources"]["london_planning_datahub"]["status"],
        "outside_london"
    );
    assert_eq!(
        card.provenance().unwrap().source.dataset,
        "PlanIt planning applications"
    );
}

// --- opt-in ------------------------------------------------------------------------

#[tokio::test]
async fn with_neither_flag_on_nothing_is_called_and_the_source_is_not_configured() {
    let source = PlanningApplications::from_clients(None, None);
    let report = engine(source).report(exampleton()).await;

    let card = the_card(&report);
    assert_eq!(card.severity(), Severity::Unavailable, "{card:#?}");
    assert_eq!(
        card.unavailable_reason(),
        Some(UnavailableReason::NotConfigured)
    );
    assert_eq!(card.source().id.as_str(), "PLANIT");
    assert_eq!(report.attributions.len(), 0);
}

#[tokio::test]
async fn the_datahub_alone_outside_london_is_not_configured_never_clear() {
    let datahub_server = MockServer::start().await;
    datahub_answers(&datahub_server, datahub_answer(0, &[])).await;
    let engine = engine(PlanningApplications::from_clients(
        None,
        Some(datahub(&datahub_server)),
    ));

    let report = engine.report(elsewhere()).await;

    let card = the_card(&report);
    assert_eq!(card.severity(), Severity::Unavailable, "{card:#?}");
    assert_eq!(
        card.unavailable_reason(),
        Some(UnavailableReason::NotConfigured)
    );
    assert!(requests_to(&datahub_server, DATAHUB_PATH).await.is_empty());
}

// --- the one-a-minute pace, and the follow-up for major developments --------------------

/// 100 of 900 matches, all within 100 m: a major application at 220 m is not
/// among them, and is found only by asking for major developments.
fn a_dense_street(authority: &str) -> Vec<Value> {
    (1..=100)
        .map(|n| {
            let mut record = planit_record(
                &format!("26/{n:05}/HOU"),
                f64::from(n),
                "Small",
                "Permitted",
            );
            record["area_name"] = json!(authority);
            record
        })
        .collect()
}

async fn a_dense_street_with_a_major_further_out(server: &MockServer) {
    Mock::given(method("GET"))
        .and(path(PLANIT_PATH))
        .and(query_param("app_size", "Large"))
        .respond_with(planit_page(
            1,
            &[planit_record("26/90001/MAJ", 220.0, "Large", "Undecided")],
        ))
        .with_priority(1)
        .mount(server)
        .await;
    Mock::given(method("GET"))
        .and(path(PLANIT_PATH))
        .respond_with(planit_page(900, &a_dense_street("Exampleton")))
        .mount(server)
        .await;
}

/// The pace is a request every `interval`: a minute in life, a moment here.
/// Everything else is as in life: the gate, the budget and the client's own
/// limiter.
fn planit_at_a_pace(server: &MockServer, interval: Duration) -> Engine {
    let client = PlanitClient::with_base_url_and_rate_limit(
        &UpstreamConfig::default(),
        &url(server),
        RateLimit::new(1, interval),
    )
    .unwrap();
    engine(PlanningApplications::from_clients(Some(client), None))
}

#[tokio::test]
async fn a_dense_area_at_planits_pace_checks_the_majors_on_the_next_report_from_the_cached_page() {
    let server = MockServer::start().await;
    a_dense_street_with_a_major_further_out(&server).await;
    let interval = Duration::from_millis(1500);
    let engine = planit_at_a_pace(&server, interval);

    // Cold: the nearest page takes the one request there is.
    let first = engine.report(exampleton()).await;
    let card = the_card(&first);
    assert_eq!(card.severity(), Severity::Info, "{card:#?}");
    assert!(
        caveat_containing(
            card,
            "Major developments within 250 m have not been checked yet"
        ),
        "{:?}",
        card.caveats()
    );
    assert!(caveat_containing(card, "Ask again in a minute or two"));
    assert_eq!(requests_to(&server, PLANIT_PATH).await.len(), 1);
    // Never a "none within 250 m".
    assert!(!card.summary().contains("None within 250 m"));

    // A moment on: the nearest page comes from the cache, and the one
    // request goes on the major developments.
    tokio::time::sleep(interval + Duration::from_millis(300)).await;
    let second = engine.report(exampleton()).await;
    let card = the_card(&second);
    assert_eq!(card.severity(), Severity::Amber, "{card:#?}");
    assert!(card.summary().contains("26/90001/MAJ"));
    assert!(!caveat_containing(card, "have not been checked yet"));
    let asked = requests_to(&server, PLANIT_PATH).await;
    assert_eq!(asked.len(), 2);
    let majors = asked
        .iter()
        .filter(|r| r.url.query().unwrap_or("").contains("app_size=Large"))
        .count();
    assert_eq!(majors, 1);

    // And now both are cached: nothing more is asked.
    let third = engine.report(exampleton()).await;
    assert_eq!(the_card(&third).severity(), Severity::Amber);
    assert_eq!(requests_to(&server, PLANIT_PATH).await.len(), 2);
}

#[tokio::test]
async fn the_first_report_in_a_dense_area_is_not_kept_so_the_next_one_tries_again() {
    let server = MockServer::start().await;
    a_dense_street_with_a_major_further_out(&server).await;
    let engine = planit_at_a_pace(&server, Duration::from_millis(1500));

    let first = engine.report(exampleton()).await;
    let again = engine.report(exampleton()).await;

    // The second is not the first's card replayed from the cache.
    assert_eq!(
        the_card(&first).severity(),
        the_card(&again).severity(),
        "still waiting for its slot"
    );
    assert_ne!(
        the_card(&again).provenance().unwrap().freshness,
        Freshness::Stale
    );
    assert!(caveat_containing(
        the_card(&again),
        "have not been checked yet"
    ));
    assert_eq!(requests_to(&server, PLANIT_PATH).await.len(), 1);
}

#[tokio::test]
async fn the_daily_budget_refuses_requests_once_it_is_spent() {
    let server = MockServer::start().await;
    planit_answers(&server, planit_page(0, &[])).await;
    // Fast enough to spend the budget's whole burst in a moment.
    let engine = engine(PlanningApplications::from_clients(
        Some(planit(&server)),
        None,
    ));

    // Twenty distinct points use the twenty tokens the budget holds.
    for n in 0..20 {
        let ctx = ctx_at(
            Precision::PostcodeCentroidOnly,
            52.5 + f64::from(n) * 0.01,
            -1.5,
        );
        assert_eq!(
            the_card(&engine.report(ctx).await).severity(),
            Severity::Clear
        );
    }
    let refused = engine
        .report(ctx_at(Precision::PostcodeCentroidOnly, 53.5, -1.5))
        .await;

    let card = the_card(&refused);
    assert_eq!(card.severity(), Severity::Unavailable, "{card:#?}");
    assert_eq!(
        card.unavailable_reason(),
        Some(UnavailableReason::RateLimited)
    );
    assert_eq!(requests_to(&server, PLANIT_PATH).await.len(), 20);
}

// --- the same application on both pages of one upstream -----------------------------------

#[tokio::test]
async fn a_major_on_both_pages_is_counted_once_for_a_council_with_no_distinctive_word() {
    for authority in ["City of London", ""] {
        let server = MockServer::start().await;
        // The near page holds 100, one of them a major at 50 m; the
        // majors page holds the same record again.
        let mut near = a_dense_street(authority);
        let mut major = planit_record("26/00050/MAJ", 50.0, "Large", "Undecided");
        major["area_name"] = json!(authority);
        near[49] = major.clone();
        Mock::given(method("GET"))
            .and(path(PLANIT_PATH))
            .and(query_param("app_size", "Large"))
            .respond_with(planit_page(1, &[major]))
            .with_priority(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path(PLANIT_PATH))
            // Cut off at 100 m, before 250 m: the majors are asked for.
            .respond_with(planit_page(900, &near))
            .mount(&server)
            .await;

        let report = planit_only(&server).report(exampleton()).await;

        let card = the_card(&report);
        assert_eq!(card.severity(), Severity::Amber, "{authority}: {card:#?}");
        let details = card.details().unwrap();
        assert_eq!(details["count"], 100, "{authority}");
        assert_eq!(
            details["major_applications"].as_array().unwrap().len(),
            1,
            "{authority}"
        );
        assert!(
            !card.summary().contains("more major"),
            "{authority}: {}",
            card.summary()
        );
    }
}

// --- which properties the Datahub can speak for --------------------------------------------

/// Watford: inside the box around Greater London, outside the boroughs.
fn watford() -> ReportContext {
    let mut ctx = ctx_at(Precision::PostcodeCentroidOnly, 51.655, -0.396);
    ctx.admin_district = Some("Watford".into());
    ctx
}

fn in_borough(district: &str) -> ReportContext {
    let mut ctx = exampleton();
    ctx.admin_district = Some(district.into());
    ctx
}

#[tokio::test]
async fn the_datahub_alone_never_gives_a_clear_for_a_town_in_the_box_around_london() {
    let datahub_server = MockServer::start().await;
    datahub_answers(&datahub_server, datahub_answer(0, &[])).await;
    let engine = engine(PlanningApplications::from_clients(
        None,
        Some(datahub(&datahub_server)),
    ));

    let report = engine.report(watford()).await;

    let card = the_card(&report);
    assert_eq!(card.severity(), Severity::Unavailable, "{card:#?}");
    assert_eq!(
        card.unavailable_reason(),
        Some(UnavailableReason::NotConfigured)
    );
    assert!(requests_to(&datahub_server, DATAHUB_PATH).await.is_empty());
}

#[tokio::test]
async fn the_datahub_alone_speaks_for_a_london_borough() {
    let datahub_server = MockServer::start().await;
    datahub_answers(&datahub_server, datahub_answer(0, &[])).await;
    let engine = engine(PlanningApplications::from_clients(
        None,
        Some(datahub(&datahub_server)),
    ));

    let report = engine.report(in_borough("Southwark")).await;

    let card = the_card(&report);
    assert_eq!(card.severity(), Severity::Clear, "{card:#?}");
    assert_eq!(requests_to(&datahub_server, DATAHUB_PATH).await.len(), 1);
    assert!(card.summary().contains("London Planning Datahub"));
    // The caveat is about what was read, not about PlanIt.
    assert!(caveat_containing(card, "The London Planning Datahub holds"));
    assert!(!caveat_containing(card, "PlanIt reads each council"));
}

#[tokio::test]
async fn with_both_on_a_town_outside_london_is_planits_alone() {
    let planit_server = MockServer::start().await;
    let datahub_server = MockServer::start().await;
    planit_answers(&planit_server, planit_page(0, &[])).await;
    datahub_answers(&datahub_server, datahub_answer(0, &[])).await;

    let report = both(&planit_server, &datahub_server)
        .report(watford())
        .await;

    let card = the_card(&report);
    assert_eq!(card.severity(), Severity::Clear, "{card:#?}");
    assert!(requests_to(&datahub_server, DATAHUB_PATH).await.is_empty());
    assert!(caveat_containing(card, "PlanIt reads each council"));
    assert!(!caveat_containing(
        card,
        "The London Planning Datahub holds"
    ));
}

#[test]
fn london_is_decided_by_the_district_and_only_without_one_by_the_box() {
    use undercroft_sources::planning_applications::in_greater_london;

    // All 33 planning authorities, in the geocoder's words and others'.
    for district in [
        "Barking and Dagenham",
        "Barking & Dagenham",
        "London Borough of Sutton",
        "Royal Borough of Kensington & Chelsea",
        "Kensington and Chelsea",
        "Richmond upon Thames",
        "Kingston upon Thames",
        "City of London",
        "City of Westminster",
        "Westminster",
        "Hammersmith and Fulham",
        "Tower Hamlets",
    ] {
        // Whatever the coordinates say.
        assert!(in_greater_london(Some(district), 52.5, -1.5), "{district}");
    }
    // In the box, but not in a borough.
    for (district, latitude, longitude) in [
        ("Watford", 51.655, -0.396),
        ("Epsom and Ewell", 51.336, -0.268),
        ("Dartford", 51.446, 0.217),
        ("Brentwood", 51.621, 0.305),
        ("Three Rivers", 51.64, -0.45),
    ] {
        assert!(
            !in_greater_london(Some(district), latitude, longitude),
            "{district}"
        );
    }
    // No district: the box.
    assert!(in_greater_london(None, 51.5, -0.1));
    assert!(!in_greater_london(None, 52.5, -1.5));
    assert!(in_greater_london(Some("  "), 51.5, -0.1));
}

// --- what each source's caveat says ------------------------------------------------------------

#[tokio::test]
async fn the_coverage_caveat_names_only_the_sources_that_were_read() {
    let planit_server = MockServer::start().await;
    let datahub_server = MockServer::start().await;
    planit_answers(&planit_server, planit_page(0, &[])).await;
    datahub_answers(&datahub_server, datahub_answer(0, &[])).await;

    let report = both(&planit_server, &datahub_server)
        .report(in_borough("Southwark"))
        .await;

    let card = the_card(&report);
    assert!(caveat_containing(card, "PlanIt reads each council"));
    assert!(caveat_containing(card, "The London Planning Datahub holds"));
}

// --- recorded responses -------------------------------------------------------------

fn replaying() -> Engine {
    let upstream = UpstreamConfig {
        fixtures: FixtureMode::Replay,
        ..UpstreamConfig::default()
    };
    engine(PlanningApplications::from_clients(
        Some(PlanitClient::new(&upstream).unwrap()),
        Some(DatahubClient::new(&upstream).unwrap()),
    ))
}

#[tokio::test]
async fn recorded_answers_from_both_upstreams_make_one_deduplicated_card() {
    let report = replaying().report(exampleton()).await;

    let card = the_card(&report);
    assert_eq!(card.severity(), Severity::Amber, "{card:#?}");
    // PlanIt's three and the Datahub's two share one application.
    assert_eq!(card.details().unwrap()["count"], 4);
    let both: Vec<_> = listed(card)
        .into_iter()
        .filter(|a| a["sources"].as_array().unwrap().len() == 2)
        .collect();
    assert_eq!(both.len(), 1, "{:#?}", listed(card));
    assert_eq!(
        card.details().unwrap()["sources"]["planit"]["status"],
        "read"
    );
    assert_eq!(
        card.details().unwrap()["sources"]["london_planning_datahub"]["status"],
        "read"
    );
}

#[tokio::test]
async fn recorded_answers_for_a_quiet_street_are_clear_with_the_caveats() {
    let quiet = ctx_at(Precision::BuildingUprn, 51.52, -0.12);
    let report = replaying().report(quiet).await;

    let card = the_card(&report);
    assert_eq!(card.severity(), Severity::Clear, "{card:#?}");
    assert!(card.caveats().iter().any(|c| c == OPEN_DATA_CAVEAT));
    assert!(caveat_containing(card, "Open planning data is incomplete"));
}

// --- the fixtures --------------------------------------------------------------------

const FICTIONAL_AUTHORITIES: &[&str] = &["Exampleton", "London Borough of Exampleton"];
const FICTIONAL_POSTCODES: &[&str] = &["ZZ1 1ZZ", "ZZ1 2ZZ"];
const FICTIONAL_STREETS: &[&str] = &["Example Street", "Sample Road"];
/// Free text a council writes. Made up, and never naming a person or a place.
const FICTIONAL_DESCRIPTIONS: &[&str] = &[
    "Erection of a rear extension",
    "Erection of a mixed-use development of 60 flats with ground floor shops",
    "Change of use of a shop to a cafe",
    "Replacement windows",
    "Demolition of a garage and erection of 12 houses",
    "Loft conversion with rear dormer",
];

fn is_fictional_address(text: &str) -> bool {
    const WORDS: &[&str] = &[
        "Flat",
        "Example",
        "Street",
        "Sample",
        "Road",
        "Exampleton",
        "ZZ1",
        "1ZZ",
        "2ZZ",
        "London",
        "Borough",
        "of",
    ];
    text.split(|c: char| !c.is_alphanumeric())
        .filter(|word| !word.is_empty())
        .all(|word| word.chars().all(|c| c.is_ascii_digit()) || WORDS.contains(&word))
}

/// Walks a JSON value, calling `visit` with each object member's name and
/// value.
fn walk(value: &Value, visit: &mut impl FnMut(&str, &Value)) {
    match value {
        Value::Object(object) => {
            for (name, member) in object {
                visit(name, member);
                walk(member, visit);
            }
        }
        Value::Array(items) => items.iter().for_each(|item| walk(item, visit)),
        _ => {}
    }
}

/// The recorded fixtures are public. Applications carry addresses, free text
/// and, upstream, applicants' and agents' names and addresses: these
/// fixtures must hold none of that, and no real application. So every
/// reference, council, address, postcode and description must be one of the
/// made-up values above, and no field that names a person or a firm may
/// appear at all.
///
/// A fresh recording fails this on purpose: edit it to made-up values.
#[test]
fn the_fixtures_hold_only_fictional_values_and_no_names() {
    let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures");
    let mut files = 0;
    for dir in ["planit", "london_planning_datahub"] {
        for entry in std::fs::read_dir(fixtures.join(dir)).unwrap() {
            let path = entry.unwrap().path();
            let text = std::fs::read_to_string(&path).unwrap();
            let doc: Value = serde_json::from_str(&text).unwrap();
            files += 1;
            assert!(!text.contains('@'), "{path:?}: an email address");
            assert!(!text.to_lowercase().contains("bearer"), "{path:?}");

            walk(&doc["response"], &mut |name, value| {
                let lower = name.to_ascii_lowercase();
                assert!(
                    ![
                        "applicant",
                        "agent",
                        "case_officer",
                        "owner",
                        "lic_hold",
                        "title_number"
                    ]
                    .iter()
                    .any(|private| lower.contains(private)),
                    "{path:?}: {name}"
                );
                let Value::String(text) = value else { return };
                let allowed = match name {
                    "uid" | "name" | "reference" | "lpa_app_no" | "altid" | "id" => {
                        text.starts_with("26/")
                            || text.starts_with("Exampleton/26/")
                            || text.starts_with("Exampleton-26_")
                    }
                    "area_name" | "lpa_name" | "borough" => {
                        FICTIONAL_AUTHORITIES.contains(&text.as_str())
                    }
                    "postcode" => FICTIONAL_POSTCODES.contains(&text.as_str()),
                    "street_name" | "secondary_street_name" => {
                        FICTIONAL_STREETS.contains(&text.as_str())
                    }
                    "address" | "site_name" | "locality" => {
                        text.is_empty() || is_fictional_address(text)
                    }
                    "description" => FICTIONAL_DESCRIPTIONS.contains(&text.as_str()),
                    "url" | "link" | "url_planning_app" => {
                        text.starts_with("https://council.example/")
                            || text.starts_with("https://planit.example/")
                    }
                    _ => true,
                };
                assert!(allowed, "{path:?}: {name} = {text}");
            });
        }
    }
    assert!(files >= 4, "{files} fixtures");
}
