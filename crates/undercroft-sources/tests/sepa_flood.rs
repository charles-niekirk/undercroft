//! The SEPA flood maps source, end to end through the engine and the upstream
//! client: replayed fixtures recorded from map.sepa.org.uk
//! (`fixtures/sepa_flood/`) for the shapes it really sends, and wiremock for
//! errors with a 200, truncation, wrong bands and caching.
//!
//! To re-record the fixtures, run these tests with `UNDERCROFT_FIXTURES=record`
//! (by hand, never in CI), then trim the files.

use serde_json::{Value, json};
use undercroft_cache::Cache;
use undercroft_core::{
    CatchCard, CircuitState, Coordinates, Country, OPEN_DATA_CAVEAT, Precision, PropertyReport,
    ReportQuery, Severity, UnavailableReason, Wgs84,
};
use undercroft_engine::{Engine, ReportContext};
use undercroft_sources::sepa_flood::{ATTRIBUTION, INDIVIDUAL_PROPERTY_CAVEAT, SepaFlood};
use undercroft_upstream::{FixtureMode, UpstreamConfig, Url};
use wiremock::matchers::{method, path, path_regex, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

const SERVICE: &str = "/server/rest/services/Open/Flood_Maps/MapServer";

fn ctx(postcode: &str, longitude: f64, latitude: f64) -> ReportContext {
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
        Country::Scotland,
    )
}

/// By the Tay at Perth: inside the High, Medium and Low river extents.
fn perth() -> ReportContext {
    ctx("PH1 5AA", -3.404_520_000_585_816, 56.415_824_143_843_636)
}

/// Dalry, Edinburgh: inside the High, Medium and Low surface water extents.
fn dalry() -> ReportContext {
    ctx("EH11 2AA", -3.204_677_812_798_762_3, 55.959_200_035_474_66)
}

/// By the Forth near Alloa: inside the coastal extents.
fn forth() -> ReportContext {
    ctx("FK10 1AA", -3.801_505_098_037_763, 56.102_977_004_565_84)
}

/// EH1 1RE, Edinburgh's old town: in no extent.
fn old_town() -> ReportContext {
    ctx("EH1 1RE", -3.190_897, 55.949_575)
}

/// An engine with just the SEPA source, answering from `fixtures/sepa_flood/`
/// (or recording them with `UNDERCROFT_FIXTURES=record`).
fn replaying() -> Engine {
    let mut upstream = UpstreamConfig::from_env().unwrap();
    if upstream.fixtures == FixtureMode::Off {
        upstream.fixtures = FixtureMode::Replay;
    }
    engine(SepaFlood::new(&upstream).unwrap())
}

fn against(server: &MockServer) -> Engine {
    let base = Url::parse(&server.uri()).unwrap();
    engine(SepaFlood::with_base_url(&UpstreamConfig::default(), &base).unwrap())
}

fn engine(source: SepaFlood) -> Engine {
    Engine::builder(Cache::builder().build())
        .source(source)
        .build()
        .unwrap()
}

fn card<'a>(report: &'a PropertyReport, id: &str) -> &'a CatchCard {
    report
        .cards
        .iter()
        .find(|card| card.id().as_str() == id)
        .unwrap_or_else(|| panic!("no {id} card in {:#?}", report.cards))
}

fn ids(report: &PropertyReport) -> Vec<&str> {
    let mut ids: Vec<&str> = report.cards.iter().map(|c| c.id().as_str()).collect();
    ids.sort_unstable();
    ids
}

// --- recorded responses ------------------------------------------------------

#[tokio::test]
async fn perth_is_high_likelihood_from_rivers() {
    let report = replaying().report(perth()).await;

    assert_eq!(ids(&report), ["flood.rivers-sea", "flood.surface-water"]);
    let rivers = card(&report, "flood.rivers-sea");
    assert_eq!(rivers.severity(), Severity::Red, "{rivers:#?}");
    assert_eq!(rivers.details().unwrap()["risk_band"], "High");
    assert_eq!(rivers.details().unwrap()["layers"], json!(["rivers"]));
    assert_eq!(
        rivers.provenance().unwrap().match_type,
        undercroft_core::MatchType::ContainedInPolygon
    );
    assert!(rivers.provenance().unwrap().data_as_of.is_some());
    for card in &report.cards {
        assert!(
            card.caveats()
                .iter()
                .any(|c| c == INDIVIDUAL_PROPERTY_CAVEAT),
            "{}",
            card.id()
        );
    }
    assert!(report.attributions.iter().any(|a| a.text == ATTRIBUTION));
}

