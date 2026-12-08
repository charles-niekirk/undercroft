//! `GET /v1/report` and `GET /v1/sources` end to end: the router, the
//! geocoder, the engine and every source, with each upstream on one wiremock
//! server.

use std::time::Duration;

use axum::{
    Router,
    body::{Body, to_bytes},
    http::{Request, Response, StatusCode, header},
};
use serde_json::{Value, json};
use time::OffsetDateTime;
use tower::ServiceExt as _;
use undercroft_api::{AppState, Config, PROBLEM_JSON, Reports, router};
use undercroft_cache::Cache;
use undercroft_core::SourceId;
use undercroft_engine::Engine;
use undercroft_sources::{Overrides, SourcesConfig, postcodes::Geocoder, register};
use undercroft_upstream::{RateLimit, Url};
use wiremock::{
    Mock, MockServer, ResponseTemplate,
    matchers::{method, path, path_regex, query_param},
};

// --- the upstreams -------------------------------------------------------------

/// BA1 1LN, as postcodes.io answers it.
const BATH: &str = r#"{"status":200,"result":{"postcode":"BA1 1LN","eastings":375191,
    "northings":164739,"country":"England","longitude":-2.357863,"latitude":51.38115,
    "admin_district":"Bath and North East Somerset","index_of_multiple_deprivation":12188,
    "codes":{"lsoa21":"E01014370"}}}"#;

const ZONES_PATH: &str = "/geoservices/datasets/04532375-a198-476e-985e-0579a0a11b47/ogc/features/v1/collections/Flood_Zones_2_3_Rivers_and_Sea/items";
const ROFRS_PATH: &str = "/geoservices/datasets/96ab4342-82c1-4095-87f1-0082e8d84ef1/ogc/features/v1/collections/rofrs_4band/items";
const ROFSW_PATH: &str = "/geoservices/datasets/b5aaa28d-6eb9-460e-8d6f-43caa71fbe0e/ogc/features/v1/collections/rofsw/items";

const CRIME_PATH: &str = "/api/crimes-street/all-crime";
/// The twelve months the crime card covers, newest last.
const WINDOW: [&str; 12] = [
    "2025-10", "2025-11", "2025-12", "2026-01", "2026-02", "2026-03", "2026-04", "2026-05",
    "2026-06", "2026-07", "2026-08", "2026-09",
];

/// The flood warning area around Bath.
const AVON: &str = "112WAFTUBA";

fn json_body(body: &Value) -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_raw(body.to_string(), "application/json")
}

async fn serve(server: &MockServer, url_path: &str, response: ResponseTemplate) {
    Mock::given(method("GET"))
        .and(path(url_path))
        .respond_with(response)
        .mount(server)
        .await;
}

async fn serve_postcode(server: &MockServer) {
    serve(
        server,
        "/postcodes/BA11LN",
        ResponseTemplate::new(200).set_body_raw(BATH, "application/json"),
    )
    .await;
}

/// Nothing from planning.data or the flood risk maps; a flood warning whose
/// area covers Bath; and three burglaries a month nearby.
async fn serve_sources(server: &MockServer) {
    serve(
        server,
        "/entity.json",
        json_body(&json!({"entities": [], "links": {}, "count": 0, "count_is_capped": false})),
    )
    .await;

    let list =
        |items: Value| json!({ "meta": { "publisher": "Environment Agency" }, "items": items });
    serve(
        server,
        "/id/floods",
        json_body(&list(json!([{
            "description": "River Avon at Bath",
            "floodArea": { "notation": AVON },
            "floodAreaID": AVON,
            "message": "Flooding is expected.",
            "severity": "Flood warning",
            "severityLevel": 2,
            "timeRaised": "2026-12-07T09:12:09"
        }]))),
    )
    .await;
    serve(
        server,
        "/id/floodAreas",
        json_body(&list(json!([{
            "notation": AVON, "label": "River Avon at Bath", "lat": 51.38, "long": -2.36
        }]))),
    )
    .await;
    serve(
        server,
        &format!("/id/floodAreas/{AVON}/polygon"),
        json_body(&json!({
            "type": "FeatureCollection",
            "features": [{ "type": "Feature", "properties": {}, "geometry": {
                "type": "Polygon",
                "coordinates": [[[-2.4, 51.36], [-2.3, 51.36], [-2.3, 51.40], [-2.4, 51.40], [-2.4, 51.36]]]
            }}]
        })),
    )
    .await;

    let empty = json!({"type": "FeatureCollection", "features": [], "numberMatched": 0, "numberReturned": 0});
    for collection in [ZONES_PATH, ROFRS_PATH, ROFSW_PATH] {
        serve(
            server,
            collection,
            ResponseTemplate::new(200).set_body_raw(empty.to_string(), "application/geo+json"),
        )
        .await;
    }

    let dates: Vec<Value> = WINDOW
        .iter()
        .rev()
        .chain(&["2025-09", "2025-08"])
        .map(|date| json!({ "date": date, "stop-and-search": ["avon-and-somerset"] }))
        .collect();
    serve(
        server,
        "/api/crimes-street-dates",
        json_body(&Value::Array(dates)),
    )
    .await;
    for month in WINDOW {
        serve_month(server, month, json_body(&burglaries(month, 3))).await;
    }
}

