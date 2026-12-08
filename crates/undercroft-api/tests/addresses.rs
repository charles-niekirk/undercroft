//! `GET /v1/postcodes/{postcode}/addresses`, the address picker, end to end:
//! postcodes.io and the EPC register on a mock server, OS Open UPRN and
//! ONSUD loaded into PostGIS by the real loaders. Every address, UPRN and
//! certificate here is made up.

mod common;

use axum::http::{StatusCode, header};
use common::{Setup, UprnRow, body, get, load_uprns, reports_from};
use serde_json::{Value, json};
use sqlx::PgPool;
use undercroft_api::Reports;
use undercroft_sources::{Overrides, SourcesConfig, epc::EpcToken};
use undercroft_upstream::Url;
use wiremock::{
    Mock, MockServer, ResponseTemplate,
    matchers::{method, path, query_param},
};

const SEARCH: &str = "/api/domestic/search";
const CERTIFICATE: &str = "/api/certificate";

fn postcode_record(postcode: &str, country: &str, lat: f64, lon: f64) -> Value {
    json!({ "status": 200, "result": {
        "postcode": postcode, "eastings": 375_191, "northings": 164_739, "country": country,
        "latitude": lat, "longitude": lon, "admin_district": "Example District",
        "codes": { "lsoa21": "E01014370" },
    }})
}

async fn serve_postcode(server: &MockServer, compact: &str, record: Value) {
    Mock::given(method("GET"))
        .and(path(format!("/postcodes/{compact}")))
        .respond_with(ResponseTemplate::new(200).set_body_json(record))
        .mount(server)
        .await;
}

fn config(server: &MockServer, token: bool) -> SourcesConfig {
    let base = Url::parse(&server.uri()).unwrap();
    SourcesConfig {
        postcodes_url: Some(base.clone()),
        overrides: Overrides {
            epc_url: Some(base),
            ..Overrides::default()
        },
        epc_token: token.then(|| EpcToken::new("test-token").unwrap()),
        ..SourcesConfig::default()
    }
}

fn reports(server: &MockServer, pool: Option<&PgPool>, token: bool) -> Reports {
    reports_from(
        &config(server, token),
        Setup {
            uprns: pool.cloned(),
            ..Setup::default()
        },
    )
}

fn summary(number: &str, uprn: Option<u64>, date: &str, flat: &str, band: &str) -> Value {
    json!({
        "certificateNumber": number,
        "addressLine1": flat,
        "addressLine2": "1 Example Street",
        "addressLine3": null,
        "addressLine4": null,
        "postTown": "EXAMPLETON",
        "postcode": "BA1 1LN",
        "council": "Example Council",
        "currentEnergyEfficiencyBand": band,
        "registrationDate": date,
        "uprn": uprn,
    })
}

async fn serve_search(server: &MockServer, data: Value) {
    let total = data.as_array().unwrap().len();
    Mock::given(method("GET"))
        .and(path(SEARCH))
        .and(query_param("postcode", "BA1 1LN"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "data": data,
            "pagination": { "totalRecords": total, "currentPage": 1, "totalPages": 1,
                            "nextPage": null, "prevPage": null, "pageSize": 5000 },
        })))
        .mount(server)
        .await;
}

async fn serve_certificate(server: &MockServer, number: &str, response: ResponseTemplate) {
    Mock::given(method("GET"))
        .and(path(CERTIFICATE))
        .and(query_param("certificate_number", number))
        .respond_with(response)
        .mount(server)
        .await;
}

fn certificate(uprn: u64, source: &str) -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_json(json!({ "data": {
        "uprn": uprn,
        "uprn_source": source,
        "address_line_1": "Flat 2",
        "postcode": "BA1 1LN",
        "registration_date": "2024-01-02",
    }}))
}

/// The register: six addresses in BA1 1LN, one with an older certificate.
async fn serve_register(server: &MockServer) {
    serve_search(
        server,
        json!([
            summary(
                "1111-1111-1111-1111-0001",
                Some(900_000_000_001),
                "2024-01-02",
                "Flat 2",
                "C"
            ),
            summary(
                "1111-1111-1111-1111-0002",
                Some(900_000_000_001),
                "2014-01-02",
                "Flat 2",
                "E"
            ),
            summary(
                "1111-1111-1111-1111-0003",
                Some(900_000_000_005),
                "2023-01-02",
                "Flat 10",
                "D"
            ),
            summary(
                "1111-1111-1111-1111-0004",
                Some(900_000_000_006),
                "2022-01-02",
                "Flat 1",
                "B"
            ),
            summary(
                "1111-1111-1111-1111-0005",
                Some(900_000_000_006),
                "2021-01-02",
                "Flat 3",
                "C"
            ),
            summary(
                "1111-1111-1111-1111-0006",
                None,
                "2020-01-02",
                "Flat 5",
                "F"
            ),
            summary(
                "1111-1111-1111-1111-0007",
                Some(900_000_000_007),
                "2019-01-02",
                "Flat 7",
                "G"
            ),
        ]),
    )
    .await;
    serve_certificate(
        server,
        "1111-1111-1111-1111-0001",
        certificate(900_000_000_001, "Energy Assessor"),
    )
    .await;
    serve_certificate(
        server,
        "1111-1111-1111-1111-0003",
        certificate(900_000_000_005, "Address Matched"),
    )
    .await;
    serve_certificate(
        server,
        "1111-1111-1111-1111-0007",
        ResponseTemplate::new(500),
    )
    .await;
}

