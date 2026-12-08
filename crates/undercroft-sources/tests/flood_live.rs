//! The live flood warnings source, end to end through the engine and the
//! upstream client: replayed fixtures recorded from the EA
//! (`fixtures/ea_flood_warnings/`) for the shapes it really sends, and
//! wiremock for failures and caching.
//!
//! To re-record the fixtures, by hand:
//! `UNDERCROFT_FIXTURES=record cargo test -p undercroft-sources --test flood_live recorded`
//! (the tests that read recorded responses then call the live EA), and trim
//! the polygons again (see `fixtures/ea_flood_warnings/README.md`).

use std::time::Duration;

use serde_json::{Value, json};
use undercroft_cache::Cache;
use undercroft_core::{
    CatchCard, Coordinates, Country, Freshness, MatchType, Precision, PropertyReport, ReportQuery,
    Severity, UnavailableReason, Wgs84,
};
use undercroft_engine::{Engine, ReportContext};
use undercroft_sources::SourcesConfig;
use undercroft_sources::flood_live::FloodLive;
use undercroft_upstream::{FixtureMode, Instant as UpstreamInstant, UpstreamConfig, Url};
use wiremock::matchers::{method, path, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn context(postcode: &str, latitude: f64, longitude: f64, country: Country) -> ReportContext {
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

/// Inside the Clanfield Brook and Shill Brook alert area.
fn clanfield() -> ReportContext {
    context("OX18 2HG", 51.724_292, -1.550_952, Country::England)
}

/// Bath city centre, near several warning areas.
fn bath() -> ReportContext {
    context("BA1 1LN", 51.381_15, -2.357_863, Country::England)
}

fn config(fixtures: FixtureMode) -> SourcesConfig {
    SourcesConfig {
        upstream: UpstreamConfig {
            fixtures,
            ..UpstreamConfig::default()
        },
        ..SourcesConfig::default()
    }
}

/// Replays `fixtures/ea_flood_warnings/`, or records it with
/// `UNDERCROFT_FIXTURES=record`. Never touches the network otherwise.
fn recorded_engine() -> Engine {
    let mode = if std::env::var("UNDERCROFT_FIXTURES").is_ok_and(|v| v == "record") {
        FixtureMode::Record
    } else {
        FixtureMode::Replay
    };
    let source = FloodLive::new(&config(mode)).unwrap();
    Engine::builder(Cache::builder().build())
        .source(source)
        .build()
        .unwrap()
}

fn card(report: &PropertyReport) -> &CatchCard {
    assert_eq!(report.cards.len(), 1, "{:#?}", report.cards);
    &report.cards[0]
}

// --- recorded responses ------------------------------------------------------

#[tokio::test]
async fn recorded_an_alert_covering_the_postcode_is_amber() {
    let report = recorded_engine().report(clanfield()).await;
    let card = card(&report);

    assert_eq!(card.id().as_str(), "flood.live");
    assert_eq!(card.severity(), Severity::Amber, "{}", card.summary());
    assert!(card.summary().contains("Flood Alert"), "{}", card.summary());
    assert!(card.summary().contains("The centre of OX18 2HG"));
    // One warning covers it, so there is nothing "more" to say.
    assert!(!card.summary().contains("more"), "{}", card.summary());
    let provenance = card.provenance().unwrap();
    assert_eq!(provenance.match_type, MatchType::ContainedInPolygon);
    assert_eq!(provenance.freshness, Freshness::Live);
    assert_eq!(card.geometry().unwrap()["type"], "MultiPolygon");
    assert_eq!(
        report
            .attributions
            .iter()
            .map(|a| a.text.as_str())
            .collect::<Vec<_>>(),
        [
            "This uses Environment Agency flood and river level data from the real-time data API (Beta)"
        ]
    );
}

#[tokio::test]
async fn recorded_bath_has_nothing_in_force() {
    let report = recorded_engine().report(bath()).await;
    let card = card(&report);

    // Five warning areas are near the centre of Bath; it is inside none.
    assert_eq!(card.severity(), Severity::Clear, "{}", card.summary());
    assert!(card.summary().contains("centre of BA1 1LN"));
    assert!(
        card.caveats()
            .iter()
            .any(|c| c.contains("long-term flood risk"))
    );
    assert!(
        !card
            .caveats()
            .iter()
            .any(|c| c.contains("could not be checked"))
    );
}

#[tokio::test]
async fn the_other_nations_are_out_of_jurisdiction_without_a_request() {
    // Replay with a fixture for nothing: any request would fail the source
    // with UPSTREAM_ERROR instead.
    for (postcode, latitude, longitude, country) in [
        ("CF10 1EP", 51.4816, -3.1791, Country::Wales),
        ("EH1 1YZ", 55.9503, -3.1883, Country::Scotland),
        ("BT1 5GS", 54.5973, -5.9301, Country::NorthernIreland),
    ] {
        let report = recorded_engine()
            .report(context(postcode, latitude, longitude, country))
            .await;
        let card = card(&report);

        assert_eq!(card.severity(), Severity::Unavailable, "{country:?}");
        assert_eq!(
            card.unavailable_reason(),
            Some(UnavailableReason::OutOfJurisdiction),
            "{country:?}"
        );
        assert_eq!(card.id().as_str(), "flood.live");
    }
}

// --- wiremock: failures, caching and the containment test ---------------------

const SQUARE: [[f64; 2]; 5] = [
    [-2.0, 51.0],
    [-1.0, 51.0],
    [-1.0, 52.0],
    [-2.0, 52.0],
    [-2.0, 51.0],
];

fn list(items: &[Value]) -> Value {
    json!({ "meta": { "publisher": "Environment Agency" }, "items": items })
}

fn flood(area: &str, level: u8) -> Value {
    json!({
        "description": format!("{area} description"),
        "floodArea": { "notation": area },
        "floodAreaID": area,
        "message": "Flooding is expected.",
        "severity": "Flood warning",
        "severityLevel": level,
        "timeRaised": "2026-12-07T09:12:09"
    })
}

fn area(notation: &str) -> Value {
    json!({ "notation": notation, "label": format!("{notation} label"), "lat": 51.5, "long": -1.5 })
}

fn polygon(ring: [[f64; 2]; 5]) -> Value {
    json!({
        "type": "FeatureCollection",
        "features": [{ "type": "Feature", "properties": {},
            "geometry": { "type": "Polygon", "coordinates": [ring] } }]
    })
}

/// A point inside `SQUARE`.
fn inside_the_square() -> ReportContext {
    context("OX1 1AA", 51.5, -1.5, Country::England)
}

fn json_body(body: &Value) -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_raw(body.to_string(), "application/json")
}

struct Fixture {
    server: MockServer,
    engine: Engine,
}

impl Fixture {
    async fn new() -> Self {
        let server = MockServer::start().await;
        let base = Url::parse(&server.uri()).unwrap();
        let source = FloodLive::with_base_url(&config(FixtureMode::Off), &base).unwrap();
        let engine = Engine::builder(Cache::builder().build())
            .deadline(Duration::from_secs(6))
            .source(source)
            .build()
            .unwrap();
        Self { server, engine }
    }

    async fn floods(&self, items: &[Value]) {
        Mock::given(method("GET"))
            .and(path("/id/floods"))
            .respond_with(json_body(&list(items)))
            .mount(&self.server)
            .await;
    }

    async fn areas(&self, items: &[Value]) {
        Mock::given(method("GET"))
            .and(path("/id/floodAreas"))
            .respond_with(json_body(&list(items)))
            .mount(&self.server)
            .await;
    }

    async fn boundary(&self, notation: &str, body: &Value) {
        Mock::given(method("GET"))
            .and(path(format!("/id/floodAreas/{notation}/polygon")))
            .respond_with(json_body(body))
            .mount(&self.server)
            .await;
    }

    async fn requests_to(&self, path_prefix: &str) -> usize {
        self.server
            .received_requests()
            .await
            .unwrap()
            .iter()
            .filter(|r| r.url.path().starts_with(path_prefix))
            .count()
    }
}

#[tokio::test]
async fn a_warning_covering_the_point_is_red() {
    let fx = Fixture::new().await;
    fx.floods(&[flood("A1", 2)]).await;
    fx.areas(&[area("A1")]).await;
    fx.boundary("A1", &polygon(SQUARE)).await;

    let report = fx.engine.report(inside_the_square()).await;
    let card = card(&report);

    assert_eq!(card.severity(), Severity::Red, "{}", card.summary());
    assert_eq!(
        card.details().unwrap()["covering_warnings"][0]["area_code"],
        "A1"
    );
}

#[tokio::test]
async fn a_warning_for_an_area_that_misses_the_point_is_info_with_a_distance() {
    let fx = Fixture::new().await;
    fx.floods(&[flood("A1", 1)]).await;
    fx.areas(&[area("A1")]).await;
    // Entirely east of the point.
    fx.boundary(
        "A1",
        &polygon([
            [-1.0, 51.0],
            [0.0, 51.0],
            [0.0, 52.0],
            [-1.0, 52.0],
            [-1.0, 51.0],
        ]),
    )
    .await;

    let report = fx.engine.report(inside_the_square()).await;
    let card = card(&report);

    assert_eq!(card.severity(), Severity::Info, "{}", card.summary());
    let metres = card.provenance().unwrap().distance_metres.unwrap();
    assert!((metres - 35_000.0).abs() < 2_000.0, "{metres}");
}

#[tokio::test]
async fn nothing_in_force_is_clear_with_the_caveats() {
    let fx = Fixture::new().await;
    fx.floods(&[]).await;
    fx.areas(&[]).await;

    let report = fx.engine.report(inside_the_square()).await;
    let card = card(&report);

    assert_eq!(card.severity(), Severity::Clear);
    assert_eq!(card.caveats().len(), 4, "{:?}", card.caveats());
    // No boundary was needed, so none was asked for.
    assert_eq!(fx.requests_to("/id/floodAreas/").await, 0);
}

#[tokio::test]
async fn requests_are_made_at_the_grid_cell_centre_with_the_documented_radii() {
    let fx = Fixture::new().await;
    Mock::given(method("GET"))
        .and(path("/id/floods"))
        .and(query_param("dist", "5"))
        .respond_with(json_body(&list(&[])))
        .expect(1)
        .mount(&fx.server)
        .await;
    Mock::given(method("GET"))
        .and(path("/id/floodAreas"))
        .and(query_param("dist", "2"))
        .respond_with(json_body(&list(&[])))
        .expect(1)
        .mount(&fx.server)
        .await;

    fx.engine.report(inside_the_square()).await;

    let requests = fx.server.received_requests().await.unwrap();
    let lat: f64 = requests[0]
        .url
        .query_pairs()
        .find(|(k, _)| k == "lat")
        .unwrap()
        .1
        .parse()
        .unwrap();
    // The cell centre, not the exact point (51.5).
    assert!(
        (lat - 51.5).abs() < 0.002 && (lat - 51.5).abs() > 1e-6,
        "{lat}"
    );
}

#[tokio::test]
async fn inside_a_warning_area_with_nothing_in_force_is_info() {
    let fx = Fixture::new().await;
    fx.floods(&[]).await;
    fx.areas(&[area("A1")]).await;
    fx.boundary("A1", &polygon(SQUARE)).await;

    let report = fx.engine.report(inside_the_square()).await;
    let card = card(&report);

    assert_eq!(card.severity(), Severity::Info, "{}", card.summary());
    assert!(card.summary().contains("A1 label"));
    assert_eq!(card.geometry().unwrap()["type"], "MultiPolygon");
}

#[tokio::test]
async fn a_withdrawn_warning_is_not_in_force() {
    let fx = Fixture::new().await;
    fx.floods(&[flood("A1", 4)]).await;
    fx.areas(&[area("A1")]).await;
    fx.boundary("A1", &polygon(SQUARE)).await;

    let report = fx.engine.report(inside_the_square()).await;

    assert_eq!(card(&report).severity(), Severity::Info);
}

// --- failure: one UNAVAILABLE card, never a failed report ----------------------

fn reason(report: &PropertyReport) -> Option<UnavailableReason> {
    let card = card(report);
    assert_eq!(card.severity(), Severity::Unavailable, "{}", card.summary());
    assert_eq!(card.id().as_str(), "flood.live");
    card.unavailable_reason()
}

#[tokio::test]
async fn an_upstream_error_is_an_unavailable_card_and_is_not_cached() {
    let fx = Fixture::new().await;
    Mock::given(method("GET"))
        .and(path("/id/floods"))
        .respond_with(ResponseTemplate::new(503))
        .up_to_n_times(3)
        .mount(&fx.server)
        .await;
    fx.floods(&[flood("A1", 3)]).await;
    fx.areas(&[area("A1")]).await;
    fx.boundary("A1", &polygon(SQUARE)).await;

    let first = fx.engine.report(inside_the_square()).await;
    assert_eq!(reason(&first), Some(UnavailableReason::UpstreamError));

    // The failure was not cached: the next report asks again and succeeds.
    let second = fx.engine.report(inside_the_square()).await;
    assert_eq!(card(&second).severity(), Severity::Amber);
}

#[tokio::test]
async fn a_slow_upstream_is_a_timeout_within_the_report_deadline() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(json_body(&list(&[])).set_delay(Duration::from_secs(5)))
        .mount(&server)
        .await;
    let base = Url::parse(&server.uri()).unwrap();
    let engine = Engine::builder(Cache::builder().build())
        .deadline(Duration::from_millis(800))
        .source(FloodLive::with_base_url(&config(FixtureMode::Off), &base).unwrap())
        .build()
        .unwrap();

    let started = std::time::Instant::now();
    let report = engine.report(inside_the_square()).await;

    assert_eq!(reason(&report), Some(UnavailableReason::Timeout));
    assert!(
        started.elapsed() < Duration::from_millis(1_500),
        "{:?}",
        started.elapsed()
    );
}

