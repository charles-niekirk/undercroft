//! The geocoder, end to end through the upstream client: replayed fixtures
//! recorded from api.postcodes.io (`fixtures/postcodes_io/`) for the shapes
//! it really sends, and wiremock for failure and caching behaviour.

use std::time::{Duration, Instant as StdInstant};

use undercroft_cache::Cache;
use undercroft_core::{Bng, Country, Freshness, Precision, ReportQuery};
use undercroft_engine::ReportContext;
use undercroft_sources::SourcesConfig;
use undercroft_sources::postcodes::{GeocodeError, Geocoder};
use undercroft_upstream::{FixtureMode, Instant, UpstreamConfig, UpstreamError, Url};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn query(postcode: &str) -> ReportQuery {
    ReportQuery {
        postcode: postcode.parse().unwrap(),
        uprn: None,
    }
}

fn soon() -> Instant {
    Instant::now() + Duration::from_secs(5)
}

// `..SourcesConfig::default()` keeps these building when later PRs add fields;
// until then clippy sees it as redundant.
/// A geocoder that answers from `fixtures/postcodes_io/` and fails any
/// request without a fixture.
#[allow(clippy::needless_update)]
fn replaying() -> Geocoder {
    let config = SourcesConfig {
        upstream: UpstreamConfig {
            fixtures: FixtureMode::Replay,
            ..UpstreamConfig::default()
        },
        postcodes_url: None,
        ..SourcesConfig::default()
    };
    Geocoder::new(Cache::builder().build(), &config).unwrap()
}

/// A geocoder that calls `server` (live mode, so wiremock answers).
#[allow(clippy::needless_update)]
fn against(server: &MockServer, base_path: &str) -> Geocoder {
    let config = SourcesConfig {
        postcodes_url: Some(Url::parse(&format!("{}{base_path}", server.uri())).unwrap()),
        ..SourcesConfig::default()
    };
    Geocoder::new(Cache::builder().build(), &config).unwrap()
}

/// The context without how it was retrieved: where the postcode is.
fn place(mut ctx: ReportContext) -> ReportContext {
    ctx.geocode = None;
    ctx
}

async fn geocode(geocoder: &Geocoder, postcode: &str) -> Result<ReportContext, GeocodeError> {
    geocoder.geocode(query(postcode), soon()).await
}

fn json(body: &str, status: u16) -> ResponseTemplate {
    ResponseTemplate::new(status).set_body_raw(body, "application/json; charset=utf-8")
}

const BATH: &str = r#"{"status":200,"result":{"postcode":"BA1 1LN","eastings":375191,
    "northings":164739,"country":"England","longitude":-2.357863,"latitude":51.38115,
    "admin_district":"Bath and North East Somerset","index_of_multiple_deprivation":12188,
    "codes":{"lsoa21":"E01014370"}}}"#;

const NOT_FOUND: &str = r#"{"status":404,"error":"Postcode not found"}"#;
const TERMINATED_NOT_FOUND: &str = r#"{"status":404,"error":"Terminated postcode not found"}"#;

// --- recorded responses ------------------------------------------------------

#[tokio::test]
async fn bath_geocodes_to_a_centroid_with_a_bng_reference() {
    let context = geocode(&replaying(), "ba1 1ln").await.unwrap();

    assert_eq!(context.query.postcode.as_str(), "BA1 1LN");
    assert_eq!(context.precision, Precision::PostcodeCentroidOnly);
    assert_eq!(context.country, Country::England);
    assert_eq!(context.coordinates.wgs84.latitude, 51.381_15);
    assert_eq!(context.coordinates.wgs84.longitude, -2.357_863);
    assert_eq!(
        context.coordinates.bng,
        Some(Bng {
            easting: 375_191.0,
            northing: 164_739.0
        })
    );
    assert_eq!(
        context.admin_district.as_deref(),
        Some("Bath and North East Somerset")
    );
    assert_eq!(context.lsoa21.as_deref(), Some("E01014370"));
    assert_eq!(context.uprn, None);
    assert_eq!(context.attributions.len(), 1);
}

#[tokio::test]
async fn belfast_has_wgs84_but_no_bng() {
    // postcodes.io's eastings and northings for BT postcodes are Irish Grid.
    let context = geocode(&replaying(), "BT1 5GS").await.unwrap();

    assert_eq!(context.country, Country::NorthernIreland);
    assert_eq!(context.coordinates.wgs84.latitude, 54.596_633);
    assert_eq!(context.coordinates.bng, None);
    assert_eq!(context.admin_district.as_deref(), Some("Belfast"));
    // A Northern Ireland small area is not an LSOA.
    assert_eq!(context.lsoa21, None);
}