async fn load_bath(pool: &PgPool) {
    load_uprns(
        pool,
        &[
            UprnRow {
                uprn: 900_000_000_001,
                postcode: Some("BA1 1LN"),
                lsoa21: "E01014370",
                point: Some(("51.3812000", "-2.3580000", "375170.00", "164745.00")),
            },
            UprnRow {
                uprn: 900_000_000_002,
                postcode: Some("BA1 1LN"),
                lsoa21: "E01014370",
                point: None,
            },
            UprnRow {
                uprn: 900_000_000_006,
                postcode: Some("BA1 1LN"),
                lsoa21: "E01014370",
                point: Some(("51.3813000", "-2.3581000", "375163.00", "164756.00")),
            },
            // Another postcode's, so not listed.
            UprnRow {
                uprn: 900_000_000_003,
                postcode: Some("BA2 2AA"),
                lsoa21: "E01014400",
                point: Some(("51.3700000", "-2.3500000", "375700.00", "163500.00")),
            },
        ],
    )
    .await;
}

async fn listing(reports: &Reports, postcode: &str) -> Value {
    let response = get(reports, &format!("/v1/postcodes/{postcode}/addresses")).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
    body(response).await
}

fn status(listing: &Value, source: &str) -> Value {
    listing["sources"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["source"] == source)
        .unwrap()
        .get("unavailable_reason")
        .cloned()
        .unwrap_or(Value::Null)
}

#[sqlx::test(migrations = "../../migrations")]
async fn the_register_and_onsud_are_merged_with_their_terms(pool: PgPool) {
    load_bath(&pool).await;
    let server = MockServer::start().await;
    serve_postcode(
        &server,
        "BA11LN",
        postcode_record("BA1 1LN", "England", 51.381_15, -2.357_863),
    )
    .await;
    serve_register(&server).await;

    let listing = listing(&reports(&server, Some(&pool), true), "ba11ln").await;

    assert_eq!(listing["postcode"], "BA1 1LN");
    assert_eq!(listing["country"], "ENGLAND");
    assert_eq!(listing["centre"]["wgs84"]["latitude"], 51.38115);
    for source in ["EPC", "ONSUD", "OS_OPEN_UPRN"] {
        assert_eq!(status(&listing, source), Value::Null, "{source}");
    }
    let point = |lat: f64, lon: f64, e: f64, n: f64| json!({ "wgs84": { "latitude": lat, "longitude": lon }, "bng": { "easting": e, "northing": n } });
    assert_eq!(
        listing["addresses"],
        json!([
            // Two flats under one UPRN: both listed, and neither trusted.
            { "uprn": "900000000006", "address": ["Flat 1", "1 Example Street"],
              "energy_band": "B", "uprn_confidence": "LOWER",
              "coordinates": point(51.3813, -2.3581, 375_163.0, 164_756.0),
              "precision": "BUILDING_UPRN" },
            // The latest of its two certificates; the assessor gave the UPRN.
            { "uprn": "900000000001", "address": ["Flat 2", "1 Example Street"],
              "energy_band": "C", "uprn_confidence": "ASSESSOR",
              "coordinates": point(51.3812, -2.358, 375_170.0, 164_745.0),
              "precision": "BUILDING_UPRN" },
            { "uprn": "900000000006", "address": ["Flat 3", "1 Example Street"],
              "energy_band": "C", "uprn_confidence": "LOWER",
              "coordinates": point(51.3813, -2.3581, 375_163.0, 164_756.0),
              "precision": "BUILDING_UPRN" },
            // No UPRN: a report can only be for the postcode's centre.
            { "address": ["Flat 5", "1 Example Street"], "energy_band": "F",
              "precision": "POSTCODE_CENTROID_ONLY" },
            // Its certificate failed to load, so its UPRN's source is unknown;
            // and ONSUD does not place the UPRN here.
            { "uprn": "900000000007", "address": ["Flat 7", "1 Example Street"],
              "energy_band": "G", "uprn_confidence": "UNKNOWN",
              "precision": "POSTCODE_CENTROID_ONLY" },
            { "uprn": "900000000005", "address": ["Flat 10", "1 Example Street"],
              "energy_band": "D", "uprn_confidence": "LOWER",
              "precision": "POSTCODE_CENTROID_ONLY" },
            // ONSUD's UPRN with no certificate, and no OS Open UPRN point.
            { "uprn": "900000000002", "precision": "POSTCODE_CENTROID_ONLY" },
        ])
    );

    // The one confidence left open because its certificate failed is
    // counted as unchecked, not passed off as the register's own UNKNOWN.
    let epc = &listing["sources"][0];
    assert_eq!(epc["source"], "EPC");
    assert_eq!(
        epc["uprn_confidence_unchecked"],
        json!({ "failed": 1, "rate_limited": 0, "out_of_time": 0, "over_limit": 0 })
    );

    // Only what choosing needs: no town, council or certificate.
    let text = listing["addresses"].to_string();
    for absent in ["EXAMPLETON", "Example Council", "1111-", "2024-01-02"] {
        assert!(!text.contains(absent), "{absent}");
    }
    // The register's terms go with its addresses.
    let notice = &listing["address_notice"];
    assert_eq!(
        notice["title"],
        "Ordnance Survey and Royal Mail Copyright and Database Right Notice"
    );
    assert!(
        notice["text"]
            .as_str()
            .unwrap()
            .contains("you must include a copy of this copyright and database right notice")
    );
    let attributions = listing["attributions"].to_string();
    for owed in [
        "Open Government Licence v3.0.",
        "Royal Mail Group Limited",
        "Contains OS data",
        "Office for National Statistics",
    ] {
        assert!(attributions.contains(owed), "{owed}: {attributions}");
    }
}

