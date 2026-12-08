//! The EPC client, through the engine's cache: replayed fixtures
//! (`fixtures/epc/`) for the shapes the API sends, and wiremock for requests,
//! paging, failures, limits and caching.
//!
//! The client makes no cards, so the tests drive it from a `Probe` source that
//! stands in for the address picker and the energy catches of 3.3 and 3.4.
//!
//! The fixtures are recorded from the live API (December 2026) with every
//! address, certificate number and UPRN replaced by a made-up one: see
//! `fixtures/README.md`.

use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{Value, json};
use undercroft_cache::Cache;
use undercroft_core::{
    CardId, CatchCard, Category, Coordinates, Country, MatchType, OGL_V3, Postcode, Precision,
    PropertyReport, Rating, ReportQuery, SourceId, SourceRef, UnavailableReason, Uprn, Wgs84,
};
use undercroft_engine::{
    Engine, Fetcher, ReportContext, Requirements, Retrieval, Source, SourceError, StandIn, coverage,
};
use undercroft_sources::SourcesConfig;
use undercroft_sources::epc::{
    Certificate, CertificateNumber, CertificateSummary, EnergyBand, Epc, EpcToken, UprnConfidence,
    UprnSource, latest_per_uprn,
};
use undercroft_upstream::{FixtureMode, UpstreamConfig, Url};
use wiremock::matchers::{header, method, path, query_param};
use wiremock::{Mock, MockServer, Request, ResponseTemplate};

const TOKEN: &str = "test-token-0123456789";
const SEARCH: &str = "/api/domestic/search";
const CERTIFICATE: &str = "/api/certificate";

// -- The probe --------------------------------------------------------------

#[derive(Debug, Clone)]
enum Task {
    Postcode(&'static str),
    Uprn(u64),
    Certificate(&'static str),
}

#[derive(Debug)]
enum Outcome {
    Summaries(Vec<CertificateSummary>),
    Certificate(Option<Box<Certificate>>),
}

/// A source whose only job is to call the EPC client the way 3.3 and 3.4 will,
/// and keep what it got.
struct Probe {
    epc: Epc,
    task: Task,
    /// Declare the token as a requirement, as a real source built on the
    /// client would.
    requires_token: bool,
    seen: Arc<Mutex<Vec<Outcome>>>,
}

impl Source for Probe {
    type Payload = Outcome;

    fn id(&self) -> SourceId {
        SourceId::Epc
    }

    fn jurisdictions(&self) -> &'static [Country] {
        coverage::ENGLAND_AND_WALES
    }

    fn requires(&self) -> Requirements {
        if self.requires_token {
            self.epc.requirements()
        } else {
            Requirements::coordinates()
        }
    }

    fn ttl(&self) -> Duration {
        Duration::from_secs(60)
    }

    fn timeout(&self) -> Duration {
        Duration::from_secs(5)
    }

    fn breakers(&self) -> Vec<undercroft_upstream::BreakerState> {
        self.epc.breakers()
    }

    fn stand_in(&self) -> StandIn {
        StandIn::new(
            CardId::from_static("epc.rating"),
            Category::RunningCosts,
            "Energy performance",
            source_ref(),
        )
    }

    async fn fetch(&self, _ctx: &ReportContext, fx: &Fetcher) -> Result<Outcome, SourceError> {
        Ok(match &self.task {
            Task::Postcode(postcode) => {
                let postcode: Postcode = postcode.parse().unwrap();
                Outcome::Summaries(self.epc.search_postcode(fx, &postcode).await?)
            }
            Task::Uprn(uprn) => {
                Outcome::Summaries(self.epc.search_uprn(fx, Uprn::new(*uprn).unwrap()).await?)
            }
            Task::Certificate(number) => {
                let number: CertificateNumber = number.parse().unwrap();
                Outcome::Certificate(self.epc.certificate(fx, &number).await?.map(Box::new))
            }
        })
    }

    fn classify(
        &self,
        _ctx: &ReportContext,
        outcome: Outcome,
        retrieval: &Retrieval,
    ) -> Vec<CatchCard> {
        self.seen.lock().unwrap().push(outcome);
        vec![CatchCard::rated(
            CardId::from_static("epc.rating"),
            Category::RunningCosts,
            Rating::Info,
            retrieval.provenance(source_ref(), MatchType::PostcodeMatch),
            "Energy performance",
            "A probe card.",
        )]
    }
}

fn source_ref() -> SourceRef {
    SourceRef::new(
        SourceId::Epc,
        "EPC register",
        "https://get-energy-performance-data.communities.gov.uk/",
        OGL_V3,
    )
}

fn ctx() -> ReportContext {
    ReportContext::new(
        ReportQuery {
            postcode: "BA1 1LN".parse().unwrap(),
            uprn: None,
        },
        Precision::PostcodeCentroidOnly,
        Coordinates {
            wgs84: Wgs84 {
                latitude: 51.381_134,
                longitude: -2.359_001,
            },
            bng: None,
        },
        Country::England,
    )
}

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

/// What a probe saw, and the report it made.
struct Run {
    outcome: Option<Outcome>,
    report: PropertyReport,
}

impl Run {
    fn reason(&self) -> Option<UnavailableReason> {
        self.report.cards[0].unavailable_reason()
    }

