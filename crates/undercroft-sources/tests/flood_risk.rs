//! The EA flood risk source, end to end through the engine and the upstream
//! client: replayed fixtures recorded from environment.data.gov.uk
//! (`fixtures/ea_flood_risk/`) for the shapes it really sends, and wiremock
//! for paging, failures, schema drift and caching.
//!
//! To re-record the fixtures, run these tests with `UNDERCROFT_FIXTURES=record`
//! (by hand, never in CI), then trim the files.

use std::time::Duration;

use serde_json::{Value, json};
use undercroft_cache::Cache;
use undercroft_core::{
    CatchCard, CircuitState, Coordinates, Country, Freshness, Precision, PropertyReport,
    ReportQuery, Severity, UnavailableReason, Wgs84,
};
use undercroft_engine::{Engine, ReportContext};
use undercroft_sources::flood_risk::{ATTRIBUTION, FloodRisk, INDIVIDUAL_PROPERTY_CAVEAT};
use undercroft_upstream::{FixtureMode, UpstreamConfig, Url};
use wiremock::matchers::{method, path, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

const ZONES_PATH: &str = "/geoservices/datasets/04532375-a198-476e-985e-0579a0a11b47/ogc/features/v1/collections/Flood_Zones_2_3_Rivers_and_Sea/items";
const ROFRS_PATH: &str = "/geoservices/datasets/96ab4342-82c1-4095-87f1-0082e8d84ef1/ogc/features/v1/collections/rofrs_4band/items";
const ROFSW_PATH: &str = "/geoservices/datasets/b5aaa28d-6eb9-460e-8d6f-43caa71fbe0e/ogc/features/v1/collections/rofsw/items";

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

/// Tewkesbury, by the Avon: Flood Zone 3, High from rivers and sea, Medium
/// from surface water (postcodes.io centroid, December 2026).
fn tewkesbury() -> ReportContext {
    ctx("GL20 5SL", -2.159_33, 51.992_084, Country::England)
}

/// Stow-on-the-Wold, on a hilltop: nothing contains the point, though the
/// surface water query returns three polygons whose envelopes cover it.
fn stow() -> ReportContext {
    ctx("GL54 4AB", -1.920_643, 51.803_274, Country::England)
}

/// Hull's old town: Flood Zone 3 from the sea (zones ignore defences), but
/// "Very low" from rivers and sea once the defences are counted.
fn hull() -> ReportContext {
    ctx("HU1 2AA", -0.333_086, 53.744_525, Country::England)
}

/// An engine with just the flood risk source, answering from
/// `fixtures/ea_flood_risk/` (or recording them with
/// `UNDERCROFT_FIXTURES=record`).
fn replaying() -> Engine {
    let mut upstream = UpstreamConfig::from_env().unwrap();
    if upstream.fixtures == FixtureMode::Off {
        upstream.fixtures = FixtureMode::Replay;
    }
    engine(FloodRisk::new(&upstream).unwrap())
}

fn against(server: &MockServer) -> Engine {
    let base = Url::parse(&server.uri()).unwrap();
    engine(FloodRisk::with_base_url(&UpstreamConfig::default(), &base).unwrap())
}

fn engine(source: FloodRisk) -> Engine {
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
async fn tewkesbury_is_flood_zone_3_and_high_risk() {
    let report = replaying().report(tewkesbury()).await;

    let zone = card(&report, "flood.zone");
    assert_eq!(zone.severity(), Severity::Red, "{zone:#?}");
    assert_eq!(zone.details().unwrap()["flood_zone"], "FZ3");

    let rivers = card(&report, "flood.rivers-sea");
    assert_eq!(rivers.severity(), Severity::Red, "{rivers:#?}");
    assert_eq!(rivers.details().unwrap()["risk_band"], "High");

    let surface = card(&report, "flood.surface-water");
    assert_eq!(surface.severity(), Severity::Amber, "{surface:#?}");
    assert_eq!(surface.details().unwrap()["risk_band"], "Medium");

    for card in &report.cards {
        assert!(
            card.caveats()
                .iter()
                .any(|c| c == INDIVIDUAL_PROPERTY_CAVEAT),
            "{}",
            card.id()
        );
        let provenance = card.provenance().unwrap();
        assert_eq!(provenance.freshness, Freshness::Live);
    }
    assert!(report.attributions.iter().any(|a| a.text == ATTRIBUTION));
}

#[tokio::test]
async fn stow_on_the_wold_is_clear_despite_envelope_matches() {
    let report = replaying().report(stow()).await;

    assert_eq!(
        ids(&report),
        ["flood.rivers-sea", "flood.surface-water", "flood.zone"]
    );
    for card in &report.cards {
        assert_eq!(card.severity(), Severity::Clear, "{card:#?}");
    }
    assert_eq!(
        card(&report, "flood.zone").details().unwrap()["flood_zone"],
        "FZ1"
    );
    assert_eq!(
        card(&report, "flood.surface-water").details().unwrap()["risk_band"],
        Value::Null
    );
}

#[tokio::test]
async fn hull_shows_why_zones_and_bands_are_separate_cards() {
    let report = replaying().report(hull()).await;

    let zone = card(&report, "flood.zone");
    assert_eq!(zone.severity(), Severity::Red);
    assert_eq!(zone.details().unwrap()["flood_sources"], json!(["sea"]));

    let rivers = card(&report, "flood.rivers-sea");
    assert_eq!(rivers.severity(), Severity::Clear);
    assert_eq!(rivers.details().unwrap()["risk_band"], "Very low");
}

// --- wiremock ----------------------------------------------------------------

fn geojson(body: &Value) -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_raw(body.to_string(), "application/geo+json")
}

/// A square of side 0.002° around `(x, y)`.
fn square(x: f64, y: f64) -> Value {
    let h = 0.001;
    json!({"type": "Polygon", "coordinates": [[
        [x - h, y - h], [x + h, y - h], [x + h, y + h], [x - h, y + h], [x - h, y - h]
    ]]})
}

const STOW: (f64, f64) = (-1.920_643, 51.803_274);

/// About 700 m east of Stow: a feature there does not contain the point,
/// but is close enough to be a plausible envelope match.
const NEARBY: (f64, f64) = (-1.910_643, 51.803_274);

fn feature(id: &str, at: (f64, f64), properties: &Value) -> Value {
    json!({"type": "Feature", "id": id, "geometry": square(at.0, at.1), "properties": properties})
}

fn collection(features: &[Value]) -> Value {
    json!({"type": "FeatureCollection", "features": features,
           "numberMatched": features.len(), "numberReturned": features.len()})
}

/// Mounts an empty answer for each of `paths`.
async fn empty(server: &MockServer, paths: &[&str]) {
    for p in paths {
        Mock::given(method("GET"))
            .and(path(*p))
            .respond_with(geojson(&collection(&[])))
            .mount(server)
            .await;
    }
}

#[tokio::test]
async fn pages_are_followed_from_the_features_actually_sent() {
    let server = MockServer::start().await;
    // The server caps pages at 2 features, below the 25 asked for, so the
    // second page must start at 2, not 25.
    let far = NEARBY;
    Mock::given(method("GET"))
        .and(path(ZONES_PATH))
        .and(query_param("startIndex", "0"))
        .and(query_param("limit", "25"))
        .respond_with(geojson(&json!({
            "type": "FeatureCollection",
            "numberMatched": 3, "numberReturned": 2,
            "features": [
                feature("a", far, &json!({"flood_zone": "FZ2"})),
                feature("b", far, &json!({"flood_zone": "FZ2"})),
            ],
            "links": [{"rel": "next", "href": "https://elsewhere.example/ignored"}]
        })))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path(ZONES_PATH))
        .and(query_param("startIndex", "2"))
        .respond_with(geojson(&json!({
            "type": "FeatureCollection",
            "numberMatched": 3, "numberReturned": 1,
            "features": [feature("c", STOW, &json!({"flood_zone": "FZ3", "flood_source": "river"}))]
        })))
        .expect(1)
        .mount(&server)
        .await;
    empty(&server, &[ROFRS_PATH, ROFSW_PATH]).await;

    let report = against(&server).report(stow()).await;

    assert_eq!(card(&report, "flood.zone").severity(), Severity::Red);
}

