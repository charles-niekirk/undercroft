//! The NRW flood risk source, end to end through the engine and the upstream
//! client: replayed fixtures recorded from datamap.gov.wales
//! (`fixtures/nrw_flood/`) for the shapes it really sends, and wiremock for
//! failures, truncation, exception reports and caching.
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
use undercroft_sources::nrw_flood::{
    ATTRIBUTION, INDIVIDUAL_PROPERTY_CAVEAT, NOT_FOR_PLANNING_CAVEAT, NrwFlood,
};
use undercroft_upstream::{FixtureMode, UpstreamConfig, Url};
use wiremock::matchers::{method, path, query_param, query_param_contains};
use wiremock::{Mock, MockServer, ResponseTemplate};

const OWS: &str = "/geoserver/ows";
const RIVERS: &str = "inspire-nrw:NRW_FLOOD_RISK_FROM_RIVERS";
const SEA: &str = "inspire-nrw:NRW_FLOOD_RISK_FROM_SEA";
const SURFACE: &str = "inspire-nrw:NRW_FLOOD_RISK_FROM_SURFACE_WATER_SMALL_WATERCOURSES";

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
        Country::Wales,
    )
}

/// The Taff's west bank in Cardiff: High from rivers and the sea. (A point
/// found in the mapped polygons, with CF10 as the postcode; December 2026.)
fn taff() -> ReportContext {
    ctx("CF10 5AA", -3.196, 51.4935)
}

/// Cardiff Bay's edge: High from surface water, and Low or nothing from the
/// others.
fn bay_surface_water() -> ReportContext {
    ctx("CF10 4PH", -3.19425, 51.475_625)
}

/// Cathays, CF10 3RB: no mapped risk from any layer.
fn cathays() -> ReportContext {
    ctx("CF10 3RB", -3.181_516, 51.482_242)
}

/// An engine with just the NRW source, answering from `fixtures/nrw_flood/`
/// (or recording them with `UNDERCROFT_FIXTURES=record`).
fn replaying() -> Engine {
    let mut upstream = UpstreamConfig::from_env().unwrap();
    if upstream.fixtures == FixtureMode::Off {
        upstream.fixtures = FixtureMode::Replay;
    }
    engine(NrwFlood::new(&upstream).unwrap())
}

fn against(server: &MockServer) -> Engine {
    let base = Url::parse(&server.uri()).unwrap();
    engine(NrwFlood::with_base_url(&UpstreamConfig::default(), &base).unwrap())
}