    fn summaries(self) -> Vec<CertificateSummary> {
        match self.outcome {
            Some(Outcome::Summaries(s)) => s,
            ref other => panic!("expected summaries, got {other:?} ({:?})", self.reason()),
        }
    }

    fn certificate(self) -> Option<Certificate> {
        match self.outcome {
            Some(Outcome::Certificate(c)) => c.map(|c| *c),
            ref other => panic!(
                "expected a certificate, got {other:?} ({:?})",
                self.reason()
            ),
        }
    }
}

async fn run_with(cache: &Cache, epc: Epc, task: Task, requires_token: bool) -> Run {
    let seen = Arc::default();
    let engine = Engine::builder(cache.clone())
        .source(Probe {
            epc,
            task,
            requires_token,
            seen: Arc::clone(&seen),
        })
        .build()
        .unwrap();
    let report = engine.report(ctx()).await;
    let outcome = seen.lock().unwrap().pop();
    Run { outcome, report }
}

async fn run(epc: Epc, task: Task) -> Run {
    run_with(&Cache::builder().build(), epc, task, true).await
}

fn replaying() -> Epc {
    Epc::new(&config(Some(TOKEN), FixtureMode::Replay)).unwrap()
}

fn mocked(server: &MockServer) -> Epc {
    Epc::with_base_url(
        &config(Some(TOKEN), FixtureMode::Off),
        &Url::parse(&server.uri()).unwrap(),
    )
    .unwrap()
}

// -- What the API really sends ----------------------------------------------

#[tokio::test]
async fn a_postcode_search_decodes_the_recorded_summaries() {
    let summaries = run(replaying(), Task::Postcode("BA1 1LN"))
        .await
        .summaries();

    assert_eq!(summaries.len(), 8);
    // Newest first, and the same date in certificate-number order.
    let dates: Vec<_> = summaries.iter().map(|s| s.registration_date).collect();
    assert!(dates.windows(2).all(|w| w[0] >= w[1]), "{dates:?}");

    let flat3 = &summaries[0];
    assert_eq!(
        flat3.certificate_number.as_str(),
        "2222-2222-2222-2222-0001"
    );
    assert_eq!(flat3.address.lines(), ["Flat 3", "8 Example Street"]);
    assert_eq!(flat3.address.post_town(), Some("BATH"));
    assert_eq!(flat3.address.postcode(), Some("BA1 1LN"));
    assert_eq!(flat3.band, Some(EnergyBand::D));
    assert_eq!(flat3.uprn, Some(Uprn::new(10_000_000_001).unwrap()));
    assert_eq!(flat3.schema_type.as_deref(), Some("RdSAP-Schema-21.0.1"));

    // A certificate with no UPRN, and a line the API sent as null.
    let no_uprn: Vec<_> = summaries.iter().filter(|s| s.uprn.is_none()).collect();
    assert_eq!(no_uprn.len(), 2);
}

#[tokio::test]
async fn the_latest_certificate_is_kept_for_each_property() {
    let summaries = run(replaying(), Task::Postcode("BA1 1LN"))
        .await
        .summaries();
    let latest = latest_per_uprn(summaries);

    let numbers: Vec<&str> = latest
        .iter()
        .map(|s| s.certificate_number.as_str())
        .collect();
    assert_eq!(
        numbers,
        [
            // UPRN ...001: one certificate.
            "2222-2222-2222-2222-0001",
            // UPRN ...002: four certificates, two on the same newest day
            // for different addresses; the higher number wins the tie.
            "2222-2222-2222-2222-0002",
            // UPRN ...003.
            "2222-2222-2222-2222-0008",
            // No UPRN: two certificates for one address (the case of the
            // lines differs), so the newer.
            "2222-2222-2222-2222-0006",
        ]
    );
}

#[tokio::test]
async fn a_uprn_search_is_zero_padded_and_decodes() {
    let summaries = run(replaying(), Task::Uprn(10_000_000_002))
        .await
        .summaries();
    assert_eq!(summaries.len(), 4);
    assert!(
        summaries
            .iter()
            .all(|s| s.uprn == Some(Uprn::new(10_000_000_002).unwrap()))
    );
    // The API reuses one UPRN for flats at two different addresses
    // (address matching): the client reports both and does not judge.
    assert!(
        summaries
            .iter()
            .any(|s| s.address.lines()[1].starts_with('6'))
    );
}

#[tokio::test]
async fn no_certificates_is_an_empty_list_not_an_error() {
    let run = run(replaying(), Task::Postcode("SW1A 2AA")).await;
    assert_eq!(run.reason(), None);
    assert_eq!(run.summaries().len(), 0);
}

#[tokio::test]
async fn a_certificate_decodes_and_tells_where_its_uprn_came_from() {
    let c1 = run(replaying(), Task::Certificate("1111-1111-1111-1111-0001"))
        .await
        .certificate()
        .expect("a certificate");
    assert_eq!(c1.certificate_number.as_str(), "1111-1111-1111-1111-0001");
    assert_eq!(c1.uprn_source, UprnSource::AddressMatched);
    assert_eq!(c1.uprn_confidence(), Some(UprnConfidence::Lower));
    assert_eq!(c1.band, Some(EnergyBand::D));
    assert_eq!(c1.potential_band, Some(EnergyBand::C));
    assert_eq!(c1.rating, Some(68));
    assert_eq!(c1.total_floor_area, Some(24.0));
    assert_eq!(c1.dwelling_type.as_deref(), Some("Mid-floor flat"));
    assert_eq!(c1.country_code.as_deref(), Some("ENG"));
    assert_eq!(c1.walls.len(), 1);
    assert_eq!(c1.walls[0].energy_efficiency_rating, Some(2));
    assert_eq!(c1.window.as_ref().unwrap().description, "Single glazed");
    assert_eq!(c1.address.lines(), ["Flat 3", "8 Example Street"]);

    // An older schema: no window, `heating_cost_current` a bare number and a
    // different SAP version, none of which the client minds.
    let c2 = run(replaying(), Task::Certificate("1111-1111-1111-1111-0002"))
        .await
        .certificate()
        .expect("a certificate");
    assert_eq!(c2.uprn_source, UprnSource::EnergyAssessor);
    assert_eq!(c2.uprn_confidence(), Some(UprnConfidence::Assessor));
    assert_eq!(c2.window, None);
    assert_eq!(c2.address.lines(), ["1 Example Street"]);

    // No UPRN, an empty source, and descriptions the API sent as
    // `{ "value": ..., "language": ... }` instead of plain text.

    let c3 = run(replaying(), Task::Certificate("1111-1111-1111-1111-0003"))
        .await
        .certificate()
        .expect("a certificate");
    assert_eq!(c3.uprn, None);
    assert_eq!(c3.uprn_source, UprnSource::NotRecorded);
    assert_eq!(c3.uprn_confidence(), None);
    assert_eq!(c3.dwelling_type.as_deref(), Some("Top-floor flat"));
    assert!(c3.walls[0].description.starts_with("Sandstone"));
    assert_eq!(
        c3.hot_water.as_ref().unwrap().energy_efficiency_rating,
        Some(1)
    );
}

#[tokio::test]
async fn an_unknown_certificate_number_is_none() {
    let run = run(replaying(), Task::Certificate("1111-1111-1111-1111-9999")).await;
    assert_eq!(run.reason(), None);
    assert!(run.certificate().is_none());
}

// -- Requests ---------------------------------------------------------------

fn summary_json(number: &str, uprn: Option<u64>, date: &str) -> Value {
    json!({
        "certificateNumber": number,
        "addressLine1": "1 Example Street", "addressLine2": null,
        "addressLine3": null, "addressLine4": null,
        "postcode": "BA1 1LN", "postTown": "BATH",
        "currentEnergyEfficiencyBand": "C", "registrationDate": date,
        "uprn": uprn, "schemaType": "RdSAP-Schema-21.0.1"
    })
}

fn page(items: &[Value], next: Option<u32>) -> Value {
    json!({
        "data": items,
        "pagination": { "totalRecords": items.len(), "currentPage": 1,
                        "totalPages": 1, "nextPage": next, "prevPage": null,
                        "pageSize": 5000 }
    })
}

#[tokio::test]
async fn searches_send_the_bearer_token_and_the_documented_parameters() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path(SEARCH))
        .and(header("authorization", format!("Bearer {TOKEN}").as_str()))
        .and(query_param("postcode", "BA1 1LN"))
        .and(query_param("page_size", "5000"))
        .and(query_param("current_page", "1"))
        .respond_with(ResponseTemplate::new(200).set_body_json(page(
            &[summary_json(
                "3333-3333-3333-3333-0001",
                Some(7),
                "2026-01-01",
            )],
            None,
        )))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path(SEARCH))
        .and(header("authorization", format!("Bearer {TOKEN}").as_str()))
        .and(query_param("uprn", "000000000007"))
        .respond_with(ResponseTemplate::new(200).set_body_json(page(
            &[summary_json(
                "3333-3333-3333-3333-0001",
                Some(7),
                "2026-01-01",
            )],
            None,
        )))
        .expect(1)
        .mount(&server)
        .await;

    let epc = mocked(&server);
    let by_postcode = run(epc.clone(), Task::Postcode("BA1 1LN"))
        .await
        .summaries();
    let by_uprn = run(epc, Task::Uprn(7)).await.summaries();
    assert_eq!(by_postcode.len(), 1);
    assert_eq!(by_uprn.len(), 1);

    let requests = server.received_requests().await.unwrap();
    let agent = requests[0]
        .headers
        .get("user-agent")
        .unwrap()
        .to_str()
        .unwrap();
    assert!(agent.starts_with("undercroft/"), "{agent}");
}