#[tokio::test]
async fn a_rate_limited_upstream_says_so() {
    let fx = Fixture::new().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(429).insert_header("retry-after", "30"))
        .mount(&fx.server)
        .await;

    let report = fx.engine.report(inside_the_square()).await;

    assert_eq!(reason(&report), Some(UnavailableReason::RateLimited));
}

#[tokio::test]
async fn responses_that_cannot_be_read_are_upstream_errors_and_never_cached() {
    for body in [
        // HTML, as a proxy or an outage page would send.
        "<html><body>Service Unavailable</body></html>".to_owned(),
        // A warning with no severity level: it cannot be rated, so it cannot
        // be dropped either.
        list(&[json!({ "floodAreaID": "A1" })]).to_string(),
        // No `items` at all.
        json!({ "meta": {} }).to_string(),
    ] {
        let fx = Fixture::new().await;
        Mock::given(method("GET"))
            .and(path("/id/floods"))
            .respond_with(ResponseTemplate::new(200).set_body_raw(body.clone(), "application/json"))
            .mount(&fx.server)
            .await;
        fx.areas(&[]).await;

        let report = fx.engine.report(inside_the_square()).await;

        assert_eq!(
            reason(&report),
            Some(UnavailableReason::UpstreamError),
            "{body}"
        );
    }
}

