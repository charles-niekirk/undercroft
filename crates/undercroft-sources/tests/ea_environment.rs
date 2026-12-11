//! The EA environment source (historic landfill, reservoir flood extents and
//! coastal erosion), end to end through the engine and the upstream client:
//! replayed fixtures recorded from environment.data.gov.uk
//! (`fixtures/ea_environment/`) for the shapes it really sends, and wiremock
//! for paging, failures, schema drift and caching.
//!
//! To re-record the fixtures, run these tests with `UNDERCROFT_FIXTURES=record`
//! (by hand, never in CI), then trim the files.

use std::time::Duration;

use serde_json::{Value, json};
use undercroft_cache::Cache;
use undercroft_core::{
    CatchCard, CircuitState, Coordinates, Country, Freshness, MatchType, Precision, PropertyReport,
    ReportQuery, Severity, UnavailableReason, Wgs84,
};
use undercroft_engine::{Engine, ReportContext};
use undercroft_sources::ea_environment::{
    ATTRIBUTION, EROSION_SCOPE, EaEnvironment, LANDFILL_ATTRIBUTION, LANDFILL_SCOPE,
    RESERVOIR_SCOPE,
};
use undercroft_upstream::{FixtureMode, UpstreamConfig, Url};
use wiremock::matchers::{method, path, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

const LANDFILL_PATH: &str = "/geoservices/datasets/7a955570-d465-11e4-a37c-f0def148f590/ogc/features/v1/collections/Historic_Landfill_Sites/items";
const WFS_PATH: &str = "/geoservices/datasets/d81646cf-37e5-4e71-bbcf-b7d5b9ca3a1c/wfs";
const WFS_DRY_PATH: &str = "/geoservices/datasets/c66ee97f-49d2-454e-9a19-d48a47bd22ad/wfs";
const EROSION_IDS: [&str; 4] = [
    "NCERM_SMP_2055_0CC",
    "NCERM_SMP_2105_0CC",
    "NCERM_NFI_2055_0CC",
    "NCERM_NFI_2105_0CC",
];

fn erosion_path(id: &str) -> String {
    format!(
        "/geoservices/datasets/9fede91f-5acd-4fd2-9bd8-98153fa3c2ff/ogc/features/v1/collections/{id}/items"
    )
}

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

/// Happisburgh's cliff top, which Norfolk's coast is eating: inside every
/// erosion zone.
const HAPPISBURGH: (f64, f64) = (1.538_45, 52.821_75);
/// A point under Audenshaw's reservoirs, inside twelve wet-day extents.
const AUDENSHAW: (f64, f64) = (-2.244_747, 53.473_135);
/// Worthing, a little north of the Hillbarn Recreation Ground, which the
/// historic landfill register lists (licence surrendered in 1993).
const WORTHING: (f64, f64) = (-0.378_9, 50.836_4);
/// Stow-on-the-Wold, on a hilltop, far from the coast.
const STOW: (f64, f64) = (-1.920_643, 51.803_274);

fn at(postcode: &str, point: (f64, f64)) -> ReportContext {
    ctx(postcode, point.0, point.1, Country::England)
}

/// An engine with just this source, answering from `fixtures/ea_environment/`
/// (or recording them with `UNDERCROFT_FIXTURES=record`).
fn replaying() -> Engine {
    let mut upstream = UpstreamConfig::from_env().unwrap();
    if upstream.fixtures == FixtureMode::Off {
        upstream.fixtures = FixtureMode::Replay;
    }
    engine(EaEnvironment::new(&upstream).unwrap())
}

fn against(server: &MockServer) -> Engine {
    let base = Url::parse(&server.uri()).unwrap();
    engine(EaEnvironment::with_base_url(&UpstreamConfig::default(), &base).unwrap())
}

fn engine(source: EaEnvironment) -> Engine {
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
async fn happisburgh_is_in_a_coastal_erosion_zone_by_2055() {
    let report = replaying().report(at("NR12 0RX", HAPPISBURGH)).await;

    let erosion = card(&report, "environment.coastal-erosion");
    assert_eq!(erosion.severity(), Severity::Red, "{erosion:#?}");
    assert_eq!(erosion.title(), "In a coastal erosion zone by 2055");
    let provenance = erosion.provenance().unwrap();
    assert_eq!(provenance.match_type, MatchType::ContainedInPolygon);
    assert_eq!(provenance.freshness, Freshness::Live);
    let zones = erosion.details().unwrap()["zones"].as_array().unwrap();
    assert_eq!(zones.len(), 4, "{zones:#?}");
    assert_eq!(zones[0]["frontage"], "Kelling Hard to Lowestoft");
    assert!(erosion.caveats().contains(&EROSION_SCOPE.to_owned()));
    assert!(report.attributions.iter().any(|a| a.text == ATTRIBUTION));
    assert!(
        report
            .attributions
            .iter()
            .any(|a| a.text == LANDFILL_ATTRIBUTION)
    );
}

#[tokio::test]
async fn audenshaw_is_in_twelve_reservoir_flood_extents() {
    let report = replaying().report(at("M34 5HX", AUDENSHAW)).await;

    let reservoirs = card(&report, "environment.reservoir-flood");
    assert_eq!(reservoirs.severity(), Severity::Amber, "{reservoirs:#?}");
    assert_eq!(reservoirs.details().unwrap()["count"], 12);
    let named = reservoirs.details().unwrap()["reservoirs"]
        .as_array()
        .unwrap();
    assert!(named.iter().any(|r| r["name"] == "Audenshaw No.1"));
    // The dry-day extents were read too; here they sit inside the wet-day set.
    assert!(
        named
            .iter()
            .any(|r| r["extents"].as_array().is_some_and(|e| e.len() == 2))
    );
    assert_eq!(
        reservoirs.provenance().unwrap().match_type,
        MatchType::ContainedInPolygon
    );
}

#[tokio::test]
async fn worthing_is_near_a_historic_landfill_site() {
    let report = replaying().report(at("BN13 1AA", WORTHING)).await;

    let landfill = card(&report, "environment.landfill");
    assert_eq!(landfill.severity(), Severity::Amber, "{landfill:#?}");
    let provenance = landfill.provenance().unwrap();
    assert_eq!(provenance.match_type, MatchType::ProximityMetres);
    assert!((1.0..250.0).contains(&provenance.distance_metres.unwrap()));
    let site = &landfill.details().unwrap()["sites"][0];
    assert_eq!(site["name"], "Hillbarn Recreation Ground");
    assert_eq!(site["reference"], "EAHLD19920");
    // No licence holder or operator, which the licence calls personal data.
    assert!(site.get("lic_hold").is_none() && site.get("operator").is_none());
    assert!(landfill.caveats().contains(&LANDFILL_SCOPE.to_owned()));
}

#[tokio::test]
async fn stow_on_the_wold_is_clear_for_all_three_with_their_scopes() {
    let report = replaying().report(at("GL54 4AB", STOW)).await;

    assert_eq!(
        ids(&report),
        [
            "environment.coastal-erosion",
            "environment.landfill",
            "environment.reservoir-flood"
        ]
    );
    for card in &report.cards {
        assert_eq!(card.severity(), Severity::Clear, "{card:#?}");
    }
    assert!(
        card(&report, "environment.landfill")
            .caveats()
            .contains(&LANDFILL_SCOPE.to_owned())
    );
    assert!(
        card(&report, "environment.reservoir-flood")
            .caveats()
            .contains(&RESERVOIR_SCOPE.to_owned())
    );
}

// --- mocks -------------------------------------------------------------------

fn geojson(body: &Value) -> ResponseTemplate {
    ResponseTemplate::new(200)
        .insert_header("content-type", "application/geo+json")
        .insert_header(
            "content-crs",
            "<http://www.opengis.net/def/crs/OGC/1.3/CRS84>",
        )
        .set_body_json(body)
}

/// A square of side `2 * half` degrees centred `north` degrees north of
/// `point`.
fn square(point: (f64, f64), north: f64, half: f64) -> Value {
    let (x, y) = (point.0, point.1 + north);
    json!({"type": "Polygon", "coordinates": [[
        [x - half, y - half], [x + half, y - half], [x + half, y + half],
        [x - half, y + half], [x - half, y - half]
    ]]})
}

#[allow(clippy::needless_pass_by_value)]
fn feature(id: &str, geometry: Value, properties: &Value) -> Value {
    json!({"type": "Feature", "id": id, "geometry": geometry, "properties": properties})
}

fn collection(features: &[Value]) -> Value {
    json!({
        "type": "FeatureCollection",
        "numberMatched": features.len(),
        "numberReturned": features.len(),
        "features": features,
    })
}

fn wfs(names: &[&str]) -> ResponseTemplate {
    let features: Vec<Value> = names
        .iter()
        .map(|name| json!({"type": "Feature", "geometry": null, "properties": {"reservoir": name}}))
        .collect();
    ResponseTemplate::new(200)
        .insert_header("content-type", "application/json;charset=UTF-8")
        .set_body_json(json!({
            "type": "FeatureCollection", "features": features,
            "numberMatched": names.len(), "numberReturned": names.len(), "crs": null
        }))
}

/// Answers the dry-day reservoir extents with `answer`.
async fn serve_dry(server: &MockServer, answer: ResponseTemplate) {
    Mock::given(method("GET"))
        .and(path(WFS_DRY_PATH))
        .respond_with(answer)
        .mount(server)
        .await;
}

async fn serve_empty(server: &MockServer) {
    let empty = collection(&[]);
    Mock::given(method("GET"))
        .and(path(LANDFILL_PATH))
        .respond_with(geojson(&empty))
        .mount(server)
        .await;
    for id in EROSION_IDS {
        Mock::given(method("GET"))
            .and(path(erosion_path(id)))
            .respond_with(geojson(&empty))
            .mount(server)
            .await;
    }
    Mock::given(method("GET"))
        .and(path(WFS_PATH))
        .respond_with(wfs(&[]))
        .mount(server)
        .await;
    serve_dry(server, wfs(&[])).await;
}

fn landfill_site(id: &str, north: f64, half: f64) -> Value {
    feature(
        id,
        square(STOW, north, half),
        &json!({"hld_ref": id, "site_name": id, "household": "Yes"}),
    )
}

// --- landfill ----------------------------------------------------------------

#[tokio::test]
async fn landfill_within_250_m_is_amber_and_beyond_is_dropped() {
    let server = MockServer::start().await;
    serve_empty_except_landfill(&server).await;
    // Edges about 167 m and 389 m away. The mock ignores the query box, as
    // the real upstream's envelope match would let the far one through.
    Mock::given(method("GET"))
        .and(path(LANDFILL_PATH))
        .respond_with(geojson(&collection(&[
            landfill_site("EAHLD-NEAR", 0.002, 0.0005),
            landfill_site("EAHLD-FAR", 0.004, 0.0005),
        ])))
        .mount(&server)
        .await;

    let report = against(&server).report(at("GL54 4AB", STOW)).await;

    let landfill = card(&report, "environment.landfill");
    assert_eq!(landfill.severity(), Severity::Amber, "{landfill:#?}");
    let provenance = landfill.provenance().unwrap();
    assert_eq!(provenance.match_type, MatchType::ProximityMetres);
    let metres = provenance.distance_metres.unwrap();
    assert!((150.0..190.0).contains(&metres), "{metres}");
    assert_eq!(landfill.details().unwrap()["count"], 1);
    assert_eq!(
        landfill.details().unwrap()["sites"][0]["name"],
        "EAHLD-NEAR"
    );
}

async fn serve_empty_except_landfill(server: &MockServer) {
    let empty = collection(&[]);
    for id in EROSION_IDS {
        Mock::given(method("GET"))
            .and(path(erosion_path(id)))
            .respond_with(geojson(&empty))
            .mount(server)
            .await;
    }
    Mock::given(method("GET"))
        .and(path(WFS_PATH))
        .respond_with(wfs(&[]))
        .mount(server)
        .await;
    serve_dry(server, wfs(&[])).await;
}

#[tokio::test]
async fn the_landfill_query_is_a_250_m_box_in_crs84() {
    let server = MockServer::start().await;
    serve_empty(&server).await;

    against(&server).report(at("GL54 4AB", STOW)).await;

    let requests = server.received_requests().await.unwrap();
    let landfill = requests
        .iter()
        .find(|r| r.url.path() == LANDFILL_PATH)
        .expect("landfill was asked");
    let query: std::collections::HashMap<_, _> = landfill.url.query_pairs().collect();
    let bbox: Vec<f64> = query["bbox"]
        .split(',')
        .map(|v| v.parse().unwrap())
        .collect();
    // Longitude first, about 250 m (0.00225°) either side of latitude.
    assert!(bbox[0] < STOW.0 && bbox[2] > STOW.0, "{bbox:?}");
    assert!(bbox[1] < STOW.1 && bbox[3] > STOW.1, "{bbox:?}");
    assert!((bbox[3] - bbox[1] - 0.0045).abs() < 0.0002, "{bbox:?}");
    assert_eq!(query["crs"], "http://www.opengis.net/def/crs/OGC/1.3/CRS84");
    assert_eq!(
        query["bbox-crs"],
        "http://www.opengis.net/def/crs/OGC/1.3/CRS84"
    );
}

#[tokio::test]
async fn a_nearer_site_on_page_two_is_not_missed() {
    let server = MockServer::start().await;
    serve_empty_except_landfill(&server).await;
    // Page one holds only a far site and promises more: the answer must wait
    // for page two, where the site the property is standing on is.
    Mock::given(method("GET"))
        .and(path(LANDFILL_PATH))
        .and(query_param("startIndex", "0"))
        .respond_with(geojson(&json!({
            "type": "FeatureCollection", "numberMatched": 2,
            "features": [landfill_site("EAHLD-FAR", 0.002, 0.0005)]
        })))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path(LANDFILL_PATH))
        .and(query_param("startIndex", "1"))
        .respond_with(geojson(&json!({
            "type": "FeatureCollection", "numberMatched": 2,
            "features": [landfill_site("EAHLD-HERE", 0.0, 0.001)]
        })))
        .expect(1)
        .mount(&server)
        .await;

    let report = against(&server).report(at("GL54 4AB", STOW)).await;

    let landfill = card(&report, "environment.landfill");
    assert_eq!(landfill.title(), "On a historic landfill site");
    assert_eq!(landfill.details().unwrap()["count"], 2);
}

/// A page of exactly 25 landfill sites (the page size), all far away.
fn full_page_of_far_sites() -> Value {
    let sites: Vec<Value> = (0..25)
        .map(|i| landfill_site(&format!("EAHLD-FAR{i}"), 0.002, 0.0005))
        .collect();
    json!({"type": "FeatureCollection", "features": sites})
}

#[tokio::test]
async fn a_full_page_with_no_count_or_next_link_is_followed_by_another() {
    let server = MockServer::start().await;
    serve_empty_except_landfill(&server).await;
    // The site the property is standing on is on the second page.
    Mock::given(method("GET"))
        .and(path(LANDFILL_PATH))
        .and(query_param("startIndex", "0"))
        .respond_with(geojson(&full_page_of_far_sites()))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path(LANDFILL_PATH))
        .and(query_param("startIndex", "25"))
        .respond_with(geojson(&json!({
            "type": "FeatureCollection",
            "features": [landfill_site("EAHLD-HERE", 0.0, 0.001)]
        })))
        .expect(1)
        .mount(&server)
        .await;

    let report = against(&server).report(at("GL54 4AB", STOW)).await;

    let landfill = card(&report, "environment.landfill");
    assert_eq!(landfill.title(), "On a historic landfill site");
}