#[sqlx::test(migrations = "../../migrations")]
async fn the_register_failing_leaves_onsuds_uprns(pool: PgPool) {
    load_bath(&pool).await;
    let server = MockServer::start().await;
    serve_postcode(
        &server,
        "BA11LN",
        postcode_record("BA1 1LN", "England", 51.381_15, -2.357_863),
    )
    .await;
    Mock::given(method("GET"))
        .and(path(SEARCH))
        .respond_with(ResponseTemplate::new(503))
        .mount(&server)
        .await;

    let listing = listing(&reports(&server, Some(&pool), true), "BA1%201LN").await;

    assert_eq!(status(&listing, "EPC"), "UPSTREAM_ERROR");
    assert_eq!(status(&listing, "ONSUD"), Value::Null);
    let uprns: Vec<&str> = listing["addresses"]
        .as_array()
        .unwrap()
        .iter()
        .map(|a| a["uprn"].as_str().unwrap())
        .collect();
    assert_eq!(uprns, ["900000000001", "900000000002", "900000000006"]);
    // No register address, so no register terms.
    assert!(listing.get("address_notice").is_none());
    assert!(
        !listing["attributions"]
            .to_string()
            .contains("Royal Mail Group Limited")
    );
}

#[tokio::test]
async fn without_a_token_or_a_database_nothing_is_listed_but_the_reasons() {
    let server = MockServer::start().await;
    serve_postcode(
        &server,
        "BA11LN",
        postcode_record("BA1 1LN", "England", 51.381_15, -2.357_863),
    )
    .await;

    let listing = listing(&reports(&server, None, false), "BA11LN").await;

    assert_eq!(status(&listing, "EPC"), "NOT_CONFIGURED");
    assert_eq!(status(&listing, "ONSUD"), "NOT_CONFIGURED");
    assert_eq!(listing["addresses"], json!([]));
    // postcodes.io's attribution, for the centre.
    assert_eq!(listing["attributions"].as_array().unwrap().len(), 1);
}

#[sqlx::test(migrations = "../../migrations")]
async fn before_the_uprn_datasets_are_loaded_onsud_is_not_configured(pool: PgPool) {
    let server = MockServer::start().await;
    serve_postcode(
        &server,
        "BA11LN",
        postcode_record("BA1 1LN", "England", 51.381_15, -2.357_863),
    )
    .await;
    serve_search(&server, json!([])).await;

    let listing = listing(&reports(&server, Some(&pool), true), "BA11LN").await;

    assert_eq!(status(&listing, "EPC"), Value::Null);
    assert_eq!(status(&listing, "ONSUD"), "NOT_CONFIGURED");
    assert_eq!(listing["addresses"], json!([]));
}