#[tokio::test]
async fn too_many_pages_is_an_upstream_error() {
    let server = MockServer::start().await;
    let far = NEARBY;
    // Four full pages of new features, and the server says there are more.
    for page in 0..4 {
        let features: Vec<Value> = (0..25)
            .map(|i| {
                let id = format!("f{}", page * 25 + i);
                feature(&id, far, &json!({"risk_band": "Low"}))
            })
            .collect();
        Mock::given(method("GET"))
            .and(path(ROFSW_PATH))
            .and(query_param("startIndex", (page * 25).to_string()))
            .respond_with(geojson(&json!({
                "type": "FeatureCollection", "numberMatched": 1000, "features": features
            })))
            .expect(1)
            .mount(&server)
            .await;
    }
    empty(&server, &[ZONES_PATH, ROFRS_PATH]).await;

    let report = against(&server).report(stow()).await;

    let surface = card(&report, "flood.surface-water");
    assert_eq!(
        surface.unavailable_reason(),
        Some(UnavailableReason::UpstreamError)
    );
    assert_eq!(card(&report, "flood.zone").severity(), Severity::Clear);
}

/// Serves `pages` of the rivers and sea collection, in order of
/// `startIndex`, and empty answers for the other two.
async fn rofrs_pages(server: &MockServer, pages: &[(u64, Value)]) {
    for (start, body) in pages {
        Mock::given(method("GET"))
            .and(path(ROFRS_PATH))
            .and(query_param("startIndex", start.to_string()))
            .respond_with(geojson(body))
            .mount(server)
            .await;
    }
    empty(server, &[ZONES_PATH, ROFSW_PATH]).await;
}