#[tokio::test]
async fn a_full_page_that_never_ends_and_has_no_count_is_an_upstream_error() {
    let server = MockServer::start().await;
    serve_empty_except_landfill(&server).await;
    Mock::given(method("GET"))
        .and(path(LANDFILL_PATH))
        .respond_with(geojson(&full_page_of_far_sites()))
        .mount(&server)
        .await;

    let report = against(&server).report(at("GL54 4AB", STOW)).await;

    assert_eq!(
        card(&report, "environment.landfill").unavailable_reason(),
        Some(UnavailableReason::UpstreamError)
    );
}

#[tokio::test]
async fn a_truncated_landfill_read_is_unavailable_never_clear() {
    let server = MockServer::start().await;
    serve_empty_except_landfill(&server).await;
    // Says three, sends one, then runs dry.
    Mock::given(method("GET"))
        .and(path(LANDFILL_PATH))
        .and(query_param("startIndex", "0"))
        .respond_with(geojson(&json!({
            "type": "FeatureCollection", "numberMatched": 3,
            "features": [landfill_site("EAHLD-FAR", 0.004, 0.0005)]
        })))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path(LANDFILL_PATH))
        .and(query_param("startIndex", "1"))
        .respond_with(geojson(
            &json!({"type": "FeatureCollection", "numberMatched": 3, "features": []}),
        ))
        .mount(&server)
        .await;

    let report = against(&server).report(at("GL54 4AB", STOW)).await;

    let landfill = card(&report, "environment.landfill");
    assert_eq!(
        landfill.unavailable_reason(),
        Some(UnavailableReason::UpstreamError),
        "{landfill:#?}"
    );
    // The other datasets still answered.
    assert_eq!(
        card(&report, "environment.reservoir-flood").severity(),
        Severity::Clear
    );
}

