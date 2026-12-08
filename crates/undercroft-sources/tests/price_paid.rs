//! The price paid source end to end through the engine, against wiremock:
//! the SPARQL endpoint and the EPC register on one mock server, with
//! made-up postcodes, addresses and transaction ids. Never the live
//! endpoint.

use std::time::Duration;

use serde_json::{Value, json};
use undercroft_cache::Cache;
use undercroft_core::{Coordinates, Country, Precision, PropertyReport, ReportQuery, Uprn, Wgs84};
use undercroft_engine::{Engine, ReportContext, Run};
use undercroft_sources::SourcesConfig;
use undercroft_sources::epc::{Epc, EpcToken};
use undercroft_sources::price_paid::{DEFAULT_RATE_LIMIT, MAX_SALES, PricePaid, attributions};
use undercroft_upstream::{Instant, UpstreamConfig, Url};
use wiremock::matchers::{header, method, path, query_param, query_param_contains};
use wiremock::{Mock, MockServer, ResponseTemplate};

const POSTCODE: &str = "ZZ1 1ZZ";
const UPRN: u64 = 10_000_000_002;
const QUERY_PATH: &str = "/landregistry/query";

fn ctx(uprn: Option<u64>) -> ReportContext {
    let uprn = uprn.map(|u| Uprn::new(u).unwrap());
    let mut ctx = ReportContext::new(
        ReportQuery {
            postcode: POSTCODE.parse().unwrap(),
            uprn,
        },
        if uprn.is_some() {
            Precision::BuildingUprn
        } else {
            Precision::PostcodeCentroidOnly
        },
        Coordinates {
            wgs84: Wgs84 {
                latitude: 51.5,
                longitude: -2.5,
            },
            bng: None,
        },
        Country::England,
    );
    ctx.uprn = uprn;
    ctx
}

fn epc(server: &MockServer, token: bool) -> Epc {
    let config = SourcesConfig {
        epc_token: token.then(|| EpcToken::new("test-token-0123456789").unwrap()),
        ..SourcesConfig::default()
    };
    Epc::with_base_url(&config, &Url::parse(&server.uri()).unwrap()).unwrap()
}

fn engine(server: &MockServer, epc: Epc) -> Engine {
    let endpoint = Url::parse(&format!("{}{QUERY_PATH}", server.uri())).unwrap();
    let source = PricePaid::with_endpoint(
        &UpstreamConfig::default(),
        &endpoint,
        epc,
        DEFAULT_RATE_LIMIT,
    )
    .unwrap();
    Engine::builder(Cache::builder().build())
        .deadline(Duration::from_secs(6))
        .source(source)
        .build()
        .unwrap()
}

async fn run(engine: &Engine, ctx: ReportContext) -> Run {
    engine
        .run_until(ctx, Instant::now() + Duration::from_secs(6))
        .await
}

fn cards(report: &PropertyReport) -> Vec<Value> {
    report
        .cards
        .iter()
        .map(|c| serde_json::to_value(c).unwrap())
        .collect()
}

fn ids(report: &PropertyReport) -> Vec<String> {
    report
        .cards
        .iter()
        .map(|c| c.id().as_str().to_owned())
        .collect()
}

fn card(report: &PropertyReport, id: &str) -> Value {
    cards(report)
        .into_iter()
        .find(|c| c["id"] == id)
        .unwrap_or_else(|| panic!("no {id} in {:?}", ids(report)))
}

/// One SPARQL row, as the endpoint writes it.
#[allow(clippy::too_many_arguments)]
fn row(
    id: &str,
    price: u64,
    date: &str,
    saon: Option<&str>,
    paon: &str,
    estate: &str,
    new: bool,
) -> Value {
    let lit = |v: &str| json!({ "type": "literal", "value": v });
    let mut row = json!({
        "id": lit(id),
        "price": { "type": "literal", "datatype": "http://www.w3.org/2001/XMLSchema#integer", "value": price.to_string() },
        "date": { "type": "literal", "datatype": "http://www.w3.org/2001/XMLSchema#date", "value": date },
        "type": { "type": "uri", "value": "http://landregistry.data.gov.uk/def/common/flat-maisonette" },
        "estate": { "type": "uri", "value": format!("http://landregistry.data.gov.uk/def/common/{estate}") },
        "new": { "type": "literal", "datatype": "http://www.w3.org/2001/XMLSchema#boolean", "value": new.to_string() },
        "category": { "type": "uri", "value": "http://landregistry.data.gov.uk/def/ppi/standardPricePaidTransaction" },
        "paon": lit(paon),
        "street": lit("EXAMPLE STREET"),
        "town": lit("EXAMPLETON"),
    });
    if let Some(saon) = saon {
        row["saon"] = lit(saon);
    }
    row
}