#[tokio::test]
async fn a_server_that_ignores_start_index_is_an_upstream_error() {
    let server = MockServer::start().await;
    // Every page is the first page: two of three features, over and over.
    let first = json!({
        "type": "FeatureCollection", "numberMatched": 3,
        "features": [
            feature("a", NEARBY, &json!({"risk_band": "Low"})),
            feature("b", NEARBY, &json!({"risk_band": "Low"})),
        ]
    });
    Mock::given(method("GET"))
        .and(path(ROFRS_PATH))
        .respond_with(geojson(&first))
        .expect(2)
        .mount(&server)
        .await;
    empty(&server, &[ZONES_PATH, ROFSW_PATH]).await;

    let report = against(&server).report(stow()).await;

    assert_eq!(
        card(&report, "flood.rivers-sea").unavailable_reason(),
        Some(UnavailableReason::UpstreamError)
    );
}

#[tokio::test]
async fn a_repeated_feature_is_read_once_and_the_count_must_add_up() {
    let server = MockServer::start().await;
    // Page two repeats `b` before sending `c`, the High polygon holding the
    // point. Deduplicated, the three distinct features match the count.
    rofrs_pages(
        &server,
        &[
            (
                0,
                json!({"type": "FeatureCollection", "numberMatched": 3, "features": [
                    feature("a", NEARBY, &json!({"risk_band": "Low"})),
                    feature("b", NEARBY, &json!({"risk_band": "Low"})),
                ]}),
            ),
            (
                2,
                json!({"type": "FeatureCollection", "numberMatched": 3, "features": [
                    feature("b", NEARBY, &json!({"risk_band": "Low"})),
                    feature("c", STOW, &json!({"risk_band": "High"})),
                ]}),
            ),
        ],
    )
    .await;

    let report = against(&server).report(stow()).await;

    assert_eq!(card(&report, "flood.rivers-sea").severity(), Severity::Red);
}

/// A page of exactly 25 features (the page size) that is not Low-band
/// scenery for the point.
fn full_page_of_low(prefix: &str) -> Value {
    let features: Vec<Value> = (0..25)
        .map(|i| {
            feature(
                &format!("{prefix}{i}"),
                NEARBY,
                &json!({"risk_band": "Low"}),
            )
        })
        .collect();
    json!({"type": "FeatureCollection", "features": features})
}

