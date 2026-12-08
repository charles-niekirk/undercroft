//! The EPC client, through the engine's cache: replayed fixtures
//! (`fixtures/epc/`) for the shapes the API sends, and wiremock for requests,
//! paging, failures, limits and caching.
//!
//! The client makes no cards, so the tests drive it from a `Probe` source that
//! stands in for the address picker and the energy catches of 3.3 and 3.4.
//!
//! The fixtures follow the structure of the live API's responses (December
//! 2026) with fictional values throughout: see `fixtures/README.md`.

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
    Certificate, CertificateNumber, CertificateSummary, EnergyBand, Epc, EpcToken, SearchResults,
    UprnConfidence, UprnSource, latest_per_uprn,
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
    Summaries(SearchResults),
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
            postcode: "ZZ1 1ZZ".parse().unwrap(),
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

    fn search(self) -> SearchResults {
        match self.outcome {
            Some(Outcome::Summaries(s)) => s,
            ref other => panic!("expected summaries, got {other:?} ({:?})", self.reason()),
        }
    }

    /// The certificates found, with none skipped.
    fn summaries(self) -> Vec<CertificateSummary> {
        let found = self.search();
        assert_eq!(found.skipped, 0);
        found.certificates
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
    let summaries = run(replaying(), Task::Postcode("ZZ1 1ZZ"))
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
    assert_eq!(flat3.address.post_town(), Some("EXAMPLETON"));
    assert_eq!(flat3.address.postcode(), Some("ZZ1 1ZZ"));
    assert_eq!(flat3.band, Some(EnergyBand::D));
    assert_eq!(flat3.uprn, Some(Uprn::new(10_000_000_001).unwrap()));
    assert_eq!(flat3.schema_type.as_deref(), Some("RdSAP-Schema-21.0.1"));

    // A certificate with no UPRN, and a line the API sent as null.
    let no_uprn: Vec<_> = summaries.iter().filter(|s| s.uprn.is_none()).collect();
    assert_eq!(no_uprn.len(), 2);
}

#[tokio::test]
async fn the_latest_certificate_is_kept_for_each_property() {
    let summaries = run(replaying(), Task::Postcode("ZZ1 1ZZ"))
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
            // UPRN ...002: four certificates, at two different addresses;
            // the newest wins.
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
    let run = run(replaying(), Task::Postcode("ZZ1 2ZZ")).await;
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
    assert_eq!(c1.rating, Some(61));
    assert_eq!(c1.total_floor_area, Some(27.5));
    assert_eq!(c1.dwelling_type.as_deref(), Some("Ground-floor flat"));
    assert_eq!(c1.country_code.as_deref(), Some("ENG"));
    assert_eq!(c1.walls.len(), 1);
    assert_eq!(c1.walls[0].energy_efficiency_rating, Some(2));
    assert_eq!(
        c1.window.as_ref().unwrap().description,
        "Fully double glazed"
    );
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
    assert_eq!(c3.dwelling_type.as_deref(), Some("Mid-floor flat"));
    assert!(c3.walls[0].description.starts_with("Solid brick"));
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
        "postcode": "ZZ1 1ZZ", "postTown": "EXAMPLETON",
        "currentEnergyEfficiencyBand": "C", "registrationDate": date,
        "uprn": uprn, "schemaType": "RdSAP-Schema-21.0.1"
    })
}

fn page(items: &[Value], next: Option<u32>) -> Value {
    page_of(items, next, items.len())
}