#[tokio::test]
async fn dalry_is_high_likelihood_from_surface_water() {
    let report = replaying().report(dalry()).await;

    let surface = card(&report, "flood.surface-water");
    assert_eq!(surface.severity(), Severity::Red, "{surface:#?}");
    assert_eq!(surface.details().unwrap()["risk_band"], "High");
}

#[tokio::test]
async fn the_forth_is_high_likelihood_from_the_coast() {
    let report = replaying().report(forth()).await;

    let sea = card(&report, "flood.rivers-sea");
    assert_eq!(sea.severity(), Severity::Red, "{sea:#?}");
    assert_eq!(sea.details().unwrap()["layers"], json!(["the sea"]));
}

#[tokio::test]
async fn the_old_town_is_clear_with_the_open_data_caveat() {
    let report = replaying().report(old_town()).await;

    for card in &report.cards {
        assert_eq!(card.severity(), Severity::Clear, "{card:#?}");
        assert!(card.caveats().iter().any(|c| c == OPEN_DATA_CAVEAT));
        assert!(
            card.caveats()
                .iter()
                .any(|c| c == INDIVIDUAL_PROPERTY_CAVEAT)
        );
    }
}

// --- wiremock ----------------------------------------------------------------

fn arcgis(body: &Value) -> ResponseTemplate {
    ResponseTemplate::new(200)
        .insert_header("content-type", "application/json;charset=utf-8")
        .set_body_json(body)
}

/// A river feature.
fn feature(prob: &str) -> Value {
    feature_of("River", prob)
}

fn feature_of(source: &str, prob: &str) -> Value {
    json!({"attributes": {
        "PROB": prob, "SOURCE": source, "SCENARIO": "Present Day", "BAND_DESC": "Appropriate",
        "REFERENCE": "HA_015", "ISSUE_DATE": 1_740_441_600_000_i64,
    }})
}

fn features(features: &[Value]) -> Value {
    json!({"displayFieldName": "SOURCE", "features": features})
}

async fn serve(server: &MockServer, layer: u8, body: ResponseTemplate) {
    Mock::given(method("GET"))
        .and(path(format!("{SERVICE}/{layer}/query")))
        .respond_with(body)
        .mount(server)
        .await;
}

async fn serve_empty(server: &MockServer, layers: &[u8]) {
    for &layer in layers {
        serve(server, layer, arcgis(&features(&[]))).await;
    }
}

const ALL: [u8; 9] = [0, 1, 2, 3, 4, 5, 6, 7, 8];

#[tokio::test]
async fn the_point_goes_in_longitude_first_in_wgs84() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path_regex(r"/query$"))
        .and(query_param("f", "json"))
        .and(query_param("inSR", "4326"))
        .and(query_param("geometryType", "esriGeometryPoint"))
        .and(query_param("spatialRel", "esriSpatialRelIntersects"))
        .and(query_param("returnGeometry", "false"))
        .and(query_param(
            "geometry",
            r#"{"x":-3.190897,"y":55.949575,"spatialReference":{"wkid":4326}}"#,
        ))
        .respond_with(arcgis(&features(&[])))
        .expect(9)
        .mount(&server)
        .await;

    let report = against(&server).report(old_town()).await;

    assert_eq!(
        card(&report, "flood.rivers-sea").severity(),
        Severity::Clear
    );
    // Nine layers, each asked once, matching the point (checked on drop).
}