#[tokio::test]
async fn too_many_landfill_pages_is_an_upstream_error() {
    let server = MockServer::start().await;
    serve_empty_except_landfill(&server).await;
    for page in 0..4u32 {
        let features: Vec<Value> = (0..25)
            .map(|i| landfill_site(&format!("s{}", page * 25 + i), 0.004, 0.0005))
            .collect();
        Mock::given(method("GET"))
            .and(path(LANDFILL_PATH))
            .and(query_param("startIndex", (page * 25).to_string()))
            .respond_with(geojson(&json!({
                "type": "FeatureCollection", "numberMatched": 1000, "features": features
            })))
            .expect(1)
            .mount(&server)
            .await;
    }

    let report = against(&server).report(at("GL54 4AB", STOW)).await;

    assert_eq!(
        card(&report, "environment.landfill").unavailable_reason(),
        Some(UnavailableReason::UpstreamError)
    );
}

#[tokio::test]
async fn a_server_that_ignores_start_index_is_an_upstream_error() {
    let server = MockServer::start().await;
    serve_empty_except_landfill(&server).await;
    let first = json!({
        "type": "FeatureCollection", "numberMatched": 3,
        "features": [landfill_site("a", 0.004, 0.0005), landfill_site("b", 0.004, 0.0005)]
    });
    Mock::given(method("GET"))
        .and(path(LANDFILL_PATH))
        .respond_with(geojson(&first))
        .mount(&server)
        .await;

    let report = against(&server).report(at("GL54 4AB", STOW)).await;

    assert_eq!(
        card(&report, "environment.landfill").unavailable_reason(),
        Some(UnavailableReason::UpstreamError)
    );
}

