//! The planning.data source, end to end through the engine: replayed fixtures
//! recorded from planning.data.gov.uk (`fixtures/planning_data/`) for the
//! shapes it really sends, and wiremock for failure and caching behaviour.

// Real coordinates are easier to check against maps without digit separators.
#![allow(clippy::unreadable_literal)]

use std::time::Duration;

use serde_json::json;
use time::macros::date;
use undercroft_cache::Cache;
use undercroft_core::{
    CatchCard, Coordinates, Country, MatchType, Precision, PropertyReport, ReportQuery, Severity,
    UnavailableReason, Wgs84,
};
use undercroft_engine::{Engine, ReportContext};
use undercroft_sources::planning::{POSTCODE_CAVEAT, PlanningData};
use undercroft_upstream::{FixtureMode, UpstreamConfig};
use wiremock::matchers::{method, path, query_param, query_param_is_missing};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn context(postcode: &str, latitude: f64, longitude: f64, country: Country) -> ReportContext {
    let mut ctx = ReportContext::new(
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
    );
    ctx.admin_district = Some("Somewhere District".into());
    ctx
}

fn bath() -> ReportContext {
    context("BA1 1LN", 51.38115, -2.357863, Country::England)
}

fn oxford() -> ReportContext {
    context("OX1 1AA", 51.752, -1.2577, Country::England)
}

fn fens() -> ReportContext {
    context("PE11 1AA", 52.85, -0.05, Country::England)
}

fn engine(source: PlanningData, cache: Cache) -> Engine {
    Engine::builder(cache)
        .deadline(Duration::from_secs(6))
        .source(source)
        .build()
        .unwrap()
}

/// The source answering from `fixtures/planning_data/`; any request without
/// a fixture fails.
fn replaying() -> Engine {
    let config = UpstreamConfig {
        fixtures: FixtureMode::Replay,
        ..UpstreamConfig::default()
    };
    engine(
        PlanningData::new(&config).unwrap(),
        Cache::builder().build(),
    )
}

/// The source calling `server` (live mode, so wiremock answers).
fn against(server: &MockServer, cache: Cache) -> Engine {
    engine(
        PlanningData::with_base_url(&UpstreamConfig::default(), &server.uri()).unwrap(),
        cache,
    )
}

fn ids(report: &PropertyReport) -> Vec<&str> {
    let mut ids: Vec<&str> = report.cards.iter().map(|c| c.id().as_str()).collect();
    ids.sort_unstable();
    ids
}

fn card<'a>(report: &'a PropertyReport, id: &str) -> &'a CatchCard {
    report
        .cards
        .iter()
        .find(|c| c.id().as_str() == id)
        .unwrap_or_else(|| panic!("no {id} card in {:#?}", report.cards))
}

fn json(body: &serde_json::Value) -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_raw(body.to_string(), "application/json")
}

fn empty() -> ResponseTemplate {
    json(&json!({"entities": [], "links": {}, "count": 0, "count_is_capped": false}))
}

// --- recorded responses ------------------------------------------------------

#[tokio::test]
async fn bath_is_a_world_heritage_site_and_conservation_area_on_a_listed_building() {
    let report = replaying().report(bath()).await;

    assert_eq!(
        ids(&report),
        [
            "planning.conservation-area",
            "planning.listed-building",
            "planning.world-heritage-site",
        ]
    );
    let conservation = card(&report, "planning.conservation-area");
    assert_eq!(conservation.severity(), Severity::Amber);
    assert!(
        conservation
            .summary()
            .contains("a conservation area: Bath.")
    );
    assert!(conservation.caveats().contains(&POSTCODE_CAVEAT.to_owned()));
    let outline = conservation.geometry().expect("an outline");
    assert_eq!(outline["type"], "MultiPolygon");
    assert!(outline.to_string().len() <= 8 * 1024);

    // Each card is dated by its own entities' newest entry-date.
    assert_eq!(
        conservation.provenance().unwrap().data_as_of,
        Some(date!(2026 - 10 - 10))
    );

    let heritage = card(&report, "planning.world-heritage-site");
    assert_eq!(heritage.severity(), Severity::Amber);
    assert!(heritage.summary().contains("City of Bath"));

    // The postcode's centre is 3 m from the listed 4 and 5, Terrace Walk, so
    // a property at this postcode may itself be listed.
    let listed = card(&report, "planning.listed-building");
    assert_eq!(listed.severity(), Severity::Red);
    assert!(
        listed
            .summary()
            .contains("4 AND 5, TERRACE WALK (grade II)")
    );
    let provenance = listed.provenance().unwrap();
    assert_eq!(provenance.match_type, MatchType::ProximityMetres);
    let nearest = provenance.distance_metres.unwrap();
    assert!(nearest <= 10.0, "{nearest}");
    assert_eq!(listed.details().unwrap()["matched"], 9);
    assert_eq!(provenance.data_as_of, Some(date!(2010 - 10 - 15)));
    assert!(!provenance.freshness.cached());

    // Every card names its dataset; the report carries the attributions.
    assert!(
        report
            .attributions
            .iter()
            .any(|a| a.text.contains("Historic England"))
    );
}