#[tokio::test]
async fn scotland_and_wales_are_recognised() {
    let geocoder = replaying();

    let edinburgh = geocode(&geocoder, "EH1 1YZ").await.unwrap();
    assert_eq!(edinburgh.country, Country::Scotland);
    assert!(edinburgh.coordinates.bng.is_some());
    // A Scottish data zone is not an LSOA.
    assert_eq!(edinburgh.lsoa21, None);

    let cardiff = geocode(&geocoder, "CF10 1EP").await.unwrap();
    assert_eq!(cardiff.country, Country::Wales);
    assert_eq!(cardiff.lsoa21.as_deref(), Some("W01002019"));
}

#[tokio::test]
async fn a_terminated_postcode_says_so() {
    // The 404 body names the termination; no second request is made (the
    // replay would fail one, as no fixture exists for it).
    let err = geocode(&replaying(), "AB1 0AA").await.unwrap_err();

    assert!(matches!(err, GeocodeError::Terminated { .. }), "{err:?}");
    assert_eq!(
        err.to_string(),
        "the postcode AB1 0AA was terminated in June 1996 and is no longer in use"
    );
    assert!(err.is_client_error());
}

#[tokio::test]
async fn an_unknown_postcode_is_not_found() {
    // postcodes.io 404s, and so does its terminated table.
    let err = geocode(&replaying(), "ZZ1 1ZZ").await.unwrap_err();

    assert!(matches!(err, GeocodeError::NotFound { .. }), "{err:?}");
    assert!(err.is_client_error());
}

#[tokio::test]
async fn channel_islands_and_isle_of_man_are_not_supported() {
    // No fixtures exist for these: the geocoder answers without a request.
    for (postcode, territory) in [
        ("JE2 3QF", "the Channel Islands"),
        ("GY1 1AA", "the Channel Islands"),
        ("IM1 1EF", "the Isle of Man"),
    ] {
        let err = geocode(&replaying(), postcode).await.unwrap_err();

        assert!(matches!(err, GeocodeError::Unsupported { .. }), "{err:?}");
        let message = err.to_string();
        assert!(message.contains(postcode), "{message}");
        assert!(message.contains(territory), "{message}");
        assert!(message.contains("does not support"), "{message}");
        assert!(err.is_client_error());
    }
}

// --- behaviour -----------------------------------------------------------------

#[tokio::test]
async fn a_uprn_in_the_query_does_not_set_the_context_uprn() {
    let server = MockServer::start().await;
    Mock::given(path("/postcodes/BA11LN"))
        .respond_with(json(BATH, 200))
        .mount(&server)
        .await;
    let mut asked = query("BA1 1LN");
    asked.uprn = Some("100120000001".parse().unwrap());

    let context = against(&server, "")
        .geocode(asked.clone(), soon())
        .await
        .unwrap();

    assert_eq!(context.query, asked);
    assert_eq!(context.uprn, None);
    assert_eq!(context.precision, Precision::PostcodeCentroidOnly);
}

#[tokio::test]
async fn a_found_postcode_is_cached() {
    let server = MockServer::start().await;
    Mock::given(path("/postcodes/BA11LN"))
        .respond_with(json(BATH, 200))
        .expect(1)
        .mount(&server)
        .await;
    let geocoder = against(&server, "");

    let first = geocode(&geocoder, "BA1 1LN").await.unwrap();
    let second = geocode(&geocoder, "ba11ln").await.unwrap();

    assert_eq!(second.geocode.unwrap().freshness, Freshness::Cached);
    assert_eq!(place(first), place(second));
    // `expect(1)` is checked when the server drops.
}

#[tokio::test]
async fn a_self_hosted_base_url_may_have_a_path() {
    let server = MockServer::start().await;
    Mock::given(path("/geo/postcodes/BA11LN"))
        .respond_with(json(BATH, 200))
        .expect(1)
        .mount(&server)
        .await;

    geocode(&against(&server, "/geo/"), "BA1 1LN")
        .await
        .unwrap();
}