#[tokio::test]
async fn a_latitude_first_landfill_response_is_an_upstream_error_not_a_clear() {
    let server = MockServer::start().await;
    serve_empty_except_landfill(&server).await;
    // The polygon around the point, but with latitude first.
    let swapped = json!({"type": "Polygon", "coordinates": [[
        [STOW.1 - 0.001, STOW.0 - 0.001], [STOW.1 - 0.001, STOW.0 + 0.001],
        [STOW.1 + 0.001, STOW.0 + 0.001], [STOW.1 + 0.001, STOW.0 - 0.001],
        [STOW.1 - 0.001, STOW.0 - 0.001]
    ]]});
    Mock::given(method("GET"))
        .and(path(LANDFILL_PATH))
        .respond_with(geojson(&collection(&[feature("x", swapped, &json!({}))])))
        .mount(&server)
        .await;

    let report = against(&server).report(at("GL54 4AB", STOW)).await;

    assert_eq!(
        card(&report, "environment.landfill").unavailable_reason(),
        Some(UnavailableReason::UpstreamError)
    );
}

#[tokio::test]
async fn a_response_in_another_crs_is_an_upstream_error() {
    let server = MockServer::start().await;
    serve_empty_except_landfill(&server).await;
    Mock::given(method("GET"))
        .and(path(LANDFILL_PATH))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-type", "application/geo+json")
                .insert_header(
                    "content-crs",
                    "<http://www.opengis.net/def/crs/EPSG/0/27700>",
                )
                .set_body_json(collection(&[])),
        )
        .mount(&server)
        .await;

    let report = against(&server).report(at("GL54 4AB", STOW)).await;

    assert_eq!(
        card(&report, "environment.landfill").unavailable_reason(),
        Some(UnavailableReason::UpstreamError)
    );
}