#[tokio::test]
async fn a_full_page_with_no_count_or_next_link_is_followed_by_another() {
    let server = MockServer::start().await;
    // No `numberMatched`, no `next` link: a full page may not be the last,
    // and the polygon holding the point is on the second.
    rofrs_pages(
        &server,
        &[
            (0, full_page_of_low("a")),
            (
                25,
                json!({"type": "FeatureCollection", "features": [
                    feature("c", STOW, &json!({"risk_band": "High"})),
                ]}),
            ),
        ],
    )
    .await;

    let report = against(&server).report(stow()).await;

    assert_eq!(card(&report, "flood.rivers-sea").severity(), Severity::Red);
}

#[tokio::test]
async fn a_full_page_that_never_ends_and_has_no_count_is_an_upstream_error() {
    let server = MockServer::start().await;
    // Every page is the same full page: it never says it is done.
    Mock::given(method("GET"))
        .and(path(ROFRS_PATH))
        .respond_with(geojson(&full_page_of_low("a")))
        .mount(&server)
        .await;
    empty(&server, &[ZONES_PATH, ROFSW_PATH]).await;

    let report = against(&server).report(stow()).await;

    assert_eq!(
        card(&report, "flood.rivers-sea").unavailable_reason(),
        Some(UnavailableReason::UpstreamError)
    );
}

#[tokio::test]
async fn fewer_features_than_number_matched_is_an_upstream_error() {
    let server = MockServer::start().await;
    // Says five, sends two, then runs dry: three are missing.
    rofrs_pages(
        &server,
        &[
            (
                0,
                json!({"type": "FeatureCollection", "numberMatched": 5, "features": [
                    feature("a", NEARBY, &json!({"risk_band": "Low"})),
                    feature("b", NEARBY, &json!({"risk_band": "Low"})),
                ]}),
            ),
            (
                2,
                json!({"type": "FeatureCollection", "numberMatched": 5, "features": []}),
            ),
        ],
    )
    .await;

    let report = against(&server).report(stow()).await;

    assert_eq!(
        card(&report, "flood.rivers-sea").unavailable_reason(),
        Some(UnavailableReason::UpstreamError)
    );
}

#[tokio::test]
async fn a_count_that_changes_between_pages_is_an_upstream_error() {
    let server = MockServer::start().await;
    // Three, then two: the read cannot be trusted to be complete.
    rofrs_pages(
        &server,
        &[
            (
                0,
                json!({"type": "FeatureCollection", "numberMatched": 3, "features": [
                    feature("a", NEARBY, &json!({"risk_band": "Low"})),
                    feature("b", NEARBY, &json!({"risk_band": "Low"})),
                ]}),
            ),
            (
                2,
                json!({"type": "FeatureCollection", "numberMatched": 2, "features": []}),
            ),
        ],
    )
    .await;

    let report = against(&server).report(stow()).await;

    assert_eq!(
        card(&report, "flood.rivers-sea").unavailable_reason(),
        Some(UnavailableReason::UpstreamError)
    );
}

#[tokio::test]
async fn more_features_than_number_matched_is_an_upstream_error() {
    let server = MockServer::start().await;
    rofrs_pages(
        &server,
        &[(
            0,
            json!({"type": "FeatureCollection", "numberMatched": 1, "features": [
                feature("a", NEARBY, &json!({"risk_band": "Low"})),
                feature("b", NEARBY, &json!({"risk_band": "Low"})),
            ]}),
        )],
    )
    .await;

    let report = against(&server).report(stow()).await;

    assert_eq!(
        card(&report, "flood.rivers-sea").unavailable_reason(),
        Some(UnavailableReason::UpstreamError)
    );
}

