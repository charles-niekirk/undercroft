//! `GET /v1/report` and `GET /v1/sources` end to end: the router, the
//! geocoder, the engine and every source, with each upstream on one wiremock
//! server.

mod common;

use std::time::Duration;

use axum::{
    body::Body,
    http::{Request, Response, StatusCode, header},
};
use common::{
    Events, Setup, UprnRow, body, card, get, load_radon, load_uprns, reports_from, stable,
};
use serde_json::{Value, json};
use sqlx::PgPool;
use time::OffsetDateTime;
use tower::ServiceExt as _;
use undercroft_api::{AppState, Config, PROBLEM_JSON, Reports, keys, router};
use undercroft_cache::{Cache, Clock};
use undercroft_sources::{Overrides, SourcesConfig, broadband::OfcomKey, epc::EpcToken};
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

/// Ofcom's broadband coverage for the postcode (the proxy's path).
/// The Coal Authority's two reporting-area layers.
const COAL_PATHS: [&str; 2] = [
    "/DevelopmentHighRiskArea/FeatureServer/0/query",
    "/DevelopmentLowRiskArea/FeatureServer/0/query",
];
const OFCOM_PATH: &str = "/broadband/coverage/BA11LN";
const NOISE_ROAD_PATH: &str = "/spatialdata/road-noise-all-metrics-england-round-4/wcs";
const NOISE_RAIL_PATH: &str = "/spatialdata/noise-data/wcs";
const EA_LANDFILL_PATH: &str = "/geoservices/datasets/7a955570-d465-11e4-a37c-f0def148f590/ogc/features/v1/collections/Historic_Landfill_Sites/items";
const EA_RESERVOIR_PATHS: [&str; 2] = [
    "/geoservices/datasets/d81646cf-37e5-4e71-bbcf-b7d5b9ca3a1c/wfs",
    "/geoservices/datasets/c66ee97f-49d2-454e-9a19-d48a47bd22ad/wfs",
];
const EA_EROSION_PATHS: [&str; 4] = [
    "/geoservices/datasets/9fede91f-5acd-4fd2-9bd8-98153fa3c2ff/ogc/features/v1/collections/NCERM_SMP_2055_0CC/items",
    "/geoservices/datasets/9fede91f-5acd-4fd2-9bd8-98153fa3c2ff/ogc/features/v1/collections/NCERM_SMP_2105_0CC/items",
    "/geoservices/datasets/9fede91f-5acd-4fd2-9bd8-98153fa3c2ff/ogc/features/v1/collections/NCERM_NFI_2055_0CC/items",
    "/geoservices/datasets/9fede91f-5acd-4fd2-9bd8-98153fa3c2ff/ogc/features/v1/collections/NCERM_NFI_2105_0CC/items",
];

/// HM Land Registry's SPARQL endpoint.
const PRICE_PAID_PATH: &str = "/landregistry/query";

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
/// Nothing is mapped near Bath's centre that the EA extras would find.
async fn serve_ea_environment(server: &MockServer, empty: &Value) {
    for collection in [EA_LANDFILL_PATH].into_iter().chain(EA_EROSION_PATHS) {
        serve(
            server,
            collection,
            ResponseTemplate::new(200).set_body_raw(empty.to_string(), "application/geo+json"),
        )
        .await;
    }
    for path in EA_RESERVOIR_PATHS {
        serve(
            server,
            path,
            ResponseTemplate::new(200).set_body_raw(empty.to_string(), "application/json"),
        )
        .await;
    }
}

/// Answers a noise request as the service does: a grid of every cell whose
/// centre lies in the requested window, none of them with a modelled level.
struct QuietNoise;

impl wiremock::Respond for QuietNoise {
    #[allow(clippy::cast_possible_truncation)]
    fn respond(&self, request: &wiremock::Request) -> ResponseTemplate {
        let subset = |axis: &str| -> (f64, f64) {
            let value = request
                .url
                .query_pairs()
                .find_map(|(key, value)| {
                    (key == "subset" && value.starts_with(axis)).then(|| value.into_owned())
                })
                .unwrap();
            let (low, high) = value[axis.len() + 1..value.len() - 1]
                .split_once(',')
                .unwrap();
            (low.parse().unwrap(), high.parse().unwrap())
        };
        let (east, north) = (subset("E"), subset("N"));
        // Cell (i, j) is centred (82650 + 10 i, 657600 - 10 j).
        let columns = (
            ((east.0 - 82_650.0) / 10.0).floor() as i64 + 1,
            ((east.1 - 82_650.0) / 10.0).ceil() as i64 - 1,
        );
        let rows = (
            ((657_600.0 - north.1) / 10.0).floor() as i64 + 1,
            ((657_600.0 - north.0) / 10.0).ceil() as i64 - 1,
        );
        let cells = usize::try_from((columns.1 - columns.0 + 1) * (rows.1 - rows.0 + 1)).unwrap();
        let body = format!(
            "<gml:RectifiedGridCoverage><gml:limits><gml:GridEnvelope>\
             <gml:low>{} {}</gml:low><gml:high>{} {}</gml:high></gml:GridEnvelope></gml:limits>\
             <gml:origin><gml:Point><gml:pos>82650.0 657600.0</gml:pos></gml:Point></gml:origin>\
             <gml:offsetVector>10.0 0.0</gml:offsetVector>\
             <gml:offsetVector>0.0 -10.0</gml:offsetVector>\
             <swe:nilValues><swe:NilValues><swe:nilValue>-96.0</swe:nilValue></swe:NilValues>\
             </swe:nilValues><tupleList>{}</tupleList></gml:RectifiedGridCoverage>",
            columns.0,
            rows.0,
            columns.1,
            rows.1,
            vec!["0.0"; cells].join(" ")
        );
        ResponseTemplate::new(200).set_body_raw(body, "application/gml+xml")
    }
}

/// Nothing is modelled near the point by either noise service.
async fn serve_noise(server: &MockServer) {
    for service in [NOISE_ROAD_PATH, NOISE_RAIL_PATH] {
        Mock::given(method("GET"))
            .and(path(service))
            .respond_with(QuietNoise)
            .mount(server)
            .await;
    }
}

/// PlanIt's nearest applications to Bath's centre: two made-up ones.
async fn serve_planit(server: &MockServer) {
    let record = |uid: &str, metres_north: f64, size: &str, state: &str| {
        json!({
            "uid": uid,
            "area_name": "Exampleton",
            "address": "1 Example Street Exampleton EX1 1AA",
            "description": "Erection of a rear extension",
            "app_size": size,
            "app_state": state,
            "start_date": "2026-06-01",
            "decided_date": null,
            "location": {"type": "Point", "coordinates": [-2.36, 51.38 + metres_north / 111_000.0]},
            "url": "https://council.example/applications/1",
            "link": "https://planit.example/planapplic/1/",
        })
    };
    serve(
        server,
        "/api/applics/json",
        json_body(&json!({
            "from": 0, "to": 1, "total": 2, "secs_taken": 0.1,
            "records": [
                record("26/00001/FUL", 120.0, "Small", "Permitted"),
                record("26/00002/FUL", 310.0, "Small", "Undecided"),
            ],
        })),
    )
    .await;
}

#[allow(clippy::too_many_lines)]
async fn serve_sources(server: &MockServer) {
    serve_planit(server).await;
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

    serve_ea_environment(server, &empty).await;
    serve_noise(server).await;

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

    // Two made-up addresses: the building the UPRN tests ask about has
    // Ultrafast, the other has only Superfast.
    serve(
        server,
        OFCOM_PATH,
        json_body(&json!({
            "PostCode": "BA11LN",
            "Count": 2,
            "Availability": [
                ofcom_row(BUILDING, (19, 1), None, Some((1800, 220))),
                ofcom_row(999_000_000_002, (19, 1), Some((80, 20)), None),
            ],
        })),
    )
    .await;

    // Outside the coal mining reporting area: neither layer holds the point.
    for layer in COAL_PATHS {
        serve(
            server,
            layer,
            json_body(&json!({ "objectIdFieldName": "FID", "features": [] })),
        )
        .await;
    }

    // No recorded sale.
    serve(
        server,
        PRICE_PAID_PATH,
        ResponseTemplate::new(200).set_body_raw(
            json!({ "head": { "vars": [] }, "results": { "bindings": [] } }).to_string(),
            "application/sparql-results+json",
        ),
    )
    .await;
}

