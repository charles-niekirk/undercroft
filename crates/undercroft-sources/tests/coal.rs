//! The coal mining source, end to end through the engine and the upstream
//! client: replayed fixtures recorded from the Coal Authority's `ArcGIS`
//! services (`fixtures/coal_authority/`) for the shapes they really send, and
//! wiremock for failures, `ArcGIS`'s 200-with-an-error-body, partial answers
//! and caching.
//!
//! To re-record the fixtures, run these tests with `UNDERCROFT_FIXTURES=record`
//! (by hand, never in CI), then trim the files.

use std::time::Duration;

use serde_json::{Value, json};
use undercroft_cache::Cache;
use undercroft_core::{
    CatchCard, CircuitState, Coordinates, Country, Freshness, MatchType, OPEN_DATA_CAVEAT,
    Precision, PropertyReport, ReportQuery, Severity, UnavailableReason, Wgs84,
};
use undercroft_engine::{Engine, ReportContext};
use undercroft_sources::coal::{AREA_CAVEAT, ATTRIBUTION, CoalMining};

/// The caveat on a result found around a postcode's centre.
const POSTCODE_CAVEAT: &str = "Matched around this postcode's centre";
use undercroft_upstream::{FixtureMode, UpstreamConfig, Url};
use wiremock::matchers::{method, path, query_param, query_param_is_missing};
use wiremock::{Mock, MockServer, ResponseTemplate};

const HIGH_PATH: &str = "/DevelopmentHighRiskArea/FeatureServer/0/query";
const LOW_PATH: &str = "/DevelopmentLowRiskArea/FeatureServer/0/query";

fn ctx(postcode: &str, longitude: f64, latitude: f64, country: Country) -> ReportContext {
    at(
        Precision::PostcodeCentroidOnly,
        postcode,
        longitude,
        latitude,
        country,
    )
}

fn at(
    precision: Precision,
    postcode: &str,
    longitude: f64,
    latitude: f64,
    country: Country,
) -> ReportContext {
    ReportContext::new(
        ReportQuery {
            postcode: postcode.parse().unwrap(),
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
        country,
    )
}

/// Wigan, inside a Development High Risk Area (postcodes.io centroid,
/// December 2026).
fn wigan() -> ReportContext {
    ctx("WN6 7TN", -2.645_364, 53.545_803, Country::England)
}

/// Wakefield, in the coal mining reporting area but outside the high risk
/// area.
fn wakefield() -> ReportContext {
    ctx("WF1 1AA", -1.500_932, 53.679_49, Country::England)
}

/// The same point as [`wigan`], for a property known to be there.
fn wigan_building() -> ReportContext {
    at(
        Precision::BuildingUprn,
        "WN6 7TN",
        -2.645_364,
        53.545_803,
        Country::England,
    )
}

/// The same point as [`wakefield`], for a property known to be there.
fn wakefield_building() -> ReportContext {
    at(
        Precision::BuildingUprn,
        "WF1 1AA",
        -1.500_932,
        53.679_49,
        Country::England,
    )
}

/// Bath, outside the reporting area.
fn bath() -> ReportContext {
    ctx("BA1 1LN", -2.357_863, 51.381_15, Country::England)
}

/// An engine with just the coal source, answering from
/// `fixtures/coal_authority/` (or recording them with
/// `UNDERCROFT_FIXTURES=record`).
fn replaying() -> Engine {
    let mut upstream = UpstreamConfig::from_env().unwrap();
    if upstream.fixtures == FixtureMode::Off {
        upstream.fixtures = FixtureMode::Replay;
    }
    engine(CoalMining::new(&upstream).unwrap())
}

fn against(server: &MockServer) -> Engine {
    engine(source(server))
}

fn source(server: &MockServer) -> CoalMining {
    let base = Url::parse(&server.uri()).unwrap();
    CoalMining::with_base_url(&UpstreamConfig::default(), &base).unwrap()
}

fn engine(source: CoalMining) -> Engine {
    Engine::builder(Cache::builder().build())
        .source(source)
        .build()
        .unwrap()
}

fn the_card(report: &PropertyReport) -> &CatchCard {
    assert_eq!(report.cards.len(), 1, "{:#?}", report.cards);
    &report.cards[0]
}

fn arcgis(body: &Value) -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_raw(body.to_string(), "application/json; charset=utf-8")
}