#[tokio::test]
async fn a_certificate_request_names_the_number() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path(CERTIFICATE))
        .and(header("authorization", format!("Bearer {TOKEN}").as_str()))
        .and(query_param(
            "certificate_number",
            "1111-1111-1111-1111-0001",
        ))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "data": { "uprn": 5, "uprn_source": "Energy Assessor",
                      "address_line_1": "1 Example Street",
                      "registration_date": "2026-03-16",
                      "current_energy_efficiency_band": "b" }
        })))
        .expect(1)
        .mount(&server)
        .await;

    let certificate = run(
        mocked(&server),
        Task::Certificate("1111-1111-1111-1111-0001"),
    )
    .await
    .certificate()
    .unwrap();
    assert_eq!(certificate.band, Some(EnergyBand::B));
    assert_eq!(certificate.rating, None);
    assert_eq!(certificate.walls, []);
}

#[tokio::test]
async fn a_search_follows_the_pages() {
    let server = MockServer::start().await;
    for (number, next, items) in [
        (
            1,
            Some(2),
            vec![summary_json(
                "3333-3333-3333-3333-0001",
                Some(1),
                "2026-01-01",
            )],
        ),
        (
            2,
            None,
            vec![summary_json(
                "3333-3333-3333-3333-0002",
                Some(2),
                "2026-02-01",
            )],
        ),
    ] {
        Mock::given(method("GET"))
            .and(path(SEARCH))
            .and(query_param("current_page", number.to_string().as_str()))
            .respond_with(ResponseTemplate::new(200).set_body_json(page(&items, next)))
            .expect(1)
            .mount(&server)
            .await;
    }

    let summaries = run(mocked(&server), Task::Postcode("BA1 1LN"))
        .await
        .summaries();
    assert_eq!(summaries.len(), 2);
}

