//! The EPC report source (`epc.certificate`): the latest certificate for the
//! property's UPRN at building precision, and `NO_PROPERTY_MATCH` whenever
//! there is no UPRN or no certificate. Replayed fixtures (`fixtures/epc/`,
//! all fictional) and wiremock; never the live register.

use serde_json::{Value, json};
use undercroft_cache::Cache;
use undercroft_core::{
    Coordinates, Country, Precision, PropertyReport, ReportQuery, UnavailableReason, Uprn, Wgs84,
};
use undercroft_engine::{Engine, ReportContext};
use undercroft_sources::SourcesConfig;
use undercroft_sources::epc::{Epc, EpcCertificates, EpcToken};
use undercroft_upstream::{FixtureMode, UpstreamConfig, Url};
use wiremock::matchers::{method, path, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

const TOKEN: &str = "test-token-0123456789";

fn config(token: Option<&str>, fixtures: FixtureMode) -> SourcesConfig {
    SourcesConfig {
        upstream: UpstreamConfig {
            fixtures,
            ..UpstreamConfig::default()
        },
        epc_token: token.map(|t| EpcToken::new(t).unwrap()),
        ..SourcesConfig::default()
    }
}

/// A report context in `country`, at building precision for `uprn` or at
/// the postcode's centre without one.
fn ctx(country: Country, uprn: Option<u64>) -> ReportContext {
    let uprn = uprn.map(|u| Uprn::new(u).unwrap());
    let mut ctx = ReportContext::new(
        ReportQuery {
            postcode: "ZZ1 1ZZ".parse().unwrap(),
            uprn,
        },
        if uprn.is_some() {
            Precision::BuildingUprn
        } else {
            Precision::PostcodeCentroidOnly
        },
        Coordinates {
            wgs84: Wgs84 {
                latitude: 51.381_134,
                longitude: -2.359_001,
            },
            bng: None,
        },
        country,
    );
    ctx.uprn = uprn;
    ctx
}

async fn run(epc: Epc, ctx: ReportContext) -> PropertyReport {
    Engine::builder(Cache::builder().build())
        .source(EpcCertificates::new(epc))
        .build()
        .unwrap()
        .report(ctx)
        .await
}

fn card(report: &PropertyReport) -> Value {
    assert_eq!(report.cards.len(), 1, "{report:#?}");
    serde_json::to_value(&report.cards[0]).unwrap()
}

fn mocked(server: &MockServer) -> Epc {
    Epc::with_base_url(
        &config(Some(TOKEN), FixtureMode::Off),
        &Url::parse(&server.uri()).unwrap(),
    )
    .unwrap()
}

fn summary(number: &str, uprn: u64, date: &str, line: &str) -> Value {
    json!({
        "certificateNumber": number,
        "addressLine1": line,
        "postcode": "ZZ1 1ZZ",
        "currentEnergyEfficiencyBand": "C",
        "registrationDate": date,
        "uprn": uprn,
    })
}

async fn search_answers(server: &MockServer, uprn: &str, response: ResponseTemplate) {
    Mock::given(method("GET"))
        .and(path("/api/domestic/search"))
        .and(query_param("uprn", uprn))
        .respond_with(response)
        .expect(1)
        .mount(server)
        .await;
}

fn page(data: &Value) -> ResponseTemplate {
    let total = data.as_array().unwrap().len();
    ResponseTemplate::new(200).set_body_json(json!({
        "data": data,
        "pagination": { "totalRecords": total, "currentPage": 1, "totalPages": 1,
                        "nextPage": null, "prevPage": null, "pageSize": 5000 },
    }))
}

#[tokio::test]
async fn the_latest_certificate_for_the_uprn_is_shown_without_its_address() {
    let epc = Epc::new(&config(Some(TOKEN), FixtureMode::Replay)).unwrap();
    let report = run(epc, ctx(Country::England, Some(10_000_000_002))).await;
    let card = card(&report);

    assert_eq!(card["id"], "epc.certificate");
    assert_eq!(card["category"], "RUNNING_COSTS");
    assert_eq!(card["severity"], "INFO");
    assert_eq!(card["provenance"]["match_type"], "UPRN_MATCH");
    assert_eq!(card["provenance"]["data_as_of"], "2026-04-21");
    assert!(
        card["summary"]
            .as_str()
            .unwrap()
            .contains("band D, registered on 21 April 2026"),
        "{card:#}"
    );
    assert_eq!(
        card["details"],
        json!({
            "certificate_number": "2222-2222-2222-2222-0002",
            "band": "D",
            "registration_date": "2026-04-21",
            "certificates_for_uprn": 4,
            // The fixture keeps the register's "Flat 1, 6 ..." and "Flat 1,
            // 8 ..." under one UPRN.
            "addresses_for_uprn": 2,
        })
    );
    // The UPRN may be address-matched, and it covers two addresses.
    assert_eq!(card["caveats"].as_array().unwrap().len(), 2, "{card:#}");
    let text = card.to_string();
    for address in ["Flat 1", "Example", "ZZ1 1ZZ", "EXAMPLETON"] {
        assert!(!text.contains(address), "{address} in {card:#}");
    }
    assert!(
        report
            .attributions
            .iter()
            .any(|a| a.text.contains("Royal Mail"))
    );
}

#[tokio::test]
async fn without_a_uprn_there_is_no_property_match_and_no_request() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(500))
        .expect(0)
        .mount(&server)
        .await;

    let report = run(mocked(&server), ctx(Country::England, None)).await;

    assert_eq!(
        report.cards[0].unavailable_reason(),
        Some(UnavailableReason::NoPropertyMatch)
    );
}