/// A page of a search with `total` records in all.
fn page_of(items: &[Value], next: Option<u32>, total: usize) -> Value {
    json!({
        "data": items,
        "pagination": { "totalRecords": total, "currentPage": 1,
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
        .and(query_param("postcode", "ZZ1 1ZZ"))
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
    let by_postcode = run(epc.clone(), Task::Postcode("ZZ1 1ZZ"))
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
            .respond_with(ResponseTemplate::new(200).set_body_json(page_of(&items, next, 2)))
            .expect(1)
            .mount(&server)
            .await;
    }

    let summaries = run(mocked(&server), Task::Postcode("ZZ1 1ZZ"))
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
            ResponseTemplate::new(200).set_body_json(page_of(
                &[summary_json(
                    "3333-3333-3333-3333-0001",
                    Some(1),
                    "2026-01-01",
                )],
                Some(current + 1),
                1_000,
            ))
        })
        .mount(&server)
        .await;

    let run = run(mocked(&server), Task::Postcode("ZZ1 1ZZ")).await;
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
            "401",
            ResponseTemplate::new(401).set_body_json(json!({"message": "Unauthorized"})),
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
        // In the API's error format, but not its "none found": a moved route
        // must not make every postcode empty for a month.
        (
            "404 api error, other message",
            ResponseTemplate::new(404).set_body_json(json!({"data": {"error": "Route not found"}})),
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

        let postcode = run(mocked(&server), Task::Postcode("ZZ1 1ZZ")).await;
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
    let failed = run_with(&cache, mocked(&server), Task::Postcode("ZZ1 1ZZ"), true).await;
    assert_eq!(failed.reason(), Some(UnavailableReason::UpstreamError));
    let fixed = run_with(&cache, mocked(&server), Task::Postcode("ZZ1 1ZZ"), true).await;
    assert_eq!(fixed.summaries().len(), 1);
}

#[tokio::test]
async fn a_404_with_the_other_endpoints_message_is_an_error_not_none_found() {
    // Each endpoint has its own "none found" message, and only that one counts.
    let search = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(
            ResponseTemplate::new(404)
                .set_body_json(json!({"data": {"error": "Certificate not found"}})),
        )
        .mount(&search)
        .await;
    let found = run(mocked(&search), Task::Postcode("ZZ1 1ZZ")).await;
    assert_eq!(found.reason(), Some(UnavailableReason::UpstreamError));

    let certificate = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(404).set_body_json(
            json!({"data": {"error": "No certificates could be found for that query"}}),
        ))
        .mount(&certificate)
        .await;
    let found = run(
        mocked(&certificate),
        Task::Certificate("1111-1111-1111-1111-0001"),
    )
    .await;
    assert_eq!(found.reason(), Some(UnavailableReason::UpstreamError));
}

#[tokio::test]
async fn an_unrecognised_404_is_not_cached_as_none_found() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(
            ResponseTemplate::new(404).set_body_json(json!({"data": {"error": "Route not found"}})),
        )
        .up_to_n_times(1)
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
    let moved = run_with(&cache, mocked(&server), Task::Postcode("ZZ1 1ZZ"), true).await;
    assert_eq!(moved.reason(), Some(UnavailableReason::UpstreamError));
    let back = run_with(&cache, mocked(&server), Task::Postcode("ZZ1 1ZZ"), true).await;
    assert_eq!(back.summaries().len(), 1);
}

// -- Paging that does not add up --------------------------------------------

#[tokio::test]
async fn a_listing_that_does_not_add_up_is_an_error_not_a_short_list() {
    let one = summary_json("3333-3333-3333-3333-0001", Some(1), "2026-01-01");
    let two = summary_json("3333-3333-3333-3333-0002", Some(2), "2026-02-01");
    let cases: Vec<(&str, Value)> = vec![
        // The API counted five and listed one, and says there is no more.
        ("ends early", page_of(std::slice::from_ref(&one), None, 5)),
        // No next page, though the count says more; same, with the field absent.
        (
            "next page missing",
            json!({"data": [one.clone()], "pagination": {"totalRecords": 2}}),
        ),
        // Skips a page.
        (
            "skips a page",
            page_of(std::slice::from_ref(&one), Some(3), 3),
        ),
        // Does not move on.
        (
            "repeats a page",
            page_of(std::slice::from_ref(&one), Some(1), 3),
        ),
        // No paging block at all.
        ("no pagination", json!({"data": [one.clone(), two.clone()]})),
        // More listed than counted.
        ("lists more", page_of(&[one.clone(), two], None, 1)),
    ];
    for (name, body) in cases {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .respond_with(ResponseTemplate::new(200).set_body_json(body))
            .mount(&server)
            .await;
        let run = run(mocked(&server), Task::Postcode("ZZ1 1ZZ")).await;
        assert_eq!(
            run.reason(),
            Some(UnavailableReason::UpstreamError),
            "{name}"
        );
        assert!(run.outcome.is_none(), "{name}");
    }

    // The count changes between pages.
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(query_param("current_page", "1"))
        .respond_with(ResponseTemplate::new(200).set_body_json(page_of(
            std::slice::from_ref(&one),
            Some(2),
            2,
        )))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(query_param("current_page", "2"))
        .respond_with(ResponseTemplate::new(200).set_body_json(page_of(&[one], None, 3)))
        .mount(&server)
        .await;
    let run = run(mocked(&server), Task::Postcode("ZZ1 1ZZ")).await;
    assert_eq!(run.reason(), Some(UnavailableReason::UpstreamError));
}