#[tokio::test]
async fn a_latitude_first_response_is_an_upstream_error_not_a_clear() {
    let server = MockServer::start().await;
    // EPSG:4326 axis order: the High polygon around the point, latitude
    // first. Read as longitude/latitude it lies off the Horn of Africa and
    // would make the card a silent CLEAR.
    let swapped = |(x, y): (f64, f64)| {
        let h = 0.001;
        json!({"type": "Feature", "id": "r",
               "bbox": [y - h, x - h, y + h, x + h],
               "geometry": {"type": "Polygon", "coordinates": [[
                   [y - h, x - h], [y - h, x + h], [y + h, x + h], [y + h, x - h], [y - h, x - h]
               ]]},
               "properties": {"risk_band": "High"}})
    };
    rofrs_pages(&server, &[(0, collection(&[swapped(STOW)]))]).await;

    let report = against(&server).report(stow()).await;

    assert_eq!(
        card(&report, "flood.rivers-sea").unavailable_reason(),
        Some(UnavailableReason::UpstreamError)
    );
    assert_eq!(card(&report, "flood.zone").severity(), Severity::Clear);
}

#[tokio::test]
async fn a_response_in_another_crs_is_an_upstream_error() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path(ZONES_PATH))
        .and(query_param(
            "crs",
            "http://www.opengis.net/def/crs/OGC/1.3/CRS84",
        ))
        .and(query_param(
            "bbox-crs",
            "http://www.opengis.net/def/crs/OGC/1.3/CRS84",
        ))
        .respond_with(geojson(&collection(&[])).insert_header(
            "content-crs",
            "<http://www.opengis.net/def/crs/EPSG/0/4326>",
        ))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path(ROFRS_PATH))
        .respond_with(geojson(&collection(&[])).insert_header(
            "content-crs",
            "<http://www.opengis.net/def/crs/OGC/1.3/CRS84>",
        ))
        .mount(&server)
        .await;
    empty(&server, &[ROFSW_PATH]).await;

    let report = against(&server).report(stow()).await;

    assert_eq!(
        card(&report, "flood.zone").unavailable_reason(),
        Some(UnavailableReason::UpstreamError)
    );
    assert_eq!(
        card(&report, "flood.rivers-sea").severity(),
        Severity::Clear
    );
}

#[tokio::test]
async fn a_point_on_a_shared_band_edge_takes_the_worse_band() {
    let server = MockServer::start().await;
    let (x, y) = STOW;
    let rect = |id: &str, x0: f64, x1: f64, band: &str| {
        json!({"type": "Feature", "id": id,
               "geometry": {"type": "Polygon", "coordinates": [[
                   [x0, y - 0.001], [x1, y - 0.001], [x1, y + 0.001], [x0, y + 0.001], [x0, y - 0.001]
               ]]},
               "properties": {"risk_band": band}})
    };
    // Medium to the west and High to the east, meeting on the point.
    rofrs_pages(
        &server,
        &[(
            0,
            collection(&[
                rect("m", x - 0.001, x, "Medium"),
                rect("h", x, x + 0.001, "High"),
            ]),
        )],
    )
    .await;

    let report = against(&server).report(stow()).await;

    let rivers = card(&report, "flood.rivers-sea");
    assert_eq!(rivers.severity(), Severity::Red);
    assert_eq!(rivers.details().unwrap()["risk_band"], "High");
}