#[tokio::test]
async fn central_oxford_is_in_an_article_4_area_with_brownfield_nearby() {
    let report = replaying().report(oxford()).await;

    let article4 = card(&report, "planning.article-4-direction");
    assert_eq!(article4.severity(), Severity::Red);
    assert_eq!(
        article4.provenance().unwrap().match_type,
        MatchType::ContainedInPolygon
    );
    assert_eq!(
        card(&report, "planning.conservation-area").severity(),
        Severity::Amber
    );
    let brownfield = card(&report, "planning.brownfield-land");
    assert_eq!(brownfield.severity(), Severity::Amber);
    let metres = brownfield.provenance().unwrap().distance_metres.unwrap();
    assert!(metres <= 250.0, "{metres}");
    // Littlegate House, 245 m away, left the register on 2021-02-26; only the
    // Clarendon Centre is still brownfield land.
    assert_eq!(brownfield.details().unwrap()["matched"], 1);
    assert!(brownfield.summary().contains("Clarendon Centre"));
    assert!(!ids(&report).contains(&"planning.constraints"));
}

#[tokio::test]
async fn the_fens_are_clear_with_the_open_data_caveat() {
    let report = replaying().report(fens()).await;

    assert_eq!(ids(&report), ["planning.constraints"]);
    let clear = &report.cards[0];
    assert_eq!(clear.severity(), Severity::Clear);
    assert!(
        clear
            .caveats()
            .iter()
            .any(|c| c.contains("verify with Somewhere District"))
    );
    assert!(clear.caveats().contains(&POSTCODE_CAVEAT.to_owned()));
    // Nothing was returned, so there is nothing to date it by.
    assert_eq!(clear.provenance().unwrap().data_as_of, None);
    // Round-trips through the wire format, caveat and all.
    let back: CatchCard = serde_json::from_value(serde_json::to_value(clear).unwrap()).unwrap();
    assert_eq!(&back, clear);
}

// --- requests ----------------------------------------------------------------

#[tokio::test]
async fn the_three_queries_ask_for_the_right_things() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/entity.json"))
        .and(query_param("latitude", "51.381150"))
        .and(query_param("longitude", "-2.357863"))
        .and(query_param("dataset", "article-4-direction-area"))
        .and(query_param("dataset", "ancient-woodland"))
        .and(query_param("field", "geometry"))
        // `field=end-date` would answer "" for every entity.
        .and(query_param("field", "end_date"))
        .and(query_param("field", "entry_date"))
        .and(query_param("limit", "500"))
        .and(query_param_is_missing("geometry"))
        .respond_with(empty())
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/entity.json"))
        .and(query_param("geometry_relation", "intersects"))
        .and(query_param("dataset", "listed-building"))
        .and(query_param("dataset", "listed-building-outline"))
        .and(query_param("dataset", "heritage-at-risk"))
        .and(query_param_is_missing("latitude"))
        .respond_with(empty())
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/entity.json"))
        .and(query_param("geometry_relation", "intersects"))
        .and(query_param("dataset", "brownfield-land"))
        .respond_with(empty())
        .expect(1)
        .mount(&server)
        .await;

    let report = against(&server, Cache::builder().build())
        .report(bath())
        .await;
    assert_eq!(ids(&report), ["planning.constraints"]);
}

#[tokio::test]
async fn answers_are_cached_per_point() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/entity.json"))
        .respond_with(empty())
        .expect(3)
        .mount(&server)
        .await;
    let engine = against(&server, Cache::builder().build());

    engine.report(bath()).await;
    let again = engine.report(bath()).await;

    let provenance = again.cards[0].provenance().unwrap();
    assert!(provenance.freshness.cached());
}

#[tokio::test]
async fn scotland_is_out_of_jurisdiction_without_a_request() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(empty())
        .expect(0)
        .mount(&server)
        .await;

    let edinburgh = context("EH1 1YZ", 55.95, -3.19, Country::Scotland);
    let report = against(&server, Cache::builder().build())
        .report(edinburgh)
        .await;
    let card = card(&report, "planning.constraints");
    assert_eq!(
        card.unavailable_reason(),
        Some(UnavailableReason::OutOfJurisdiction)
    );
}