#[tokio::test]
async fn not_found_is_not_cached() {
    let server = MockServer::start().await;
    Mock::given(path("/postcodes/ZZ11ZZ"))
        .respond_with(json(NOT_FOUND, 404))
        .mount(&server)
        .await;
    Mock::given(path("/terminated_postcodes/ZZ11ZZ"))
        .respond_with(json(TERMINATED_NOT_FOUND, 404))
        .mount(&server)
        .await;
    let geocoder = against(&server, "");

    for _ in 0..2 {
        let err = geocode(&geocoder, "ZZ1 1ZZ").await.unwrap_err();
        assert!(matches!(err, GeocodeError::NotFound { .. }), "{err:?}");
    }

    // Each attempt asks both tables: a postcode introduced later is found.
    assert_eq!(server.received_requests().await.unwrap().len(), 4);
}

#[tokio::test]
async fn the_terminated_table_is_asked_when_the_404_does_not_say() {
    // Self-hosted versions that predate the `terminated` field in the 404.
    let server = MockServer::start().await;
    Mock::given(path("/postcodes/AB10AA"))
        .respond_with(json(NOT_FOUND, 404))
        .mount(&server)
        .await;
    Mock::given(path("/terminated_postcodes/AB10AA"))
        .respond_with(json(
            r#"{"status":200,"result":{"postcode":"AB1 0AA","year_terminated":1996,"month_terminated":6}}"#,
            200,
        ))
        .mount(&server)
        .await;

    let err = geocode(&against(&server, ""), "AB1 0AA").await.unwrap_err();

    assert!(matches!(err, GeocodeError::Terminated { .. }), "{err:?}");
    assert!(err.to_string().contains("June 1996"), "{err}");
}

#[tokio::test]
async fn a_404_that_is_not_postcodes_io_is_not_a_missing_postcode() {
    // A proxy's HTML 404 (a wrong base URL, say) says nothing about the postcode.
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(
            ResponseTemplate::new(404).set_body_raw("<h1>404 Not Found</h1>", "text/html"),
        )
        .mount(&server)
        .await;

    let err = geocode(&against(&server, ""), "BA1 1LN").await.unwrap_err();

    assert!(matches!(err, GeocodeError::Upstream(_)), "{err:?}");
    assert!(!err.is_client_error());
}

#[tokio::test]
async fn a_failing_upstream_is_an_upstream_error() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(503))
        .mount(&server)
        .await;

    let err = geocode(&against(&server, ""), "BA1 1LN").await.unwrap_err();

    assert!(
        matches!(&err, GeocodeError::Upstream(e) if matches!(**e, UpstreamError::Status { .. })),
        "{err:?}"
    );
}

#[tokio::test]
async fn an_unusable_200_is_an_upstream_error() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(json(r#"{"status":200,"result":null}"#, 200))
        .mount(&server)
        .await;

    let err = geocode(&against(&server, ""), "BA1 1LN").await.unwrap_err();

    assert!(
        matches!(&err, GeocodeError::Upstream(e) if matches!(**e, UpstreamError::Decode(_))),
        "{err:?}"
    );
}

#[tokio::test]
async fn crown_dependency_answers_for_other_postcodes_are_not_supported() {
    // postcodes.io says "Isle of Man" with no coordinates; the postcode's
    // area did not give it away.
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(json(
            r#"{"status":200,"result":{"postcode":"BA1 1LN","country":"Isle of Man",
                "latitude":null,"longitude":null,"eastings":null,"northings":null,
                "admin_district":"Isle of Man","codes":{"lsoa21":"L99999999"}}}"#,
            200,
        ))
        .mount(&server)
        .await;

    let err = geocode(&against(&server, ""), "BA1 1LN").await.unwrap_err();

    assert!(matches!(err, GeocodeError::Unsupported { .. }), "{err:?}");
}

#[tokio::test]
async fn a_slow_upstream_ends_at_the_deadline() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(json(BATH, 200).set_delay(Duration::from_secs(3)))
        .mount(&server)
        .await;
    let geocoder = against(&server, "");
    let started = StdInstant::now();

    let err = geocoder
        .geocode(
            query("BA1 1LN"),
            Instant::now() + Duration::from_millis(400),
        )
        .await
        .unwrap_err();

    assert!(
        started.elapsed() < Duration::from_secs(1),
        "{:?}",
        started.elapsed()
    );
    assert!(matches!(err, GeocodeError::Timeout), "{err:?}");
    assert!(!err.is_client_error());
}