fn found(label: &str) -> Value {
    json!({"objectIdFieldName": "FID", "geometryType": "esriGeometryPolygon",
           "features": [{"attributes": {"FEATURE_TY": label}}]})
}

fn nothing() -> Value {
    json!({"objectIdFieldName": "FID", "features": []})
}

async fn answer(server: &MockServer, at: &str, body: Value) {
    Mock::given(method("GET"))
        .and(path(at))
        .respond_with(arcgis(&body))
        .mount(server)
        .await;
}

// --- recorded responses ------------------------------------------------------

#[tokio::test]
async fn wigan_is_in_a_development_high_risk_area() {
    let report = replaying().report(wigan()).await;

    let card = the_card(&report);
    assert_eq!(card.id().as_str(), "ground.coal-mining");
    assert_eq!(card.severity(), Severity::Amber, "{card:#?}");
    assert_eq!(
        card.details().unwrap()["coal_mining_area"],
        "development_high_risk"
    );
    assert!(card.caveats().iter().any(|c| c == AREA_CAVEAT));
    assert_eq!(card.provenance().unwrap().freshness, Freshness::Live);
    assert!(report.attributions.iter().any(|a| a.text == ATTRIBUTION));
}

#[tokio::test]
async fn at_a_postcode_a_high_risk_area_within_reach_is_amber_and_says_how_near() {
    // Wakefield's postcode centre is in the low risk area, but a high risk
    // area comes within 250 m of it: the property could be in that one.
    let report = replaying().report(wakefield()).await;

    let card = the_card(&report);
    assert_eq!(card.severity(), Severity::Amber, "{card:#?}");
    assert!(
        card.summary()
            .contains("lies within 250 m of this postcode's centre"),
        "{}",
        card.summary()
    );
    assert!(
        card.caveats()
            .iter()
            .any(|c| c.starts_with(POSTCODE_CAVEAT))
    );
    let provenance = card.provenance().unwrap();
    assert_eq!(provenance.match_type, MatchType::ProximityMetres);
    assert_eq!(provenance.distance_metres, Some(250.0));
    assert_eq!(card.details().unwrap()["search_distance_metres"], 250);
}

#[tokio::test]
async fn wigan_is_inside_the_area_at_the_building() {
    let report = replaying().report(wigan_building()).await;

    let card = the_card(&report);
    assert_eq!(card.severity(), Severity::Amber, "{card:#?}");
    assert!(
        card.summary()
            .starts_with("This property's location is inside"),
        "{}",
        card.summary()
    );
    assert_eq!(
        card.provenance().unwrap().match_type,
        MatchType::ContainedInPolygon
    );
}

#[tokio::test]
async fn wakefield_is_in_the_reporting_area_at_low_risk_at_the_building() {
    let report = replaying().report(wakefield_building()).await;

    let card = the_card(&report);
    assert_eq!(card.severity(), Severity::Info, "{card:#?}");
    assert_eq!(
        card.details().unwrap()["coal_mining_area"],
        "development_low_risk"
    );
}

#[tokio::test]
async fn bath_is_clear_only_with_the_open_data_caveat() {
    let report = replaying().report(bath()).await;

    let card = the_card(&report);
    assert_eq!(card.severity(), Severity::Clear, "{card:#?}");
    assert!(card.caveats().iter().any(|c| c == OPEN_DATA_CAVEAT));
    assert_eq!(
        card.details().unwrap()["coal_mining_area"],
        "outside_reporting_area"
    );
}

// --- wiremock ----------------------------------------------------------------