async fn serve_month(server: &MockServer, month: &str, response: ResponseTemplate) {
    Mock::given(method("GET"))
        .and(path(CRIME_PATH))
        .and(query_param("date", month))
        .respond_with(response)
        .mount(server)
        .await;
}

fn burglaries(month: &str, n: usize) -> Value {
    let burglary = json!({
        "category": "burglary",
        "location_type": "Force",
        "location": { "latitude": "51.381", "street": { "id": 1, "name": "On or near Guinea Lane" }, "longitude": "-2.358" },
        "context": "",
        "outcome_status": null,
        "persistent_id": "",
        "id": 1,
        "location_subtype": "",
        "month": month,
    });
    Value::Array(vec![burglary; n])
}

/// How a test's reports differ from production's.
#[derive(Default)]
struct Setup {
    /// The cache, e.g. with a source's TTL capped.
    cache: Option<Cache>,
    /// The report deadline, in place of the engine's 6 s.
    deadline: Option<Duration>,
    /// How long postcodes are kept, in place of 30 days.
    postcode_ttl: Option<Duration>,
}

/// Every registered source and postcodes.io, as `serve` builds them, with
/// their upstreams on `server`.
fn reports(server: &MockServer) -> Reports {
    reports_with(server, Setup::default())
}

fn reports_with(server: &MockServer, setup: Setup) -> Reports {
    let base = Url::parse(&server.uri()).unwrap();
    let config = SourcesConfig {
        postcodes_url: Some(base.clone()),
        overrides: Overrides {
            planning_url: Some(base.clone()),
            flood_live_url: Some(base.clone()),
            flood_risk_url: Some(base.clone()),
            police_url: Some(base),
            // A cold report in milliseconds, not the 4 s the real pace takes.
            police_rate_limit: Some(RateLimit::per_second(1_000)),
        },
        ..SourcesConfig::default()
    };
    let cache = setup.cache.unwrap_or_else(|| Cache::builder().build());
    let mut builder = Engine::builder(cache.clone());
    if let Some(deadline) = setup.deadline {
        builder = builder.deadline(deadline);
    }
    let engine = register(builder, &config).unwrap().build().unwrap();
    let mut geocoder = Geocoder::new(cache, &config).unwrap();
    if let Some(ttl) = setup.postcode_ttl {
        geocoder = geocoder.with_ttl(ttl);
    }
    Reports::new(engine, geocoder)
}

fn app(reports: &Reports) -> Router {
    router(
        AppState::new(None).with_reports(reports.clone()),
        &Config::default(),
    )
}

// --- the client side -------------------------------------------------------------

async fn get(reports: &Reports, uri: &str) -> Response<Body> {
    app(reports)
        .oneshot(Request::get(uri).body(Body::empty()).unwrap())
        .await
        .unwrap()
}

async fn body(response: Response<Body>) -> Value {
    let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    serde_json::from_slice(&bytes).unwrap()
}

async fn problem(response: Response<Body>, status: StatusCode) -> String {
    assert_eq!(response.status(), status);
    assert_eq!(response.headers()[header::CONTENT_TYPE], PROBLEM_JSON);
    body(response).await["type"]
        .as_str()
        .unwrap()
        .trim_start_matches("urn:undercroft:problem:")
        .to_owned()
}

fn card<'a>(report: &'a Value, id: &str) -> &'a Value {
    report["cards"]
        .as_array()
        .unwrap()
        .iter()
        .find(|card| card["id"] == id)
        .unwrap_or_else(|| panic!("no {id} card in {report:#}"))
}