#[tokio::test]
async fn a_caller_waiting_on_anothers_lookup_still_keeps_its_own_deadline() {
    // The first caller's lookup is slow and its deadline far; the second,
    // joining it, has a short one and must not wait for it.
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(json(BATH, 200).set_delay(Duration::from_secs(2)))
        .mount(&server)
        .await;
    let geocoder = against(&server, "");
    let slow = tokio::spawn({
        let geocoder = geocoder.clone();
        async move { geocode(&geocoder, "BA1 1LN").await }
    });
    tokio::time::sleep(Duration::from_millis(100)).await;
    let started = StdInstant::now();

    let err = geocoder
        .geocode(
            query("BA1 1LN"),
            Instant::now() + Duration::from_millis(300),
        )
        .await
        .unwrap_err();

    assert!(matches!(err, GeocodeError::Timeout), "{err:?}");
    assert!(
        started.elapsed() < Duration::from_secs(1),
        "{:?}",
        started.elapsed()
    );
    assert!(slow.await.unwrap().is_ok());
}

// --- records without a location ----------------------------------------------

/// A valid England postcode that postcodes.io has no point for yet.
const NO_LOCATION: &str = r#"{"status":200,"result":{"postcode":"BA1 1LN","eastings":null,
    "northings":null,"country":"England","longitude":null,"latitude":null,
    "admin_district":"Bath and North East Somerset","codes":{"lsoa21":null}}}"#;

/// Not in the UK: postcodes.io's old "unknown" marker.
const NULL_ISLAND: &str = r#"{"status":200,"result":{"postcode":"BA1 1LN","eastings":0,
    "northings":0,"country":"England","longitude":0,"latitude":0,
    "admin_district":"Bath and North East Somerset","codes":{"lsoa21":null}}}"#;

#[tokio::test]
async fn a_postcode_without_coordinates_is_not_found_and_not_pinned_in_the_cache() {
    let server = MockServer::start().await;
    // First there are no coordinates; later postcodes.io adds them.
    Mock::given(path("/postcodes/BA11LN"))
        .respond_with(json(NO_LOCATION, 200))
        .up_to_n_times(1)
        .with_priority(1)
        .mount(&server)
        .await;
    Mock::given(path("/postcodes/BA11LN"))
        .respond_with(json(BATH, 200))
        .with_priority(2)
        .mount(&server)
        .await;
    let geocoder = against(&server, "");

    let err = geocode(&geocoder, "BA1 1LN").await.unwrap_err();
    assert!(matches!(err, GeocodeError::NoLocation { .. }), "{err:?}");
    assert!(err.is_client_error());
    assert!(err.to_string().contains("no location"), "{err}");

    // The next request asks again, and now succeeds.
    let context = geocode(&geocoder, "BA1 1LN").await.unwrap();
    assert_eq!(context.country, Country::England);
    assert_eq!(server.received_requests().await.unwrap().len(), 2);
}

#[tokio::test]
async fn a_nonsense_point_is_not_pinned_in_the_cache_either() {
    let server = MockServer::start().await;
    Mock::given(path("/postcodes/BA11LN"))
        .respond_with(json(NULL_ISLAND, 200))
        .up_to_n_times(1)
        .with_priority(1)
        .mount(&server)
        .await;
    Mock::given(path("/postcodes/BA11LN"))
        .respond_with(json(BATH, 200))
        .with_priority(2)
        .mount(&server)
        .await;
    let geocoder = against(&server, "");

    let err = geocode(&geocoder, "BA1 1LN").await.unwrap_err();
    assert!(matches!(err, GeocodeError::Upstream(_)), "{err:?}");

    assert!(geocode(&geocoder, "BA1 1LN").await.is_ok());
}

#[tokio::test]
async fn an_expired_record_without_a_location_is_replaced_by_the_stale_one() {
    // The postcode was found, then postcodes.io loses its point: the old
    // record still answers.
    let server = MockServer::start().await;
    Mock::given(path("/postcodes/BA11LN"))
        .respond_with(json(BATH, 200))
        .up_to_n_times(1)
        .with_priority(1)
        .mount(&server)
        .await;
    Mock::given(path("/postcodes/BA11LN"))
        .respond_with(json(NO_LOCATION, 200))
        .with_priority(2)
        .mount(&server)
        .await;
    let geocoder = against(&server, "").with_ttl(Duration::ZERO);

    let first = geocode(&geocoder, "BA1 1LN").await.unwrap();
    let second = geocode(&geocoder, "BA1 1LN").await.unwrap();

    assert_eq!(second.geocode.unwrap().freshness, Freshness::Stale);
    assert_eq!(place(first), place(second));
    assert_eq!(server.received_requests().await.unwrap().len(), 2);
}

// --- failures ------------------------------------------------------------------