#[tokio::test]
async fn the_worst_likelihood_over_rivers_and_the_coast_decides() {
    let server = MockServer::start().await;
    serve(&server, 2, arcgis(&features(&[feature("L")]))).await;
    serve(&server, 1, arcgis(&features(&[feature("M")]))).await;
    serve(&server, 8, arcgis(&features(&[feature_of("Coastal", "L")]))).await;
    serve_empty(&server, &[0, 3, 4, 5, 6, 7]).await;

    let report = against(&server).report(perth()).await;

    let rivers = card(&report, "flood.rivers-sea");
    assert_eq!(rivers.severity(), Severity::Amber);
    assert_eq!(rivers.details().unwrap()["risk_band"], "Medium");
    assert_eq!(
        card(&report, "flood.surface-water").severity(),
        Severity::Clear
    );
}

#[tokio::test]
async fn low_likelihood_alone_is_clear_with_the_caveat() {
    let server = MockServer::start().await;
    serve(
        &server,
        5,
        arcgis(&features(&[feature_of("Surface Water", "L")])),
    )
    .await;
    serve_empty(&server, &[0, 1, 2, 3, 4, 6, 7, 8]).await;

    let report = against(&server).report(perth()).await;

    let surface = card(&report, "flood.surface-water");
    assert_eq!(surface.severity(), Severity::Clear);
    assert_eq!(surface.details().unwrap()["risk_band"], "Low");
    assert!(surface.caveats().iter().any(|c| c == OPEN_DATA_CAVEAT));
}

#[tokio::test]
async fn an_error_with_a_200_is_unavailable_not_clear() {
    let server = MockServer::start().await;
    serve(
        &server,
        3,
        arcgis(
            &json!({"error": {"code": 400, "message": "Failed to execute query.", "details": []}}),
        ),
    )
    .await;
    serve_empty(&server, &[0, 1, 2, 4, 5, 6, 7, 8]).await;

    let report = against(&server).report(perth()).await;

    let surface = card(&report, "flood.surface-water");
    assert_eq!(surface.severity(), Severity::Unavailable);
    assert_eq!(
        surface.unavailable_reason(),
        Some(UnavailableReason::UpstreamError)
    );
    assert_eq!(
        card(&report, "flood.rivers-sea").severity(),
        Severity::Clear
    );
}

#[tokio::test]
async fn a_cut_off_answer_is_unavailable_not_a_shorter_one() {
    let server = MockServer::start().await;
    serve(
        &server,
        0,
        arcgis(&json!({"features": [], "exceededTransferLimit": true})),
    )
    .await;
    serve_empty(&server, &[1, 2, 3, 4, 5, 6, 7, 8]).await;

    let report = against(&server).report(perth()).await;

    assert_eq!(
        card(&report, "flood.rivers-sea").severity(),
        Severity::Unavailable
    );
}

#[tokio::test]
async fn an_answer_without_features_is_unavailable() {
    let server = MockServer::start().await;
    serve(&server, 4, arcgis(&json!({"fields": []}))).await;
    serve_empty(&server, &[0, 1, 2, 3, 5, 6, 7, 8]).await;

    let report = against(&server).report(perth()).await;

    assert_eq!(
        card(&report, "flood.surface-water").severity(),
        Severity::Unavailable
    );
}

#[tokio::test]
async fn a_layer_serving_the_wrong_band_or_scenario_is_unavailable() {
    for (prob, scenario) in [("L", "Present Day"), ("H", "Climate Change")] {
        let server = MockServer::start().await;
        let mut odd = feature(prob);
        odd["attributes"]["SCENARIO"] = json!(scenario);
        // Layer 0 is the High river layer.
        serve(&server, 0, arcgis(&features(&[odd]))).await;
        serve_empty(&server, &[1, 2, 3, 4, 5, 6, 7, 8]).await;

        let report = against(&server).report(perth()).await;

        assert_eq!(
            card(&report, "flood.rivers-sea").severity(),
            Severity::Unavailable,
            "{prob} {scenario}"
        );
    }
}

#[tokio::test]
async fn a_layer_serving_another_hazard_is_unavailable_not_clear() {
    // SEPA renumbering its layers must not read a coastal layer as the river
    // one (or the reverse): every feature says what it is.
    for (layer, source) in [(0, "Coastal"), (3, "River"), (6, "Surface Water")] {
        let server = MockServer::start().await;
        serve(
            &server,
            layer,
            arcgis(&features(&[feature_of(source, "H")])),
        )
        .await;
        let others: Vec<u8> = (0..=8).filter(|id| *id != layer).collect();
        serve_empty(&server, &others).await;

        let report = against(&server).report(perth()).await;

        let id = if layer == 3 {
            "flood.surface-water"
        } else {
            "flood.rivers-sea"
        };
        assert_eq!(
            card(&report, id).severity(),
            Severity::Unavailable,
            "layer {layer} serving {source}"
        );
    }
}

