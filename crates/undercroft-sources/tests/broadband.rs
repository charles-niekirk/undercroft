//! The broadband source end to end through the engine: replayed fixtures
//! (`fixtures/ofcom_broadband/`, with made-up postcodes and UPRNs) for the
//! shapes Ofcom sends, and wiremock for requests, failures, caching and the
//! key. Never the live API.

use std::path::Path;
use std::time::Duration;

use serde_json::{Value, json};
use undercroft_cache::Cache;
use undercroft_core::{
    Coordinates, Country, Precision, PropertyReport, ReportQuery, SourceId, Uprn, Wgs84,
};
use undercroft_engine::{Engine, ReportContext, Run, Source};
use undercroft_sources::SourcesConfig;
use undercroft_sources::broadband::{
    Broadband, DEFAULT_RATE_LIMIT, KEY_ENV, MAX_TTL, OfcomKey, TTL, attributions,
};
use undercroft_upstream::{FixtureMode, Instant, UpstreamConfig, Url};
use wiremock::matchers::{header, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

const KEY: &str = "test-key-0123456789abcdef";
/// Fixtures: a postcode Ofcom does not know (a real recorded 404), one with
/// a Basic, a Superfast and an Ultrafast address and one without a
/// prediction, and one where every address has Ultrafast.
const UNKNOWN: &str = "ZZ1 1ZZ";
const MIXED: &str = "ZZ1 2ZZ";
const FAST: &str = "ZZ1 3ZZ";
const ULTRAFAST_FLAT: u64 = 900_000_000_101;
const SUPERFAST_FLAT: u64 = 900_000_000_102;
const BASIC_FLAT: u64 = 900_000_000_103;
const NO_PREDICTION_FLAT: u64 = 900_000_000_104;
const NOT_LISTED: u64 = 900_000_000_199;

fn ctx(postcode: &str, uprn: Option<u64>) -> ReportContext {
    let uprn = uprn.map(|u| Uprn::new(u).unwrap());
    let mut ctx = ReportContext::new(
        ReportQuery {
            postcode: postcode.parse().unwrap(),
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

fn config(key: Option<&str>, fixtures: FixtureMode) -> SourcesConfig {
    SourcesConfig {
        upstream: UpstreamConfig {
            fixtures,
            ..UpstreamConfig::default()
        },
        ofcom_key: key.map(|k| OfcomKey::new(k).unwrap()),
        ..SourcesConfig::default()
    }
}

fn engine(source: Broadband) -> Engine {
    Engine::builder(Cache::builder().build())
        .deadline(Duration::from_secs(6))
        .source(source)
        .build()
        .unwrap()
}

fn replaying() -> Engine {
    engine(Broadband::new(&config(Some(KEY), FixtureMode::Replay)).unwrap())
}

fn mocked(server: &MockServer) -> Engine {
    engine(
        Broadband::with_base_url(
            &UpstreamConfig::default(),
            &Url::parse(&server.uri()).unwrap(),
            OfcomKey::new(KEY).unwrap(),
            DEFAULT_RATE_LIMIT,
        )
        .unwrap(),
    )
}

async fn run(engine: &Engine, ctx: ReportContext) -> Run {
    engine
        .run_until(ctx, Instant::now() + Duration::from_secs(6))
        .await
}

fn the_card(report: &PropertyReport) -> Value {
    assert_eq!(report.cards.len(), 1, "{:?}", report.cards);
    serde_json::to_value(&report.cards[0]).unwrap()
}

async fn card_at(engine: &Engine, postcode: &str, uprn: Option<u64>) -> Value {
    let run = run(engine, ctx(postcode, uprn)).await;
    let card = the_card(&run.report);
    // Ofcom's acknowledgement and disclaimer accompany its data, i.e. a
    // rated card.
    let expected = if card["severity"] == "UNAVAILABLE" {
        vec![]
    } else {
        attributions()
    };
    assert_eq!(run.report.attributions, expected, "{card:#}");
    card
}

// -- Replayed fixtures ---------------------------------------------------------

#[tokio::test]
async fn an_unknown_postcode_is_info_never_broadband_and_carries_ofcoms_attribution() {
    let engine = replaying();
    for uprn in [None, Some(ULTRAFAST_FLAT)] {
        let card = card_at(&engine, UNKNOWN, uprn).await;
        assert_eq!(card["id"], "broadband.coverage");
        // Rated (not UNAVAILABLE) so that Ofcom's attribution and disclaimer
        // come with it: card_at checks they do.
        assert_eq!(card["severity"], "INFO", "{card:#}");
        assert_eq!(card["provenance"]["match_type"], "POSTCODE_MATCH");
        assert!(card["summary"].as_str().unwrap().contains(
            "Ofcom has no coverage predictions for this postcode (this is not the same as no broadband)"
        ));
        assert_eq!(card["details"]["addresses"], 0);
    }
}

#[tokio::test]
async fn a_postcode_is_rated_by_its_worst_address() {
    let card = card_at(&replaying(), MIXED, None).await;
    assert_eq!(card["severity"], "RED", "{card:#}");
    assert_eq!(card["category"], "CONNECTIVITY");
    assert_eq!(card["provenance"]["match_type"], "POSTCODE_MATCH");
    assert_eq!(card["provenance"]["source_id"], "OFCOM_BROADBAND");
    let details = &card["details"];
    assert_eq!(details["scope"], "postcode");
    assert_eq!(details["addresses"], 4);
    assert_eq!(details["best_down_mbit"], 1800);
    assert_eq!(details["worst_down_mbit"], 9);
    assert_eq!(details["worst_tier"], "Basic");
    assert_eq!(
        details["addresses_by_tier"],
        json!({ "Basic": 1, "Superfast": 1, "Ultrafast": 1, "no_prediction": 1 })
    );
    let summary = card["summary"].as_str().unwrap();
    assert!(summary.contains("summary of the postcode"), "{summary}");
    assert!(summary.contains("not of one property"), "{summary}");
    // Ofcom's rows are not the card: no address, no UPRN.
    let text = card.to_string();
    assert!(!text.contains("EXAMPLE STREET"), "{text}");
    assert!(!text.contains("90000000"), "{text}");
}

#[tokio::test]
async fn a_property_gets_its_own_row() {
    let engine = replaying();
    for (uprn, severity, tier) in [
        (ULTRAFAST_FLAT, "CLEAR", "Ultrafast"),
        (SUPERFAST_FLAT, "AMBER", "Superfast"),
        (BASIC_FLAT, "RED", "Basic"),
    ] {
        let card = card_at(&engine, MIXED, Some(uprn)).await;
        assert_eq!(card["severity"], severity, "{uprn}: {card:#}");
        assert_eq!(card["details"]["tier"], tier);
        assert_eq!(card["provenance"]["match_type"], "UPRN_MATCH");
        assert_eq!(card["details"]["scope"], "property");
    }
    let clear = card_at(&engine, MIXED, Some(ULTRAFAST_FLAT)).await;
    assert!(clear["caveats"].as_array().unwrap().iter().any(|c| {
        c.as_str()
            .unwrap()
            .contains("None recorded in national open data")
    }));
    assert_eq!(clear["details"]["gigabit_capable"], true);

    // A property Ofcom has no prediction for is not "covered".
    let none = card_at(&engine, MIXED, Some(NO_PREDICTION_FLAT)).await;
    assert_eq!(none["severity"], "INFO", "{none:#}");
}

#[tokio::test]
async fn a_uprn_ofcom_does_not_list_is_a_labelled_postcode_summary() {
    let engine = replaying();
    // Its postcode is poor: worth asking about, but not RED for a property
    // that Ofcom said nothing about.
    let card = card_at(&engine, MIXED, Some(NOT_LISTED)).await;
    assert_eq!(card["severity"], "AMBER", "{card:#}");
    assert_eq!(card["provenance"]["match_type"], "POSTCODE_MATCH");
    assert_eq!(card["details"]["property_match"], "uprn_not_in_ofcom_rows");
    assert_eq!(card["title"], "Broadband (postcode summary)");
    assert!(
        card["summary"]
            .as_str()
            .unwrap()
            .contains("no prediction for this property itself")
    );
    // Its postcode is entirely Ultrafast: still not CLEAR.
    let card = card_at(&engine, FAST, Some(NOT_LISTED)).await;
    assert_eq!(card["severity"], "INFO", "{card:#}");
    // Whereas the postcode on its own is.
    let card = card_at(&engine, FAST, None).await;
    assert_eq!(card["severity"], "CLEAR", "{card:#}");
}

// -- Requests ------------------------------------------------------------------

fn rows(n: usize) -> Value {
    let rows: Vec<Value> = (0..n)
        .map(|i| {
            json!({
                "UPRN": 900_000_000_100_u64 + i as u64 + 1,
                "AddressShortDescription": "1, EXAMPLE STREET",
                "PostCode": "ZZ12ZZ",
                "MaxBbPredictedDown": 19, "MaxBbPredictedUp": 1,
                "MaxSfbbPredictedDown": -1, "MaxSfbbPredictedUp": -1,
                "MaxUfbbPredictedDown": 1800, "MaxUfbbPredictedUp": 220,
                "MaxPredictedDown": 1800, "MaxPredictedUp": 220,
            })
        })
        .collect();
    json!({ "PostCode": "ZZ12ZZ", "Count": n, "Availability": rows })
}

fn json_body(status: u16, body: &Value) -> ResponseTemplate {
    ResponseTemplate::new(status).set_body_raw(body.to_string(), "application/json")
}

#[tokio::test]
async fn it_asks_for_the_compact_postcode_with_the_key_in_its_header() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/broadband/coverage/ZZ12ZZ"))
        .and(header("ocp-apim-subscription-key", KEY))
        .and(header("user-agent", undercroft_upstream::USER_AGENT))
        .respond_with(json_body(200, &rows(2)))
        .expect(1)
        .mount(&server)
        .await;

    let card = card_at(&mocked(&server), MIXED, None).await;
    assert_eq!(card["severity"], "CLEAR", "{card:#}");

    // The key is in the header and nowhere else.
    let requests = server.received_requests().await.unwrap();
    assert_eq!(requests.len(), 1);
    assert!(!requests[0].url.as_str().contains(KEY));
    assert_eq!(requests[0].body.len(), 0);
}

#[tokio::test]
async fn a_report_is_cached_and_the_card_says_so() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/broadband/coverage/ZZ12ZZ"))
        .respond_with(json_body(200, &rows(1)))
        .expect(1)
        .mount(&server)
        .await;
    let engine = mocked(&server);

    let first = card_at(&engine, MIXED, None).await;
    assert_eq!(first["provenance"]["cached"], false);
    // Another property in the same postcode reads the same cached rows.
    let second = card_at(&engine, MIXED, Some(900_000_000_101)).await;
    assert_eq!(second["provenance"]["cached"], true);
    assert_eq!(second["provenance"]["match_type"], "UPRN_MATCH");
}

#[tokio::test]
async fn a_failure_is_unavailable_and_never_cached_as_an_empty_postcode() {
    for (status, body, reason) in [
        // A rejected key, with Ofcom's own error body.
        (
            401,
            json!({ "statusCode": 401, "message": "Access denied due to invalid subscription key." }),
            "UPSTREAM_ERROR",
        ),
        (403, json!({ "message": "forbidden" }), "UPSTREAM_ERROR"),
        (500, json!({ "message": "oops" }), "UPSTREAM_ERROR"),
        (429, json!({ "message": "slow down" }), "RATE_LIMITED"),
        // A 404 that is not Ofcom's "Post code not found" is a moved route,
        // not an empty postcode.
        (
            404,
            json!({ "statusCode": 404, "message": "Resource not found" }),
            "UPSTREAM_ERROR",
        ),
        // A body that does not decode.
        (200, json!({ "unexpected": true }), "UPSTREAM_ERROR"),
        // Ofcom's own count disagrees with its list.
        (
            200,
            json!({ "Count": 3, "Availability": [] }),
            "UPSTREAM_ERROR",
        ),
    ] {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .respond_with(json_body(status, &body))
            .mount(&server)
            .await;
        let engine = mocked(&server);

        let run = run(&engine, ctx(MIXED, None)).await;
        let card = the_card(&run.report);
        assert_eq!(card["severity"], "UNAVAILABLE", "{status}: {card:#}");
        assert_eq!(card["unavailable_reason"], reason, "{status}");
        assert_eq!(card["id"], "broadband.coverage");
        assert!(run.cache_for.is_none(), "{status}: a failure is not cached");
        // The next report asks again.
        let before = server.received_requests().await.unwrap().len();
        self::run(&engine, ctx(MIXED, None)).await;
        assert!(
            server.received_requests().await.unwrap().len() > before,
            "{status}"
        );
    }
}

#[tokio::test]
async fn a_row_that_cannot_be_read_is_counted_and_stops_a_clear() {
    let server = MockServer::start().await;
    let mut body = rows(2);
    body["Availability"][1] = json!({ "UPRN": "not a number" });
    Mock::given(method("GET"))
        .respond_with(json_body(200, &body))
        .mount(&server)
        .await;

    let card = card_at(&mocked(&server), MIXED, None).await;
    assert_eq!(card["severity"], "INFO", "{card:#}");
    assert_eq!(card["details"]["unreadable_rows"], 1);
    assert!(
        card["summary"]
            .as_str()
            .unwrap()
            .contains("could not be read")
    );
}

#[tokio::test]
async fn a_listing_cut_short_is_summarised_as_info_with_a_caveat() {
    let server = MockServer::start().await;
    let mut body = rows(2);
    body["Count"] = json!(500);
    Mock::given(method("GET"))
        .respond_with(json_body(200, &body))
        .mount(&server)
        .await;

    // Two Ultrafast rows would be CLEAR; with 498 not sent they are not.
    let card = card_at(&mocked(&server), MIXED, None).await;
    assert_eq!(card["severity"], "INFO", "{card:#}");
    assert_eq!(card["details"]["ofcom_counted_rows"], 500);
    assert!(
        card["summary"]
            .as_str()
            .unwrap()
            .contains("not all premises were returned")
    );
    let caveats = card["caveats"].to_string();
    assert!(
        caveats.contains("not all premises were returned"),
        "{caveats}"
    );
}

#[tokio::test]
async fn a_fractional_speed_or_string_uprn_does_not_hide_a_red() {
    let server = MockServer::start().await;
    let mut body = rows(2);
    // Row 1 is 0.5 Mbit/s with a string UPRN: slow, not skipped.
    body["Availability"][0] = json!({
        "UPRN": "900000000101",
        "MaxBbPredictedDown": 0.5, "MaxBbPredictedUp": 0.1,
        "MaxSfbbPredictedDown": -1, "MaxUfbbPredictedDown": -1,
        "MaxPredictedDown": 0.5, "MaxPredictedUp": 0.1,
    });
    Mock::given(method("GET"))
        .respond_with(json_body(200, &body))
        .mount(&server)
        .await;
    let engine = mocked(&server);

    let card = card_at(&engine, MIXED, None).await;
    assert_eq!(card["severity"], "RED", "{card:#}");
    assert_eq!(card["details"]["unreadable_rows"], 0);
    let card = card_at(&engine, MIXED, Some(900_000_000_101)).await;
    assert_eq!(card["severity"], "RED", "{card:#}");
    assert_eq!(card["details"]["tier"], "Basic");
}

// -- Not configured, and the key -------------------------------------------------

#[tokio::test]
async fn without_a_key_it_is_not_configured_and_asks_nobody() {
    let server = MockServer::start().await;
    let config = SourcesConfig {
        overrides: undercroft_sources::Overrides {
            ofcom_url: Some(Url::parse(&server.uri()).unwrap()),
            ..undercroft_sources::Overrides::default()
        },
        ..config(None, FixtureMode::Off)
    };
    let source = Broadband::new(&config).unwrap();
    let card = card_at(&engine(source), MIXED, None).await;
    assert_eq!(card["severity"], "UNAVAILABLE", "{card:#}");
    assert_eq!(card["unavailable_reason"], "NOT_CONFIGURED");
    assert_eq!(server.received_requests().await.unwrap().len(), 0);
    assert_eq!(KEY_ENV, "UNDERCROFT_OFCOM_KEY");
}

#[test]
fn the_key_never_shows_in_debug_output() {
    let config = config(Some(KEY), FixtureMode::Off);
    assert!(!format!("{config:?}").contains(KEY));
    let source = Broadband::new(&config).unwrap();
    assert!(!format!("{source:?}").contains(KEY));
    assert!(!format!("{:?}", OfcomKey::new(KEY).unwrap()).contains(KEY));
}

/// The fixture recorder writes the request's headers, so a recording made
/// with a real key must hold `REDACTED` and not the key.
#[tokio::test]
async fn recording_redacts_the_subscription_key() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(json_body(200, &rows(1)))
        .mount(&server)
        .await;
    let dir = std::env::temp_dir().join(format!("undercroft-ofcom-record-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let source = Broadband::with_base_url(
        &UpstreamConfig {
            fixtures: FixtureMode::Record,
            fixtures_dir: dir.clone(),
        },
        &Url::parse(&server.uri()).unwrap(),
        OfcomKey::new(KEY).unwrap(),
        DEFAULT_RATE_LIMIT,
    )
    .unwrap();
    card_at(&engine(source), MIXED, None).await;

    let files: Vec<_> = std::fs::read_dir(dir.join("ofcom_broadband"))
        .unwrap()
        .map(|e| e.unwrap().path())
        .collect();
    assert_eq!(files.len(), 1);
    let text = std::fs::read_to_string(&files[0]).unwrap();
    std::fs::remove_dir_all(&dir).unwrap();
    assert!(!text.contains(KEY), "{text}");
    let doc: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(
        doc["request"]["headers"]["ocp-apim-subscription-key"],
        "REDACTED"
    );
}

// -- Ofcom's terms ----------------------------------------------------------------

#[test]
fn rows_are_kept_for_at_most_ofcoms_one_month_and_calls_paced_at_100_a_minute() {
    assert!(TTL <= MAX_TTL);
    assert_eq!(MAX_TTL, Duration::from_hours(30 * 24));
    let source = Broadband::new(&config(Some(KEY), FixtureMode::Off)).unwrap();
    // Whatever a source (or a test) asks for, the cache gives Ofcom's data
    // no more than 30 days.
    let cache = Cache::builder().build();
    for asked in [TTL, MAX_TTL, Duration::from_hours(24 * 365)] {
        assert!(cache.ttl_for(SourceId::OfcomBroadband, asked) <= MAX_TTL);
        assert!(cache.ttl_for(SourceId::OfcomBroadband, asked) <= asked);
    }
    assert!(
        source
            .clone()
            .with_ttl(Duration::from_hours(24 * 365))
            .ttl()
            <= MAX_TTL
    );
    // A GCRA lets through the rate plus the burst in any period: that must
    // not pass Ofcom's 100 a minute.
    assert_eq!(DEFAULT_RATE_LIMIT.period(), Duration::from_secs(60));
    assert!(
        DEFAULT_RATE_LIMIT.requests().get() + DEFAULT_RATE_LIMIT.burst().get() <= 100,
        "{DEFAULT_RATE_LIMIT:?}"
    );
}

// -- The fixtures ------------------------------------------------------------------

const FICTIONAL_POSTCODES: &[&str] = &["ZZ11ZZ", "ZZ12ZZ", "ZZ13ZZ"];
const FICTIONAL_UPRNS: &[u64] = &[
    900_000_000_101,
    900_000_000_102,
    900_000_000_103,
    900_000_000_104,
];
const FICTIONAL_ADDRESSES: &[&str] = &[
    "FLAT 1, 1, EXAMPLE STREET",
    "FLAT 2, 1, EXAMPLE STREET",
    "FLAT 3, 1, EXAMPLE STREET",
    "FLAT 4, 1, EXAMPLE STREET",
];

/// The recorded fixtures (`fixtures/ofcom_broadband/` and every
/// `fixtures/scenarios/*/ofcom_broadband/`) are public, and Ofcom's rows carry
/// UPRNs and addresses: so every postcode, UPRN and address, in the request
/// and the response, must be one of the made-up values above, and no file may
/// hold a key.
///
/// A fresh `cargo xtask fixtures record` fails this on purpose: edit the new
/// fixtures down to made-up values first, then add them to the allow-lists.
#[test]
fn the_fixtures_hold_no_key_and_only_fictional_identifying_values() {
    let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures");
    let mut dirs = vec![fixtures.join("ofcom_broadband")];
    for scenario in std::fs::read_dir(fixtures.join("scenarios")).unwrap() {
        let dir = scenario.unwrap().path().join("ofcom_broadband");
        if dir.is_dir() {
            dirs.push(dir);
        }
    }
    let mut files = 0;
    for entry in dirs.iter().flat_map(|d| std::fs::read_dir(d).unwrap()) {
        let path = entry.unwrap().path();
        let text = std::fs::read_to_string(&path).unwrap();
        let doc: Value = serde_json::from_str(&text).unwrap();
        files += 1;
        // The recorder writes the header, redacted.
        for (name, value) in doc["request"]["headers"].as_object().unwrap() {
            assert_eq!(value, "REDACTED", "{path:?}: request header {name}");
        }
        // No 32-character hex run: the shape of a subscription key.
        assert!(!has_key_shaped_run(&text), "{path:?}");
        // The request names a made-up postcode.
        let key = doc["key"].as_str().unwrap();
        let requested = key.rsplit('/').next().unwrap();
        assert!(FICTIONAL_POSTCODES.contains(&requested), "{key}");

        walk(&doc["response"], &mut |name, value| match (name, value) {
            ("PostCode", Value::String(postcode)) => {
                assert!(FICTIONAL_POSTCODES.contains(&postcode.as_str()), "{path:?}");
            }
            ("UPRN", value) => {
                assert!(
                    FICTIONAL_UPRNS.contains(&value.as_u64().unwrap()),
                    "{path:?}: UPRN = {value}"
                );
            }
            ("AddressShortDescription", Value::String(address)) => {
                assert!(FICTIONAL_ADDRESSES.contains(&address.as_str()), "{path:?}");
            }
            _ => {}
        });
    }
    assert!(files >= 3, "{files} fixtures");
}

fn has_key_shaped_run(text: &str) -> bool {
    let mut run = 0;
    for c in text.chars() {
        run = if c.is_ascii_hexdigit() { run + 1 } else { 0 };
        if run >= 32 {
            return true;
        }
    }
    false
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