/// The report with what changes from run to run replaced: when it was
/// generated and retrieved (or the warnings fetched), and the current year in
/// the attributions.
fn stable(mut report: Value) -> Value {
    fn walk(value: &mut Value) {
        match value {
            Value::Object(fields) => {
                for (key, field) in fields.iter_mut() {
                    match key.as_str() {
                        "generated_at" | "retrieved_at" | "warnings_as_of" => {
                            *field = json!("[timestamp]");
                        }
                        _ => walk(field),
                    }
                }
            }
            Value::Array(items) => items.iter_mut().for_each(walk),
            _ => {}
        }
    }
    walk(&mut report);
    let year = OffsetDateTime::now_utc().year().to_string();
    for attribution in report["attributions"].as_array_mut().unwrap() {
        if let Some(Value::String(text)) = attribution.get_mut("text") {
            *text = text.replace(&year, "[year]");
        }
    }
    report
}

async fn requests_to(server: &MockServer, prefix: &str) -> usize {
    server
        .received_requests()
        .await
        .unwrap()
        .iter()
        .filter(|request| request.url.path().starts_with(prefix))
        .count()
}

/// How many times the police were asked for `month`.
async fn asked_for(server: &MockServer, month: &str) -> usize {
    let needle = format!("date={month}");
    server
        .received_requests()
        .await
        .unwrap()
        .iter()
        .filter(|request| {
            request.url.path() == CRIME_PATH && request.url.query().unwrap_or("").contains(&needle)
        })
        .count()
}

// --- reports ---------------------------------------------------------------------

#[tokio::test]
async fn a_report_for_bath_has_a_card_from_every_source() {
    let server = MockServer::start().await;
    serve_postcode(&server).await;
    serve_sources(&server).await;
    let reports = reports(&server);

    let response = get(&reports, "/v1/report?postcode=ba1%201ln").await;

    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers()[header::CONTENT_TYPE], "application/json");
    let report = body(response).await;
    assert_eq!(report["query"], json!({ "postcode": "BA1 1LN" }));
    assert_eq!(report["jurisdiction"]["country"], "ENGLAND");
    assert_eq!(card(&report, "flood.live")["severity"], "RED");
    assert_eq!(card(&report, "crime.street")["severity"], "INFO");
    for card in report["cards"].as_array().unwrap() {
        assert_ne!(card["severity"], "UNAVAILABLE", "{card:#}");
    }
    insta::assert_json_snapshot!(stable(report));
}

#[tokio::test]
async fn a_report_is_served_again_from_the_cache() {
    let server = MockServer::start().await;
    serve_postcode(&server).await;
    serve_sources(&server).await;
    let reports = reports(&server);

    let first = body(get(&reports, "/v1/report?postcode=BA1%201LN").await).await;
    let asked = server.received_requests().await.unwrap().len();
    let second = body(get(&reports, "/v1/report?postcode=BA11LN").await).await;

    assert_eq!(server.received_requests().await.unwrap().len(), asked);
    assert_eq!(second["generated_at"], first["generated_at"]);
    for card in first["cards"].as_array().unwrap() {
        assert_eq!(card["provenance"]["cached"], false, "{card:#}");
    }
    for card in second["cards"].as_array().unwrap() {
        assert_eq!(card["provenance"]["cached"], true, "{card:#}");
        assert_eq!(card["provenance"]["stale"], false, "{card:#}");
    }
    // Apart from the cached flags, the very same report, retrieval times included.
    let mut as_live = second.clone();
    for card in as_live["cards"].as_array_mut().unwrap() {
        card["provenance"]["cached"] = json!(false);
    }
    assert_eq!(as_live, first);
}

#[tokio::test]
async fn a_report_with_a_failed_source_is_returned_but_not_cached() {
    let server = MockServer::start().await;
    serve_postcode(&server).await;
    // Police answer 503 for one month, before the mocks that would answer it.
    serve_month(&server, "2026-09", ResponseTemplate::new(503)).await;
    serve_sources(&server).await;
    let reports = reports(&server);

    let response = get(&reports, "/v1/report?postcode=BA1%201LN").await;

    assert_eq!(response.status(), StatusCode::OK);
    let report = body(response).await;
    let crime = card(&report, "crime.street");
    assert_eq!(crime["severity"], "UNAVAILABLE", "{crime:#}");
    assert_eq!(crime["unavailable_reason"], "UPSTREAM_ERROR");
    assert_eq!(card(&report, "flood.live")["severity"], "RED");

    let floods = requests_to(&server, "/id/floods").await;
    let failed_month = asked_for(&server, "2026-09").await;
    get(&reports, "/v1/report?postcode=BA1%201LN").await;
    assert!(
        asked_for(&server, "2026-09").await > failed_month,
        "the report was assembled again, asking the police again"
    );
    assert_eq!(
        requests_to(&server, "/id/floods").await,
        floods,
        "the sources' own caches still answer"
    );
    assert_eq!(
        requests_to(&server, "/postcodes").await,
        1,
        "the geocode is cached too"
    );
}