#[tokio::test]
async fn a_failing_high_layer_does_not_hide_behind_covering_lower_ones() {
    let server = MockServer::start().await;
    // The Medium and Low extents hold the point; the High layer failed. The
    // High extent nests inside them, so the risk may be higher than Medium.
    serve(&server, 0, ResponseTemplate::new(500)).await;
    serve(&server, 1, arcgis(&features(&[feature("M")]))).await;
    serve(&server, 2, arcgis(&features(&[feature("L")]))).await;
    serve_empty(&server, &[3, 4, 5, 6, 7, 8]).await;

    let report = against(&server).report(perth()).await;

    let rivers = card(&report, "flood.rivers-sea");
    assert_eq!(rivers.severity(), Severity::Amber);
    assert_eq!(
        rivers.details().unwrap()["unchecked_layers"],
        json!(["rivers"])
    );
    assert!(
        rivers
            .caveats()
            .iter()
            .any(|c| c.contains("may be higher than shown")),
        "{:?}",
        rivers.caveats()
    );
}

#[tokio::test]
async fn a_failing_layer_with_nothing_worse_than_low_is_unavailable() {
    let server = MockServer::start().await;
    serve(&server, 1, ResponseTemplate::new(500)).await;
    serve(&server, 2, arcgis(&features(&[feature("L")]))).await;
    serve_empty(&server, &[0, 3, 4, 5, 6, 7, 8]).await;

    let report = against(&server).report(perth()).await;

    assert_eq!(
        card(&report, "flood.rivers-sea").severity(),
        Severity::Unavailable
    );
    assert_eq!(
        card(&report, "flood.surface-water").severity(),
        Severity::Clear
    );
}

#[tokio::test]
async fn when_nothing_answers_the_stand_in_says_why() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(503))
        .mount(&server)
        .await;

    let report = against(&server).report(perth()).await;

    assert_eq!(ids(&report), ["flood.zone"]);
    let stand_in = card(&report, "flood.zone");
    assert_eq!(stand_in.severity(), Severity::Unavailable);
    assert_eq!(stand_in.title(), "Long-term flood risk");
}

#[tokio::test]
async fn answers_are_cached_per_layer_and_point() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path_regex(r"/query$"))
        .respond_with(arcgis(&features(&[])))
        .expect(9)
        .mount(&server)
        .await;
    let engine = against(&server);

    let first = engine.report(old_town()).await;
    let second = engine.report(old_town()).await;

    assert_eq!(ids(&first), ids(&second));
    // `expect(9)` fails the test on drop if the second report asked again.
}

#[tokio::test]
async fn the_breaker_is_the_sources_and_starts_closed() {
    let server = MockServer::start().await;
    serve_empty(&server, &ALL).await;
    let engine = against(&server);

    let _ = engine.report(old_town()).await;

    let states: Vec<_> = engine.sources().into_iter().map(|s| s.circuit).collect();
    assert_eq!(states, [Some(CircuitState::Closed)]);
}

#[tokio::test]
async fn outside_scotland_nothing_is_asked() {
    let server = MockServer::start().await;
    let wales = ReportContext::new(
        ReportQuery {
            postcode: "CF10 3RB".parse().unwrap(),
            uprn: None,
        },
        Precision::PostcodeCentroidOnly,
        Coordinates {
            wgs84: Wgs84 {
                latitude: 51.482_242,
                longitude: -3.181_516,
            },
            bng: None,
        },
        Country::Wales,
    );

    let report = against(&server).report(wales).await;

    assert!(server.received_requests().await.unwrap().is_empty());
    assert_eq!(
        card(&report, "flood.zone").unavailable_reason(),
        Some(UnavailableReason::OutOfJurisdiction)
    );
}