#[tokio::test]
async fn a_feature_without_geometry_is_an_upstream_error() {
    let server = MockServer::start().await;
    serve_empty_except_landfill(&server).await;
    Mock::given(method("GET"))
        .and(path(LANDFILL_PATH))
        .respond_with(geojson(&collection(&[json!({
            "type": "Feature", "id": "x", "geometry": null, "properties": {}
        })])))
        .mount(&server)
        .await;

    let report = against(&server).report(at("GL54 4AB", STOW)).await;

    assert_eq!(
        card(&report, "environment.landfill").unavailable_reason(),
        Some(UnavailableReason::UpstreamError)
    );
}

// --- reservoirs --------------------------------------------------------------

#[tokio::test]
async fn the_reservoir_query_sends_longitude_then_latitude_without_geometry() {
    let server = MockServer::start().await;
    serve_empty(&server).await;

    against(&server).report(at("GL54 4AB", STOW)).await;

    let requests = server.received_requests().await.unwrap();
    let asked = requests
        .iter()
        .find(|r| r.url.path() == WFS_PATH)
        .expect("reservoirs were asked");
    let query: std::collections::HashMap<_, _> = asked.url.query_pairs().collect();
    assert_eq!(
        query["cql_filter"],
        "INTERSECTS(shape,SRID=4326;POINT(-1.920643 51.803274))"
    );
    assert_eq!(query["typeNames"], "Reservoir_Flood_Extents_Wet_Day");
    assert_eq!(query["outputFormat"], "application/json");
    // Without `propertyName` the answer carries 100 MB of polygons, and the
    // undertaker (who can be an individual) is never asked for.
    assert!(query["propertyName"].split(',').all(|p| p != "shape"));
    assert!(query["propertyName"].split(',').all(|p| p != "undertaker"));

    // The dry-day extents are read too, for the same point.
    let dry = requests
        .iter()
        .find(|r| r.url.path() == WFS_DRY_PATH)
        .expect("dry-day reservoirs were asked");
    let dry: std::collections::HashMap<_, _> = dry.url.query_pairs().collect();
    assert_eq!(dry["typeNames"], "Reservoir_Flood_Extents_Dry_Day");
    assert_eq!(dry["cql_filter"], query["cql_filter"]);
}

#[tokio::test]
async fn a_reservoir_extent_is_amber() {
    let server = MockServer::start().await;
    serve_empty_except_reservoirs(&server).await;
    Mock::given(method("GET"))
        .and(path(WFS_PATH))
        .respond_with(wfs(&["Wayoh", "Entwistle"]))
        .mount(&server)
        .await;

    let report = against(&server).report(at("GL54 4AB", STOW)).await;

    let reservoirs = card(&report, "environment.reservoir-flood");
    assert_eq!(reservoirs.severity(), Severity::Amber);
    assert_eq!(reservoirs.details().unwrap()["count"], 2);
    assert!(reservoirs.summary().contains("Entwistle or Wayoh"));
}

#[tokio::test]
async fn a_dry_day_only_extent_is_amber_not_clear() {
    let server = MockServer::start().await;
    serve_dry(&server, wfs(&["Wayoh"])).await;
    serve_empty_except_reservoirs(&server).await;
    Mock::given(method("GET"))
        .and(path(WFS_PATH))
        .respond_with(wfs(&[]))
        .mount(&server)
        .await;

    let report = against(&server).report(at("GL54 4AB", STOW)).await;

    let reservoirs = card(&report, "environment.reservoir-flood");
    assert_eq!(reservoirs.severity(), Severity::Amber, "{reservoirs:#?}");
    assert_eq!(
        reservoirs.details().unwrap()["reservoirs"][0]["extents"],
        json!(["dry day"])
    );
}

#[tokio::test]
async fn the_two_extents_are_unioned_by_reservoir_name() {
    let server = MockServer::start().await;
    serve_dry(&server, wfs(&["Wayoh", "Entwistle"])).await;
    serve_empty_except_reservoirs(&server).await;
    Mock::given(method("GET"))
        .and(path(WFS_PATH))
        .respond_with(wfs(&["Wayoh"]))
        .mount(&server)
        .await;

    let report = against(&server).report(at("GL54 4AB", STOW)).await;

    let reservoirs = card(&report, "environment.reservoir-flood");
    assert_eq!(reservoirs.details().unwrap()["count"], 2);
}