/// One made-up row of Ofcom's coverage: speeds are (down, up) in Mbit/s, and
/// a tier that is not available is `-1`, as Ofcom writes it.
fn ofcom_row(
    uprn: u64,
    basic: (i64, i64),
    superfast: Option<(i64, i64)>,
    ultrafast: Option<(i64, i64)>,
) -> Value {
    let tier = |t: Option<(i64, i64)>| t.unwrap_or((-1, -1));
    let (sf, uf) = (tier(superfast), tier(ultrafast));
    let best = [basic, sf, uf].into_iter().max().unwrap();
    json!({
        "UPRN": uprn,
        "AddressShortDescription": "1, MADE UP ROAD",
        "PostCode": "BA11LN",
        "MaxBbPredictedDown": basic.0, "MaxBbPredictedUp": basic.1,
        "MaxSfbbPredictedDown": sf.0, "MaxSfbbPredictedUp": sf.1,
        "MaxUfbbPredictedDown": uf.0, "MaxUfbbPredictedUp": uf.1,
        "MaxPredictedDown": best.0, "MaxPredictedUp": best.1,
    })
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
            police_url: Some(base.clone()),
            // A cold report in milliseconds, not the 4 s the real pace takes.
            police_rate_limit: Some(RateLimit::per_second(1_000)),
            epc_url: Some(base.clone()),
            // Certificates are judged against this day, so the fixtures'
            // ages (and the snapshots) do not change as time passes.
            epc_today: Some(time::macros::date!(2026 - 12 - 08)),
            price_paid_url: Some(base.join(PRICE_PAID_PATH).unwrap()),
            ofcom_url: Some(base.clone()),
            coal_url: Some(base.clone()),
            ea_environment_url: Some(base.clone()),
            nrw_flood_url: Some(base.clone()),
            sepa_flood_url: Some(base.clone()),
            noise_url: Some(base.clone()),
            planit_url: Some(base.clone()),
            london_datahub_url: Some(base.clone()),
        },
        // Both opt-in sources on, so every source answers.
        enable_planit: true,
        enable_london_datahub: true,
        epc_token: Some(EpcToken::new("test-token").unwrap()),
        ofcom_key: Some(OfcomKey::new("test-key").unwrap()),
        ..SourcesConfig::default()
    };
    reports_from(&config, setup)
}

// --- the client side -------------------------------------------------------------