#[tokio::test]
async fn paging_that_does_not_end_is_an_error_not_a_short_list() {
    let server = MockServer::start().await;
    // Every page says there is another, past the page budget.
    Mock::given(method("GET"))
        .and(path(SEARCH))
        .respond_with(|request: &Request| {
            let current: u32 = request
                .url
                .query_pairs()
                .find(|(name, _)| name == "current_page")
                .and_then(|(_, value)| value.parse().ok())
                .unwrap();
            ResponseTemplate::new(200).set_body_json(page(
                &[summary_json(
                    "3333-3333-3333-3333-0001",
                    Some(1),
                    "2026-01-01",
                )],
                Some(current + 1),
            ))
        })
        .mount(&server)
        .await;

    let run = run(mocked(&server), Task::Postcode("BA1 1LN")).await;
    assert_eq!(run.reason(), Some(UnavailableReason::UpstreamError));
    assert!(run.outcome.is_none());
}

// -- Failures are never "no certificates" -----------------------------------

#[tokio::test]
async fn failures_make_the_source_unavailable_and_are_never_read_as_empty() {
    let cases: Vec<(&str, ResponseTemplate, UnavailableReason)> = vec![
        // A bad or missing token: plain text from the CDN.
        (
            "403",
            ResponseTemplate::new(403).set_body_string("Access denied. Bad authentication header."),
            UnavailableReason::UpstreamError,
        ),
        (
            "400",
            ResponseTemplate::new(400)
                .set_body_json(json!({"data": {"error": "The search query was invalid"}})),
            UnavailableReason::UpstreamError,
        ),
        // A 404 from a gateway, not the API's own "none found".
        (
            "404 html",
            ResponseTemplate::new(404).set_body_string("<html>Not Found</html>"),
            UnavailableReason::UpstreamError,
        ),
        (
            "404 other json",
            ResponseTemplate::new(404).set_body_json(json!({"message": "Not Found"})),
            UnavailableReason::UpstreamError,
        ),
        (
            "500",
            ResponseTemplate::new(500),
            UnavailableReason::UpstreamError,
        ),
        (
            "200 not json",
            ResponseTemplate::new(200).set_body_string("<html>maintenance</html>"),
            UnavailableReason::UpstreamError,
        ),
        (
            "200 wrong shape",
            ResponseTemplate::new(200).set_body_json(json!({"data": {"error": "x"}})),
            UnavailableReason::UpstreamError,
        ),
        (
            "429",
            ResponseTemplate::new(429).insert_header("retry-after", "120"),
            UnavailableReason::RateLimited,
        ),
        (
            "204",
            ResponseTemplate::new(204),
            UnavailableReason::UpstreamError,
        ),
    ];
    for (name, response, reason) in cases {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .respond_with(response)
            .mount(&server)
            .await;

        let postcode = run(mocked(&server), Task::Postcode("BA1 1LN")).await;
        assert_eq!(postcode.reason(), Some(reason), "{name}: postcode search");
        assert!(postcode.outcome.is_none(), "{name}");

        let certificate = run(
            mocked(&server),
            Task::Certificate("1111-1111-1111-1111-0001"),
        )
        .await;
        assert_eq!(certificate.reason(), Some(reason), "{name}: certificate");
    }
}