fn results(rows: &[Value]) -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_raw(
        json!({
            "head": { "vars": ["id", "price", "date"] },
            "results": { "bindings": rows },
        })
        .to_string(),
        "application/sparql-results+json; charset=utf-8",
    )
}

/// Two flats at number 12: flat 2 bought new and resold quickly for more,
/// and flat 12, whose sales must never be flat 2's.
fn block() -> Vec<Value> {
    vec![
        row(
            "T4",
            150_000,
            "2024-03-01",
            Some("FLAT 12"),
            "12",
            "leasehold",
            false,
        ),
        row(
            "T3",
            260_000,
            "2023-11-20",
            Some("FLAT 2"),
            "12",
            "leasehold",
            false,
        ),
        row(
            "T2",
            200_000,
            "2023-02-01",
            Some("FLAT 2"),
            "12",
            "leasehold",
            false,
        ),
        row(
            "T1",
            180_000,
            "2019-05-10",
            Some("FLAT 2"),
            "12",
            "leasehold",
            true,
        ),
    ]
}

async fn sparql_answers(server: &MockServer, response: ResponseTemplate, times: u64) {
    Mock::given(method("GET"))
        .and(path(QUERY_PATH))
        .and(query_param_contains(
            "query",
            "lrcommon:postcode \"ZZ1 1ZZ\"",
        ))
        .and(query_param_contains("query", "LIMIT 1001"))
        .and(header("accept", "application/sparql-results+json"))
        .respond_with(response)
        .expect(times)
        .mount(server)
        .await;
}

/// The EPC register's search for [`UPRN`], with certificates at `lines`.
async fn epc_answers(server: &MockServer, addresses: &[(&str, &str)], postcode: &str) {
    let data: Vec<Value> = addresses
        .iter()
        .enumerate()
        .map(|(i, (line1, line2))| {
            json!({
                "certificateNumber": format!("1111-1111-1111-1111-000{}", i + 1),
                "addressLine1": line1,
                "addressLine2": line2,
                "postcode": postcode,
                "currentEnergyEfficiencyBand": "C",
                "registrationDate": format!("2024-01-0{}", i + 1),
                "uprn": UPRN,
            })
        })
        .collect();
    Mock::given(method("GET"))
        .and(path("/api/domestic/search"))
        .and(query_param("uprn", "010000000002"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "data": data,
            "pagination": { "totalRecords": data.len(), "currentPage": 1, "totalPages": 1,
                            "nextPage": null, "prevPage": null, "pageSize": 5000 },
        })))
        .mount(server)
        .await;
}

#[tokio::test]
async fn a_postcode_report_lists_the_postcodes_sales_and_caches_them() {
    let server = MockServer::start().await;
    sparql_answers(&server, results(&block()), 1).await;
    let engine = engine(&server, epc(&server, true));

    let run = run(&engine, ctx(None)).await;
    let report = &run.report;
    assert_eq!(ids(report), ["price-paid.sales"]);
    let sales = card(report, "price-paid.sales");
    assert_eq!(sales["severity"], "INFO");
    assert_eq!(sales["provenance"]["match_type"], "POSTCODE_MATCH");
    assert_eq!(sales["details"]["property_match"]["status"], "NOT_CHOSEN");
    assert_eq!(sales["details"]["sales"].as_array().unwrap().len(), 4);
    assert!(run.cache_for.is_some());
    assert_eq!(report.attributions, attributions());

    // The second report reads the cache: the mock expects one request.
    let again = engine.report(ctx(None)).await;
    assert_eq!(
        card(&again, "price-paid.sales")["provenance"]["cached"],
        true
    );
}

#[tokio::test]
async fn the_chosen_flat_gets_its_own_sales_and_catches() {
    let server = MockServer::start().await;
    sparql_answers(&server, results(&block()), 1).await;
    epc_answers(&server, &[("Flat 2", "12 Example St")], POSTCODE).await;

    let run = run(&engine(&server, epc(&server, true)), ctx(Some(UPRN))).await;
    let report = &run.report;
    assert_eq!(
        ids(report),
        [
            "price-paid.leasehold",
            "price-paid.quick-resale",
            "price-paid.new-build",
            "price-paid.sales",
        ]
    );
    for card in cards(report) {
        assert_eq!(
            card["provenance"]["match_type"], "ADDRESS_MATCH",
            "{}",
            card["id"]
        );
    }
    let sales = card(report, "price-paid.sales");
    let listed: Vec<&str> = sales["details"]["sales"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["transaction_id"].as_str().unwrap())
        .collect();
    assert_eq!(listed, ["T3", "T2", "T1"], "flat 12's sale is not flat 2's");
    let resale = card(report, "price-paid.quick-resale");
    assert_eq!(resale["severity"], "AMBER");
    assert!(resale["summary"].as_str().unwrap().contains("30% more"));
    assert!(run.cache_for.is_some());
}