async fn problem(response: Response<Body>, status: StatusCode) -> String {
    assert_eq!(response.status(), status);
    assert_eq!(response.headers()[header::CONTENT_TYPE], PROBLEM_JSON);
    body(response).await["type"]
        .as_str()
        .unwrap()
        .trim_start_matches("urn:undercroft:problem:")
        .to_owned()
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
    // Postcode precision: rated by the worst of the postcode's addresses.
    let broadband = card(&report, "broadband.coverage");
    assert_eq!(broadband["severity"], "AMBER", "{broadband:#}");
    assert_eq!(broadband["provenance"]["match_type"], "POSTCODE_MATCH");
    let attributions = report["attributions"].to_string();
    assert!(
        attributions.contains("Powered by Ofcom API"),
        "{attributions}"
    );
    assert!(
        attributions.contains("does not necessarily mean"),
        "{attributions}"
    );
    // Ofcom was asked for the compact postcode, with the key in its header
    // and nowhere in the report.
    let asked = server.received_requests().await.unwrap();
    let ofcom = asked.iter().find(|r| r.url.path() == OFCOM_PATH).unwrap();
    assert_eq!(ofcom.headers["ocp-apim-subscription-key"], "test-key");
    assert!(!report.to_string().contains("test-key"));
    for card in report["cards"].as_array().unwrap() {
        if card["id"] == "epc.certificate" {
            // A postcode-only report has no property to match a certificate to.
            assert_eq!(card["unavailable_reason"], "NO_PROPERTY_MATCH", "{card:#}");
        } else if card["id"] == "ground.radon" || card["id"] == "deprivation.index" {
            // These reports have no database to read the radon atlas or the
            // indices of deprivation from.
            assert_eq!(card["unavailable_reason"], "NOT_CONFIGURED", "{card:#}");
        } else {
            assert_ne!(card["severity"], "UNAVAILABLE", "{card:#}");
        }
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
    // Every card but EPC's, which has no property to match, and radon's and
    // deprivation's, which have no database to read: none of them has
    // provenance.
    let rated = |report: &Value| -> Vec<Value> {
        report["cards"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|card| card["severity"] != "UNAVAILABLE")
            .cloned()
            .collect()
    };
    assert_eq!(
        rated(&first).len(),
        first["cards"].as_array().unwrap().len() - 3
    );
    for card in rated(&first) {
        assert_eq!(card["provenance"]["cached"], false, "{card:#}");
    }
    for card in rated(&second) {
        assert_eq!(card["provenance"]["cached"], true, "{card:#}");
        assert_eq!(card["provenance"]["stale"], false, "{card:#}");
    }
    // Apart from the cached flags, the very same report, retrieval times included.
    let mut as_live = second.clone();
    for card in as_live["cards"].as_array_mut().unwrap() {
        if card["severity"] != "UNAVAILABLE" {
            card["provenance"]["cached"] = json!(false);
        }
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
    // Live flood warnings, the shortest-lived source, last 15 minutes.
    let clock = Clock::manual(OffsetDateTime::now_utc());
    let reports = reports_with(
        &server,
        Setup {
            cache: Some(Cache::builder().clock(clock.clone()).build()),
            ..Setup::default()
        },
    );
    let generated = |report: &Value| report["generated_at"].clone();

    let first = body(get(&reports, "/v1/report?postcode=BA1%201LN").await).await;
    clock.advance(Duration::from_secs(15 * 60 - 1));
    let again = body(get(&reports, "/v1/report?postcode=BA1%201LN").await).await;
    assert_eq!(
        generated(&again),
        generated(&first),
        "served from the cache"
    );
    assert_eq!(requests_to(&server, "/id/floods").await, 1);

    clock.advance(Duration::from_secs(1));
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
    // The latest month of crime hangs; everything else answers at once.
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

// --- streaming ------------------------------------------------------------------

const STREAM: &str = "/v1/report/stream?postcode=BA1%201LN";

async fn stream(reports: &Reports, uri: &str) -> Events {
    let response = get(reports, uri).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response.headers()[header::CONTENT_TYPE],
        "text/event-stream"
    );
    // So a proxy such as nginx passes each event on as it comes.
    assert_eq!(response.headers()["x-accel-buffering"], "no");
    Events::read(response).await
}

#[tokio::test]
async fn a_stream_adds_up_to_the_report_v1_report_gives() {
    let server = MockServer::start().await;
    serve_postcode(&server).await;
    serve_sources(&server).await;
    // Two deployments, each with its own caches, so both build it live.
    let plain = body(get(&reports(&server), "/v1/report?postcode=BA1%201LN").await).await;
    let events = stream(&reports(&server), STREAM).await;

    // Every card once (no source here sends an id twice), then the summary.
    let streamed = events.report();
    assert_eq!(
        events.cards().len(),
        plain["cards"].as_array().unwrap().len()
    );
    // Alike but for the times each was fetched and assembled.
    assert_eq!(stable(streamed), stable(plain.clone()));
    assert_eq!(events.summary()["summary"], plain["summary"]);
    assert_eq!(events.summary()["attributions"], plain["attributions"]);
    for card in events.cards() {
        if card["severity"] != "UNAVAILABLE" {
            assert_eq!(card["provenance"]["cached"], false, "{card:#}");
        }
    }
}

#[tokio::test]
async fn a_streamed_report_is_cached_for_v1_report_and_streams_again_at_once() {
    let server = MockServer::start().await;
    serve_postcode(&server).await;
    serve_sources(&server).await;
    let reports = reports(&server);

    let live = stream(&reports, STREAM).await.report();
    let asked = server.received_requests().await.unwrap().len();
    let cached = body(get(&reports, "/v1/report?postcode=BA11LN").await).await;
    let again = stream(&reports, "/v1/report/stream?postcode=ba1+1ln").await;

    assert_eq!(server.received_requests().await.unwrap().len(), asked);
    assert_eq!(cached["generated_at"], live["generated_at"]);
    assert_eq!(again.report(), cached);
    // From the cache: in the report's order.
    let order: Vec<_> = again
        .cards()
        .iter()
        .map(|card| card["id"].clone())
        .collect();
    assert_eq!(
        Value::Array(order),
        again.summary()["card_ids"],
        "a cached report is sent in order"
    );
    for card in again.cards() {
        if card["severity"] != "UNAVAILABLE" {
            assert_eq!(card["provenance"]["cached"], true, "{card:#}");
        }
    }
}

#[tokio::test]
async fn a_report_cached_by_v1_report_streams_at_once() {
    let server = MockServer::start().await;
    serve_postcode(&server).await;
    serve_sources(&server).await;
    let reports = reports(&server);

    body(get(&reports, "/v1/report?postcode=BA1%201LN").await).await;
    let asked = server.received_requests().await.unwrap().len();
    let cached = body(get(&reports, "/v1/report?postcode=BA1%201LN").await).await;
    let events = stream(&reports, STREAM).await;

    assert_eq!(server.received_requests().await.unwrap().len(), asked);
    assert_eq!(events.report(), cached);
}

#[tokio::test]
async fn a_stream_with_a_failed_source_is_not_cached() {
    let server = MockServer::start().await;
    serve_postcode(&server).await;
    serve_month(&server, "2026-09", ResponseTemplate::new(503)).await;
    serve_sources(&server).await;
    let reports = reports(&server);

    let first = stream(&reports, STREAM).await.report();
    let crime = card(&first, "crime.street");
    assert_eq!(crime["unavailable_reason"], "UPSTREAM_ERROR", "{crime:#}");
    let failed_month = asked_for(&server, "2026-09").await;
    let second = body(get(&reports, "/v1/report?postcode=BA1%201LN").await).await;

    assert_ne!(second["generated_at"], first["generated_at"]);
    assert!(asked_for(&server, "2026-09").await > failed_month);
}

#[tokio::test]
async fn a_source_past_the_deadline_gets_its_card_before_the_summary() {
    let server = MockServer::start().await;
    serve_postcode(&server).await;
    // The latest month of crime hangs; everything else answers at once.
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
    )
    .with_stream_keep_alive(Duration::from_millis(100));

    let started = std::time::Instant::now();
    let events = stream(&reports, STREAM).await;
    let took = started.elapsed();

    assert!(took < Duration::from_millis(1_500), "{took:?}");
    assert!(events.comments > 0, "keep-alives while crime ran");
    let report = events.report();
    // The hung month is the latest, which crime cannot do without, so it
    // has nothing to show by the deadline: the engine's stand-in.
    let crime = card(&report, "crime.street");
    assert_eq!(crime["severity"], "UNAVAILABLE", "{crime:#}");
    assert_eq!(crime["unavailable_reason"], "TIMEOUT", "{crime:#}");
    // The first cards came long before the slow one.
    let first = events.cards()[0]["id"].clone();
    assert_ne!(first, "crime.street");

    // Crime was incomplete, so nothing was cached.
    let again = stream(&reports, STREAM).await;
    assert_ne!(
        again.summary()["generated_at"],
        events.summary()["generated_at"]
    );
}

#[tokio::test]
async fn a_client_leaving_cancels_nothing_another_report_waits_on() {
    let server = MockServer::start().await;
    serve_postcode(&server).await;
    serve_month(
        &server,
        "2026-09",
        json_body(&burglaries("2026-09", 3)).set_delay(Duration::from_millis(800)),
    )
    .await;
    serve_sources(&server).await;
    let reports = reports(&server);

    // The stream starts the slow fetch, then its client goes away.
    let response = get(&reports, STREAM).await;
    assert_eq!(response.status(), StatusCode::OK);
    tokio::time::sleep(Duration::from_millis(200)).await;
    let waiting = tokio::spawn({
        let reports = reports.clone();
        async move { body(get(&reports, "/v1/report?postcode=BA1%201LN").await).await }
    });
    tokio::time::sleep(Duration::from_millis(200)).await;
    drop(response);

    let report = waiting.await.unwrap();
    let crime = card(&report, "crime.street");
    assert_eq!(
        crime["details"]["period"]["months_covered"], 12,
        "{crime:#}"
    );
    assert_eq!(asked_for(&server, "2026-09").await, 1, "one shared fetch");
}

#[tokio::test]
async fn a_stream_that_cannot_geocode_is_a_problem_not_a_stream() {
    let server = MockServer::start().await;
    serve(&server, "/postcodes/BA11LN", ResponseTemplate::new(500)).await;
    let reports = reports(&server);

    let response = get(&reports, STREAM).await;
    assert_eq!(
        problem(response, StatusCode::SERVICE_UNAVAILABLE).await,
        "geocoder-unavailable"
    );
    let response = get(&reports, "/v1/report/stream?postcode=NOPE").await;
    assert_eq!(
        problem(response, StatusCode::UNPROCESSABLE_ENTITY).await,
        "invalid-postcode"
    );
}

// This belongs with the key tests in auth.rs, but there it made
// `the_http_span_names_the_route_for_admitted_and_refused_keys` flaky (2 runs
// in 25): a stream's spans, in another test of the same binary, race that
// test's thread-local subscriber for the callsites' cached interest.
// `tracing::callsite::rebuild_interest_cache()` after `set_default` did not
// help (still 2 in 40), so it lives here, in a binary that captures no spans.
#[sqlx::test(migrations = "../../migrations")]
async fn a_stream_needs_a_key_and_is_one_request_against_its_rate(pool: PgPool) {
    let server = MockServer::start().await;
    serve_postcode(&server).await;
    serve_sources(&server).await;
    let rate = std::num::NonZeroU32::new(1);
    let (key, _) = keys::create(&pool, "one a minute", rate).await.unwrap();
    // As production runs: `UNDERCROFT_REQUIRE_API_KEY` unset.
    let app = router(
        AppState::new(Some(pool)).with_reports(reports(&server)),
        &Config::from_lookup(|_| None).unwrap(),
    );
    let call = |authorization: Option<String>| {
        let mut request = Request::get(STREAM);
        if let Some(value) = authorization {
            request = request.header(header::AUTHORIZATION, value);
        }
        app.clone().oneshot(request.body(Body::empty()).unwrap())
    };
    let authorization = format!("Bearer {}", key.expose().as_str());

    let refused = call(None).await.unwrap();
    assert_eq!(refused.status(), StatusCode::UNAUTHORIZED);
    let streamed = call(Some(authorization.clone())).await.unwrap();
    assert_eq!(streamed.status(), StatusCode::OK);
    Events::read(streamed).await.summary();
    // One stream was one request: the key's one a minute is spent.
    let limited = call(Some(authorization)).await.unwrap();
    assert_eq!(limited.status(), StatusCode::TOO_MANY_REQUESTS);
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
            "POLICE_UK",
            "EPC",
            "HMLR_PRICE_PAID",
            "OFCOM_BROADBAND",
            "COAL_AUTHORITY",
            "RADON",
            "EA_ENVIRONMENT",
            "DEFRA_NOISE",
            "PLANIT",
            "DEPRIVATION",
            "NRW_FLOOD",
            "SEPA_FLOOD",
        ]
    );
    for source in &sources {
        if source["id"] == "RADON" || source["id"] == "DEPRIVATION" {
            // It reads our own database, so has no upstream to break.
            assert_eq!(source["circuit"], Value::Null, "{source:#}");
        } else {
            assert_eq!(source["circuit"], "CLOSED", "{source:#}");
        }
        assert_ne!(source["attributions"], json!([]), "{source:#}");
    }
    let ttl = |id: &str| {
        sources.iter().find(|source| source["id"] == id).unwrap()["ttl_seconds"]
            .as_u64()
            .unwrap()
    };
    assert_eq!(ttl("EA_FLOOD_WARNINGS"), 15 * 60);
    assert_eq!(ttl("POSTCODES_IO"), 30 * 24 * 60 * 60);
    assert_eq!(ttl("HMLR_PRICE_PAID"), 7 * 24 * 60 * 60);
}