#[tokio::test]
async fn a_report_expires_with_its_shortest_source_ttl() {
    let server = MockServer::start().await;
    serve_postcode(&server).await;
    serve_sources(&server).await;
    // Live flood warnings, the shortest-lived source, last 1 s here.
    let cache = Cache::builder()
        .max_ttl(SourceId::EaFloodWarnings, Duration::from_secs(1))
        .build();
    let reports = reports_with(
        &server,
        Setup {
            cache: Some(cache),
            ..Setup::default()
        },
    );
    let generated = |report: &Value| report["generated_at"].clone();

    let first = body(get(&reports, "/v1/report?postcode=BA1%201LN").await).await;
    let again = body(get(&reports, "/v1/report?postcode=BA1%201LN").await).await;
    assert_eq!(
        generated(&again),
        generated(&first),
        "served from the cache"
    );
    assert_eq!(requests_to(&server, "/id/floods").await, 1);

    tokio::time::sleep(Duration::from_millis(1_200)).await;
    let later = body(get(&reports, "/v1/report?postcode=BA1%201LN").await).await;

    assert_ne!(generated(&later), generated(&first), "assembled again");
    assert_eq!(requests_to(&server, "/id/floods").await, 2);
    // The longer-lived sources answered from their own caches.
    assert_eq!(card(&later, "flood.zone")["provenance"]["cached"], true);
    assert_eq!(card(&later, "flood.live")["provenance"]["cached"], false);
}

#[tokio::test]
async fn the_uprn_is_part_of_the_key_and_a_stale_geocode_is_not_cached() {
    let server = MockServer::start().await;
    // postcodes.io answers once, then fails.
    Mock::given(path("/postcodes/BA11LN"))
        .respond_with(ResponseTemplate::new(200).set_body_raw(BATH, "application/json"))
        .up_to_n_times(1)
        .with_priority(1)
        .mount(&server)
        .await;
    Mock::given(path("/postcodes/BA11LN"))
        .respond_with(ResponseTemplate::new(503))
        .with_priority(2)
        .mount(&server)
        .await;
    serve_sources(&server).await;
    // Postcode records expire at once, so the next lookup asks again.
    let reports = reports_with(
        &server,
        Setup {
            postcode_ttl: Some(Duration::ZERO),
            ..Setup::default()
        },
    );
    let generated = |report: &Value| report["generated_at"].clone();
    let with_uprn = "/v1/report?postcode=BA1%201LN&uprn=100121112345";

    let plain = body(get(&reports, "/v1/report?postcode=BA1%201LN").await).await;
    let first = body(get(&reports, with_uprn).await).await;
    let second = body(get(&reports, with_uprn).await).await;

    // Another key: assembled, not the plain report from the cache.
    assert_eq!(first["query"]["uprn"], "100121112345");
    assert_ne!(generated(&first), generated(&plain));
    // Built on a stale geocode (postcodes.io failed), so not cached either.
    assert_ne!(generated(&second), generated(&first));
    // The plain report is still cached under its own key.
    let plain_again = body(get(&reports, "/v1/report?postcode=BA1%201LN").await).await;
    assert_eq!(generated(&plain_again), generated(&plain));
}

#[tokio::test]
async fn a_slow_source_still_answers_within_the_deadline_and_is_not_cached() {
    let server = MockServer::start().await;
    serve_postcode(&server).await;
    // One month of crime hangs; everything else answers at once.
    serve_month(
        &server,
        "2026-09",
        json_body(&burglaries("2026-09", 3)).set_delay(Duration::from_secs(30)),
    )
    .await;
    serve_sources(&server).await;
    let reports = reports_with(
        &server,
        Setup {
            deadline: Some(Duration::from_secs(1)),
            ..Setup::default()
        },
    );

    let started = std::time::Instant::now();
    let response = get(&reports, "/v1/report?postcode=BA1%201LN").await;
    let took = started.elapsed();

    assert_eq!(response.status(), StatusCode::OK);
    assert!(took < Duration::from_millis(1_500), "{took:?}");
    let first = body(response).await;
    assert_eq!(card(&first, "flood.live")["severity"], "RED");
    let crime = card(&first, "crime.street");
    assert!(
        crime["severity"] == "UNAVAILABLE" || crime["details"]["period"]["months_covered"] == 11,
        "{crime:#}"
    );

    // Crime was incomplete, so the next request assembles the report again.
    let second = body(get(&reports, "/v1/report?postcode=BA1%201LN").await).await;
    assert_ne!(second["generated_at"], first["generated_at"]);
}