#[tokio::test]
async fn a_failed_list_of_areas_is_unavailable_too() {
    let fx = Fixture::new().await;
    fx.floods(&[]).await;
    Mock::given(method("GET"))
        .and(path("/id/floodAreas"))
        .respond_with(ResponseTemplate::new(404))
        .mount(&fx.server)
        .await;

    let report = fx.engine.report(inside_the_square()).await;

    assert_eq!(reason(&report), Some(UnavailableReason::UpstreamError));
}

// --- partial failure: the boundaries ------------------------------------------

async fn boundary_missing(fx: &Fixture, notation: &str) {
    // The EA answers an unknown area with an HTML 404.
    Mock::given(method("GET"))
        .and(path(format!("/id/floodAreas/{notation}/polygon")))
        .respond_with(
            ResponseTemplate::new(404).set_body_raw("<html>404 Not Found</html>", "text/html"),
        )
        .mount(&fx.server)
        .await;
}

#[tokio::test]
async fn an_area_that_cannot_be_checked_is_admitted_when_nothing_is_in_force() {
    let fx = Fixture::new().await;
    fx.floods(&[]).await;
    fx.areas(&[area("A1"), area("A2")]).await;
    fx.boundary("A1", &polygon(SQUARE)).await;
    boundary_missing(&fx, "A2").await;

    let report = fx.engine.report(inside_the_square()).await;
    let card = card(&report);

    // A1 still gives its context, and the card says A2 was not checked.
    assert_eq!(card.severity(), Severity::Info, "{}", card.summary());
    assert!(
        card.caveats()
            .iter()
            .any(|c| c.starts_with("1 nearby flood warning area could not be checked"))
    );
}