// --- building precision (?uprn=) --------------------------------------------------

/// A building in BA1 1LN, about a kilometre from the postcode's centre so
/// that a request made at either point is told apart. The UPRNs are made up.
const BUILDING: u64 = 900_000_000_001;
const BUILDING_LAT: &str = "51.3900000";
const BUILDING_LON: &str = "-2.3700000";
/// In BA1 1LN by ONSUD, with no OS Open UPRN point.
const NO_POINT: u64 = 900_000_000_002;
/// In ONSUD under another postcode.
const ELSEWHERE: u64 = 900_000_000_003;
/// In OS Open UPRN only.
const UNLISTED: u64 = 900_000_000_004;
/// In neither.
const UNKNOWN: u64 = 900_000_000_099;

async fn load_bath(pool: &PgPool) {
    let point = Some((BUILDING_LAT, BUILDING_LON, "374330.00", "165740.00"));
    load_uprns(
        pool,
        &[
            UprnRow {
                uprn: BUILDING,
                postcode: Some("BA1 1LN"),
                lsoa21: "E01014371",
                point,
            },
            UprnRow {
                uprn: NO_POINT,
                postcode: Some("BA1 1LN"),
                lsoa21: "E01014370",
                point: None,
            },
            UprnRow {
                uprn: ELSEWHERE,
                postcode: Some("BA2 2AA"),
                lsoa21: "E01014400",
                point,
            },
            UprnRow {
                uprn: UNLISTED,
                postcode: None,
                lsoa21: "",
                point,
            },
        ],
    )
    .await;
}

/// The latest certificate the register has for `BUILDING`, made up.
async fn serve_certificate(server: &MockServer) {
    Mock::given(method("GET"))
        .and(path("/api/domestic/search"))
        .and(query_param("uprn", "900000000001"))
        .respond_with(json_body(&json!({
            "data": [{
                "certificateNumber": "1111-1111-1111-1111-0009",
                "addressLine1": "1 Example Street",
                "postcode": "BA1 1LN",
                "currentEnergyEfficiencyBand": "E",
                "registrationDate": "2021-06-01",
                "uprn": BUILDING,
            }],
            "pagination": { "totalRecords": 1, "currentPage": 1, "totalPages": 1,
                            "nextPage": null, "prevPage": null, "pageSize": 5000 },
        })))
        .mount(server)
        .await;
    // Its full record, for the energy and fabric catches.
    Mock::given(method("GET"))
        .and(path("/api/certificate"))
        .and(query_param(
            "certificate_number",
            "1111-1111-1111-1111-0009",
        ))
        .respond_with(json_body(&json!({ "data": {
            "uprn": BUILDING, "uprn_source": "Energy Assessor",
            "address_line_1": "1 Example Street", "postcode": "BA1 1LN",
            "current_energy_efficiency_band": "E",
            "registration_date": "2021-06-01",
            "walls": [{ "description": "Solid brick, as built, no insulation (assumed)" }],
        }})))
        .mount(server)
        .await;
}

async fn bath_with_uprns(server: &MockServer, pool: &PgPool) -> Reports {
    serve_postcode(server).await;
    serve_sources(server).await;
    serve_certificate(server).await;
    reports_with(
        server,
        Setup {
            uprns: Some(pool.clone()),
            ..Setup::default()
        },
    )
}

/// Every request a source made, as `path?query`, leaving out postcodes.io.
async fn source_requests(server: &MockServer) -> Vec<String> {
    server
        .received_requests()
        .await
        .unwrap()
        .iter()
        .filter(|request| !request.url.path().starts_with("/postcodes/"))
        .map(|request| {
            format!(
                "{}?{}",
                request.url.path(),
                request.url.query().unwrap_or_default()
            )
        })
        .collect()
}

#[sqlx::test(migrations = "../../migrations")]
async fn a_uprn_in_the_postcode_puts_every_source_at_the_building(pool: PgPool) {
    load_bath(&pool).await;
    let server = MockServer::start().await;
    let reports = bath_with_uprns(&server, &pool).await;

    let response = get(&reports, "/v1/report?postcode=BA1%201LN&uprn=900000000001").await;

    assert_eq!(response.status(), StatusCode::OK);
    let report = body(response).await;
    assert_eq!(report["precision"], "BUILDING_UPRN");
    assert!(report.get("precision_note").is_none(), "{report:#}");
    assert_eq!(
        report["coordinates"],
        json!({
            "wgs84": { "latitude": 51.39, "longitude": -2.37 },
            "bng": { "easting": 374_330.0, "northing": 165_740.0 },
        })
    );

    // Every point-based source asked about the building, none about the
    // postcode's centre (51.38115, -2.357863).
    let requests = source_requests(&server).await;
    for prefix in ["/entity.json", "/id/floods", "/geoservices/", CRIME_PATH] {
        let asked: Vec<_> = requests.iter().filter(|r| r.starts_with(prefix)).collect();
        assert!(!asked.is_empty(), "{prefix}: {requests:#?}");
        for request in asked {
            if request.starts_with("/id/floods?") || request.starts_with("/api/crimes-street-dates")
            {
                continue;
            }
            assert!(request.contains("51.39"), "{request}");
            assert!(!request.contains("51.381"), "{request}");
        }
    }
    // No card speaks of the postcode's centre.
    for card in report["cards"].as_array().unwrap() {
        assert!(!card.to_string().contains("postcode's centre"), "{card:#}");
    }
    let epc = card(&report, "epc.certificate");
    assert_eq!(epc["severity"], "INFO", "{epc:#}");
    assert_eq!(epc["details"]["band"], "E");
    assert!(!epc.to_string().contains("Example Street"), "{epc:#}");
    // Band E with uninsulated solid walls is a catch, at the building.
    let walls = card(&report, "epc.solid-walls");
    assert_eq!(walls["severity"], "RED", "{walls:#}");
    assert_eq!(walls["provenance"]["match_type"], "UPRN_MATCH");
    assert_eq!(card(&report, "epc.rental-minimum")["severity"], "AMBER");
    // Ofcom's row for the building itself, not the postcode's worst.
    let broadband = card(&report, "broadband.coverage");
    assert_eq!(broadband["severity"], "CLEAR", "{broadband:#}");
    assert_eq!(broadband["provenance"]["match_type"], "UPRN_MATCH");
    assert_eq!(broadband["details"]["tier"], "Ultrafast");
    assert!(!report.to_string().contains("Example Street"), "{report:#}");
    let attributions = report["attributions"].to_string();
    for owed in [
        "Contains OS data",
        "Office for National Statistics",
        "Royal Mail",
    ] {
        assert!(attributions.contains(owed), "{owed}: {attributions}");
    }
    insta::assert_json_snapshot!(stable(report));
}

#[sqlx::test(migrations = "../../migrations")]
async fn radon_is_read_from_the_loaded_atlas_at_the_building(pool: PgPool) {
    load_bath(&pool).await;
    // The building (374330, 165740) is in the 374/165 km square.
    load_radon(&pool, &[(374, 165, 5), (373, 165, 1), (375, 165, 2)]).await;
    let server = MockServer::start().await;
    let reports = bath_with_uprns(&server, &pool).await;

    let response = get(&reports, "/v1/report?postcode=BA1%201LN&uprn=900000000001").await;

    assert_eq!(response.status(), StatusCode::OK);
    let report = body(response).await;
    let radon = card(&report, "ground.radon");
    assert_eq!(radon["severity"], "AMBER", "{radon:#}");
    assert_eq!(radon["details"]["radon_class"], 5);
    assert_eq!(radon["provenance"]["match_type"], "CONTAINED_IN_POLYGON");
    let attributions = report["attributions"].to_string();
    assert!(
        attributions.contains("British Geological Survey"),
        "{attributions}"
    );
}