#[tokio::test]
async fn no_certificate_for_the_uprn_is_no_property_match_not_clear() {
    let server = MockServer::start().await;
    search_answers(
        &server,
        "010000000004",
        ResponseTemplate::new(404).set_body_json(json!({
            "data": { "error": "No certificates could be found for that query" }
        })),
    )
    .await;

    let report = run(mocked(&server), ctx(Country::Wales, Some(10_000_000_004))).await;

    assert_eq!(
        report.cards[0].unavailable_reason(),
        Some(UnavailableReason::NoPropertyMatch)
    );
}

#[tokio::test]
async fn without_a_token_it_is_not_configured() {
    let epc = Epc::new(&config(None, FixtureMode::Off)).unwrap();
    let report = run(epc, ctx(Country::England, Some(10_000_000_002))).await;

    assert_eq!(
        report.cards[0].unavailable_reason(),
        Some(UnavailableReason::NotConfigured)
    );
}

#[tokio::test]
async fn scotland_and_northern_ireland_are_out_of_jurisdiction() {
    for country in [Country::Scotland, Country::NorthernIreland] {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .respond_with(ResponseTemplate::new(500))
            .expect(0)
            .mount(&server)
            .await;

        let report = run(mocked(&server), ctx(country, Some(10_000_000_002))).await;

        assert_eq!(
            report.cards[0].unavailable_reason(),
            Some(UnavailableReason::OutOfJurisdiction),
            "{country:?}"
        );
    }
}

#[tokio::test]
async fn certificates_for_two_addresses_on_one_uprn_are_flagged() {
    let server = MockServer::start().await;
    search_answers(
        &server,
        "010000000001",
        page(&json!([
            summary(
                "1111-1111-1111-1111-0001",
                10_000_000_001,
                "2024-01-02",
                "Flat 1"
            ),
            summary(
                "1111-1111-1111-1111-0002",
                10_000_000_001,
                "2023-01-02",
                "Flat 3"
            ),
        ])),
    )
    .await;

    let report = run(mocked(&server), ctx(Country::England, Some(10_000_000_001))).await;
    let card = card(&report);

    assert_eq!(
        card["details"]["certificate_number"],
        "1111-1111-1111-1111-0001"
    );
    assert_eq!(card["details"]["addresses_for_uprn"], 2);
    assert!(
        card["caveats"][1]
            .as_str()
            .unwrap()
            .contains("2 different addresses"),
        "{card:#}"
    );
}

#[tokio::test]
async fn unreadable_records_are_said_and_all_unreadable_is_an_upstream_error() {
    let server = MockServer::start().await;
    search_answers(
        &server,
        "010000000001",
        page(&json!([
            summary("1111-1111-1111-1111-0001", 10_000_000_001, "2024-01-02", "Flat 1"),
            { "certificateNumber": "1111-1111-1111-1111-0002" },
        ])),
    )
    .await;
    let report = run(mocked(&server), ctx(Country::England, Some(10_000_000_001))).await;
    let card = card(&report);
    assert_eq!(card["details"]["skipped"], 1);
    assert!(card["caveats"].to_string().contains("could not be read"));

    let server = MockServer::start().await;
    search_answers(
        &server,
        "010000000001",
        page(&json!([{ "certificateNumber": "1111-1111-1111-1111-0002" }])),
    )
    .await;
    let report = run(mocked(&server), ctx(Country::England, Some(10_000_000_001))).await;
    assert_eq!(
        report.cards[0].unavailable_reason(),
        Some(UnavailableReason::UpstreamError)
    );
}