// --- failures ----------------------------------------------------------------

async fn unavailable_when(server: &MockServer) -> UnavailableReason {
    let report = against(server, Cache::builder().build())
        .report(bath())
        .await;
    assert_eq!(
        ids(&report),
        ["planning.constraints"],
        "{:#?}",
        report.cards
    );
    let card = &report.cards[0];
    assert_eq!(card.severity(), Severity::Unavailable);
    card.unavailable_reason().unwrap()
}

#[tokio::test]
async fn a_422_is_unavailable_not_clear() {
    // What planning.data sends for a parameter it does not accept.
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(422).set_body_raw(
            r#"{"detail":[{"type":"value_error","loc":["query","dataset"]}]}"#,
            "application/json",
        ))
        .mount(&server)
        .await;
    assert_eq!(
        unavailable_when(&server).await,
        UnavailableReason::UpstreamError
    );
}

#[tokio::test]
async fn one_failing_query_fails_the_source() {
    // The point and brownfield queries answer, the near query does not: the
    // listed-building check is missing, so nothing may read as clear.
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(query_param("dataset", "listed-building"))
        .respond_with(ResponseTemplate::new(503))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .respond_with(empty())
        .mount(&server)
        .await;
    assert_eq!(
        unavailable_when(&server).await,
        UnavailableReason::UpstreamError
    );
}

#[tokio::test]
async fn an_html_page_is_an_upstream_error() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(
            ResponseTemplate::new(200).set_body_raw("<!DOCTYPE html><html></html>", "text/html"),
        )
        .mount(&server)
        .await;
    assert_eq!(
        unavailable_when(&server).await,
        UnavailableReason::UpstreamError
    );
}

#[tokio::test]
async fn a_slow_upstream_times_out() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(empty().set_delay(Duration::from_secs(10)))
        .mount(&server)
        .await;

    let engine = Engine::builder(Cache::builder().build())
        .deadline(Duration::from_millis(800))
        .grace(Duration::from_millis(100))
        .source(PlanningData::with_base_url(&UpstreamConfig::default(), &server.uri()).unwrap())
        .build()
        .unwrap();
    let report = engine.report(bath()).await;
    assert_eq!(
        report.cards[0].unavailable_reason(),
        Some(UnavailableReason::Timeout)
    );
}

#[tokio::test]
async fn a_failure_is_not_cached() {
    let server = MockServer::start().await;
    let engine = against(&server, Cache::builder().build());

    let failing = Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(422))
        .mount_as_scoped(&server)
        .await;
    let first = engine.report(bath()).await;
    assert_eq!(first.cards[0].severity(), Severity::Unavailable);
    // The report fails at the first failed query; the other two queries'
    // flights carry on without it. Let them land, so the next report starts
    // its own instead of joining theirs.
    while server.received_requests().await.unwrap().len() < 3 {
        tokio::task::yield_now().await;
    }
    tokio::time::sleep(Duration::from_millis(50)).await;
    drop(failing);

    Mock::given(method("GET"))
        .respond_with(empty())
        .mount(&server)
        .await;
    let second = engine.report(bath()).await;
    assert_eq!(second.cards[0].severity(), Severity::Clear);
}

// --- responses that cannot be the whole, filtered answer ------------------------

/// The engine's answer when the point query (latitude 51.381150) gets `body`
/// and the buffer queries get nothing.
async fn when_the_point_query_answers(body: serde_json::Value) -> PropertyReport {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(query_param("latitude", "51.381150"))
        .respond_with(json(&body))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .respond_with(empty())
        .mount(&server)
        .await;
    against(&server, Cache::builder().build())
        .report(bath())
        .await
}

fn assert_unavailable(report: &PropertyReport) {
    assert_eq!(ids(report), ["planning.constraints"], "{:#?}", report.cards);
    assert_eq!(
        report.cards[0].unavailable_reason(),
        Some(UnavailableReason::UpstreamError),
        "{:#?}",
        report.cards
    );
}

/// `n` listed buildings far from Bath, in Newcastle.
fn far_listed_buildings(n: u64) -> Vec<serde_json::Value> {
    (0..n)
        .map(|i| {
            json!({
                "entity": 31_000_000 + i, "dataset": "listed-building", "name": "FAR AWAY",
                "geometry": "", "point": "POINT (-1.6178 54.9783)"
            })
        })
        .collect()
}