/// The report's cards with every `cached` flag cleared.
fn uncached(report: &Value) -> Value {
    let mut cards = report["cards"].clone();
    for card in cards.as_array_mut().unwrap() {
        card["provenance"]["cached"] = json!(false);
    }
    cards
}

#[sqlx::test(migrations = "../../migrations")]
async fn a_uprn_that_cannot_be_placed_in_the_postcode_falls_back_to_its_centre(pool: PgPool) {
    load_bath(&pool).await;
    let server = MockServer::start().await;
    let reports = bath_with_uprns(&server, &pool).await;
    let plain = body(get(&reports, "/v1/report?postcode=BA1%201LN").await).await;

    for (uprn, reason) in [
        (NO_POINT, "UPRN_NOT_FOUND"),
        (UNKNOWN, "UPRN_NOT_FOUND"),
        (ELSEWHERE, "UPRN_NOT_IN_POSTCODE"),
        (UNLISTED, "UPRN_NOT_IN_POSTCODE"),
    ] {
        let uri = format!("/v1/report?postcode=BA1%201LN&uprn={uprn}");
        let response = get(&reports, &uri).await;
        assert_eq!(response.status(), StatusCode::OK, "{uprn}");
        let report = body(response).await;

        assert_eq!(report["query"]["uprn"], uprn.to_string());
        assert_eq!(report["precision"], "POSTCODE_CENTROID_ONLY", "{uprn}");
        assert_eq!(report["precision_note"]["reason"], reason, "{uprn}");
        assert_eq!(report["coordinates"], plain["coordinates"], "{uprn}");
        // The same cards as the postcode's own report (read from the cache
        // it warmed): EPC has no property, and says why the UPRN was not
        // used rather than asking for one.
        let (mut cards, mut plain_cards) = (uncached(&report), uncached(&plain));
        for cards in [&mut cards, &mut plain_cards] {
            for card in cards.as_array_mut().unwrap() {
                if card["id"] == "epc.certificate" {
                    card["summary"] = Value::Null;
                }
                // Broadband says that the chosen property was not used.
                if card["id"] == "broadband.coverage" {
                    card["summary"] = Value::Null;
                    card["details"]["property_match"] = Value::Null;
                }
            }
        }
        assert!(cards == plain_cards, "{uprn}");
        let summary = card(&report, "epc.certificate")["summary"].to_string();
        assert!(
            summary.contains("See the report's precision note"),
            "{summary}"
        );
        let broadband = card(&report, "broadband.coverage");
        assert_eq!(broadband["details"]["property_match"], "uprn_not_used");
        assert_eq!(broadband["severity"], "AMBER", "{broadband:#}");
        assert_eq!(report["attributions"], plain["attributions"], "{uprn}");
    }
    // The building in another postcode was never asked about.
    let requests = source_requests(&server).await;
    assert!(
        requests.iter().all(|r| !r.contains("51.39")),
        "{requests:#?}"
    );
}

#[sqlx::test(migrations = "../../migrations")]
async fn a_picker_on_a_cold_postcode_leaves_the_register_to_reports(pool: PgPool) {
    load_bath(&pool).await;
    let server = MockServer::start().await;
    let reports = bath_with_uprns(&server, &pool).await;
    // 40 addresses, each with a UPRN of its own and a certificate saying the
    // assessor gave it: more than the picker reads, and more than its share
    // of the register's rate limit lets it read at once.
    let flats: Vec<Value> = (1..=40_u64)
        .map(|n| {
            json!({
                "certificateNumber": format!("2222-2222-2222-2222-{n:04}"),
                "addressLine1": format!("Flat {n}"),
                "addressLine2": "1 Example Street",
                "postcode": "BA1 1LN",
                "currentEnergyEfficiencyBand": "C",
                "registrationDate": "2024-01-02",
                "uprn": 900_000_000_100 + n,
            })
        })
        .collect();
    Mock::given(method("GET"))
        .and(path("/api/domestic/search"))
        .and(query_param("postcode", "BA1 1LN"))
        .respond_with(json_body(&json!({
            "data": flats,
            "pagination": { "totalRecords": 40, "currentPage": 1, "totalPages": 1,
                            "nextPage": null, "prevPage": null, "pageSize": 5000 },
        })))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/certificate"))
        .respond_with(json_body(&json!({ "data": {
            "uprn": 900_000_000_101_u64, "uprn_source": "Energy Assessor",
            "address_line_1": "Flat 1", "postcode": "BA1 1LN",
            "registration_date": "2024-01-02",
        }})))
        .mount(&server)
        .await;

    let (listing, report) = tokio::join!(
        async { body(get(&reports, "/v1/postcodes/BA11LN/addresses").await).await },
        async {
            body(get(&reports, "/v1/report?postcode=BA1%201LN&uprn=900000000001").await).await
        },
    );

    // The report's own lookup landed.
    let epc = card(&report, "epc.certificate");
    assert_eq!(epc["severity"], "INFO", "{epc:#}");
    assert_eq!(epc["details"]["band"], "E");

    // The picker read at most its burst of 10 (and the odd token refilled
    // meanwhile), never the 30 it would like, let alone all 40.
    let requests = server.received_requests().await.unwrap();
    let read = requests
        .iter()
        // The picker's reads, not the report's own (1111-…).
        .filter(|r| r.url.path() == "/api/certificate" && r.url.query().is_some_and(|q| q.contains("2222")))
        .count();
    let budget = undercroft_sources::epc::PICKER_BUDGET.burst().get() as usize;
    assert!((budget..=budget + 2).contains(&read), "{read}");
    let assessor = listing["addresses"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|a| a["uprn_confidence"] == "ASSESSOR")
        .count();
    assert_eq!(assessor, read);
    let unchecked = &listing["sources"][0]["uprn_confidence_unchecked"];
    assert_eq!(unchecked["over_limit"], 10, "{unchecked}");
    assert_eq!(unchecked["rate_limited"], 30 - read, "{unchecked}");
    assert_eq!(unchecked["failed"], 0, "{unchecked}");
    assert_eq!(unchecked["out_of_time"], 0, "{unchecked}");
}

#[sqlx::test(migrations = "../../migrations")]
async fn before_the_uprn_datasets_are_loaded_a_uprn_cannot_be_checked(pool: PgPool) {
    let server = MockServer::start().await;
    let reports = bath_with_uprns(&server, &pool).await;

    let uri = "/v1/report?postcode=BA1%201LN&uprn=900000000001";
    let report = body(get(&reports, uri).await).await;

    assert_eq!(report["precision"], "POSTCODE_CENTROID_ONLY");
    assert_eq!(
        report["precision_note"]["reason"],
        "UPRN_LOOKUP_UNAVAILABLE"
    );
    let epc = card(&report, "epc.certificate");
    assert_eq!(epc["unavailable_reason"], "NO_PROPERTY_MATCH");
    // The UPRN was given: the card says why it was not used, not "choose".
    let summary = epc["summary"].as_str().unwrap();
    assert!(!summary.contains("Choose"), "{summary}");
    assert!(summary.contains("could not be checked"), "{summary}");

    // Not cached: once the datasets load, the next request is at the
    // building.
    load_bath(&pool).await;
    let loaded = body(get(&reports, uri).await).await;
    assert_eq!(loaded["precision"], "BUILDING_UPRN", "{loaded:#}");
}

#[sqlx::test(migrations = "../../migrations")]
async fn a_dataset_without_its_attribution_is_not_used(pool: PgPool) {
    load_bath(&pool).await;
    sqlx::query("DELETE FROM datasets WHERE name = 'onsud'")
        .execute(&pool)
        .await
        .unwrap();
    let server = MockServer::start().await;
    let reports = bath_with_uprns(&server, &pool).await;

    let report = body(get(&reports, "/v1/report?postcode=BA1%201LN&uprn=900000000001").await).await;

    assert_eq!(report["precision"], "POSTCODE_CENTROID_ONLY");
    assert_eq!(
        report["precision_note"]["reason"],
        "UPRN_LOOKUP_UNAVAILABLE"
    );
}