#[tokio::test]
async fn a_warning_whose_area_cannot_be_checked_is_not_reported_clear() {
    let fx = Fixture::new().await;
    fx.floods(&[flood("A1", 1)]).await;
    fx.areas(&[area("A1")]).await;
    boundary_missing(&fx, "A1").await;

    let report = fx.engine.report(inside_the_square()).await;

    // It may well cover the property, so nothing honest can be said.
    assert_eq!(reason(&report), Some(UnavailableReason::UpstreamError));
}

#[tokio::test]
async fn a_known_covering_warning_still_shows_when_another_area_cannot_be_checked() {
    let fx = Fixture::new().await;
    fx.floods(&[flood("A1", 1), flood("A2", 3)]).await;
    fx.areas(&[area("A1"), area("A2")]).await;
    fx.boundary("A1", &polygon(SQUARE)).await;
    boundary_missing(&fx, "A2").await;

    let report = fx.engine.report(inside_the_square()).await;
    let card = card(&report);

    assert_eq!(card.severity(), Severity::Red, "{}", card.summary());
    assert!(
        card.caveats()
            .iter()
            .any(|c| c.contains("could not be checked"))
    );
}

#[tokio::test]
async fn an_unusable_boundary_is_not_cached_and_does_not_count_as_outside() {
    let fx = Fixture::new().await;
    fx.floods(&[flood("A1", 2)]).await;
    fx.areas(&[area("A1")]).await;
    // A point where a polygon should be.
    fx.boundary(
        "A1",
        &json!({ "features": [{ "geometry": { "type": "Point", "coordinates": [-1.5, 51.5] } }] }),
    )
    .await;

    let report = fx.engine.report(inside_the_square()).await;

    assert_eq!(reason(&report), Some(UnavailableReason::UpstreamError));
}