#[tokio::test]
async fn the_point_is_sent_as_wgs84_with_no_geometry_back() {
    let server = MockServer::start().await;
    for p in [HIGH_PATH, LOW_PATH] {
        Mock::given(method("GET"))
            .and(path(p))
            .and(query_param("f", "json"))
            .and(query_param("geometry", "-2.645364,53.545803"))
            .and(query_param("geometryType", "esriGeometryPoint"))
            .and(query_param("inSR", "4326"))
            .and(query_param("spatialRel", "esriSpatialRelIntersects"))
            .and(query_param("returnGeometry", "false"))
            .and(query_param_is_missing("distance"))
            .respond_with(arcgis(&nothing()))
            .expect(1)
            .mount(&server)
            .await;
    }

    let report = against(&server).report(wigan_building()).await;

    assert_eq!(the_card(&report).severity(), Severity::Clear);
}

#[tokio::test]
async fn at_a_postcode_the_layers_are_asked_within_250_metres() {
    let server = MockServer::start().await;
    for p in [HIGH_PATH, LOW_PATH] {
        Mock::given(method("GET"))
            .and(path(p))
            .and(query_param("distance", "250"))
            .and(query_param("units", "esriSRUnit_Meter"))
            .and(query_param("geometry", "-2.645364,53.545803"))
            .respond_with(arcgis(&nothing()))
            .expect(1)
            .mount(&server)
            .await;
    }

    let report = against(&server).report(wigan()).await;

    let card = the_card(&report);
    // Nothing within reach is a clear, and it says only that.
    assert_eq!(card.severity(), Severity::Clear, "{card:#?}");
    assert!(
        card.summary()
            .contains("within 250 m of this postcode's centre"),
        "{}",
        card.summary()
    );
    assert!(card.caveats().iter().any(|c| c == OPEN_DATA_CAVEAT));
}

#[tokio::test]
async fn a_high_risk_hit_is_amber_whatever_the_other_layer_says() {
    let server = MockServer::start().await;
    answer(&server, HIGH_PATH, found("Development High Risk Area")).await;
    answer(&server, LOW_PATH, found("Development Low Risk Area")).await;

    let report = against(&server).report(wigan()).await;

    assert_eq!(the_card(&report).severity(), Severity::Amber);
}

#[tokio::test]
async fn an_error_body_with_status_200_is_never_read_as_outside() {
    // `ArcGIS` answers an expired token, a stopped service or a bad query with
    // 200 and an `error` object.
    for error in [
        json!({"error": {"code": 499, "message": "Token Required", "details": []}}),
        json!({"error": {"code": 400, "message": "Unable to complete operation.", "details": ["Invalid"]}}),
    ] {
        let server = MockServer::start().await;
        answer(&server, HIGH_PATH, error.clone()).await;
        answer(&server, LOW_PATH, nothing()).await;

        let report = against(&server).report(bath()).await;

        let card = the_card(&report);
        assert_eq!(
            card.unavailable_reason(),
            Some(UnavailableReason::UpstreamError),
            "{error}"
        );
        assert_ne!(card.severity(), Severity::Clear);
    }
}

#[tokio::test]
async fn a_partial_or_featureless_answer_is_never_read_as_outside() {
    for body in [
        // More matches than it will send.
        json!({"features": [{"attributes": {"FEATURE_TY": "x"}}], "exceededTransferLimit": true}),
        // Not a query answer at all.
        json!({"currentVersion": 12}),
        json!({"features": null}),
    ] {
        let server = MockServer::start().await;
        answer(&server, HIGH_PATH, nothing()).await;
        answer(&server, LOW_PATH, body.clone()).await;

        let report = against(&server).report(bath()).await;

        assert_eq!(
            the_card(&report).unavailable_reason(),
            Some(UnavailableReason::UpstreamError),
            "{body}"
        );
    }
}

#[tokio::test]
async fn an_unreadable_body_or_an_error_status_is_an_upstream_error() {
    for response in [
        ResponseTemplate::new(200).set_body_string("<html>Service unavailable</html>"),
        ResponseTemplate::new(404).set_body_string("{}"),
        ResponseTemplate::new(500),
    ] {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path(HIGH_PATH))
            .respond_with(response)
            .mount(&server)
            .await;
        answer(&server, LOW_PATH, nothing()).await;

        let report = against(&server).report(bath()).await;

        assert_eq!(
            the_card(&report).unavailable_reason(),
            Some(UnavailableReason::UpstreamError)
        );
    }
}