#[sqlx::test(migrations = "../../migrations")]
async fn a_failed_uprn_lookup_is_not_cached(pool: PgPool) {
    load_bath(&pool).await;
    let server = MockServer::start().await;
    let reports = bath_with_uprns(&server, &pool).await;
    pool.close().await;
    let uri = "/v1/report?postcode=BA1%201LN&uprn=900000000001";

    let first = body(get(&reports, uri).await).await;
    let second = body(get(&reports, uri).await).await;

    assert_eq!(first["precision_note"]["reason"], "UPRN_LOOKUP_UNAVAILABLE");
    assert_ne!(first["generated_at"], second["generated_at"]);
}

// --- saved reports --------------------------------------------------------------

const DAY: Duration = Duration::from_hours(24);

/// The app with a database for saved reports, in open mode.
fn app_with_db(reports: &Reports, pool: &PgPool) -> axum::Router {
    router(
        AppState::new(Some(pool.clone())).with_reports(reports.clone()),
        &Config {
            require_api_key: false,
            ..Config::default()
        },
    )
}

async fn call(
    app: &axum::Router,
    request: axum::http::request::Builder,
    body: Option<&Value>,
) -> Response<Body> {
    let request = match body {
        Some(body) => request
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(body.to_string())),
        None => request.body(Body::empty()),
    };
    app.clone().oneshot(request.unwrap()).await.unwrap()
}

async fn save(app: &axum::Router, query: &Value) -> Value {
    let response = call(app, Request::post("/v1/reports"), Some(query)).await;
    assert_eq!(response.status(), StatusCode::CREATED);
    assert_eq!(
        response.headers()[header::CACHE_CONTROL],
        "private, no-store"
    );
    let location = response.headers()[header::LOCATION]
        .to_str()
        .unwrap()
        .to_owned();
    let saved = body(response).await;
    assert_eq!(
        location,
        format!("/v1/reports/{}", saved["id"].as_str().unwrap())
    );
    saved
}

async fn fetch(app: &axum::Router, id: &str) -> Response<Body> {
    call(app, Request::get(format!("/v1/reports/{id}")), None).await
}

fn rfc3339(at: OffsetDateTime) -> Value {
    json!(
        at.format(&time::format_description::well_known::Rfc3339)
            .unwrap()
    )
}

async fn saved_rows(pool: &PgPool) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM saved_reports")
        .fetch_one(pool)
        .await
        .unwrap()
}

#[sqlx::test(migrations = "../../migrations")]
async fn a_saved_report_comes_back_exactly_as_saved(pool: PgPool) {
    load_bath(&pool).await;
    let server = MockServer::start().await;
    serve_postcode(&server).await;
    serve_sources(&server).await;
    serve_certificate(&server).await;
    let start = OffsetDateTime::now_utc().replace_nanosecond(0).unwrap();
    let clock = Clock::manual(start);
    let reports = reports_with(
        &server,
        Setup {
            cache: Some(Cache::builder().clock(clock.clone()).build()),
            uprns: Some(pool.clone()),
            ..Setup::default()
        },
    );
    let app = app_with_db(&reports, &pool);
    let query = json!({ "postcode": "ba1 1ln", "uprn": BUILDING.to_string() });

    let saved = save(&app, &query).await;

    let id = saved["id"].as_str().unwrap();
    assert!(id.starts_with("rpt_") && id.len() == 52, "{id}");
    assert!(!id.contains("BA1") && !id.contains(&BUILDING.to_string()));
    assert_eq!(saved["saved_at"], rfc3339(start));
    // Every card was fetched now. The cache keeps Ofcom's data 14 days
    // (its 7-day TTL and the 7-day stale window), so the snapshot does too.
    assert_eq!(saved["expires_at"], rfc3339(start + 14 * DAY));
    // The report as /v1/report gave it: live, at the building, with EPC.
    let report = &saved["report"];
    assert_eq!(report["precision"], "BUILDING_UPRN");
    assert_eq!(
        card(report, "epc.certificate")["provenance"]["cached"],
        false
    );
    let served = body(get(&reports, "/v1/report?postcode=BA1%201LN&uprn=900000000001").await).await;
    assert_eq!(served["generated_at"], report["generated_at"]);

    // Ten days on, it is still the very same report.
    clock.advance(10 * DAY);
    let response = fetch(&app, id).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response.headers()[header::CACHE_CONTROL],
        "private, no-store"
    );
    assert_eq!(body(response).await, saved);
}

#[sqlx::test(migrations = "../../migrations")]
async fn a_saved_report_expires_with_its_oldest_restricted_data_then_is_purged(pool: PgPool) {
    load_bath(&pool).await;
    let server = MockServer::start().await;
    serve_postcode(&server).await;
    serve_sources(&server).await;
    serve_certificate(&server).await;
    let start = OffsetDateTime::now_utc().replace_nanosecond(0).unwrap();
    let clock = Clock::manual(start);
    let reports = reports_with(
        &server,
        Setup {
            cache: Some(Cache::builder().clock(clock.clone()).build()),
            uprns: Some(pool.clone()),
            ..Setup::default()
        },
    );
    let app = app_with_db(&reports, &pool);
    let query = json!({ "postcode": "BA1 1LN", "uprn": BUILDING.to_string() });

    // The EPC register is read now and cached for 30 days; twenty days
    // later a report is saved with that cached certificate in it.
    body(get(&reports, "/v1/report?postcode=BA1%201LN&uprn=900000000001").await).await;
    clock.advance(20 * DAY);
    let saved = save(&app, &query).await;
    let id = saved["id"].as_str().unwrap();
    let epc = card(&saved["report"], "epc.certificate");
    assert_eq!(epc["provenance"]["retrieved_at"], rfc3339(start), "{epc:#}");
    assert_eq!(epc["provenance"]["cached"], true);
    // Ofcom's 7-day TTL had run out, so its data is fresh and good for 14
    // days more: EPC's runs out first, 30 days after it was fetched.
    let ofcom = card(&saved["report"], "broadband.coverage");
    assert_eq!(ofcom["provenance"]["cached"], false, "{ofcom:#}");
    assert_eq!(saved["expires_at"], rfc3339(start + 30 * DAY));

    // A report saved now, with nothing restricted cached, lasts longer.
    let other = save(&app, &json!({ "postcode": "BA1 1LN" })).await;
    let other_id = other["id"].as_str().unwrap();
    assert_ne!(other_id, id);

    clock.advance(9 * DAY + Duration::from_secs(86_399));
    assert_eq!(fetch(&app, id).await.status(), StatusCode::OK);
    clock.advance(Duration::from_secs(1));
    let expired = fetch(&app, id).await;
    let never = fetch(&app, &format!("rpt_{}", "0".repeat(48))).await;
    let malformed = fetch(&app, "1").await;
    // All alike: nothing says which ever existed.
    let expired = body(expired).await;
    assert_eq!(
        expired["type"],
        "urn:undercroft:problem:saved-report-not-found"
    );
    assert_eq!(body(never).await, expired);
    assert_eq!(body(malformed).await, expired);
    assert_eq!(fetch(&app, other_id).await.status(), StatusCode::OK);

    // Hidden, not yet deleted; the purge deletes it and only it.
    assert_eq!(saved_rows(&pool).await, 2);
    let deleted = undercroft_api::saved::purge_expired(&pool, clock.now())
        .await
        .unwrap();
    assert_eq!(deleted, 1);
    assert_eq!(saved_rows(&pool).await, 1);
    assert_eq!(fetch(&app, other_id).await.status(), StatusCode::OK);
}

/// A report app over a manual clock, with the building's UPRNs loaded.
async fn clocked_app(
    pool: &PgPool,
    server: &MockServer,
    start: OffsetDateTime,
) -> (Clock, axum::Router) {
    load_bath(pool).await;
    serve_postcode(server).await;
    serve_sources(server).await;
    serve_certificate(server).await;
    let clock = Clock::manual(start);
    let reports = reports_with(
        server,
        Setup {
            cache: Some(Cache::builder().clock(clock.clone()).build()),
            uprns: Some(pool.clone()),
            ..Setup::default()
        },
    );
    let app = app_with_db(&reports, pool);
    (clock, app)
}