#[tokio::test]
async fn a_truncated_response_is_unavailable_not_clear() {
    // As if planning.data dropped the buffer filter: the first 500 listed
    // buildings in England, none of them near. Measuring them would say
    // "nothing within 30 m".
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(query_param("dataset", "listed-building"))
        .respond_with(json(&json!({
            "entities": far_listed_buildings(500),
            "count": 382_395,
            "count_is_capped": false
        })))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .respond_with(empty())
        .mount(&server)
        .await;
    assert_unavailable(
        &against(&server, Cache::builder().build())
            .report(bath())
            .await,
    );
}

#[tokio::test]
async fn a_capped_count_is_unavailable() {
    assert_unavailable(
        &when_the_point_query_answers(json!({
            "entities": [], "count": 10_000, "count_is_capped": true
        }))
        .await,
    );
}

#[tokio::test]
async fn a_full_page_without_a_count_is_unavailable() {
    let entities: Vec<_> = (0..500)
        .map(|i| {
            json!({
                "entity": i, "dataset": "conservation-area", "name": "Bath",
                "geometry": "", "point": "POINT (-2.357863 51.38115)"
            })
        })
        .collect();
    assert_unavailable(&when_the_point_query_answers(json!({ "entities": entities })).await);
}

#[tokio::test]
async fn an_entity_far_beyond_the_buffer_is_unavailable() {
    // A complete count, but an entity 300 km away: the filter was not applied.
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(query_param("dataset", "listed-building"))
        .respond_with(json(&json!({
            "entities": far_listed_buildings(1), "count": 1
        })))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .respond_with(empty())
        .mount(&server)
        .await;
    assert_unavailable(
        &against(&server, Cache::builder().build())
            .report(bath())
            .await,
    );
}

#[tokio::test]
async fn a_dataset_that_was_not_asked_for_is_unavailable() {
    // As if planning.data dropped the dataset filter: the point query then
    // returns `border`, `local-resilience-forum-boundary` and the like.
    assert_unavailable(
        &when_the_point_query_answers(json!({
            "entities": [{
                "entity": 31000, "dataset": "border", "name": "England",
                "geometry": "", "point": "POINT (-2.357863 51.38115)"
            }],
            "count": 1
        }))
        .await,
    );
}

#[tokio::test]
async fn an_area_far_from_the_point_is_unavailable() {
    // As if planning.data ignored the location filter: a conservation area
    // 90 km away cannot be "containing" the point, nor can the answer be
    // trusted to have found the one that does.
    assert_unavailable(
        &when_the_point_query_answers(json!({
            "entities": [{
                "entity": 1, "dataset": "conservation-area", "name": "Elsewhere",
                "geometry": "MULTIPOLYGON (((-1.0 52.0, -0.99 52.0, -0.99 52.01, -1.0 52.01, -1.0 52.0)))",
                "point": "POINT (-0.995 52.005)"
            }],
            "count": 1
        }))
        .await,
    );
}

// --- cache ---------------------------------------------------------------------

#[tokio::test]
async fn an_expired_answer_is_served_stale_when_the_refetch_gets_a_5xx() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(query_param("latitude", "51.381150"))
        .respond_with(json(&json!({
            "entities": [{
                "entity": 44_006_636, "dataset": "conservation-area", "name": "Bath",
                "entry-date": "2026-10-10",
                "geometry": "MULTIPOLYGON (((-2.37 51.37, -2.34 51.37, -2.34 51.39, -2.37 51.39, -2.37 51.37)))",
                "point": "POINT (-2.355 51.38)"
            }],
            "count": 1
        })))
        .up_to_n_times(1)
        .with_priority(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(query_param("latitude", "51.381150"))
        .respond_with(ResponseTemplate::new(503))
        .with_priority(2)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .respond_with(empty())
        .with_priority(3)
        .mount(&server)
        .await;
    // Answers expire at once, so the second report refetches.
    let source = PlanningData::with_base_url(&UpstreamConfig::default(), &server.uri())
        .unwrap()
        .with_ttl(Duration::ZERO);
    let engine = engine(source, Cache::builder().build());

    let first = engine.report(bath()).await;
    let fresh = card(&first, "planning.conservation-area")
        .provenance()
        .unwrap();
    assert!(!fresh.freshness.cached());

    let second = engine.report(bath()).await;
    let conservation = card(&second, "planning.conservation-area");
    assert_eq!(conservation.severity(), Severity::Amber);
    let provenance = conservation.provenance().unwrap();
    assert!(provenance.freshness.stale(), "{provenance:?}");
    assert_eq!(provenance.data_as_of, Some(date!(2026 - 10 - 10)));
}
