//! The EPC report source: the latest certificate for the property's UPRN at
//! building precision (`epc.certificate`) and the energy and fabric catches
//! drawn from its full record (`epc.rental-minimum`, `epc.solid-walls`,
//! `epc.fabric`), and `NO_PROPERTY_MATCH` whenever there is no UPRN or no
//! certificate. Replayed fixtures (`fixtures/epc/`, all fictional) and
//! wiremock; never the live register.

use serde_json::{Value, json};
use time::macros::date;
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

/// The day the tests judge a certificate's age on, so that they do not start
/// failing as their fixtures age.
const TODAY: time::Date = date!(2026 - 12 - 08);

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
        .source(EpcCertificates::new(epc).with_today(TODAY))
        .build()
        .unwrap()
        .report(ctx)
        .await
}

/// The report's card with this id.
fn card_with(report: &PropertyReport, id: &str) -> Value {
    let cards: Vec<Value> = report
        .cards
        .iter()
        .map(|c| serde_json::to_value(c).unwrap())
        .filter(|c| c["id"] == id)
        .collect();
    assert_eq!(cards.len(), 1, "{id} in {report:#?}");
    cards.into_iter().next().unwrap()
}

/// The cards' ids, sorted: the engine orders cards by severity.
fn ids(report: &PropertyReport) -> Vec<String> {
    let mut ids: Vec<String> = report.cards.iter().map(|c| c.id().to_string()).collect();
    ids.sort();
    ids
}

/// A full certificate for UPRN 10,000,000,001 as the API sends it, with
/// fields replaced by `extra`.
fn full_certificate(extra: &Value) -> Value {
    let mut data = json!({
        "uprn": 10_000_000_001_u64,
        "uprn_source": "Energy Assessor",
        "post_town": "EXAMPLETON",
        "postcode": "ZZ1 1ZZ",
        "address_line_1": "1 Example Street",
        "current_energy_efficiency_band": "D",
        "potential_energy_efficiency_band": "C",
        "energy_rating_current": 58,
        "energy_rating_potential": 72,
        "total_floor_area": 88.4,
        "registration_date": "2024-01-02",
        "assessment_type": "RdSAP",
        "country_code": "EAW",
        "walls": [{ "description": "Solid brick, as built, no insulation (assumed)" }],
        "roofs": [{ "description": "Pitched, 100 mm loft insulation" }],
        "window": { "description": "Fully double glazed" },
        "main_heating": [{ "description": "Boiler and radiators, mains gas" }],
    });
    for (key, value) in extra.as_object().unwrap() {
        data[key] = value.clone();
    }
    json!({ "data": data })
}

async fn certificate_answers(server: &MockServer, number: &str, response: ResponseTemplate) {
    Mock::given(method("GET"))
        .and(path("/api/certificate"))
        .and(query_param("certificate_number", number))
        .respond_with(response)
        .expect(1)
        .mount(server)
        .await;
}

/// A server with one certificate listed under UPRN 10,000,000,001, whose
/// full record is `full`.
async fn server_with(registered: &str, full: ResponseTemplate) -> MockServer {
    let server = MockServer::start().await;
    search_answers(
        &server,
        "010000000001",
        page(&json!([summary(
            "1111-1111-1111-1111-0001",
            10_000_000_001,
            registered,
            "1 Example Street"
        )])),
    )
    .await;
    certificate_answers(&server, "1111-1111-1111-1111-0001", full).await;
    server
}

fn ok(extra: &Value) -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_json(full_certificate(extra))
}