#[tokio::test]
async fn a_failed_high_risk_layer_leaves_a_low_risk_hit_unavailable() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path(HIGH_PATH))
        .respond_with(ResponseTemplate::new(500))
        .mount(&server)
        .await;
    answer(&server, LOW_PATH, found("Development Low Risk Area")).await;

    let report = against(&server).report(wakefield()).await;

    // Low risk would be INFO, but the high risk layer might have said AMBER.
    assert_eq!(
        the_card(&report).unavailable_reason(),
        Some(UnavailableReason::UpstreamError)
    );
}

#[tokio::test]
async fn a_high_risk_hit_stands_when_the_low_risk_layer_failed() {
    let server = MockServer::start().await;
    answer(&server, HIGH_PATH, found("Development High Risk Area")).await;
    Mock::given(method("GET"))
        .and(path(LOW_PATH))
        .respond_with(ResponseTemplate::new(500))
        .mount(&server)
        .await;

    let report = against(&server).report(wigan()).await;

    let card = the_card(&report);
    assert_eq!(card.severity(), Severity::Amber);
    assert_eq!(card.details().unwrap()["low_risk_area"], "unavailable");
}

#[tokio::test]
async fn when_nothing_answers_the_stand_in_says_why() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(429).insert_header("retry-after", "120"))
        .mount(&server)
        .await;

    let report = against(&server).report(wigan()).await;

    let card = the_card(&report);
    assert_eq!(card.id().as_str(), "ground.coal-mining");
    assert!(card.unavailable_reason().is_some(), "{card:#?}");
}

#[tokio::test]
async fn answers_are_cached_per_layer_for_a_month() {
    let server = MockServer::start().await;
    for p in [HIGH_PATH, LOW_PATH] {
        Mock::given(method("GET"))
            .and(path(p))
            .respond_with(arcgis(&nothing()))
            .expect(1)
            .mount(&server)
            .await;
    }
    let engine = against(&server);

    let first = engine.report(bath()).await;
    let second = engine.report(bath()).await;

    assert_eq!(
        the_card(&first).provenance().unwrap().freshness,
        Freshness::Live
    );
    assert_eq!(
        the_card(&second).provenance().unwrap().freshness,
        Freshness::Cached
    );
}

#[tokio::test]
async fn an_expired_answer_is_served_stale_when_the_service_fails() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(arcgis(&nothing()))
        .up_to_n_times(2)
        .mount(&server)
        .await;
    let engine = engine(source(&server).with_ttl(Duration::ZERO));
    engine.report(bath()).await;
    server.reset().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(500))
        .mount(&server)
        .await;

    let report = engine.report(bath()).await;

    let card = the_card(&report);
    assert_eq!(card.severity(), Severity::Clear);
    assert_eq!(card.provenance().unwrap().freshness, Freshness::Stale);
}

#[tokio::test]
async fn northern_ireland_is_out_of_jurisdiction_without_a_request() {
    let server = MockServer::start().await;
    let belfast = ctx("BT1 5GS", -5.93, 54.597, Country::NorthernIreland);

    let report = against(&server).report(belfast).await;

    assert_eq!(
        the_card(&report).unavailable_reason(),
        Some(UnavailableReason::OutOfJurisdiction)
    );
    assert!(server.received_requests().await.unwrap().is_empty());
}

#[tokio::test]
async fn a_failing_layer_does_not_trip_the_others_breaker() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path(HIGH_PATH))
        .respond_with(ResponseTemplate::new(500))
        .mount(&server)
        .await;
    answer(&server, LOW_PATH, nothing()).await;
    let engine = against(&server);

    engine.report(bath()).await;

    // One failure is not enough to open a breaker.
    assert_eq!(engine.sources()[0].circuit, Some(CircuitState::Closed));
}