fn engine(source: NrwFlood) -> Engine {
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
async fn the_taff_is_high_risk_from_rivers_and_the_sea() {
    let report = replaying().report(taff()).await;

    assert_eq!(ids(&report), ["flood.rivers-sea", "flood.surface-water"]);
    let rivers = card(&report, "flood.rivers-sea");
    assert_eq!(rivers.severity(), Severity::Red, "{rivers:#?}");
    assert_eq!(rivers.details().unwrap()["risk_band"], "High");
    assert_eq!(
        rivers.provenance().unwrap().match_type,
        undercroft_core::MatchType::ContainedInPolygon
    );
    assert!(rivers.provenance().unwrap().data_as_of.is_some());
    for card in &report.cards {
        for caveat in [INDIVIDUAL_PROPERTY_CAVEAT, NOT_FOR_PLANNING_CAVEAT] {
            assert!(card.caveats().iter().any(|c| c == caveat), "{}", card.id());
        }
    }
    assert!(report.attributions.iter().any(|a| a.text == ATTRIBUTION));
}

#[tokio::test]
async fn bay_surface_water_is_high() {
    let report = replaying().report(bay_surface_water()).await;

    let surface = card(&report, "flood.surface-water");
    assert_eq!(surface.severity(), Severity::Red, "{surface:#?}");
    assert_eq!(surface.details().unwrap()["risk_band"], "High");
}

#[tokio::test]
async fn cathays_is_clear_with_both_caveats() {
    let report = replaying().report(cathays()).await;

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

fn geojson(body: &Value) -> ResponseTemplate {
    ResponseTemplate::new(200)
        .insert_header("content-type", "application/json;charset=UTF-8")
        .set_body_json(body)
}

/// A `MultiPolygon` square around `taff()`, half a milli-degree each way.
fn feature(id: &str, risk: &str) -> Value {
    json!({
        "type": "Feature", "id": id,
        "geometry": {"type": "MultiPolygon", "coordinates": [[[
            [-3.1965, 51.4930], [-3.1955, 51.4930], [-3.1955, 51.4940],
            [-3.1965, 51.4940], [-3.1965, 51.4930],
        ]]]},
        "geometry_name": "geom",
        "properties": {"risk": risk, "mm_id": "Taff_1", "pub_date": "2026-11-26"},
    })
}

fn collection(features: &[Value]) -> Value {
    json!({
        "type": "FeatureCollection", "features": features,
        "totalFeatures": features.len(), "numberMatched": features.len(),
        "numberReturned": features.len(),
    })
}

/// Serves `body` for the layer `type_name`.
async fn serve(server: &MockServer, type_name: &str, body: ResponseTemplate) {
    Mock::given(method("GET"))
        .and(path(OWS))
        .and(query_param("typeNames", type_name))
        .respond_with(body)
        .mount(server)
        .await;
}

async fn serve_empty(server: &MockServer, type_names: &[&str]) {
    for type_name in type_names {
        serve(server, type_name, geojson(&collection(&[]))).await;
    }
}

#[tokio::test]
async fn the_point_goes_in_longitude_first_and_the_layers_own_geometry_name() {
    let server = MockServer::start().await;
    for (type_name, geometry) in [(RIVERS, "geom"), (SEA, "geom"), (SURFACE, "fme_geometry")] {
        Mock::given(method("GET"))
            .and(path(OWS))
            .and(query_param("typeNames", type_name))
            .and(query_param("service", "WFS"))
            .and(query_param("version", "2.0.0"))
            .and(query_param("srsName", "CRS:84"))
            .and(query_param(
                "cql_filter",
                format!("INTERSECTS({geometry},SRID=4326;POINT(-3.196 51.4935))"),
            ))
            .respond_with(geojson(&collection(&[])))
            .expect(1)
            .mount(&server)
            .await;
    }

    let report = against(&server).report(taff()).await;

    assert_eq!(
        card(&report, "flood.rivers-sea").severity(),
        Severity::Clear
    );
    // The mock's expectations (one request each, matching the filter) are
    // checked when the server drops.
}

#[tokio::test]
async fn the_worst_of_rivers_and_the_sea_decides_and_covering_lows_do_not_hide_it() {
    let server = MockServer::start().await;
    serve(
        &server,
        RIVERS,
        geojson(&collection(&[
            feature("r.1", "Low"),
            feature("r.2", "Medium"),
        ])),
    )
    .await;
    serve(&server, SEA, geojson(&collection(&[feature("s.1", "Low")]))).await;
    serve_empty(&server, &[SURFACE]).await;

    let report = against(&server).report(taff()).await;

    let rivers = card(&report, "flood.rivers-sea");
    assert_eq!(rivers.severity(), Severity::Amber);
    assert_eq!(rivers.details().unwrap()["layers"], json!(["rivers"]));
    assert_eq!(
        card(&report, "flood.surface-water").severity(),
        Severity::Clear
    );
}

#[tokio::test]
async fn an_exception_report_with_a_200_is_unavailable_not_clear() {
    let server = MockServer::start().await;
    let exception = ResponseTemplate::new(200)
        .insert_header("content-type", "text/xml")
        .set_body_string(
            r#"<?xml version="1.0"?><ows:ExceptionReport xmlns:ows="http://www.opengis.net/ows/1.1">
            <ows:Exception exceptionCode="InvalidParameterValue"><ows:ExceptionText>bad</ows:ExceptionText>
            </ows:Exception></ows:ExceptionReport>"#,
        );
    serve(&server, RIVERS, exception).await;
    serve_empty(&server, &[SEA, SURFACE]).await;

    let report = against(&server).report(taff()).await;

    let rivers = card(&report, "flood.rivers-sea");
    assert_eq!(rivers.severity(), Severity::Unavailable);
    assert_eq!(
        rivers.unavailable_reason(),
        Some(UnavailableReason::UpstreamError)
    );
    // The other hazard, which answered, is still rated.
    assert_eq!(
        card(&report, "flood.surface-water").severity(),
        Severity::Clear
    );
}

#[tokio::test]
async fn a_json_exception_is_unavailable_not_clear() {
    let server = MockServer::start().await;
    serve(
        &server,
        SURFACE,
        geojson(&json!({"exceptions": [{"code": "NoApplicableCode", "text": "boom"}]})),
    )
    .await;
    serve_empty(&server, &[RIVERS, SEA]).await;

    let report = against(&server).report(taff()).await;

    assert_eq!(
        card(&report, "flood.surface-water").severity(),
        Severity::Unavailable
    );
}

#[tokio::test]
async fn fewer_features_than_the_count_is_unavailable() {
    let server = MockServer::start().await;
    let mut body = collection(&[feature("r.1", "Low")]);
    body["numberMatched"] = json!(3);
    serve(&server, RIVERS, geojson(&body)).await;
    serve_empty(&server, &[SEA, SURFACE]).await;

    let report = against(&server).report(taff()).await;

    assert_eq!(
        card(&report, "flood.rivers-sea").severity(),
        Severity::Unavailable
    );
}

#[tokio::test]
async fn a_full_page_with_no_count_is_unavailable_not_the_whole_answer() {
    let server = MockServer::start().await;
    let features: Vec<Value> = (0..500)
        .map(|i| feature(&format!("s.{i}"), "Low"))
        .collect();
    let mut body = collection(&features);
    body.as_object_mut().unwrap().remove("numberMatched");
    serve(&server, SURFACE, geojson(&body)).await;
    serve_empty(&server, &[RIVERS, SEA]).await;

    let report = against(&server).report(taff()).await;

    assert_eq!(
        card(&report, "flood.surface-water").severity(),
        Severity::Unavailable
    );
}

#[tokio::test]
async fn a_latitude_first_response_is_unavailable_not_clear() {
    let server = MockServer::start().await;
    let mut swapped = feature("r.1", "High");
    swapped["geometry"]["coordinates"] = json!([[[
        [51.4930, -3.1965],
        [51.4930, -3.1955],
        [51.4940, -3.1955],
        [51.4940, -3.1965],
        [51.4930, -3.1965],
    ]]]);
    serve(&server, RIVERS, geojson(&collection(&[swapped]))).await;
    serve_empty(&server, &[SEA, SURFACE]).await;

    let report = against(&server).report(taff()).await;

    assert_eq!(
        card(&report, "flood.rivers-sea").severity(),
        Severity::Unavailable
    );
}

#[tokio::test]
async fn a_feature_that_does_not_hold_the_point_is_unavailable() {
    let server = MockServer::start().await;
    let mut beside = feature("r.1", "High");
    beside["geometry"]["coordinates"] = json!([[[
        [-3.1985, 51.4930],
        [-3.1975, 51.4930],
        [-3.1975, 51.4940],
        [-3.1985, 51.4940],
        [-3.1985, 51.4930],
    ]]]);
    serve(&server, RIVERS, geojson(&collection(&[beside]))).await;
    serve_empty(&server, &[SEA, SURFACE]).await;

    let report = against(&server).report(taff()).await;

    assert_eq!(
        card(&report, "flood.rivers-sea").severity(),
        Severity::Unavailable
    );
}

#[tokio::test]
async fn an_unknown_band_is_unavailable() {
    let server = MockServer::start().await;
    serve(
        &server,
        RIVERS,
        geojson(&collection(&[feature("r.1", "Very high")])),
    )
    .await;
    serve_empty(&server, &[SEA, SURFACE]).await;

    let report = against(&server).report(taff()).await;

    assert_eq!(
        card(&report, "flood.rivers-sea").severity(),
        Severity::Unavailable
    );
}

#[tokio::test]
async fn a_failing_sea_layer_does_not_turn_a_clear_rivers_layer_clear() {
    let server = MockServer::start().await;
    serve_empty(&server, &[RIVERS, SURFACE]).await;
    serve(&server, SEA, ResponseTemplate::new(500)).await;

    let report = against(&server).report(taff()).await;

    // Rivers say nothing, the sea could not be read: never "clear".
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
async fn a_known_high_survives_a_failing_sea_layer() {
    let server = MockServer::start().await;
    serve(
        &server,
        RIVERS,
        geojson(&collection(&[feature("r.1", "High")])),
    )
    .await;
    serve(&server, SEA, ResponseTemplate::new(500)).await;
    serve_empty(&server, &[SURFACE]).await;

    let report = against(&server).report(taff()).await;

    let rivers = card(&report, "flood.rivers-sea");
    assert_eq!(rivers.severity(), Severity::Red);
    assert_eq!(
        rivers.details().unwrap()["unchecked_layers"],
        json!(["the sea"])
    );
}

#[tokio::test]
async fn a_known_amber_survives_but_says_the_risk_may_be_higher() {
    let server = MockServer::start().await;
    serve(
        &server,
        RIVERS,
        geojson(&collection(&[feature("r.1", "Medium")])),
    )
    .await;
    serve(&server, SEA, ResponseTemplate::new(500)).await;
    serve_empty(&server, &[SURFACE]).await;

    let report = against(&server).report(taff()).await;

    let rivers = card(&report, "flood.rivers-sea");
    assert_eq!(rivers.severity(), Severity::Amber);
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
async fn when_nothing_answers_the_stand_in_says_why() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path(OWS))
        .respond_with(ResponseTemplate::new(503))
        .mount(&server)
        .await;

    let report = against(&server).report(taff()).await;

    assert_eq!(ids(&report), ["flood.zone"]);
    let stand_in = card(&report, "flood.zone");
    assert_eq!(stand_in.severity(), Severity::Unavailable);
    assert_eq!(stand_in.title(), "Long-term flood risk");
}

#[tokio::test]
async fn answers_are_cached_per_layer_and_point() {
    let server = MockServer::start().await;
    for type_name in [RIVERS, SEA, SURFACE] {
        Mock::given(method("GET"))
            .and(path(OWS))
            .and(query_param_contains("typeNames", type_name))
            .respond_with(geojson(&collection(&[])))
            .expect(1)
            .mount(&server)
            .await;
    }
    let engine = against(&server);

    let first = engine.report(taff()).await;
    let second = engine.report(taff()).await;

    assert_eq!(ids(&first), ids(&second));
    // `expect(1)` fails the test on drop if the second report asked again.
}

#[tokio::test]
async fn the_breaker_is_the_sources_and_starts_closed() {
    let server = MockServer::start().await;
    serve_empty(&server, &[RIVERS, SEA, SURFACE]).await;
    let engine = against(&server);

    let _ = engine.report(taff()).await;

    let states: Vec<_> = engine.sources().into_iter().map(|s| s.circuit).collect();
    assert_eq!(states, [Some(CircuitState::Closed)]);
}

#[tokio::test]
async fn outside_wales_nothing_is_asked() {
    let server = MockServer::start().await;
    let england = ReportContext::new(
        ReportQuery {
            postcode: "GL20 5SL".parse().unwrap(),
            uprn: None,
        },
        Precision::PostcodeCentroidOnly,
        Coordinates {
            wgs84: Wgs84 {
                latitude: 51.992_084,
                longitude: -2.159_33,
            },
            bng: None,
        },
        Country::England,
    );

    let report = against(&server).report(england).await;

    assert!(server.received_requests().await.unwrap().is_empty());
    assert_eq!(
        card(&report, "flood.zone").unavailable_reason(),
        Some(UnavailableReason::OutOfJurisdiction)
    );
}