// --- geocoding failures ---------------------------------------------------------

#[tokio::test]
async fn an_unknown_postcode_is_404() {
    let server = MockServer::start().await;
    serve(
        &server,
        "/postcodes/ZZ11ZZ",
        ResponseTemplate::new(404).set_body_raw(
            r#"{"status":404,"error":"Postcode not found"}"#,
            "application/json",
        ),
    )
    .await;
    serve(
        &server,
        "/terminated_postcodes/ZZ11ZZ",
        ResponseTemplate::new(404).set_body_raw(
            r#"{"status":404,"error":"Terminated postcode not found"}"#,
            "application/json",
        ),
    )
    .await;

    let response = get(&reports(&server), "/v1/report?postcode=ZZ1%201ZZ").await;

    assert_eq!(
        problem(response, StatusCode::NOT_FOUND).await,
        "postcode-not-found"
    );
}

#[tokio::test]
async fn a_crown_dependency_postcode_is_422_without_asking_postcodes_io() {
    let server = MockServer::start().await;

    let response = get(&reports(&server), "/v1/report?postcode=JE2%203AB").await;

    assert_eq!(
        problem(response, StatusCode::UNPROCESSABLE_ENTITY).await,
        "unsupported-territory"
    );
    assert!(server.received_requests().await.unwrap().is_empty());
}

#[tokio::test]
async fn postcodes_io_failing_is_503() {
    let server = MockServer::start().await;
    serve(&server, "/postcodes/BA11LN", ResponseTemplate::new(500)).await;

    let response = get(&reports(&server), "/v1/report?postcode=BA1%201LN").await;

    assert_eq!(
        problem(response, StatusCode::SERVICE_UNAVAILABLE).await,
        "geocoder-unavailable"
    );
}

#[tokio::test]
async fn postcodes_io_too_slow_is_504() {
    let server = MockServer::start().await;
    Mock::given(path_regex("^/postcodes/"))
        .respond_with(ResponseTemplate::new(200).set_delay(Duration::from_secs(30)))
        .mount(&server)
        .await;
    let reports = reports_with(
        &server,
        Setup {
            deadline: Some(Duration::from_millis(300)),
            ..Setup::default()
        },
    );

    let response = get(&reports, "/v1/report?postcode=BA1%201LN").await;

    assert_eq!(
        problem(response, StatusCode::GATEWAY_TIMEOUT).await,
        "timeout"
    );
}

#[tokio::test]
async fn a_malformed_query_is_422() {
    let server = MockServer::start().await;
    let reports = reports(&server);

    for (uri, slug) in [
        ("/v1/report", "invalid-postcode"),
        ("/v1/report?postcode=", "invalid-postcode"),
        ("/v1/report?postcode=NOPE", "invalid-postcode"),
        ("/v1/report?postcode=BA1%201LN&uprn=abc", "invalid-uprn"),
    ] {
        let response = get(&reports, uri).await;
        assert_eq!(
            problem(response, StatusCode::UNPROCESSABLE_ENTITY).await,
            slug,
            "{uri}"
        );
    }
    assert!(server.received_requests().await.unwrap().is_empty());
}

// --- sources -------------------------------------------------------------------

#[tokio::test]
async fn sources_lists_postcodes_io_then_every_source_with_its_circuit() {
    let server = MockServer::start().await;

    let response = get(&reports(&server), "/v1/sources").await;

    assert_eq!(response.status(), StatusCode::OK);
    let sources = body(response).await["sources"].as_array().unwrap().clone();
    let ids: Vec<&str> = sources
        .iter()
        .map(|source| source["id"].as_str().unwrap())
        .collect();
    assert_eq!(
        ids,
        [
            "POSTCODES_IO",
            "PLANNING_DATA",
            "EA_FLOOD_WARNINGS",
            "EA_FLOOD_RISK",
            "POLICE_UK"
        ]
    );
    for source in &sources {
        assert_eq!(source["circuit"], "CLOSED", "{source:#}");
        assert_ne!(source["attributions"], json!([]), "{source:#}");
    }
    let ttl = |id: &str| {
        sources.iter().find(|source| source["id"] == id).unwrap()["ttl_seconds"]
            .as_u64()
            .unwrap()
    };
    assert_eq!(ttl("EA_FLOOD_WARNINGS"), 15 * 60);
    assert_eq!(ttl("POSTCODES_IO"), 30 * 24 * 60 * 60);
}