#[tokio::test]
async fn one_unreadable_record_is_skipped_and_counted_not_fatal() {
    let good = summary_json("3333-3333-3333-3333-0001", Some(1), "2026-01-01");
    // Right number, but a date that is not one; and no number at all.
    let bad_date = summary_json("3333-3333-3333-3333-0002", Some(2), "last Tuesday");
    let bad_number = json!({"addressLine1": "1 Example Street", "registrationDate": "2026-01-01"});
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(page(&[good, bad_date, bad_number], None)),
        )
        .expect(1)
        .mount(&server)
        .await;

    // The skip is counted, and stays counted when the search is served from
    // the cache.
    let cache = Cache::builder().build();
    for _ in 0..2 {
        let found = run_with(&cache, mocked(&server), Task::Postcode("ZZ1 1ZZ"), true)
            .await
            .search();
        assert_eq!(found.skipped, 2);
        assert_eq!(found.certificates.len(), 1);
        assert_eq!(
            found.certificates[0].certificate_number.as_str(),
            "3333-3333-3333-3333-0001"
        );
    }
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
        Task::Postcode("ZZ1 1ZZ"),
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
        .and(query_param("postcode", "ZZ1 1ZZ"))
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
        .and(query_param("postcode", "ZZ1 2ZZ"))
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
        let found = run_with(&cache, mocked(&server), Task::Postcode("ZZ1 1ZZ"), true).await;
        assert_eq!(found.summaries().len(), 1);
        let none = run_with(&cache, mocked(&server), Task::Postcode("ZZ1 2ZZ"), true).await;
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
    let summaries = run(replaying(), Task::Postcode("ZZ1 1ZZ"))
        .await
        .summaries();
    let shown = format!("{summaries:?}");
    assert!(!shown.contains("Example Street"), "{shown}");
    assert!(shown.contains("hidden"));

    let epc = mocked(&MockServer::start().await);
    assert!(!format!("{epc:?}").contains(TOKEN));
}

// -- The fixtures -----------------------------------------------------------

/// Fixture values that are made up. Anything else in an address, a postcode
/// or an identifier of a fixture is not.
const FICTIONAL_ADDRESS_LINES: &[&str] = &[
    "Flat 1",
    "Flat 3",
    "Flat 5",
    "Top Floor Flat",
    "Example House",
    "Example Quarter",
    "1 Example Street",
    "2 Example Street",
    "6 Example Street",
    "8 Example Street",
    "8 example street",
];
const FICTIONAL_TOWNS: &[&str] = &["EXAMPLETON", "Exampleton"];
const FICTIONAL_POSTCODES: &[&str] = &["ZZ1 1ZZ", "ZZ1 2ZZ"];
const FICTIONAL_COUNCILS: &[&str] = &["Example Council"];
const FICTIONAL_CONSTITUENCIES: &[&str] = &["Example North"];
const FICTIONAL_UPRNS: &[u64] = &[
    10_000_000_001,
    10_000_000_002,
    10_000_000_003,
    10_000_000_004,
    // `epc-fallback`'s UPRN with no certificate (xtask `EPC_FALLBACK_UPRN`).
    999_000_000_001,
];
/// The register's stock wording for a certificate's fabric and heating, which
/// the catches read. Free text the assessor's software composes, so it should
/// never name a place: a fixture whose description is not one of these has
/// text in it that was not checked.
const STOCK_DESCRIPTIONS: &[&str] = &[
    "(another dwelling above)",
    "Boiler and radiators, mains gas",
    "Flat, limited insulation",
    "From main system",
    "Fully double glazed",
    "Pitched, 100 mm loft insulation",
    "Solid brick, as built, no insulation (assumed)",
    "Solid, no insulation (assumed)",
];
const STOCK_DWELLING_TYPES: &[&str] = &[
    "Ground-floor flat",
    "Mid-floor flat",
    "Top-floor maisonette",
];
const FICTIONAL_NUMBER_PREFIXES: &[&str] = &["1111-1111-1111-1111-", "2222-2222-2222-2222-"];