#[tokio::test]
async fn an_expired_record_is_served_stale_when_the_refetch_gets_a_5xx() {
    let server = MockServer::start().await;
    Mock::given(path("/postcodes/BA11LN"))
        .respond_with(json(BATH, 200))
        .up_to_n_times(1)
        .with_priority(1)
        .mount(&server)
        .await;
    Mock::given(path("/postcodes/BA11LN"))
        .respond_with(ResponseTemplate::new(503))
        .with_priority(2)
        .mount(&server)
        .await;
    // Records expire at once, so the second lookup refetches.
    let geocoder = against(&server, "").with_ttl(Duration::ZERO);

    let first = geocode(&geocoder, "BA1 1LN").await.unwrap();
    let second = geocode(&geocoder, "BA1 1LN").await.unwrap();

    // The context says the record was served stale, so the report built on
    // it is not cached.
    let (live, stale) = (first.geocode.unwrap(), second.geocode.unwrap());
    assert_eq!(live.freshness, Freshness::Live);
    assert_eq!(stale.freshness, Freshness::Stale);
    assert_eq!(stale.retrieved_at, live.retrieved_at);
    assert_eq!(place(first), place(second));
    assert!(server.received_requests().await.unwrap().len() >= 2);
}

#[tokio::test]
async fn a_slow_lookup_gives_way_to_a_stale_record_early() {
    let server = MockServer::start().await;
    Mock::given(path("/postcodes/BA11LN"))
        .respond_with(json(BATH, 200))
        .up_to_n_times(1)
        .with_priority(1)
        .mount(&server)
        .await;
    Mock::given(path("/postcodes/BA11LN"))
        .respond_with(json(BATH, 200).set_delay(Duration::from_secs(30)))
        .with_priority(2)
        .mount(&server)
        .await;
    let geocoder = against(&server, "")
        .with_ttl(Duration::ZERO)
        .with_stale_after(Duration::from_millis(300));
    let live = geocode(&geocoder, "BA1 1LN").await.unwrap();

    // The report has 5 s, but the lookup hangs: the stale record answers
    // after 300 ms, leaving the rest of the time to the sources.
    let started = StdInstant::now();
    let stale = geocode(&geocoder, "BA1 1LN").await.unwrap();

    let took = started.elapsed();
    assert!(took >= Duration::from_millis(300), "{took:?}");
    assert!(took < Duration::from_secs(2), "{took:?}");
    assert_eq!(stale.geocode.unwrap().freshness, Freshness::Stale);
    assert_eq!(place(stale), place(live));
}

#[tokio::test]
async fn a_slow_lookup_with_nothing_stale_is_waited_on_until_the_deadline() {
    let server = MockServer::start().await;
    Mock::given(path("/postcodes/BA11LN"))
        .respond_with(json(BATH, 200).set_delay(Duration::from_millis(800)))
        .expect(1)
        .mount(&server)
        .await;
    let geocoder = against(&server, "").with_stale_after(Duration::from_millis(200));

    let started = StdInstant::now();
    let context = geocode(&geocoder, "BA1 1LN").await.unwrap();

    assert!(started.elapsed() >= Duration::from_millis(800));
    assert_eq!(context.geocode.unwrap().freshness, Freshness::Live);
    // Still the one lookup: waiting longer joined it rather than asking again.
}

#[tokio::test]
async fn a_429_is_an_upstream_error() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(429).insert_header("retry-after", "0"))
        .mount(&server)
        .await;

    let err = geocode(&against(&server, ""), "BA1 1LN").await.unwrap_err();

    assert!(
        matches!(&err, GeocodeError::Upstream(e) if matches!(**e, UpstreamError::RateLimited { .. })),
        "{err:?}"
    );
    assert!(!err.is_client_error());
}

#[tokio::test]
async fn an_open_circuit_breaker_fails_fast_without_calling_upstream() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(500))
        .mount(&server)
        .await;
    let geocoder = against(&server, "");
    // Each lookup makes several failing attempts; a few open the breaker.
    for _ in 0..3 {
        let _ = geocode(&geocoder, "BA1 1LN").await;
    }
    let calls = server.received_requests().await.unwrap().len();

    let err = geocode(&geocoder, "BA1 1LN").await.unwrap_err();

    assert!(
        matches!(&err, GeocodeError::Upstream(e) if matches!(**e, UpstreamError::CircuitOpen)),
        "{err:?}"
    );
    assert_eq!(server.received_requests().await.unwrap().len(), calls);
}