// --- caching ------------------------------------------------------------------

#[tokio::test]
async fn the_second_report_for_a_nearby_point_is_served_from_the_cache() {
    let fx = Fixture::new().await;
    fx.floods(&[flood("A1", 3)]).await;
    fx.areas(&[area("A1")]).await;
    fx.boundary("A1", &polygon(SQUARE)).await;

    let first = fx.engine.report(inside_the_square()).await;
    // Another postcode in the same 250 m cell.
    let neighbour = context("OX1 1AB", 51.5001, -1.5001, Country::England);
    let second = fx.engine.report(neighbour).await;

    assert_eq!(
        card(&first).provenance().unwrap().freshness,
        Freshness::Live
    );
    assert_eq!(
        card(&second).provenance().unwrap().freshness,
        Freshness::Cached
    );
    assert_eq!(card(&second).severity(), Severity::Amber);
    assert_eq!(fx.requests_to("/id/floods").await, 1);
    assert_eq!(
        fx.requests_to("/id/floodAreas").await,
        2,
        "the list and the one boundary"
    );
}

#[tokio::test]
async fn at_most_twenty_boundaries_are_fetched() {
    let fx = Fixture::new().await;
    let notations: Vec<String> = (0..25).map(|i| format!("AREA{i:02}")).collect();
    let areas: Vec<Value> = notations.iter().map(|n| area(n)).collect();
    fx.floods(&[]).await;
    fx.areas(&areas).await;
    for notation in &notations {
        fx.boundary(notation, &polygon(SQUARE)).await;
    }

    let report = fx.engine.report(inside_the_square()).await;
    let card = card(&report);

    assert_eq!(fx.requests_to("/id/floodAreas/").await, 20);
    assert!(
        card.caveats()
            .iter()
            .any(|c| c.starts_with("5 nearby flood warning areas"))
    );
}

// --- a warning that cannot be checked must not be hidden by a lesser one -----------

#[tokio::test]
async fn a_covering_alert_does_not_hide_an_unchecked_warning_that_is_more_severe() {
    // Flood warning areas usually sit inside the alert areas around them: the
    // alert (level 3) covers the point, the warning (level 2) is on a small
    // area inside it, and that area's boundary cannot be had. The property
    // may be under the warning, so AMBER would be wrong.
    for unchecked_level in [1, 2] {
        let fx = Fixture::new().await;
        fx.floods(&[flood("WA1", 3), flood("FW1", unchecked_level)])
            .await;
        fx.areas(&[area("WA1"), area("FW1")]).await;
        fx.boundary("WA1", &polygon(SQUARE)).await;
        boundary_missing(&fx, "FW1").await;

        let report = fx.engine.report(inside_the_square()).await;

        assert_eq!(
            reason(&report),
            Some(UnavailableReason::UpstreamError),
            "level {unchecked_level}"
        );
    }
}