#[tokio::test]
async fn a_failed_wet_day_read_with_an_empty_dry_day_is_unavailable() {
    let server = MockServer::start().await;
    serve_empty_except_reservoirs(&server).await;
    Mock::given(method("GET"))
        .and(path(WFS_PATH))
        .respond_with(ResponseTemplate::new(500))
        .mount(&server)
        .await;

    let report = against(&server).report(at("GL54 4AB", STOW)).await;

    assert_eq!(
        card(&report, "environment.reservoir-flood").unavailable_reason(),
        Some(UnavailableReason::UpstreamError)
    );
}

#[tokio::test]
async fn a_failed_dry_day_read_with_an_empty_wet_day_is_unavailable() {
    let server = MockServer::start().await;
    serve_dry(&server, ResponseTemplate::new(500)).await;
    serve_empty_except_reservoirs(&server).await;
    Mock::given(method("GET"))
        .and(path(WFS_PATH))
        .respond_with(wfs(&[]))
        .mount(&server)
        .await;

    let report = against(&server).report(at("GL54 4AB", STOW)).await;

    assert_eq!(
        card(&report, "environment.reservoir-flood").unavailable_reason(),
        Some(UnavailableReason::UpstreamError)
    );
}

#[tokio::test]
async fn a_hit_stands_as_amber_when_the_other_extent_fails() {
    let server = MockServer::start().await;
    serve_dry(&server, ResponseTemplate::new(500)).await;
    serve_empty_except_reservoirs(&server).await;
    Mock::given(method("GET"))
        .and(path(WFS_PATH))
        .respond_with(wfs(&["Wayoh"]))
        .mount(&server)
        .await;

    let report = against(&server).report(at("GL54 4AB", STOW)).await;

    let reservoirs = card(&report, "environment.reservoir-flood");
    assert_eq!(reservoirs.severity(), Severity::Amber, "{reservoirs:#?}");
    assert!(
        reservoirs
            .caveats()
            .iter()
            .any(|c| c.contains("dry day flood extent could not be checked")),
        "{:?}",
        reservoirs.caveats()
    );
}

/// Everything but the wet-day reservoir extents answers empty. The dry-day
/// extents answer empty too, unless a test mounted its own answer first
/// (the first matching mock wins).
async fn serve_empty_except_reservoirs(server: &MockServer) {
    serve_dry(server, wfs(&[])).await;
    let empty = collection(&[]);
    Mock::given(method("GET"))
        .and(path(LANDFILL_PATH))
        .respond_with(geojson(&empty))
        .mount(server)
        .await;
    for id in EROSION_IDS {
        Mock::given(method("GET"))
            .and(path(erosion_path(id)))
            .respond_with(geojson(&empty))
            .mount(server)
            .await;
    }
}

#[tokio::test]
async fn a_cut_off_reservoir_answer_is_an_upstream_error_not_a_clear() {
    let server = MockServer::start().await;
    serve_empty_except_reservoirs(&server).await;
    // Says four matched, sends one.
    Mock::given(method("GET"))
        .and(path(WFS_PATH))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "type": "FeatureCollection", "numberMatched": 4, "numberReturned": 1,
            "features": [{"type": "Feature", "geometry": null, "properties": {"reservoir": "Wayoh"}}]
        })))
        .mount(&server)
        .await;

    let report = against(&server).report(at("GL54 4AB", STOW)).await;

    assert_eq!(
        card(&report, "environment.reservoir-flood").unavailable_reason(),
        Some(UnavailableReason::UpstreamError)
    );
}

#[tokio::test]
async fn a_wfs_exception_report_is_an_upstream_error_not_a_clear() {
    let server = MockServer::start().await;
    serve_empty_except_reservoirs(&server).await;
    // GeoServer can answer a bad filter with an XML report and a 200.
    Mock::given(method("GET"))
        .and(path(WFS_PATH))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-type", "application/xml")
                .set_body_string(
                    "<?xml version=\"1.0\"?><ows:ExceptionReport><ows:Exception/></ows:ExceptionReport>",
                ),
        )
        .mount(&server)
        .await;

    let report = against(&server).report(at("GL54 4AB", STOW)).await;

    assert_eq!(
        card(&report, "environment.reservoir-flood").unavailable_reason(),
        Some(UnavailableReason::UpstreamError)
    );
}

#[tokio::test]
async fn an_ignored_filter_is_an_upstream_error() {
    let server = MockServer::start().await;
    serve_empty_except_reservoirs(&server).await;
    // Every reservoir in the country: the filter was not applied.
    let names: Vec<String> = (0..101).map(|i| format!("Reservoir {i}")).collect();
    let names: Vec<&str> = names.iter().map(String::as_str).collect();
    Mock::given(method("GET"))
        .and(path(WFS_PATH))
        .respond_with(wfs(&names))
        .mount(&server)
        .await;

    let report = against(&server).report(at("GL54 4AB", STOW)).await;

    assert_eq!(
        card(&report, "environment.reservoir-flood").unavailable_reason(),
        Some(UnavailableReason::UpstreamError)
    );
}

// --- erosion -----------------------------------------------------------------

