//! The noise source (Defra round 4 road and rail Lden), end to end through the
//! engine and the upstream client: replayed fixtures recorded from
//! environment.data.gov.uk (`fixtures/defra_noise/`) for the answers the
//! service really sends, and wiremock for failures, drift, request shape and
//! caching.
//!
//! To re-record the fixtures, run these tests with `UNDERCROFT_FIXTURES=record`
//! and `--test-threads=1` (by hand, never in CI: the service turns clients away
//! after a few requests a second).

use std::time::Duration;

use serde_json::Value;
use undercroft_cache::Cache;
use undercroft_core::{
    Bng, CatchCard, Coordinates, Country, Freshness, MatchType, Precision, PropertyReport,
    ReportQuery, Severity, UnavailableReason, Wgs84,
};
use undercroft_engine::{Engine, ReportContext};
use undercroft_sources::noise::{ATTRIBUTION, DefraNoise, NO_LEVEL_CAVEAT, PUBLISHED, SCOPE, TTL};
use undercroft_upstream::{FixtureMode, Instant, UpstreamConfig, Url};
use wiremock::matchers::{method, path, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

const ROAD_PATH: &str = "/spatialdata/road-noise-all-metrics-england-round-4/wcs";
const RAIL_PATH: &str = "/spatialdata/noise-data/wcs";

/// A real window of the road raster at Westway, London.
const WESTWAY_GML: &str = include_str!("noise/westway.gml");
/// A real window outside the mapped area (Cardiff): every cell is the nil.
const NIL_GML: &str = include_str!("noise/nil.gml");
/// The service's answer for a window wholly outside the raster.
const EMPTY_INTERSECTION: &str = include_str!("noise/empty-intersection.xml");

/// Where each report is made, in British National Grid metres. Undercroft
/// never converts, so the WGS84 half is a stand-in and is not used.
type Grid = (f64, f64);

/// Beside the A40 Westway, where the road model has 60 dB at the point and
/// louder cells around it.
const WESTWAY: Grid = (525_800.0, 181_900.0);
/// A back street a block north of the Westway: 56 dB at the building, but
/// 68 dB in a spot within 50 m.
const BACK_STREET: Grid = (525_560.0, 182_190.0);
/// A spot on the A40 Westway's verge: 81 dB.
const WESTWAY_VERGE: Grid = (525_500.0, 181_810.0);
/// A spot beside the railway out of Paddington, loud in the rail model.
const PADDINGTON_RAIL: Grid = (526_300.0, 181_520.0);
/// Open moorland in the Peak District: nothing modelled for either mode.
const MOORLAND: Grid = (412_100.0, 390_100.0);
/// Cardiff: inside the raster's extent but outside the mapped area (nil).
const CARDIFF: Grid = (318_000.0, 177_000.0);
/// Far south-west of the raster's extent altogether.
const OFF_THE_MAP: Grid = (10_000.0, 10_000.0);

fn ctx(postcode: &str, grid: Grid, precision: Precision, country: Country) -> ReportContext {
    ReportContext::new(
        ReportQuery {
            postcode: postcode.parse().unwrap(),
            uprn: None,
        },
        precision,
        Coordinates {
            wgs84: Wgs84 {
                latitude: 51.5,
                longitude: -0.2,
            },
            bng: Some(Bng {
                easting: grid.0,
                northing: grid.1,
            }),
        },
        country,
    )
}

fn at(grid: Grid, precision: Precision) -> ReportContext {
    ctx("W2 1AA", grid, precision, Country::England)
}

/// An engine with just this source, answering from `fixtures/defra_noise/`
/// (or recording them with `UNDERCROFT_FIXTURES=record`).
fn replaying() -> Engine {
    let mut upstream = UpstreamConfig::from_env().unwrap();
    if upstream.fixtures == FixtureMode::Off {
        upstream.fixtures = FixtureMode::Replay;
    }
    engine(DefraNoise::new(&upstream).unwrap())
}

fn against(server: &MockServer) -> Engine {
    let base = Url::parse(&server.uri()).unwrap();
    engine(DefraNoise::with_base_url(&UpstreamConfig::default(), &base).unwrap())
}

fn engine(source: DefraNoise) -> Engine {
    Engine::builder(Cache::builder().build())
        .source(source)
        .build()
        .unwrap()
}

fn noise(report: &PropertyReport) -> &CatchCard {
    assert_eq!(report.cards.len(), 1, "{:#?}", report.cards);
    &report.cards[0]
}

// --- recorded responses ------------------------------------------------------

#[tokio::test]
async fn a_building_beside_the_westway_is_rated_by_its_own_cells_not_the_road_s_peak() {
    let report = replaying()
        .report(at(WESTWAY, Precision::BuildingUprn))
        .await;

    let card = noise(&report);
    assert_eq!(card.id().as_str(), "environment.noise");
    assert_eq!(card.severity(), Severity::Clear, "{card:#?}");
    let road = &card.details().unwrap()["road"];
    assert_eq!(road["result"], "LEVEL");
    assert!(road["max_db"].as_f64().unwrap() < 65.0, "{road}");
    // The caveats say what the maps are, in a clear card too.
    assert!(card.caveats().contains(&SCOPE.to_owned()));
    assert!(report.attributions.iter().any(|a| a.text == ATTRIBUTION));
}

#[tokio::test]
async fn the_same_point_at_postcode_precision_sees_the_louder_road_nearby() {
    let engine = replaying();
    let building = engine
        .report(at(BACK_STREET, Precision::BuildingUprn))
        .await;
    let postcode = engine
        .report(at(BACK_STREET, Precision::PostcodeCentroidOnly))
        .await;

    // At the building nothing near it reaches 65 dB…
    assert_eq!(noise(&building).severity(), Severity::Clear);
    // …but within 50 m of the postcode's centre, something does.
    let card = noise(&postcode);
    assert_eq!(card.severity(), Severity::Amber, "{card:#?}");
    assert!(
        card.summary()
            .starts_with("Within 50 m of this postcode's centre, road noise is modelled at up to 68.2 dB Lden, in a spot 50 m away"),
        "{}",
        card.summary()
    );
    let provenance = card.provenance().unwrap();
    assert_eq!(provenance.match_type, MatchType::ProximityMetres);
    assert!(provenance.distance_metres.unwrap() > 10.0);
    assert!(
        card.caveats()
            .iter()
            .any(|c| c.contains("postcode-level check")),
        "{:#?}",
        card.caveats()
    );
    assert_eq!(card.details().unwrap()["sample_reach_metres"], 50.0);
}

#[tokio::test]
async fn the_westway_verge_is_red() {
    let report = replaying()
        .report(at(WESTWAY_VERGE, Precision::BuildingUprn))
        .await;

    let card = noise(&report);
    assert_eq!(card.severity(), Severity::Red, "{card:#?}");
    assert!(card.title().contains("road"), "{}", card.title());
    let road = &card.details().unwrap()["road"];
    assert!(road["max_db"].as_f64().unwrap() >= 75.0, "{road}");
    assert_eq!(card.provenance().unwrap().freshness, Freshness::Live);
}

#[tokio::test]
async fn a_railway_alone_can_make_the_card_red() {
    let report = replaying()
        .report(at(PADDINGTON_RAIL, Precision::BuildingUprn))
        .await;

    let card = noise(&report);
    assert_eq!(card.severity(), Severity::Red, "{card:#?}");
    let rail = &card.details().unwrap()["rail"];
    assert_eq!(rail["result"], "LEVEL", "{rail}");
    assert!(rail["max_db"].as_f64().unwrap() >= 75.0, "{rail}");
    assert!(card.title().contains("rail"), "{}", card.title());
}

#[tokio::test]
async fn moorland_has_no_modelled_noise_which_is_clear_only_with_its_caveats() {
    let report = replaying()
        .report(at(MOORLAND, Precision::BuildingUprn))
        .await;

    let card = noise(&report);
    assert_eq!(card.severity(), Severity::Clear, "{card:#?}");
    assert_eq!(card.details().unwrap()["road"]["result"], "NONE_MODELLED");
    assert_eq!(card.details().unwrap()["rail"]["result"], "NONE_MODELLED");
    assert!(card.caveats().contains(&NO_LEVEL_CAVEAT.to_owned()));
    assert!(card.caveats().contains(&SCOPE.to_owned()));
    // The open-data caveat every CLEAR carries.
    assert!(card.caveats().len() >= 3, "{:#?}", card.caveats());
}

#[tokio::test]
async fn a_point_outside_the_mapped_area_is_unavailable_never_clear() {
    // Cardiff is inside the raster's extent but the cells are nil; a window
    // outside the extent altogether is the service's "empty intersection".
    for grid in [CARDIFF, OFF_THE_MAP] {
        let report = replaying().report(at(grid, Precision::BuildingUprn)).await;

        let card = noise(&report);
        assert_eq!(
            card.severity(),
            Severity::Unavailable,
            "{grid:?}: {card:#?}"
        );
        assert_eq!(
            card.unavailable_reason(),
            Some(UnavailableReason::NoPropertyMatch),
            "{grid:?}"
        );
    }
}

// --- the shape of the request --------------------------------------------------

fn query_of(request: &wiremock::Request) -> std::collections::BTreeMap<String, Vec<String>> {
    let mut map = std::collections::BTreeMap::<String, Vec<String>>::new();
    for (key, value) in request.url.query_pairs() {
        map.entry(key.into_owned())
            .or_default()
            .push(value.into_owned());
    }
    map
}

fn gml(body: &str) -> ResponseTemplate {
    ResponseTemplate::new(200)
        .insert_header("content-type", "application/gml+xml")
        .set_body_string(body)
}

/// A 1×1 grid holding `value` in the cell centred (525800, 181900): far less
/// than the window asked for, as a clipped answer would be.
fn one_cell(value: &str) -> String {
    NIL_GML
        .replace(
            &NIL_GML[NIL_GML.find("<gml:low>").unwrap()
                ..NIL_GML.find("</gml:high>").unwrap() + "</gml:high>".len()],
            "<gml:low>44315 47570</gml:low><gml:high>44315 47570</gml:high>",
        )
        .replace(
            &NIL_GML[NIL_GML.find("<tupleList>").unwrap()
                ..NIL_GML.find("</tupleList>").unwrap() + "</tupleList>".len()],
            &format!("<tupleList>{value}</tupleList>"),
        )
}

/// Answers any window with a full grid, as the real service does: every cell
/// whose centre lies inside the requested `subset`, each holding `value`.
struct Window {
    value: &'static str,
    delay: Option<Duration>,
}

impl Window {
    fn of(value: &'static str) -> Self {
        Self { value, delay: None }
    }

    fn after(mut self, delay: Duration) -> Self {
        self.delay = Some(delay);
        self
    }
}

impl wiremock::Respond for Window {
    #[allow(clippy::cast_possible_truncation)]
    fn respond(&self, request: &wiremock::Request) -> ResponseTemplate {
        let query = query_of(request);
        let range = |axis: &str| -> (f64, f64) {
            let subset = query["subset"]
                .iter()
                .find_map(|s| s.strip_prefix(&format!("{axis}(")))
                .unwrap();
            let (low, high) = subset.trim_end_matches(')').split_once(',').unwrap();
            (low.parse().unwrap(), high.parse().unwrap())
        };
        let (east, north) = (range("E"), range("N"));
        // Cell (i, j) is centred (82650 + 10 i, 657600 - 10 j).
        let columns = (
            ((east.0 - 82_650.0) / 10.0).floor() as i64 + 1,
            ((east.1 - 82_650.0) / 10.0).ceil() as i64 - 1,
        );
        let rows = (
            ((657_600.0 - north.1) / 10.0).floor() as i64 + 1,
            ((657_600.0 - north.0) / 10.0).ceil() as i64 - 1,
        );
        let width = usize::try_from(columns.1 - columns.0 + 1).unwrap();
        let height = usize::try_from(rows.1 - rows.0 + 1).unwrap();
        let low = format!("<gml:low>{} {}</gml:low>", columns.0, rows.0);
        let high = format!("<gml:high>{} {}</gml:high>", columns.1, rows.1);
        let body = NIL_GML
            .replace(
                &NIL_GML[NIL_GML.find("<gml:low>").unwrap()
                    ..NIL_GML.find("</gml:high>").unwrap() + "</gml:high>".len()],
                &format!("{low}{high}"),
            )
            .replace(
                &NIL_GML[NIL_GML.find("<tupleList>").unwrap()
                    ..NIL_GML.find("</tupleList>").unwrap() + "</tupleList>".len()],
                &format!(
                    "<tupleList>{}</tupleList>",
                    vec![self.value; width * height].join(" ")
                ),
            );
        let response = gml(&body);
        match self.delay {
            Some(delay) => response.set_delay(delay),
            None => response,
        }
    }
}

async fn serve_both(
    server: &MockServer,
    road: impl wiremock::Respond + 'static,
    rail: impl wiremock::Respond + 'static,
) {
    Mock::given(method("GET"))
        .and(path(ROAD_PATH))
        .respond_with(road)
        .mount(server)
        .await;
    Mock::given(method("GET"))
        .and(path(RAIL_PATH))
        .respond_with(rail)
        .mount(server)
        .await;
}

#[tokio::test]
async fn each_mode_is_asked_of_its_own_service_for_a_window_around_the_point() {
    let server = MockServer::start().await;
    serve_both(&server, Window::of("0.0"), Window::of("0.0")).await;

    against(&server)
        .report(at(WESTWAY, Precision::PostcodeCentroidOnly))
        .await;

    let requests = server.received_requests().await.unwrap();
    assert_eq!(requests.len(), 2);
    for (request, coverage) in [
        (
            requests.iter().find(|r| r.url.path() == ROAD_PATH).unwrap(),
            "562c9d56-7c2d-4d42-83bb-578d6e97a517__Road_Noise_Lden_England_Round_4_All",
        ),
        (
            requests.iter().find(|r| r.url.path() == RAIL_PATH).unwrap(),
            "3fb3c2d7-292c-4e0a-bd5b-d8e4e1fe2947__Rail_Noise_Lden_England_Round_4_All",
        ),
    ] {
        let query = query_of(request);
        assert_eq!(query["service"], ["WCS"]);
        assert_eq!(query["version"], ["2.0.1"]);
        assert_eq!(query["request"], ["GetCoverage"]);
        assert_eq!(query["coverageId"], [coverage]);
        assert_eq!(query["format"], ["application/gml+xml"]);
        // 50 m of reach and half a cell either side, in British National
        // Grid metres (east first, then north: the CRS's own axis order).
        assert_eq!(query["subset"], ["E(525745,525855)", "N(181845,181955)"]);
    }
}

#[tokio::test]
async fn at_building_precision_the_window_is_a_cell_and_a_bit() {
    let server = MockServer::start().await;
    serve_both(&server, Window::of("0.0"), Window::of("0.0")).await;

    against(&server)
        .report(at(WESTWAY, Precision::BuildingUprn))
        .await;

    let requests = server.received_requests().await.unwrap();
    let query = query_of(&requests[0]);
    assert_eq!(query["subset"], ["E(525785,525815)", "N(181885,181915)"]);
}

// --- failures are never "no noise" --------------------------------------------

/// What a throttled client gets: an HTML page, with a 200.
const THROTTLED: &str = "<html>\n<body>\n<p>You are making too many requests. Please try \
    again later.</p>\n</body>\n</html>";

#[tokio::test]
async fn a_throttling_page_served_as_200_is_never_read_as_no_noise() {
    let server = MockServer::start().await;
    serve_both(
        &server,
        ResponseTemplate::new(200)
            .insert_header("content-type", "text/html")
            .set_body_string(THROTTLED),
        ResponseTemplate::new(200)
            .insert_header("content-type", "text/html")
            .set_body_string(THROTTLED),
    )
    .await;

    let report = against(&server)
        .report(at(WESTWAY, Precision::BuildingUprn))
        .await;

    let card = noise(&report);
    assert_eq!(card.severity(), Severity::Unavailable, "{card:#?}");
    assert_eq!(
        card.unavailable_reason(),
        Some(UnavailableReason::UpstreamError)
    );
}

#[tokio::test]
async fn the_services_429_is_rate_limited_not_quiet() {
    let server = MockServer::start().await;
    // What the service really sends to a client that goes too fast.
    let busy = || {
        ResponseTemplate::new(429)
            .insert_header("content-type", "text/html")
            .set_body_string(THROTTLED)
    };
    serve_both(&server, busy(), busy()).await;

    let report = against(&server)
        .report(at(WESTWAY, Precision::BuildingUprn))
        .await;

    let card = noise(&report);
    assert_eq!(card.severity(), Severity::Unavailable, "{card:#?}");
    assert_eq!(
        card.unavailable_reason(),
        Some(UnavailableReason::RateLimited)
    );
}

#[tokio::test]
async fn an_exception_report_served_as_200_is_never_read_as_no_noise() {
    let server = MockServer::start().await;
    // The rail service is fine and finds nothing; the road service sends
    // GeoServer's error document with a 200.
    serve_both(
        &server,
        ResponseTemplate::new(200)
            .insert_header("content-type", "application/xml")
            .set_body_string(
                "<?xml version=\"1.0\"?><ows:ExceptionReport version=\"2.0.0\">\
                 <ows:Exception exceptionCode=\"NoApplicableCode\"/></ows:ExceptionReport>",
            ),
        Window::of("0.0"),
    )
    .await;

    let report = against(&server)
        .report(at(WESTWAY, Precision::BuildingUprn))
        .await;

    let card = noise(&report);
    assert_eq!(card.severity(), Severity::Unavailable, "{card:#?}");
    assert_eq!(
        card.unavailable_reason(),
        Some(UnavailableReason::UpstreamError)
    );
}

#[tokio::test]
async fn an_image_instead_of_a_grid_is_an_upstream_error() {
    let server = MockServer::start().await;
    serve_both(
        &server,
        ResponseTemplate::new(200)
            .insert_header("content-type", "image/png")
            .set_body_bytes(b"\x89PNG\r\n\x1a\n".to_vec()),
        Window::of("0.0"),
    )
    .await;

    let report = against(&server)
        .report(at(WESTWAY, Precision::BuildingUprn))
        .await;

    assert_eq!(
        noise(&report).unavailable_reason(),
        Some(UnavailableReason::UpstreamError)
    );
}

#[tokio::test]
async fn a_failed_mode_beside_a_quiet_one_is_unavailable_not_clear() {
    let server = MockServer::start().await;
    serve_both(&server, Window::of("0.0"), ResponseTemplate::new(503)).await;

    let report = against(&server)
        .report(at(WESTWAY, Precision::BuildingUprn))
        .await;

    let card = noise(&report);
    assert_eq!(card.severity(), Severity::Unavailable, "{card:#?}");
    assert_eq!(
        card.unavailable_reason(),
        Some(UnavailableReason::UpstreamError)
    );
}

#[tokio::test]
async fn a_failed_mode_beside_a_loud_one_leaves_the_loud_card_saying_so() {
    let server = MockServer::start().await;
    serve_both(&server, Window::of("68.4"), ResponseTemplate::new(503)).await;

    let report = against(&server)
        .report(at(WESTWAY, Precision::BuildingUprn))
        .await;

    let card = noise(&report);
    assert_eq!(card.severity(), Severity::Amber, "{card:#?}");
    assert!(
        card.caveats()
            .iter()
            .any(|c| c.starts_with("Rail noise could not be checked")),
        "{:#?}",
        card.caveats()
    );
    // Not cached as a finished report: the next request tries rail again.
    let run = against(&server)
        .run_until(
            at(WESTWAY, Precision::BuildingUprn),
            Instant::now() + Duration::from_secs(6),
        )
        .await;
    assert_eq!(run.cache_for, None);
}

#[tokio::test]
async fn a_404_that_is_not_an_empty_intersection_is_an_error() {
    let server = MockServer::start().await;
    serve_both(
        &server,
        ResponseTemplate::new(404).set_body_string(include_str!("noise/no-such-coverage.xml")),
        ResponseTemplate::new(404).set_body_string("<html>Not found</html>"),
    )
    .await;

    let report = against(&server)
        .report(at(WESTWAY, Precision::BuildingUprn))
        .await;

    assert_eq!(
        noise(&report).unavailable_reason(),
        Some(UnavailableReason::UpstreamError)
    );
}

#[tokio::test]
async fn the_services_own_empty_intersection_is_a_gap_in_the_map() {
    let server = MockServer::start().await;
    serve_both(
        &server,
        ResponseTemplate::new(404).set_body_string(EMPTY_INTERSECTION),
        ResponseTemplate::new(404).set_body_string(EMPTY_INTERSECTION),
    )
    .await;

    let report = against(&server)
        .report(at(OFF_THE_MAP, Precision::BuildingUprn))
        .await;

    assert_eq!(
        noise(&report).unavailable_reason(),
        Some(UnavailableReason::NoPropertyMatch)
    );
}

#[tokio::test]
async fn a_grid_with_a_missing_cell_is_an_error_not_a_reading() {
    let server = MockServer::start().await;
    // Thirty-six cells promised, thirty-five sent.
    let start = WESTWAY_GML.find("<tupleList>").unwrap() + "<tupleList>".len();
    let end = WESTWAY_GML.find("</tupleList>").unwrap();
    let cells: Vec<&str> = WESTWAY_GML[start..end].split_whitespace().collect();
    let truncated = WESTWAY_GML.replace(
        &WESTWAY_GML[start..end],
        &cells[..cells.len() - 1].join(" "),
    );
    serve_both(&server, gml(&truncated), Window::of("0.0")).await;

    let report = against(&server)
        .report(at(WESTWAY, Precision::BuildingUprn))
        .await;

    assert_eq!(
        noise(&report).unavailable_reason(),
        Some(UnavailableReason::UpstreamError)
    );
}

#[tokio::test]
async fn a_grid_that_stops_short_of_the_window_is_an_error_not_a_quiet_reading() {
    // A valid 1×1 grid of zero where a 50 m window was asked for: the cells
    // that were never sent (a 70 dB road, say) must not read as no noise.
    for precision in [Precision::PostcodeCentroidOnly, Precision::BuildingUprn] {
        let server = MockServer::start().await;
        serve_both(&server, gml(&one_cell("0.0")), Window::of("0.0")).await;

        let report = against(&server).report(at(WESTWAY, precision)).await;

        let card = noise(&report);
        assert_eq!(card.severity(), Severity::Unavailable, "{card:#?}");
        assert_eq!(
            card.unavailable_reason(),
            Some(UnavailableReason::UpstreamError)
        );
    }
}

#[tokio::test]
async fn a_clipped_grid_is_never_cached() {
    let server = MockServer::start().await;
    serve_both(&server, gml(&one_cell("0.0")), Window::of("0.0")).await;
    let engine = against(&server);

    for _ in 0..2 {
        engine
            .report(at(WESTWAY, Precision::PostcodeCentroidOnly))
            .await;
    }

    let road_requests = server
        .received_requests()
        .await
        .unwrap()
        .iter()
        .filter(|r| r.url.path() == ROAD_PATH)
        .count();
    assert!(road_requests >= 2, "a clipped read was cached");
}

#[tokio::test]
async fn nothing_answering_shows_the_stand_in_with_the_reason() {
    let server = MockServer::start().await;
    serve_both(
        &server,
        ResponseTemplate::new(503),
        ResponseTemplate::new(503),
    )
    .await;

    let report = against(&server)
        .report(at(WESTWAY, Precision::BuildingUprn))
        .await;

    let card = noise(&report);
    assert_eq!(card.title(), "Road and rail noise");
    assert_eq!(card.severity(), Severity::Unavailable);
    assert_eq!(
        card.unavailable_reason(),
        Some(UnavailableReason::UpstreamError)
    );
}

#[tokio::test]
async fn a_slow_mode_times_out_alone() {
    let server = MockServer::start().await;
    serve_both(
        &server,
        Window::of("68.4"),
        Window::of("0.0").after(Duration::from_secs(30)),
    )
    .await;
    let engine = Engine::builder(Cache::builder().build())
        .deadline(Duration::from_secs(2))
        .source(
            DefraNoise::with_base_url(
                &UpstreamConfig::default(),
                &Url::parse(&server.uri()).unwrap(),
            )
            .unwrap(),
        )
        .build()
        .unwrap();

    let report = engine.report(at(WESTWAY, Precision::BuildingUprn)).await;

    let card = noise(&report);
    assert_eq!(card.severity(), Severity::Amber, "{card:#?}");
    assert_eq!(card.details().unwrap()["rail"]["reason"], "TIMEOUT");
}

// --- caching and dating ------------------------------------------------------

#[tokio::test]
async fn answers_are_cached_for_months_and_dated_by_the_publication() {
    assert_eq!(TTL, Duration::from_hours(90 * 24));
    let server = MockServer::start().await;
    serve_both(&server, Window::of("68.4"), Window::of("0.0")).await;
    let engine = against(&server);

    let first = engine.report(at(WESTWAY, Precision::BuildingUprn)).await;
    let again = engine.report(at(WESTWAY, Precision::BuildingUprn)).await;

    let (first, again) = (noise(&first), noise(&again));
    let provenance = again.provenance().unwrap();
    assert_eq!(provenance.freshness, Freshness::Cached);
    // The data's date is the publication's, and what was retrieved is when
    // the service was asked, not when this report was made.
    assert_eq!(provenance.data_as_of, Some(PUBLISHED));
    assert_eq!(
        provenance.retrieved_at,
        first.provenance().unwrap().retrieved_at
    );
    assert_eq!(server.received_requests().await.unwrap().len(), 2);
}

#[tokio::test]
async fn a_finished_report_is_cached_for_the_hour_not_for_the_age_of_the_data() {
    let server = MockServer::start().await;
    serve_both(&server, Window::of("68.4"), Window::of("0.0")).await;
    let engine = against(&server);

    // Asked twice: the second is built from cached reads, whose
    // `retrieved_at` is the first read's. The report must still be cached
    // (not left with no time because the data "was retrieved a while ago").
    let _ = engine.report(at(WESTWAY, Precision::BuildingUprn)).await;
    let run = engine
        .run_until(
            at(WESTWAY, Precision::BuildingUprn),
            Instant::now() + Duration::from_secs(6),
        )
        .await;

    assert_eq!(
        run.cache_for,
        Some(Duration::from_secs(3600)),
        "{:#?}",
        run.report.cards
    );
}

#[tokio::test]
async fn a_failed_read_is_not_cached() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path(ROAD_PATH))
        .and(query_param("service", "WCS"))
        .respond_with(ResponseTemplate::new(503))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path(RAIL_PATH))
        .respond_with(Window::of("0.0"))
        .mount(&server)
        .await;
    let engine = against(&server);

    for _ in 0..2 {
        let report = engine.report(at(WESTWAY, Precision::BuildingUprn)).await;
        assert_eq!(noise(&report).severity(), Severity::Unavailable);
    }

    let road_requests = server
        .received_requests()
        .await
        .unwrap()
        .iter()
        .filter(|r| r.url.path() == ROAD_PATH)
        .count();
    assert!(
        road_requests >= 2,
        "a failed read was cached: {road_requests}"
    );
}