#[tokio::test]
async fn a_failed_search_is_not_cached_as_empty() {
    let server = MockServer::start().await;
    // The first report's attempt and its two retries fail; the next report
    // gets an answer.
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(503))
        .up_to_n_times(3)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(200).set_body_json(page(
            &[summary_json(
                "3333-3333-3333-3333-0001",
                Some(1),
                "2026-01-01",
            )],
            None,
        )))
        .mount(&server)
        .await;

    let cache = Cache::builder().build();
    let failed = run_with(&cache, mocked(&server), Task::Postcode("BA1 1LN"), true).await;
    assert_eq!(failed.reason(), Some(UnavailableReason::UpstreamError));
    let fixed = run_with(&cache, mocked(&server), Task::Postcode("BA1 1LN"), true).await;
    assert_eq!(fixed.summaries().len(), 1);
}

// -- Not configured ---------------------------------------------------------

#[tokio::test]
async fn without_a_token_nothing_is_called_and_the_source_is_not_configured() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(200))
        .expect(0)
        .mount(&server)
        .await;
    let epc = Epc::with_base_url(
        &config(None, FixtureMode::Off),
        &Url::parse(&server.uri()).unwrap(),
    )
    .unwrap();
    assert!(!epc.is_configured());

    // A source that declares the requirement is never called.
    let declared = run_with(
        &Cache::builder().build(),
        epc.clone(),
        Task::Postcode("BA1 1LN"),
        true,
    )
    .await;
    assert_eq!(declared.reason(), Some(UnavailableReason::NotConfigured));
    assert!(declared.outcome.is_none());

    // One that forgot to declare it still gets `NotConfigured` from the client.
    let forgot = run_with(
        &Cache::builder().build(),
        epc,
        Task::Certificate("1111-1111-1111-1111-0001"),
        false,
    )
    .await;
    assert_eq!(forgot.reason(), Some(UnavailableReason::NotConfigured));
}