#[sqlx::test(migrations = "../../migrations")]
async fn scotland_lists_onsud_and_never_asks_the_register(pool: PgPool) {
    load_uprns(
        &pool,
        &[UprnRow {
            uprn: 900_000_000_010,
            postcode: Some("EH1 1RE"),
            lsoa21: "S01008653",
            point: Some(("55.9500000", "-3.1900000", "325600.00", "673700.00")),
        }],
    )
    .await;
    let server = MockServer::start().await;
    serve_postcode(
        &server,
        "EH11RE",
        postcode_record("EH1 1RE", "Scotland", 55.95, -3.19),
    )
    .await;
    Mock::given(method("GET"))
        .and(path(SEARCH))
        .respond_with(ResponseTemplate::new(500))
        .expect(0)
        .mount(&server)
        .await;

    let listing = listing(&reports(&server, Some(&pool), true), "EH11RE").await;

    assert_eq!(status(&listing, "EPC"), "OUT_OF_JURISDICTION");
    assert_eq!(listing["addresses"][0]["uprn"], "900000000010");
    assert_eq!(listing["addresses"][0]["precision"], "BUILDING_UPRN");
    assert!(listing.get("address_notice").is_none());
}

#[sqlx::test(migrations = "../../migrations")]
async fn northern_ireland_has_no_uprn_data(pool: PgPool) {
    let server = MockServer::start().await;
    let mut record = postcode_record("BT1 5GS", "Northern Ireland", 54.596_633, -5.930_077);
    record["result"]["codes"]["lsoa21"] = json!("N21000251");
    serve_postcode(&server, "BT15GS", record).await;

    let listing = listing(&reports(&server, Some(&pool), true), "BT15GS").await;

    for source in ["EPC", "ONSUD", "OS_OPEN_UPRN"] {
        assert_eq!(status(&listing, source), "OUT_OF_JURISDICTION", "{source}");
    }
    assert_eq!(listing["addresses"], json!([]));
}

#[tokio::test]
async fn a_bad_or_unknown_postcode_is_a_problem() {
    let server = MockServer::start().await;
    for (url_path, error) in [
        ("/postcodes/ZZ99ZZ", "Postcode not found"),
        (
            "/terminated_postcodes/ZZ99ZZ",
            "Terminated postcode not found",
        ),
    ] {
        Mock::given(method("GET"))
            .and(path(url_path))
            .respond_with(
                ResponseTemplate::new(404).set_body_json(json!({ "status": 404, "error": error })),
            )
            .mount(&server)
            .await;
    }
    let reports = reports(&server, None, true);

    let response = get(&reports, "/v1/postcodes/not-a-postcode/addresses").await;
    assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(
        body(response).await["type"],
        "urn:undercroft:problem:invalid-postcode"
    );

    let response = get(&reports, "/v1/postcodes/ZZ9%209ZZ/addresses").await;
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn certificates_still_loading_at_the_deadline_leave_the_rest_listed() {
    let server = MockServer::start().await;
    serve_postcode(
        &server,
        "BA11LN",
        postcode_record("BA1 1LN", "England", 51.381_15, -2.357_863),
    )
    .await;
    let flats: Vec<Value> = (1..=6)
        .map(|n| {
            summary(
                &format!("1111-1111-1111-1111-000{n}"),
                Some(900_000_000_000 + n),
                "2024-01-02",
                &format!("Flat {n}"),
                "C",
            )
        })
        .collect();
    serve_search(&server, Value::Array(flats)).await;
    for n in 1..=6_u64 {
        let answer = certificate(900_000_000_000 + n, "Energy Assessor");
        // Two answer at once; the rest outlast the listing's deadline.
        let answer = if n <= 2 {
            answer
        } else {
            answer.set_delay(std::time::Duration::from_secs(5))
        };
        serve_certificate(&server, &format!("1111-1111-1111-1111-000{n}"), answer).await;
    }
    let reports = reports_from(
        &config(&server, true),
        Setup {
            deadline: Some(std::time::Duration::from_secs(1)),
            ..Setup::default()
        },
    );

    let started = std::time::Instant::now();
    let listing = listing(&reports, "BA11LN").await;

    assert!(started.elapsed() < std::time::Duration::from_secs(2));
    let confidences: Vec<_> = listing["addresses"]
        .as_array()
        .unwrap()
        .iter()
        .map(|a| a["uprn_confidence"].as_str().unwrap().to_owned())
        .collect();
    // What finished in time is kept.
    assert_eq!(
        confidences,
        [
            "ASSESSOR", "ASSESSOR", "UNKNOWN", "UNKNOWN", "UNKNOWN", "UNKNOWN"
        ]
    );
    assert_eq!(
        listing["sources"][0]["uprn_confidence_unchecked"],
        json!({ "failed": 0, "rate_limited": 0, "out_of_time": 4, "over_limit": 0 })
    );
}