#[tokio::test]
async fn an_address_the_sales_cannot_be_matched_to_falls_back_to_the_postcode() {
    for (addresses, postcode, status) in [
        // No such flat among the sales.
        (vec![("Flat 3", "12 Example Street")], POSTCODE, "NO_MATCH"),
        // "2" alone is the house number, not flat 2.
        (vec![("2 Example Street", "")], POSTCODE, "NO_MATCH"),
        // Two addresses under one UPRN: which is this property?
        (
            vec![
                ("Flat 2", "12 Example Street"),
                ("Flat 12", "12 Example Street"),
            ],
            POSTCODE,
            "ADDRESS_UNKNOWN",
        ),
        // The certificate is in another postcode.
        (
            vec![("Flat 2", "12 Example Street")],
            "ZZ9 9ZZ",
            "ADDRESS_UNKNOWN",
        ),
    ] {
        let server = MockServer::start().await;
        sparql_answers(&server, results(&block()), 1).await;
        epc_answers(&server, &addresses, postcode).await;

        let report = engine(&server, epc(&server, true))
            .report(ctx(Some(UPRN)))
            .await;
        assert_eq!(ids(&report), ["price-paid.sales"], "{addresses:?}");
        let sales = card(&report, "price-paid.sales");
        assert_eq!(sales["severity"], "INFO");
        assert_eq!(sales["provenance"]["match_type"], "POSTCODE_MATCH");
        assert_eq!(
            sales["details"]["property_match"]["status"], status,
            "{addresses:?}"
        );
    }
}

#[tokio::test]
async fn without_an_epc_token_the_postcodes_sales_say_why() {
    let server = MockServer::start().await;
    sparql_answers(&server, results(&block()), 1).await;

    let report = engine(&server, epc(&server, false))
        .report(ctx(Some(UPRN)))
        .await;
    let sales = card(&report, "price-paid.sales");
    assert_eq!(
        sales["details"]["property_match"]["status"],
        "ADDRESS_UNKNOWN"
    );
    assert!(sales["caveats"][0].as_str().unwrap().contains("not set up"));
}

#[tokio::test]
async fn an_epc_register_failing_leaves_the_postcodes_sales_and_the_report_uncached() {
    let server = MockServer::start().await;
    sparql_answers(&server, results(&block()), 1).await;
    Mock::given(path("/api/domestic/search"))
        .respond_with(ResponseTemplate::new(503))
        .mount(&server)
        .await;

    let run = run(&engine(&server, epc(&server, true)), ctx(Some(UPRN))).await;
    let sales = card(&run.report, "price-paid.sales");
    assert_eq!(sales["severity"], "INFO");
    assert_eq!(
        sales["details"]["property_match"]["epc_unavailable_reason"],
        "UPSTREAM_ERROR"
    );
    assert_eq!(
        run.cache_for, None,
        "the next report may match the property"
    );
}

#[tokio::test]
async fn no_sales_in_the_postcode_is_clear_with_the_caveat() {
    let server = MockServer::start().await;
    sparql_answers(&server, results(&[]), 1).await;

    let report = engine(&server, epc(&server, true)).report(ctx(None)).await;
    let sales = card(&report, "price-paid.sales");
    assert_eq!(sales["severity"], "CLEAR");
    assert!(sales["caveats"].as_array().unwrap().iter().any(|c| {
        c.as_str()
            .unwrap()
            .contains("None recorded in national open data")
    }));
}

#[tokio::test]
async fn a_failure_is_never_no_sales() {
    let failures = [
        ResponseTemplate::new(400).set_body_string("Parse error"),
        ResponseTemplate::new(503),
        ResponseTemplate::new(200).set_body_raw("<html>maintenance</html>", "text/html"),
        ResponseTemplate::new(200).set_body_raw(
            r#"{"head":{},"results":{"bindings":[{"id":"#,
            "application/sparql-results+json",
        ),
        // Rows, none of them readable.
        results(&[json!({ "id": { "type": "literal", "value": "T1" } })]),
    ];
    for failure in failures {
        let server = MockServer::start().await;
        Mock::given(path(QUERY_PATH))
            .respond_with(failure)
            .mount(&server)
            .await;

        let run = run(&engine(&server, epc(&server, true)), ctx(None)).await;
        let sales = card(&run.report, "price-paid.sales");
        assert_eq!(sales["severity"], "UNAVAILABLE");
        assert_eq!(sales["unavailable_reason"], "UPSTREAM_ERROR");
        assert_eq!(run.cache_for, None);
    }
}