#[sqlx::test(migrations = "../../migrations")]
async fn a_snapshot_keeps_ofcom_data_14_days_from_when_it_was_fetched(pool: PgPool) {
    let server = MockServer::start().await;
    let start = OffsetDateTime::now_utc().replace_nanosecond(0).unwrap();
    let (clock, app) = clocked_app(&pool, &server, start).await;
    let query = json!({ "postcode": "BA1 1LN", "uprn": BUILDING.to_string() });

    // Everything is cached now. Eight days on, Ofcom's 7-day TTL has run
    // out and it is fetched afresh; EPC's certificate is still cached.
    call(
        &app,
        Request::get("/v1/report?postcode=BA1%201LN&uprn=900000000001"),
        None,
    )
    .await;
    clock.advance(8 * DAY);
    let saved = save(&app, &query).await;
    let id = saved["id"].as_str().unwrap();

    let ofcom = card(&saved["report"], "broadband.coverage");
    assert_eq!(ofcom["provenance"]["cached"], false, "{ofcom:#}");
    let fetched = start + 8 * DAY;
    assert_eq!(ofcom["provenance"]["retrieved_at"], rfc3339(fetched));
    let epc = card(&saved["report"], "epc.certificate");
    assert_eq!(epc["provenance"]["retrieved_at"], rfc3339(start));
    // Ofcom's 14 days run out before EPC's 30.
    assert_eq!(saved["expires_at"], rfc3339(fetched + 14 * DAY));

    clock.advance(13 * DAY + Duration::from_secs(86_399));
    assert_eq!(fetch(&app, id).await.status(), StatusCode::OK);
    clock.advance(Duration::from_secs(1));
    assert_eq!(fetch(&app, id).await.status(), StatusCode::NOT_FOUND);
}

#[sqlx::test(migrations = "../../migrations")]
async fn a_snapshot_with_under_an_hour_to_live_is_refused_until_its_data_is_fetched_again(
    pool: PgPool,
) {
    let server = MockServer::start().await;
    let start = OffsetDateTime::now_utc().replace_nanosecond(0).unwrap();
    let (clock, app) = clocked_app(&pool, &server, start).await;
    let query = json!({ "postcode": "BA1 1LN", "uprn": BUILDING.to_string() });

    // EPC's certificate is cached now, and may be kept 30 days.
    call(
        &app,
        Request::get("/v1/report?postcode=BA1%201LN&uprn=900000000001"),
        None,
    )
    .await;

    // With an hour of it left, a snapshot is still saved, for that hour.
    clock.advance(29 * DAY + Duration::from_hours(23));
    let saved = save(&app, &query).await;
    assert_eq!(saved["expires_at"], rfc3339(start + 30 * DAY));

    // A second later it would live under the hour: refused, never stored.
    clock.advance(Duration::from_secs(1));
    let refused = call(&app, Request::post("/v1/reports"), Some(&query)).await;
    assert_eq!(refused.headers()[header::RETRY_AFTER], "3600");
    assert_eq!(
        problem(refused, StatusCode::SERVICE_UNAVAILABLE).await,
        "report-expiring"
    );
    assert_eq!(saved_rows(&pool).await, 1);

    // After the Retry-After the certificate is read again, and saving works.
    clock.advance(Duration::from_secs(3_600));
    let again = save(&app, &query).await;
    let epc = card(&again["report"], "epc.certificate");
    assert_eq!(epc["provenance"]["cached"], false, "{epc:#}");
    // Ofcom's data, fetched for the first save, now runs out first.
    let first_save = start + 30 * DAY - Duration::from_hours(1);
    let ofcom = card(&again["report"], "broadband.coverage");
    assert_eq!(ofcom["provenance"]["retrieved_at"], rfc3339(first_save));
    assert_eq!(again["expires_at"], rfc3339(first_save + 14 * DAY));
}