#[tokio::test]
async fn one_collection_served_stale_while_the_others_are_live() {
    let server = MockServer::start().await;
    // The surface water layer answers once, then fails.
    Mock::given(method("GET"))
        .and(path(ROFSW_PATH))
        .respond_with(geojson(&collection(&[feature(
            "s",
            STOW,
            &json!({"risk_band": "High"}),
        )])))
        .up_to_n_times(1)
        .with_priority(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path(ROFSW_PATH))
        .respond_with(ResponseTemplate::new(503))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path(ZONES_PATH))
        .respond_with(geojson(&collection(&[])))
        .expect(2)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path(ROFRS_PATH))
        .respond_with(geojson(&collection(&[])))
        .expect(2)
        .mount(&server)
        .await;
    // Entries expire at once, so the second report asks all three again.
    let base = Url::parse(&server.uri()).unwrap();
    let engine = engine(
        FloodRisk::with_base_url(&UpstreamConfig::default(), &base)
            .unwrap()
            .with_ttl(Duration::ZERO),
    );

    let first = engine.report(stow()).await;
    assert_eq!(
        card(&first, "flood.surface-water").severity(),
        Severity::Red
    );

    let second = engine.report(stow()).await;

    // The failed refetch is answered by the expired entry, not UNAVAILABLE,
    // and the other two were fetched live (each mock asked twice).
    let surface = card(&second, "flood.surface-water");
    assert_eq!(surface.severity(), Severity::Red);
    assert_eq!(surface.provenance().unwrap().freshness, Freshness::Stale);
    assert_eq!(card(&second, "flood.zone").severity(), Severity::Clear);
    // Each card carries its own dataset's freshness: the stale surface
    // water answer does not mark the live ones stale.
    for live in ["flood.zone", "flood.rivers-sea"] {
        let provenance = card(&second, live).provenance().unwrap();
        assert_eq!(provenance.freshness, Freshness::Live, "{live}");
        assert!(
            provenance.retrieved_at > surface.provenance().unwrap().retrieved_at,
            "{live}"
        );
    }
}

#[tokio::test]
async fn one_failing_dataset_does_not_hide_the_others() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path(ZONES_PATH))
        .respond_with(geojson(&collection(&[feature(
            "z",
            STOW,
            &json!({"flood_zone": "FZ3"}),
        )])))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path(ROFRS_PATH))
        .respond_with(ResponseTemplate::new(503))
        .mount(&server)
        .await;
    empty(&server, &[ROFSW_PATH]).await;

    let report = against(&server).report(stow()).await;

    assert_eq!(
        ids(&report),
        ["flood.rivers-sea", "flood.surface-water", "flood.zone"]
    );
    assert_eq!(card(&report, "flood.zone").severity(), Severity::Red);
    let rivers = card(&report, "flood.rivers-sea");
    assert_eq!(
        rivers.unavailable_reason(),
        Some(UnavailableReason::UpstreamError)
    );
    assert!(
        rivers
            .caveats()
            .iter()
            .any(|c| c == INDIVIDUAL_PROPERTY_CAVEAT)
    );
    assert_eq!(
        card(&report, "flood.surface-water").severity(),
        Severity::Clear
    );
}

#[tokio::test]
async fn a_failing_dataset_does_not_trip_the_others_breakers() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path(ROFRS_PATH))
        .respond_with(ResponseTemplate::new(503))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path(ZONES_PATH))
        .respond_with(geojson(&collection(&[])))
        .expect(2)
        .mount(&server)
        .await;
    empty(&server, &[ROFSW_PATH]).await;
    let engine = against(&server);
    assert_eq!(engine.sources()[0].circuit, Some(CircuitState::Closed));

    // Two reports for one point: the zones and surface water answers are
    // cached after the first, so the second makes only failing rivers and
    // sea attempts. Six failures in all open that collection's breaker.
    for _ in 0..2 {
        let report = engine.report(stow()).await;
        assert_eq!(
            card(&report, "flood.rivers-sea").unavailable_reason(),
            Some(UnavailableReason::UpstreamError)
        );
    }
    // `GET /v1/sources` rolls the three breakers up: one open shows.
    assert_eq!(engine.sources()[0].circuit, Some(CircuitState::Open));

    // A new point: the flood zones are still asked, not refused by a
    // breaker the rivers and sea failures opened.
    let elsewhere = ctx("GL54 1AA", STOW.0 + 0.01, STOW.1, Country::England);
    let report = engine.report(elsewhere).await;
    assert_eq!(card(&report, "flood.zone").severity(), Severity::Clear);
    assert_eq!(
        card(&report, "flood.surface-water").severity(),
        Severity::Clear
    );
}