async fn report_for(server: &MockServer) -> PropertyReport {
    run(mocked(server), ctx(Country::England, Some(10_000_000_001))).await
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

    assert_eq!(
        ids(&report),
        [
            "epc.certificate",
            "epc.fabric",
            "epc.rental-minimum",
            "epc.solid-walls",
        ]
    );
    let card = card_with(&report, "epc.certificate");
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
            "valid_until": "2036-04-21",
            "expired": false,
            "certificates_for_uprn": 4,
            // The fixture keeps the register's "Flat 1, 6 ..." and "Flat 1,
            // 8 ..." under one UPRN.
            "addresses_for_uprn": 2,
        })
    );
    // The UPRN may be address-matched, and it covers two addresses.
    assert_eq!(card["caveats"].as_array().unwrap().len(), 2, "{card:#}");

    // Band D against C, and uninsulated solid walls at band D.
    let rental = card_with(&report, "epc.rental-minimum");
    assert_eq!(rental["severity"], "AMBER");
    assert_eq!(rental["provenance"]["match_type"], "UPRN_MATCH");
    assert_eq!(rental["details"]["standard"]["applies_from"], "2030-10-01");
    assert_eq!(
        rental["details"]["standard"]["status"],
        "subject_to_parliamentary_approval"
    );
    assert_eq!(rental["details"]["legacy_rating"]["potential_band"], "C");
    let walls = card_with(&report, "epc.solid-walls");
    assert_eq!(walls["severity"], "AMBER");
    assert_eq!(walls["details"]["verdict"], "uninsulated");
    let fabric = card_with(&report, "epc.fabric");
    assert_eq!(fabric["severity"], "INFO");
    assert_eq!(
        fabric["summary"],
        "From the certificate: roof insulation none needed (another dwelling above); glazing \
         double or better; main heating fuel mains gas; floor area 64.5 m²."
    );

    // Not one card, nor the report, carries the address.
    let text = serde_json::to_string(&report.cards).unwrap();
    for address in ["Flat 1", "Example", "ZZ1 1ZZ", "EXAMPLETON"] {
        assert!(!text.contains(address), "{address} in {text}");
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
    certificate_answers(&server, "1111-1111-1111-1111-0001", ok(&json!({}))).await;

    let report = run(mocked(&server), ctx(Country::England, Some(10_000_000_001))).await;
    let card = card_with(&report, "epc.certificate");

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
    // The doubt is on the catches too: a RED or AMBER here could be about
    // another flat.
    for id in ["epc.rental-minimum", "epc.solid-walls", "epc.fabric"] {
        let caveats = card_with(&report, id)["caveats"].to_string();
        assert!(caveats.contains("2 different addresses"), "{id}: {caveats}");
    }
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
    certificate_answers(&server, "1111-1111-1111-1111-0001", ok(&json!({}))).await;
    let report = run(mocked(&server), ctx(Country::England, Some(10_000_000_001))).await;
    let card = card_with(&report, "epc.certificate");
    assert_eq!(card["details"]["skipped"], 1);
    assert!(card["caveats"].to_string().contains("could not be read"));
    assert!(
        card_with(&report, "epc.rental-minimum")["caveats"]
            .to_string()
            .contains("a newer certificate may exist")
    );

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

#[tokio::test]
async fn the_latest_certificates_full_record_is_read_once_and_cached() {
    let server = server_with("2024-01-02", ok(&json!({}))).await;
    let epc = mocked(&server);
    let cache = Cache::builder().build();
    let engine = Engine::builder(cache)
        .source(EpcCertificates::new(epc).with_today(TODAY))
        .build()
        .unwrap();
    for _ in 0..2 {
        let report = engine
            .report(ctx(Country::England, Some(10_000_000_001)))
            .await;
        assert_eq!(report.cards.len(), 4);
    }
    // `.expect(1)` on both mocks: a second report called neither.
}

#[tokio::test]
async fn a_failing_full_record_keeps_the_band_card_and_says_the_rest_could_not_be_checked() {
    for response in [
        ResponseTemplate::new(500),
        ResponseTemplate::new(200).set_body_json(json!({ "data": { "nonsense": true } })),
    ] {
        // The client retries a failure, so there is no call count to expect.
        let server = MockServer::start().await;
        let mut listed = summary(
            "1111-1111-1111-1111-0001",
            10_000_000_001,
            "2024-01-02",
            "1 Example Street",
        );
        listed["currentEnergyEfficiencyBand"] = json!("G");
        search_answers(&server, "010000000001", page(&json!([listed]))).await;
        Mock::given(method("GET"))
            .and(path("/api/certificate"))
            .respond_with(response)
            .mount(&server)
            .await;
        let report = report_for(&server).await;

        // Every card is there; none is UNAVAILABLE and none CLEAR.
        assert_eq!(report.cards.len(), 4, "{report:#?}");
        for card in &report.cards {
            assert_eq!(card.unavailable_reason(), None, "{card:#?}");
            let card = serde_json::to_value(card).unwrap();
            assert_ne!(card["severity"], "CLEAR");
            assert!(
                card["caveats"].to_string().contains("full certificate"),
                "{card:#}"
            );
        }
        // The band card of 3.3, from the search alone.
        let certificate = card_with(&report, "epc.certificate");
        assert_eq!(certificate["severity"], "INFO");
        assert_eq!(certificate["details"]["band"], "G");
        assert_eq!(card_with(&report, "epc.rental-minimum")["severity"], "RED");
        // The cards that need the full record say so. At band G the walls
        // cannot be ruled out.
        let walls = card_with(&report, "epc.solid-walls");
        assert_eq!(walls["severity"], "AMBER");
        assert!(
            walls["summary"]
                .as_str()
                .unwrap()
                .starts_with("Could not tell")
        );
        let fabric = card_with(&report, "epc.fabric");
        assert_eq!(fabric["severity"], "INFO");
        assert!(
            fabric["summary"]
                .as_str()
                .unwrap()
                .starts_with("Could not tell")
        );
        assert!(fabric["caveats"].to_string().contains("Try again later"));
    }
}

#[tokio::test]
async fn a_certificate_the_register_no_longer_has_still_shows_what_the_search_knew() {
    let server = server_with(
        "2024-01-02",
        ResponseTemplate::new(404).set_body_json(json!({
            "data": { "error": "Certificate not found" }
        })),
    )
    .await;
    let report = report_for(&server).await;

    assert_eq!(report.cards.len(), 4, "{report:#?}");
    for id in ["epc.solid-walls", "epc.fabric"] {
        let card = card_with(&report, id);
        assert_eq!(card["severity"], "INFO", "{id}");
        assert!(
            card["summary"]
                .as_str()
                .unwrap()
                .starts_with("Could not tell"),
            "{card:#}"
        );
        assert!(
            card["caveats"]
                .to_string()
                .contains("could not be read from the register")
        );
    }
}

#[tokio::test]
async fn walls_in_welsh_or_as_a_u_value_are_could_not_tell_not_all_clear() {
    for description in [
        "Briciau solet, fel yr adeiladwyd, dim inswleiddio (rhagdybiaeth)",
        "Average thermal transmittance 0.18 W/m²K",
    ] {
        let server = server_with(
            "2024-01-02",
            ok(&json!({
                "current_energy_efficiency_band": "F",
                "walls": [{ "description": description }],
            })),
        )
        .await;
        let report = report_for(&server).await;
        // At band F uninsulated solid walls cannot be ruled out.
        let walls = card_with(&report, "epc.solid-walls");
        assert_eq!(walls["severity"], "AMBER", "{description}");
        assert!(
            walls["summary"]
                .as_str()
                .unwrap()
                .starts_with("Could not tell")
        );
        assert_eq!(walls["details"]["verdict"], "cannot_tell");
        // The band is still rated.
        assert_eq!(card_with(&report, "epc.rental-minimum")["severity"], "RED");
    }
}

#[tokio::test]
async fn a_certificate_over_ten_years_old_is_amber_with_the_doubt_on_every_card() {
    let server = server_with(
        "2014-03-04",
        ok(&json!({
            "registration_date": "2014-03-04",
            "current_energy_efficiency_band": "B",
            "walls": [{ "description": "Cavity wall, filled cavity" }],
        })),
    )
    .await;
    let report = report_for(&server).await;

    assert_eq!(report.cards.len(), 4);
    let certificate = card_with(&report, "epc.certificate");
    assert_eq!(certificate["severity"], "AMBER");
    assert_eq!(certificate["details"]["expired"], true);
    assert_eq!(certificate["details"]["valid_until"], "2024-03-04");
    // Band B is no comfort from an expired certificate.
    assert_eq!(
        card_with(&report, "epc.rental-minimum")["severity"],
        "AMBER"
    );
    for card in &report.cards {
        let text = serde_json::to_string(card).unwrap();
        assert!(text.contains("more than 10 years ago"), "{text}");
    }
}

#[tokio::test]
async fn the_rating_follows_the_certificates_band_and_walls() {
    // band, walls, expected rental, expected solid walls.
    let cases = [
        (
            "G",
            "Solid brick, as built, no insulation (assumed)",
            "RED",
            "RED",
        ),
        (
            "E",
            "Sandstone, as built, no insulation (assumed)",
            "AMBER",
            "RED",
        ),
        (
            "D",
            "Solid brick, as built, no insulation (assumed)",
            "AMBER",
            "AMBER",
        ),
        (
            "C",
            "Solid brick, as built, no insulation (assumed)",
            "INFO",
            "INFO",
        ),
        (
            "E",
            "Solid brick, with internal insulation",
            "AMBER",
            "INFO",
        ),
    ];
    for (band, walls, rental, solid) in cases {
        let server = server_with(
            "2024-01-02",
            ok(&json!({
                "current_energy_efficiency_band": band,
                "walls": [{ "description": walls }],
            })),
        )
        .await;
        let report = report_for(&server).await;
        assert_eq!(
            card_with(&report, "epc.rental-minimum")["severity"],
            rental,
            "{band} {walls}"
        );
        assert_eq!(
            card_with(&report, "epc.solid-walls")["severity"],
            solid,
            "{band} {walls}"
        );
    }
}

#[tokio::test]
async fn an_address_matched_uprn_is_said_on_every_card() {
    let server = server_with(
        "2024-01-02",
        ok(&json!({ "uprn_source": "Address Matched" })),
    )
    .await;
    let report = report_for(&server).await;
    for card in &report.cards {
        let text = serde_json::to_string(card).unwrap();
        assert!(text.contains("matched this certificate"), "{text}");
    }
}