// -- Caching ----------------------------------------------------------------

#[tokio::test]
async fn searches_and_certificates_are_cached_including_empty_ones() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path(SEARCH))
        .and(query_param("postcode", "BA1 1LN"))
        .respond_with(ResponseTemplate::new(200).set_body_json(page(
            &[summary_json(
                "3333-3333-3333-3333-0001",
                Some(1),
                "2026-01-01",
            )],
            None,
        )))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path(SEARCH))
        .and(query_param("postcode", "SW1A 2AA"))
        .respond_with(ResponseTemplate::new(404).set_body_json(
            json!({"data": {"error": "No certificates could be found for that query"}}),
        ))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path(CERTIFICATE))
        .respond_with(
            ResponseTemplate::new(404)
                .set_body_json(json!({"data": {"error": "Certificate not found"}})),
        )
        .expect(1)
        .mount(&server)
        .await;

    // Two engines (two reports) sharing one cache: the second is served from it.
    let cache = Cache::builder().build();
    for _ in 0..2 {
        let found = run_with(&cache, mocked(&server), Task::Postcode("BA1 1LN"), true).await;
        assert_eq!(found.summaries().len(), 1);
        let none = run_with(&cache, mocked(&server), Task::Postcode("SW1A 2AA"), true).await;
        assert_eq!(none.summaries().len(), 0);
        let missing = run_with(
            &cache,
            mocked(&server),
            Task::Certificate("1111-1111-1111-1111-9999"),
            true,
        )
        .await;
        assert!(missing.certificate().is_none());
    }
}

// -- Types ------------------------------------------------------------------

#[test]
fn certificate_numbers_are_checked_before_they_reach_a_query() {
    assert!(
        "2529-9973-2310-7703-1683"
            .parse::<CertificateNumber>()
            .is_ok()
    );
    assert!(
        " 2529-9973-2310-7703-1683 "
            .parse::<CertificateNumber>()
            .is_ok()
    );
    for bad in [
        "",
        "2529-9973-2310-7703",
        "2529-9973-2310-7703-16830",
        "2529-9973-2310-7703-168a",
        "2529-9973-2310-7703-1683&x=1",
        "2529997323107703168",
        "LMK123456789",
    ] {
        assert!(bad.parse::<CertificateNumber>().is_err(), "{bad:?}");
    }
}

#[tokio::test]
async fn addresses_do_not_show_in_debug_output() {
    let summaries = run(replaying(), Task::Postcode("BA1 1LN"))
        .await
        .summaries();
    let shown = format!("{summaries:?}");
    assert!(!shown.contains("Example Street"), "{shown}");
    assert!(shown.contains("hidden"));

    let epc = mocked(&MockServer::start().await);
    assert!(!format!("{epc:?}").contains(TOKEN));
}

// -- The fixtures -----------------------------------------------------------

/// The recorded fixtures are public: they must hold no token and no real
/// address (the licence and UK GDPR forbid it), so every address in them is
/// made up.
#[test]
fn the_fixtures_hold_no_token_and_only_made_up_addresses() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/epc");
    let mut files = 0;
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        let text = std::fs::read_to_string(&path).unwrap();
        let doc: Value = serde_json::from_str(&text).unwrap();
        files += 1;
        assert!(!text.to_lowercase().contains("bearer"), "{path:?}");
        assert!(doc["request"].get("headers").is_none(), "{path:?}");
        walk(&doc, &mut |name, value| {
            let is_address = name.starts_with("addressLine") || name.starts_with("address_line");
            if let (true, Value::String(text)) = (is_address, value) {
                assert!(
                    text.to_lowercase().contains("example")
                        || text.starts_with("Flat ")
                        || text.starts_with("Top Floor"),
                    "{path:?}: {name} = {text}"
                );
            }
        });
    }
    assert!(files >= 7, "{files} fixtures");
}

fn walk(value: &Value, visit: &mut impl FnMut(&str, &Value)) {
    match value {
        Value::Object(map) => {
            for (name, value) in map {
                visit(name, value);
                walk(value, visit);
            }
        }
        Value::Array(items) => items.iter().for_each(|item| walk(item, visit)),
        _ => {}
    }
}