/// A zone around `HAPPISBURGH` with the properties of the collection `id`.
fn erosion_zone(id: &str, properties: &Value) -> Value {
    feature(id, square(HAPPISBURGH, 0.0, 0.001), properties)
}

async fn serve_erosion(server: &MockServer, id: &str, features: &[Value]) {
    Mock::given(method("GET"))
        .and(path(erosion_path(id)))
        .respond_with(geojson(&collection(features)))
        .mount(server)
        .await;
}

async fn serve_all_but_erosion(server: &MockServer) {
    let empty = collection(&[]);
    Mock::given(method("GET"))
        .and(path(LANDFILL_PATH))
        .respond_with(geojson(&empty))
        .mount(server)
        .await;
    Mock::given(method("GET"))
        .and(path(WFS_PATH))
        .respond_with(wfs(&[]))
        .mount(server)
        .await;
    serve_dry(server, wfs(&[])).await;
}

#[tokio::test]
async fn a_2105_only_zone_is_amber() {
    let server = MockServer::start().await;
    serve_all_but_erosion(&server).await;
    serve_erosion(&server, "NCERM_SMP_2055_0CC", &[]).await;
    serve_erosion(&server, "NCERM_NFI_2055_0CC", &[]).await;
    let props = json!({"smp_name": "Kelling Hard to Lowestoft", "smp2105_0": 160, "lt_smp": "No Active Intervention"});
    serve_erosion(
        &server,
        "NCERM_SMP_2105_0CC",
        &[erosion_zone("NCERM_SMP_2105_0CC.1", &props)],
    )
    .await;
    serve_erosion(&server, "NCERM_NFI_2105_0CC", &[]).await;

    let report = against(&server).report(at("NR12 0RX", HAPPISBURGH)).await;

    let erosion = card(&report, "environment.coastal-erosion");
    assert_eq!(erosion.severity(), Severity::Amber, "{erosion:#?}");
    assert_eq!(erosion.title(), "In a coastal erosion zone by 2105");
    let zone = &erosion.details().unwrap()["zones"][0];
    assert_eq!(zone["erosion_metres"], 160.0);
    assert_eq!(zone["policy"], "No Active Intervention");
}

#[tokio::test]
async fn an_erosion_envelope_that_does_not_hold_the_point_is_clear() {
    let server = MockServer::start().await;
    serve_all_but_erosion(&server).await;
    // The upstream matches envelopes: this square is near but not on it.
    let near = feature(
        "x",
        square(HAPPISBURGH, 0.01, 0.001),
        &json!({"smp_name": "elsewhere"}),
    );
    for id in EROSION_IDS {
        serve_erosion(&server, id, std::slice::from_ref(&near)).await;
    }

    let report = against(&server).report(at("NR12 0RX", HAPPISBURGH)).await;

    assert_eq!(
        card(&report, "environment.coastal-erosion").severity(),
        Severity::Clear
    );
}

#[tokio::test]
async fn a_failed_2055_collection_does_not_let_an_amber_stand_alone() {
    let server = MockServer::start().await;
    serve_all_but_erosion(&server).await;
    Mock::given(method("GET"))
        .and(path(erosion_path("NCERM_SMP_2055_0CC")))
        .respond_with(ResponseTemplate::new(500))
        .mount(&server)
        .await;
    serve_erosion(&server, "NCERM_NFI_2055_0CC", &[]).await;
    let props = json!({"smp_name": "Kelling Hard to Lowestoft"});
    serve_erosion(
        &server,
        "NCERM_SMP_2105_0CC",
        &[erosion_zone("NCERM_SMP_2105_0CC.1", &props)],
    )
    .await;
    serve_erosion(&server, "NCERM_NFI_2105_0CC", &[]).await;

    let report = against(&server).report(at("NR12 0RX", HAPPISBURGH)).await;

    let erosion = card(&report, "environment.coastal-erosion");
    assert_eq!(erosion.severity(), Severity::Unavailable, "{erosion:#?}");
    assert!(erosion.caveats().iter().any(|c| c.contains("by 2105")));
    // The other two datasets are unaffected.
    assert_eq!(
        card(&report, "environment.landfill").severity(),
        Severity::Clear
    );
}

#[tokio::test]
async fn a_failed_collection_does_not_let_a_clear_stand() {
    let server = MockServer::start().await;
    serve_all_but_erosion(&server).await;
    serve_erosion(&server, "NCERM_SMP_2055_0CC", &[]).await;
    serve_erosion(&server, "NCERM_SMP_2105_0CC", &[]).await;
    serve_erosion(&server, "NCERM_NFI_2055_0CC", &[]).await;
    Mock::given(method("GET"))
        .and(path(erosion_path("NCERM_NFI_2105_0CC")))
        .respond_with(ResponseTemplate::new(500))
        .mount(&server)
        .await;

    let report = against(&server).report(at("NR12 0RX", HAPPISBURGH)).await;

    assert_eq!(
        card(&report, "environment.coastal-erosion").severity(),
        Severity::Unavailable
    );
}

// --- failure, caching, jurisdiction -------------------------------------------

