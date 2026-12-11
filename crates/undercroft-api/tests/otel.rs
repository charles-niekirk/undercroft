//! OTLP export: off by default, never in the way, and free of anything that
//! identifies a property. A wiremock server plays the collector.

use std::time::{Duration, Instant};

use axum::{
    body::Body,
    http::{Request, StatusCode},
};
use tower::ServiceExt as _;
use tracing_subscriber::{Registry, layer::SubscriberExt as _};
use undercroft_api::{AppState, Config, OtelConfig, router};
use undercroft_core::SourceId;
use undercroft_upstream::{SourcePolicy, UpstreamClient, UpstreamConfig};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn enabled(endpoint: &str) -> OtelConfig {
    OtelConfig {
        enabled: true,
        endpoint: Some(endpoint.to_owned()),
        ..OtelConfig::default()
    }
}

/// Needles that must not reach a collector: the property, and the secrets a
/// careless span could pick up.
const SECRETS: &[&[u8]] = &[
    b"SW1A1AA",
    b"SW1A 1AA",
    b"SW1A+1AA",
    b"100023336956",
    b"s3cret-token",
    b"postcode=",
];

#[test]
fn export_is_off_unless_enabled() {
    let (layer, telemetry) = undercroft_api::otel_layer::<Registry>(&OtelConfig::default());

    assert!(layer.is_none());
    assert!(!telemetry.is_exporting());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_missing_collector_neither_fails_nor_hangs() {
    let started = Instant::now();

    // Nothing listens on port 1.
    let (layer, telemetry) = undercroft_api::otel_layer::<Registry>(&enabled("http://127.0.0.1:1"));
    assert!(telemetry.is_exporting());
    let subscriber = Registry::default().with(layer);
    tracing::subscriber::with_default(subscriber, || {
        for _ in 0..50 {
            tracing::info_span!(target: "undercroft_api::test", "work").in_scope(|| {});
        }
    });
    tokio::task::spawn_blocking(move || telemetry.shutdown())
        .await
        .unwrap();

    assert!(
        started.elapsed() < Duration::from_secs(10),
        "took {:?}",
        started.elapsed()
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn exported_spans_carry_the_source_and_the_route_and_nothing_about_the_property() {
    let collector = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/traces"))
        .respond_with(ResponseTemplate::new(200))
        .mount(&collector)
        .await;
    let upstream = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(200))
        .mount(&upstream)
        .await;
    let (layer, telemetry) = undercroft_api::otel_layer::<Registry>(&enabled(&collector.uri()));
    let subscriber = Registry::default().with(layer);
    let guard = tracing::subscriber::set_default(subscriber);

    // An upstream call whose URL holds a postcode, a UPRN and a token.
    let client = UpstreamClient::new(
        SourceId::Epc,
        SourcePolicy::default(),
        &UpstreamConfig::default(),
    )
    .unwrap();
    client
        .get(format!("{}/search/SW1A1AA", upstream.uri()))
        .query(&[
            ("postcode", "SW1A 1AA"),
            ("uprn", "100023336956"),
            ("token", "s3cret-token"),
        ])
        .send(undercroft_upstream::Instant::now() + Duration::from_secs(5))
        .await
        .unwrap();
    // An API request with the postcode in its path.
    let response = router(AppState::new(None), &Config::default())
        .oneshot(
            Request::get("/v1/postcodes/SW1A1AA/addresses")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_ne!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);
    // The span ends with the response body.
    drop(response);
    // An event with a postcode inside one of our spans: events are not exported.
    tracing::info_span!(target: "undercroft_api::test", "work").in_scope(|| {
        tracing::warn!(postcode = "SW1A1AA", "a log line a collector must not see");
    });
    // A span from a dependency's target is not exported either.
    tracing::info_span!(target: "hyper", "noise", postcode = "SW1A1AA").in_scope(|| {});
    drop(guard);

    tokio::task::spawn_blocking(move || telemetry.shutdown())
        .await
        .unwrap();

    let received = collector.received_requests().await.unwrap();
    assert!(!received.is_empty(), "the collector got nothing");
    let body: Vec<u8> = received.iter().flat_map(|r| r.body.clone()).collect();
    let contains = |needle: &[u8]| body.windows(needle.len()).any(|w| w == needle);
    for wanted in [
        &b"upstream.request"[..],
        b"EPC",
        b"127.0.0.1",
        b"/v1/postcodes/{postcode}/addresses",
        b"undercroft",
    ] {
        assert!(contains(wanted), "no {}", String::from_utf8_lossy(wanted));
    }
    for secret in SECRETS {
        assert!(
            !contains(secret),
            "exported {}",
            String::from_utf8_lossy(secret)
        );
    }
    assert!(!contains(b"a log line"));
    assert!(!contains(b"noise"));
}