#[sqlx::test(migrations = "../../migrations")]
async fn a_saved_report_records_the_key_that_saved_it(pool: PgPool) {
    let server = MockServer::start().await;
    serve_postcode(&server).await;
    serve_sources(&server).await;
    let reports = reports(&server);
    let (key, record) = keys::create(&pool, "saver", None).await.unwrap();
    let keyed = router(
        AppState::new(Some(pool.clone())).with_reports(reports.clone()),
        &Config::from_lookup(|_| None).unwrap(),
    );
    let query = json!({ "postcode": "BA1 1LN" });

    let response = call(
        &keyed,
        Request::post("/v1/reports").header(
            header::AUTHORIZATION,
            format!("Bearer {}", key.expose().as_str()),
        ),
        Some(&query),
    )
    .await;
    assert_eq!(response.status(), StatusCode::CREATED);
    // In open mode there is no key to record.
    save(&app_with_db(&reports, &pool), &query).await;

    let mut savers: Vec<Option<String>> = sqlx::query_scalar(
        "SELECT k.public_id FROM saved_reports s LEFT JOIN api_keys k ON k.id = s.saved_by",
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    savers.sort();
    assert_eq!(savers, [None, Some(record.public_id)]);
}

/// The app as production runs it (keys required), with each key allowed
/// `limit` unexpired saved reports.
fn keyed_app(reports: &Reports, pool: &PgPool, limit: &str) -> axum::Router {
    let config = Config::from_lookup(|name| {
        (name == "UNDERCROFT_SAVED_REPORTS_PER_KEY").then(|| limit.to_owned())
    })
    .unwrap();
    assert_eq!(config.saved_reports_per_key.to_string(), limit);
    router(
        AppState::new(Some(pool.clone())).with_reports(reports.clone()),
        &config,
    )
}

/// `POST /v1/reports` with `key`.
async fn save_with(app: &axum::Router, key: &keys::ApiKey, query: &Value) -> Response<Body> {
    call(
        app,
        Request::post("/v1/reports").header(
            header::AUTHORIZATION,
            format!("Bearer {}", key.expose().as_str()),
        ),
        Some(query),
    )
    .await
}

fn expires(saved: &Value) -> OffsetDateTime {
    OffsetDateTime::parse(
        saved["expires_at"].as_str().unwrap(),
        &time::format_description::well_known::Rfc3339,
    )
    .unwrap()
}

#[sqlx::test(migrations = "../../migrations")]
async fn a_key_past_its_saved_report_cap_is_refused_until_one_expires(pool: PgPool) {
    let server = MockServer::start().await;
    serve_postcode(&server).await;
    serve_sources(&server).await;
    let start = OffsetDateTime::now_utc().replace_nanosecond(0).unwrap();
    let clock = Clock::manual(start);
    let reports = reports_with(
        &server,
        Setup {
            cache: Some(Cache::builder().clock(clock.clone()).build()),
            ..Setup::default()
        },
    );
    let app = keyed_app(&reports, &pool, "2");
    let (key, _) = keys::create(&pool, "capped", None).await.unwrap();
    let (other, _) = keys::create(&pool, "other", None).await.unwrap();
    let query = json!({ "postcode": "BA1 1LN" });

    let mut held = Vec::new();
    for _ in 0..2 {
        let response = save_with(&app, &key, &query).await;
        assert_eq!(response.status(), StatusCode::CREATED);
        held.push(expires(&body(response).await));
        clock.advance(Duration::from_hours(1));
    }

    // The third is refused until the first of the two expires, and not stored.
    let refused = save_with(&app, &key, &query).await;
    let frees_at = *held.iter().min().unwrap();
    let wait = (frees_at - clock.now()).whole_seconds();
    assert!(wait > 0);
    assert_eq!(refused.headers()[header::RETRY_AFTER], wait.to_string());
    assert_eq!(refused.status(), StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(refused.headers()[header::CONTENT_TYPE], PROBLEM_JSON);
    let problem = body(refused).await;
    assert_eq!(problem["type"], "urn:undercroft:problem:saved-report-limit");
    assert!(
        problem["detail"].as_str().unwrap().contains(" 2 "),
        "{problem:#}"
    );
    assert_eq!(saved_rows(&pool).await, 2);

    // The cap is per key.
    let response = save_with(&app, &other, &query).await;
    assert_eq!(response.status(), StatusCode::CREATED);

    // Once one has expired it no longer counts, purged or not.
    clock.advance(Duration::from_secs(wait.unsigned_abs()));
    let response = save_with(&app, &key, &query).await;
    assert_eq!(response.status(), StatusCode::CREATED);
    assert_eq!(saved_rows(&pool).await, 4);
}

#[sqlx::test(migrations = "../../migrations")]
async fn a_lowered_cap_waits_for_enough_reports_to_expire(pool: PgPool) {
    let server = MockServer::start().await;
    serve_postcode(&server).await;
    serve_sources(&server).await;
    let app = keyed_app(&reports(&server), &pool, "1");
    let (key, record) = keys::create(&pool, "over", None).await.unwrap();
    let key_id: i64 = sqlx::query_scalar("SELECT id FROM api_keys WHERE public_id = $1")
        .bind(&record.public_id)
        .fetch_one(&pool)
        .await
        .unwrap();
    // Three live reports, saved under a higher cap, and one expired.
    let now = OffsetDateTime::now_utc().replace_nanosecond(0).unwrap();
    for (tag, expires) in [
        (1_u8, now + 3 * DAY),
        (2, now + DAY),
        (3, now + 2 * DAY),
        (4, now - DAY),
    ] {
        sqlx::query(
            "INSERT INTO saved_reports (id_hash, report, saved_at, expires_at, saved_by) \
             VALUES ($1, '{}', $2, $3, $4)",
        )
        .bind(vec![tag; 32])
        .bind(now - 5 * DAY)
        .bind(expires)
        .bind(key_id)
        .execute(&pool)
        .await
        .unwrap();
    }

    let refused = save_with(&app, &key, &json!({ "postcode": "BA1 1LN" })).await;

    // Three live under a cap of one: a place is free only once all three
    // have gone, the last three days from now (less the moments the request
    // took). The expired fourth is not counted.
    let wait: i64 = refused.headers()[header::RETRY_AFTER]
        .to_str()
        .unwrap()
        .parse()
        .unwrap();
    let three_days = (3 * DAY).as_secs().cast_signed();
    assert!((three_days - 60..=three_days).contains(&wait), "{wait}");
    assert_eq!(refused.status(), StatusCode::TOO_MANY_REQUESTS);
}

#[sqlx::test(migrations = "../../migrations")]
async fn saves_racing_for_a_keys_last_place_get_one_place(pool: PgPool) {
    let server = MockServer::start().await;
    serve_postcode(&server).await;
    serve_sources(&server).await;
    let reports = reports(&server);
    let app = keyed_app(&reports, &pool, "1");
    let (key, _) = keys::create(&pool, "racer", None).await.unwrap();
    let key = std::sync::Arc::new(key);
    // Cache the report first, so the saves arrive together.
    body(
        call(
            &app,
            Request::get("/v1/report?postcode=BA1%201LN").header(
                header::AUTHORIZATION,
                format!("Bearer {}", key.expose().as_str()),
            ),
            None,
        )
        .await,
    )
    .await;

    let mut saves = tokio::task::JoinSet::new();
    for _ in 0..6 {
        let (app, key) = (app.clone(), key.clone());
        saves.spawn(async move {
            save_with(&app, &key, &json!({ "postcode": "BA1 1LN" }))
                .await
                .status()
        });
    }
    let mut statuses = saves.join_all().await;
    statuses.sort();

    assert_eq!(
        statuses,
        [
            StatusCode::CREATED,
            StatusCode::TOO_MANY_REQUESTS,
            StatusCode::TOO_MANY_REQUESTS,
            StatusCode::TOO_MANY_REQUESTS,
            StatusCode::TOO_MANY_REQUESTS,
            StatusCode::TOO_MANY_REQUESTS,
        ]
    );
    assert_eq!(saved_rows(&pool).await, 1);
}

#[sqlx::test(migrations = "../../migrations")]
async fn open_mode_has_no_key_and_so_no_cap(pool: PgPool) {
    let server = MockServer::start().await;
    serve_postcode(&server).await;
    serve_sources(&server).await;
    let app = router(
        AppState::new(Some(pool.clone())).with_reports(reports(&server)),
        &Config {
            require_api_key: false,
            saved_reports_per_key: std::num::NonZeroU32::MIN,
            ..Config::default()
        },
    );

    for _ in 0..3 {
        save(&app, &json!({ "postcode": "BA1 1LN" })).await;
    }
    assert_eq!(saved_rows(&pool).await, 3);
}

#[sqlx::test(migrations = "../../migrations")]
async fn the_purge_deletes_every_expired_row(pool: PgPool) {
    let now = OffsetDateTime::now_utc().replace_nanosecond(0).unwrap();
    for (tag, expires) in [(1_u8, now - DAY), (2, now), (3, now + DAY)] {
        sqlx::query(
            "INSERT INTO saved_reports (id_hash, report, saved_at, expires_at) \
             VALUES ($1, '{}', $2, $3)",
        )
        .bind(vec![tag; 32])
        .bind(now - 30 * DAY)
        .bind(expires)
        .execute(&pool)
        .await
        .unwrap();
    }

    let deleted = undercroft_api::saved::purge_expired(&pool, now)
        .await
        .unwrap();

    assert_eq!(deleted, 2);
    let left: Vec<Vec<u8>> = sqlx::query_scalar("SELECT id_hash FROM saved_reports")
        .fetch_all(&pool)
        .await
        .unwrap();
    assert_eq!(left, [vec![3_u8; 32]]);
}

#[sqlx::test(migrations = "../../migrations")]
async fn saving_needs_a_key_and_any_key_can_fetch(pool: PgPool) {
    let server = MockServer::start().await;
    serve_postcode(&server).await;
    serve_sources(&server).await;
    let (saver, _) = keys::create(&pool, "saver", None).await.unwrap();
    let (reader, _) = keys::create(&pool, "reader", None).await.unwrap();
    // As production runs: `UNDERCROFT_REQUIRE_API_KEY` unset.
    let app = router(
        AppState::new(Some(pool.clone())).with_reports(reports(&server)),
        &Config::from_lookup(|_| None).unwrap(),
    );
    let bearer = |key: &keys::ApiKey| format!("Bearer {}", key.expose().as_str());
    let query = json!({ "postcode": "BA1 1LN" });

    let refused = call(&app, Request::post("/v1/reports"), Some(&query)).await;
    assert_eq!(refused.status(), StatusCode::UNAUTHORIZED);
    let saved = call(
        &app,
        Request::post("/v1/reports").header(header::AUTHORIZATION, bearer(&saver)),
        Some(&query),
    )
    .await;
    assert_eq!(saved.status(), StatusCode::CREATED);
    let uri = format!("/v1/reports/{}", body(saved).await["id"].as_str().unwrap());

    let refused = call(&app, Request::get(&uri), None).await;
    assert_eq!(refused.status(), StatusCode::UNAUTHORIZED);
    let fetched = call(
        &app,
        Request::get(&uri).header(header::AUTHORIZATION, bearer(&reader)),
        None,
    )
    .await;
    assert_eq!(fetched.status(), StatusCode::OK);
}

#[sqlx::test(migrations = "../../migrations")]
async fn a_bad_save_is_refused_before_any_report_is_built(pool: PgPool) {
    let server = MockServer::start().await;
    let reports = reports(&server);
    let app = app_with_db(&reports, &pool);

    let not_json = call(
        &app,
        Request::post("/v1/reports").header(header::CONTENT_TYPE, "application/json"),
        None,
    )
    .await;
    assert_eq!(
        problem(not_json, StatusCode::BAD_REQUEST).await,
        "invalid-body"
    );
    let no_postcode = call(&app, Request::post("/v1/reports"), Some(&json!({}))).await;
    assert_eq!(
        problem(no_postcode, StatusCode::UNPROCESSABLE_ENTITY).await,
        "invalid-postcode"
    );
    // No database: nowhere to save to.
    let response = call(
        &common::app(&reports),
        Request::post("/v1/reports"),
        Some(&json!({ "postcode": "BA1 1LN" })),
    )
    .await;
    assert_eq!(
        problem(response, StatusCode::SERVICE_UNAVAILABLE).await,
        "not-ready"
    );
    assert!(server.received_requests().await.unwrap().is_empty());
    assert_eq!(saved_rows(&pool).await, 0);
}