#[tokio::test]
async fn when_nothing_answers_the_stand_in_says_why() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(503))
        .mount(&server)
        .await;

    let report = against(&server).report(at("GL54 4AB", STOW)).await;

    assert_eq!(ids(&report), ["environment.landfill"]);
    let stand_in = card(&report, "environment.landfill");
    assert_eq!(stand_in.severity(), Severity::Unavailable);
    assert_eq!(stand_in.title(), "Historic landfill");
    assert_eq!(
        stand_in.unavailable_reason(),
        Some(UnavailableReason::UpstreamError)
    );
}

#[tokio::test]
async fn a_failing_dataset_does_not_trip_the_others_breakers() {
    let server = MockServer::start().await;
    serve_empty_except_reservoirs(&server).await;
    Mock::given(method("GET"))
        .and(path(WFS_PATH))
        .respond_with(ResponseTemplate::new(503))
        .mount(&server)
        .await;
    let engine = against(&server);
    assert_eq!(engine.sources()[0].circuit, Some(CircuitState::Closed));

    // Two reports for one point: landfill and erosion are cached after the
    // first, so the second makes only failing reservoir attempts. Six
    // failures in all open that dataset's breaker.
    for _ in 0..2 {
        let report = engine.report(at("GL54 4AB", STOW)).await;
        assert_eq!(
            card(&report, "environment.reservoir-flood").unavailable_reason(),
            Some(UnavailableReason::UpstreamError)
        );
        assert_eq!(
            card(&report, "environment.landfill").severity(),
            Severity::Clear
        );
    }
    // `GET /v1/sources` rolls the breakers up: one open shows.
    assert_eq!(engine.sources()[0].circuit, Some(CircuitState::Open));

    // A new point: landfill and erosion are still asked, not refused by a
    // breaker the reservoir failures opened.
    let elsewhere = ctx("GL54 1AA", STOW.0 + 0.01, STOW.1, Country::England);
    let report = engine.report(elsewhere).await;
    assert_eq!(
        card(&report, "environment.landfill").severity(),
        Severity::Clear
    );
    assert_eq!(
        card(&report, "environment.coastal-erosion").severity(),
        Severity::Clear
    );
}

#[tokio::test]
async fn answers_are_cached_per_dataset_and_point() {
    let server = MockServer::start().await;
    serve_empty(&server).await;
    let engine = against(&server);

    engine.report(at("GL54 4AB", STOW)).await;
    let again = engine.report(at("GL54 4AB", STOW)).await;

    for card in &again.cards {
        assert_eq!(
            card.provenance().unwrap().freshness,
            Freshness::Cached,
            "{}",
            card.id()
        );
    }
    // Landfill, wet and dry reservoirs and four erosion collections, once each.
    assert_eq!(server.received_requests().await.unwrap().len(), 7);
}

#[tokio::test]
async fn schema_drift_is_an_upstream_error_and_is_not_cached() {
    let server = MockServer::start().await;
    serve_empty_except_landfill(&server).await;
    Mock::given(method("GET"))
        .and(path(LANDFILL_PATH))
        .respond_with(geojson(&json!({"type": "FeatureCollection", "items": []})))
        .mount(&server)
        .await;
    let engine = against(&server);

    for _ in 0..2 {
        let report = engine.report(at("GL54 4AB", STOW)).await;
        assert_eq!(
            card(&report, "environment.landfill").unavailable_reason(),
            Some(UnavailableReason::UpstreamError)
        );
    }
    let asked = server
        .received_requests()
        .await
        .unwrap()
        .iter()
        .filter(|r| r.url.path() == LANDFILL_PATH)
        .count();
    assert!(asked >= 2, "a failed read was cached: {asked}");
}

#[tokio::test]
async fn outside_england_nothing_is_asked() {
    let server = MockServer::start().await;
    serve_empty(&server).await;

    let report = against(&server)
        .report(ctx("CF10 3RB", -3.17, 51.48, Country::Wales))
        .await;

    assert_eq!(
        card(&report, "environment.landfill").unavailable_reason(),
        Some(UnavailableReason::OutOfJurisdiction)
    );
    assert!(server.received_requests().await.unwrap().is_empty());
}

#[tokio::test]
async fn a_slow_dataset_times_out_alone() {
    let server = MockServer::start().await;
    serve_empty_except_reservoirs(&server).await;
    Mock::given(method("GET"))
        .and(path(WFS_PATH))
        .respond_with(wfs(&[]).set_delay(Duration::from_secs(30)))
        .mount(&server)
        .await;
    let engine = Engine::builder(Cache::builder().build())
        .deadline(Duration::from_secs(2))
        .source(
            EaEnvironment::with_base_url(
                &UpstreamConfig::default(),
                &Url::parse(&server.uri()).unwrap(),
            )
            .unwrap(),
        )
        .build()
        .unwrap();

    let report = engine.report(at("GL54 4AB", STOW)).await;

    assert_eq!(
        card(&report, "environment.landfill").severity(),
        Severity::Clear
    );
    assert_eq!(
        card(&report, "environment.reservoir-flood").unavailable_reason(),
        Some(UnavailableReason::Timeout)
    );
}