#[tokio::test]
async fn when_nothing_answers_the_stand_in_says_why() {
    let server = MockServer::start().await;
    for p in [ZONES_PATH, ROFRS_PATH, ROFSW_PATH] {
        Mock::given(method("GET"))
            .and(path(p))
            .respond_with(
                ResponseTemplate::new(200).set_body_raw("<html>maintenance</html>", "text/html"),
            )
            .mount(&server)
            .await;
    }

    let report = against(&server).report(stow()).await;

    assert_eq!(ids(&report), ["flood.zone"]);
    let zone = card(&report, "flood.zone");
    assert_eq!(zone.title(), "Long-term flood risk");
    assert_eq!(
        zone.unavailable_reason(),
        Some(UnavailableReason::UpstreamError)
    );
}

#[tokio::test]
async fn schema_drift_is_an_upstream_error_and_is_not_cached() {
    let server = MockServer::start().await;
    // The key property has been renamed: the feature holds the point, but
    // its band cannot be read.
    Mock::given(method("GET"))
        .and(path(ROFRS_PATH))
        .respond_with(geojson(&collection(&[feature(
            "r",
            STOW,
            &json!({"riskBand": "High"}),
        )])))
        .up_to_n_times(1)
        .with_priority(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path(ROFRS_PATH))
        .respond_with(geojson(&collection(&[feature(
            "r",
            STOW,
            &json!({"risk_band": "High"}),
        )])))
        .mount(&server)
        .await;
    empty(&server, &[ZONES_PATH, ROFSW_PATH]).await;
    let engine = against(&server);

    let drifted = engine.report(stow()).await;
    assert_eq!(
        card(&drifted, "flood.rivers-sea").unavailable_reason(),
        Some(UnavailableReason::UpstreamError)
    );

    // The unreadable answer was not cached: the next report asks again.
    let fixed = engine.report(stow()).await;
    assert_eq!(card(&fixed, "flood.rivers-sea").severity(), Severity::Red);
}

#[tokio::test]
async fn answers_are_cached_per_dataset_and_point() {
    let server = MockServer::start().await;
    for p in [ZONES_PATH, ROFRS_PATH, ROFSW_PATH] {
        Mock::given(method("GET"))
            .and(path(p))
            .respond_with(geojson(&collection(&[])))
            .expect(1)
            .mount(&server)
            .await;
    }
    let engine = against(&server);

    let first = engine.report(stow()).await;
    let second = engine.report(stow()).await;

    for card in &first.cards {
        assert_eq!(card.provenance().unwrap().freshness, Freshness::Live);
    }
    for card in &second.cards {
        assert_eq!(card.provenance().unwrap().freshness, Freshness::Cached);
    }
}

#[tokio::test]
async fn outside_england_nothing_is_asked() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(geojson(&collection(&[])))
        .expect(0)
        .mount(&server)
        .await;
    let engine = against(&server);

    for (country, postcode) in [
        (Country::Wales, "CF10 1EP"),
        (Country::Scotland, "EH1 1YZ"),
        (Country::NorthernIreland, "BT1 5GS"),
    ] {
        let report = engine.report(ctx(postcode, -3.18, 51.48, country)).await;
        assert_eq!(ids(&report), ["flood.zone"]);
        assert_eq!(
            card(&report, "flood.zone").unavailable_reason(),
            Some(UnavailableReason::OutOfJurisdiction)
        );
    }
}

#[tokio::test]
async fn a_slow_dataset_times_out_alone() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path(ROFSW_PATH))
        .respond_with(geojson(&collection(&[])).set_delay(Duration::from_secs(30)))
        .mount(&server)
        .await;
    empty(&server, &[ZONES_PATH, ROFRS_PATH]).await;
    let engine = Engine::builder(Cache::builder().build())
        .deadline(Duration::from_secs(2))
        .source(
            FloodRisk::with_base_url(
                &UpstreamConfig::default(),
                &Url::parse(&server.uri()).unwrap(),
            )
            .unwrap(),
        )
        .build()
        .unwrap();

    let report = engine.report(stow()).await;

    assert_eq!(card(&report, "flood.zone").severity(), Severity::Clear);
    assert_eq!(
        card(&report, "flood.surface-water").unavailable_reason(),
        Some(UnavailableReason::Timeout)
    );
}