#[tokio::test]
async fn a_covering_warning_still_shows_when_a_lesser_one_cannot_be_checked() {
    let fx = Fixture::new().await;
    fx.floods(&[flood("FW1", 2), flood("WA1", 3), flood("WA2", 2)])
        .await;
    fx.areas(&[area("FW1"), area("WA1"), area("WA2")]).await;
    fx.boundary("FW1", &polygon(SQUARE)).await;
    boundary_missing(&fx, "WA1").await;
    // The same level as the one that covers: it cannot make the card worse.
    boundary_missing(&fx, "WA2").await;

    let report = fx.engine.report(inside_the_square()).await;
    let card = card(&report);

    assert_eq!(card.severity(), Severity::Red, "{}", card.summary());
    assert!(card.caveats().iter().any(|c| c.starts_with(
        "2 nearby flood warning areas with a warning in force could not be checked. None is more severe"
    )), "{:?}", card.caveats());
}

#[tokio::test]
async fn simplifying_a_big_boundary_never_turns_a_rated_card_into_a_timeout() {
    // 30,000 vertices take seconds to simplify in a debug build, far past the
    // report's deadline. The card is still the RED it was, without a boundary.
    let ring: Vec<[f64; 2]> = (0..30_000)
        .map(|i| {
            let angle = f64::from(i) * std::f64::consts::TAU / 30_000.0;
            [-1.5 + 0.3 * angle.cos(), 51.5 + 0.3 * angle.sin()]
        })
        .collect();
    let mut closed = ring.clone();
    closed.push(ring[0]);

    let server = MockServer::start().await;
    let fx = Fixture {
        engine: Engine::builder(Cache::builder().build())
            .deadline(Duration::from_millis(1_500))
            .source(
                FloodLive::with_base_url(
                    &config(FixtureMode::Off),
                    &Url::parse(&server.uri()).unwrap(),
                )
                .unwrap(),
            )
            .build()
            .unwrap(),
        server,
    };
    fx.floods(&[flood("A1", 2)]).await;
    fx.areas(&[area("A1")]).await;
    fx.boundary(
        "A1",
        &json!({ "features": [{ "geometry": { "type": "Polygon", "coordinates": [closed] } }] }),
    )
    .await;

    let started = std::time::Instant::now();
    let report = fx.engine.report(inside_the_square()).await;
    let card = card(&report);

    assert_eq!(card.severity(), Severity::Red, "{}", card.summary());
    assert!(
        started.elapsed() < Duration::from_millis(1_800),
        "{:?}",
        started.elapsed()
    );
    if cfg!(debug_assertions) {
        assert!(card.geometry().is_none());
    }
}

#[tokio::test]
async fn a_stale_area_boundary_is_caveated_and_the_report_not_cached() {
    let server = MockServer::start().await;
    // The warnings list always answers; the areas and the boundary answer
    // once, then fail.
    Mock::given(method("GET"))
        .and(path("/id/floods"))
        .respond_with(json_body(&list(&[flood("A1", 3)])))
        .mount(&server)
        .await;
    for (url_path, body) in [
        ("/id/floodAreas", list(&[area("A1")])),
        ("/id/floodAreas/A1/polygon", polygon(SQUARE)),
    ] {
        Mock::given(method("GET"))
            .and(path(url_path))
            .respond_with(json_body(&body))
            .up_to_n_times(1)
            .with_priority(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path(url_path))
            .respond_with(ResponseTemplate::new(500))
            .with_priority(2)
            .mount(&server)
            .await;
    }
    // The areas and boundaries expire at once; the warnings list does not.
    let base = Url::parse(&server.uri()).unwrap();
    let source = FloodLive::with_base_url(&config(FixtureMode::Off), &base)
        .unwrap()
        .with_areas_ttl(Duration::ZERO);
    let engine = Engine::builder(Cache::builder().build())
        .source(source)
        .build()
        .unwrap();
    let deadline = || UpstreamInstant::now() + engine.deadline();

    let fresh = engine.run_until(inside_the_square(), deadline()).await;
    let refreshed = engine.run_until(inside_the_square(), deadline()).await;

    let stale_caveat = |report: &PropertyReport| {
        card(report)
            .caveats()
            .iter()
            .any(|caveat| caveat.contains("could not be refreshed"))
    };
    assert!(!stale_caveat(&fresh.report));
    assert!(fresh.cache_for.is_some());

    // The cached warnings are rated against the stale boundary, which the
    // card owns up to; the report is not cached.
    let card = card(&refreshed.report);
    assert_eq!(card.severity(), Severity::Amber);
    assert_eq!(card.provenance().unwrap().freshness, Freshness::Cached);
    assert!(stale_caveat(&refreshed.report), "{:#?}", card.caveats());
    assert_eq!(refreshed.cache_for, None);
}