#[tokio::test]
async fn a_postcode_with_more_sales_than_are_read_says_so() {
    let server = MockServer::start().await;
    let rows: Vec<Value> = (0..=MAX_SALES)
        .map(|i| {
            let day = 1 + i % 28;
            let year = 2024 - i / 336;
            let month = 1 + (i / 28) % 12;
            row(
                &format!("T{i}"),
                100_000,
                &format!("{year}-{month:02}-{day:02}"),
                Some(&format!("FLAT {i}")),
                "12",
                "leasehold",
                false,
            )
        })
        .collect();
    sparql_answers(&server, results(&rows), 1).await;

    let report = engine(&server, epc(&server, true)).report(ctx(None)).await;
    let sales = card(&report, "price-paid.sales");
    assert_eq!(sales["severity"], "INFO");
    assert_eq!(sales["details"]["truncated"], true);
    assert_eq!(sales["details"]["postcode_sales_read"], MAX_SALES);
    assert!(
        sales["summary"]
            .as_str()
            .unwrap()
            .contains("more than 1,000 sales")
    );
    assert!(
        sales["caveats"]
            .as_array()
            .unwrap()
            .iter()
            .any(|c| c.as_str().unwrap().contains("older sales are missing"))
    );
}

#[tokio::test]
async fn scotland_and_northern_ireland_are_out_of_jurisdiction_without_a_request() {
    let server = MockServer::start().await;
    sparql_answers(&server, results(&block()), 0).await;
    let engine = engine(&server, epc(&server, true));
    for country in [Country::Scotland, Country::NorthernIreland] {
        let mut ctx = ctx(None);
        ctx.country = country;
        let report = engine.report(ctx).await;
        let sales = card(&report, "price-paid.sales");
        assert_eq!(sales["unavailable_reason"], "OUT_OF_JURISDICTION");
    }
}

/// Made-up streets, one per contract scenario.
const FICTIONAL_STREETS: &[&str] = &["EXAMPLE TERRACE", "SAMPLE AVENUE", "SPECIMEN LANE"];

/// Made-up building names.
const FICTIONAL_BUILDINGS: &[&str] = &[
    "EXAMPLE HOUSE",
    "SAMPLE COURT",
    "SPECIMEN HOUSE",
    "MODEL HOUSE",
    "PATTERN HOUSE",
    "TEMPLATE COURT",
    "MOCK HOUSE",
    "DUMMY COURT",
];

/// Made-up transaction ids start with this.
const FICTIONAL_ID_PREFIX: &str = "00000000-0000-4000-8000-";

/// The contract scenarios' recorded price paid answers
/// (`fixtures/scenarios/*/hmlr_price_paid/`) are public, and a real street,
/// house number and price would name a real sale and its buyer's home. So
/// every street, building name and transaction id is one of the made-up
/// values above, a house or flat number is only a number, a locality is
/// only the town, and every price ends in 123 (a made-up price, not one
/// recorded). Postcodes, dates, towns and the kinds of sale are kept.
///
/// A fresh `cargo xtask fixtures record` fails this on purpose: edit the new
/// fixtures to made-up values.
#[test]
fn the_scenario_fixtures_hold_only_fictional_addresses_and_prices() {
    let scenarios =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/scenarios");
    let mut rows = 0;
    for scenario in std::fs::read_dir(scenarios).unwrap() {
        let dir = scenario.unwrap().path().join("hmlr_price_paid");
        if !dir.is_dir() {
            continue;
        }
        for file in std::fs::read_dir(dir).unwrap() {
            let path = file.unwrap().path();
            let doc: Value =
                serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
            let bindings = doc["response"]["body"]["json"]["results"]["bindings"]
                .as_array()
                .unwrap_or_else(|| panic!("{path:?}: no bindings"));
            for row in bindings {
                rows += 1;
                let field = |name: &str| row[name]["value"].as_str();
                let number = |text: &str| {
                    text.trim_start_matches("FLAT ")
                        .chars()
                        .all(|c| c.is_ascii_digit())
                };
                if let Some(street) = field("street") {
                    assert!(FICTIONAL_STREETS.contains(&street), "{path:?}: {street}");
                }
                if let Some(paon) = field("paon") {
                    assert!(
                        number(paon) || FICTIONAL_BUILDINGS.contains(&paon),
                        "{path:?}: {paon}"
                    );
                }
                if let Some(saon) = field("saon") {
                    assert!(
                        saon.starts_with("FLAT ") && number(saon),
                        "{path:?}: {saon}"
                    );
                }
                if let Some(locality) = field("locality") {
                    assert_eq!(Some(locality), field("town"), "{path:?}");
                }
                let id = field("id").unwrap();
                assert!(id.starts_with(FICTIONAL_ID_PREFIX), "{path:?}: {id}");
                let price: u64 = field("price").unwrap().parse().unwrap();
                assert_eq!(price % 1_000, 123, "{path:?}: {price}");
            }
        }
    }
    assert!(rows >= 40, "{rows} rows");
}