/// The recorded fixtures (`fixtures/epc/` and every
/// `fixtures/scenarios/*/epc/`) are public: they must hold no token and nothing that
/// identifies a real property. The licence limits the address and postcode
/// fields and UK GDPR covers them, and a real postcode, date and rating
/// together would find the certificate in the public register. So every
/// address line, town, postcode, council, certificate number and UPRN must be
/// one of the made-up values above, in the request as well as the response.
///
/// A fresh `cargo xtask fixtures record` fails this on purpose: edit the new
/// fixtures to made-up values, perturbing dates, ratings and floor areas.
#[test]
fn the_fixtures_hold_no_token_and_only_fictional_identifying_values() {
    let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures");
    // The client's fixtures, and every contract scenario's EPC fixtures.
    let mut dirs = vec![fixtures.join("epc")];
    for scenario in std::fs::read_dir(fixtures.join("scenarios")).unwrap() {
        let epc = scenario.unwrap().path().join("epc");
        if epc.is_dir() {
            dirs.push(epc);
        }
    }
    let paths: Vec<_> = dirs
        .iter()
        .flat_map(|dir| std::fs::read_dir(dir).unwrap())
        .map(|entry| entry.unwrap().path())
        .collect();
    let mut files = 0;
    for path in paths {
        let text = std::fs::read_to_string(&path).unwrap();
        let doc: Value = serde_json::from_str(&text).unwrap();
        files += 1;
        assert!(!text.to_lowercase().contains("bearer"), "{path:?}");

        // The recorder writes the header, redacted.
        if let Some(headers) = doc["request"].get("headers") {
            for (name, value) in headers.as_object().unwrap() {
                assert_eq!(value, "REDACTED", "{path:?}: request header {name}");
            }
        }
        // The request names only made-up values.
        let key = doc["key"].as_str().unwrap();
        assert!(!key.contains('@'), "{key}");
        for (name, value) in url_query(key) {
            match name.as_str() {
                "postcode" => assert!(FICTIONAL_POSTCODES.contains(&value.as_str()), "{key}"),
                "certificate_number" => assert!(is_fictional_number(&value), "{key}"),
                "uprn" => assert!(
                    FICTIONAL_UPRNS.contains(&value.parse().unwrap_or(0)),
                    "{key}"
                ),
                _ => {}
            }
        }

        walk(&doc["response"], &mut |name, value| {
            let allowed: Option<&[&str]> = match name {
                "addressLine1" | "addressLine2" | "addressLine3" | "addressLine4"
                | "address_line_1" | "address_line_2" | "address_line_3" | "address_line_4" => {
                    Some(FICTIONAL_ADDRESS_LINES)
                }
                "postTown" | "post_town" => Some(FICTIONAL_TOWNS),
                "postcode" => Some(FICTIONAL_POSTCODES),
                "council" => Some(FICTIONAL_COUNCILS),
                "constituency" => Some(FICTIONAL_CONSTITUENCIES),
                // The free text the catches (3.4) read.
                "description" => Some(STOCK_DESCRIPTIONS),
                "dwelling_type" => Some(STOCK_DWELLING_TYPES),
                _ => None,
            };
            // The register sends some free text as `{ "value": ..., "language": ... }`.
            let value = match value {
                Value::Object(object) if matches!(name, "description" | "dwelling_type") => {
                    object.get("value").unwrap_or(value)
                }
                other => other,
            };
            match (allowed, value) {
                (_, Value::Null) | (None, _) => {}
                (Some(allowed), Value::String(text)) => {
                    assert!(
                        allowed.contains(&text.as_str()),
                        "{path:?}: {name} = {text}"
                    );
                }
                (Some(_), other) => panic!("{path:?}: {name} is {other}"),
            }
            if name == "certificateNumber" {
                assert!(is_fictional_number(value.as_str().unwrap()), "{path:?}");
            }
            if name == "uprn" && !value.is_null() {
                assert!(
                    FICTIONAL_UPRNS.contains(&value.as_u64().unwrap()),
                    "{path:?}: uprn = {value}"
                );
            }
        });
    }
    assert!(files >= 8, "{files} fixtures");
}

fn is_fictional_number(number: &str) -> bool {
    FICTIONAL_NUMBER_PREFIXES
        .iter()
        .any(|prefix| number.starts_with(prefix))
}

fn url_query(key: &str) -> Vec<(String, String)> {
    let url = key.split_once(' ').map_or(key, |(_, url)| url);
    Url::parse(url)
        .unwrap()
        .query_pairs()
        .map(|(name, value)| (name.into_owned(), value.into_owned()))
        .collect()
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