#[tokio::test]
async fn outside_england_nothing_is_asked() {
    let server = MockServer::start().await;
    serve_both(&server, Window::of("0.0"), Window::of("0.0")).await;

    let report = against(&server)
        .report(ctx(
            "CF10 3RB",
            CARDIFF,
            Precision::BuildingUprn,
            Country::Wales,
        ))
        .await;

    assert_eq!(
        noise(&report).unavailable_reason(),
        Some(UnavailableReason::OutOfJurisdiction)
    );
    assert!(server.received_requests().await.unwrap().is_empty());
}

#[tokio::test]
async fn a_property_without_grid_coordinates_is_no_property_match_not_quiet() {
    let server = MockServer::start().await;
    serve_both(&server, Window::of("0.0"), Window::of("0.0")).await;
    let mut context = at(WESTWAY, Precision::BuildingUprn);
    context.coordinates.bng = None;

    let report = against(&server).report(context).await;

    assert_eq!(
        noise(&report).unavailable_reason(),
        Some(UnavailableReason::NoPropertyMatch)
    );
    assert!(server.received_requests().await.unwrap().is_empty());
}

#[tokio::test]
async fn the_source_is_listed_with_its_terms() {
    let engine = against(&MockServer::start().await);
    let info = &engine.sources()[0];

    assert_eq!(info.coverage, [Country::England]);
    assert_eq!(info.ttl_seconds, 90 * 24 * 3600);
    assert_eq!(info.licence, "OGL-UK-3.0");
    let _: Value = serde_json::to_value(info).unwrap();
}
