//! `UpstreamClient` against a local wiremock server. Real time, short durations.

use std::time::Duration;

use serde_json::{Value, json};
use undercroft_core::{SourceId, UnavailableReason};
use undercroft_upstream::{
    Instant, SourcePolicy, StatusCode, USER_AGENT, UpstreamClient, UpstreamError,
};
use wiremock::matchers::{header, method, path, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn policy() -> SourcePolicy {
    SourcePolicy {
        connect_timeout: Duration::from_millis(500),
        timeout: Duration::from_millis(500),
    }
}

fn client(policy: SourcePolicy) -> UpstreamClient {
    UpstreamClient::new(SourceId::PostcodesIo, policy).unwrap()
}

fn in_secs(secs: u64) -> Instant {
    Instant::now() + Duration::from_secs(secs)
}

#[tokio::test]
async fn sends_the_user_agent_and_returns_the_body() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/postcodes/BA11LN"))
        .and(query_param("filter", "country"))
        .and(header("user-agent", USER_AGENT))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"status": 200})))
        .expect(1)
        .mount(&server)
        .await;

    let response = client(policy())
        .get(format!("{}/postcodes/BA11LN", server.uri()))
        .query(&[("filter", "country")])
        .send(in_secs(5))
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.json::<Value>().unwrap(), json!({"status": 200}));
}

#[tokio::test]
async fn a_client_error_is_returned_for_the_source_to_judge() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(404).set_body_string("not found"))
        .mount(&server)
        .await;

    let response = client(policy())
        .get(server.uri())
        .send(in_secs(5))
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    assert_eq!(response.text().unwrap(), "not found");
    let error = response.error_for_status().unwrap_err();
    assert!(matches!(error, UpstreamError::Status { status } if status == 404));
}

#[tokio::test]
async fn a_slow_upstream_times_out_at_the_policy_timeout() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(200).set_delay(Duration::from_secs(5)))
        .mount(&server)
        .await;

    let started = Instant::now();
    let error = client(policy())
        .get(server.uri())
        .send(in_secs(10))
        .await
        .unwrap_err();

    assert!(matches!(error, UpstreamError::Timeout), "{error:?}");
    assert_eq!(error.unavailable_reason(), UnavailableReason::Timeout);
    assert!(started.elapsed() < Duration::from_secs(2));
}

#[tokio::test]
async fn the_callers_deadline_cuts_an_attempt_short() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(200).set_delay(Duration::from_secs(5)))
        .mount(&server)
        .await;
    let generous = SourcePolicy {
        timeout: Duration::from_secs(30),
        ..policy()
    };

    let started = Instant::now();
    let error = client(generous)
        .get(server.uri())
        .send(Instant::now() + Duration::from_millis(200))
        .await
        .unwrap_err();

    assert!(matches!(error, UpstreamError::Timeout), "{error:?}");
    assert!(started.elapsed() < Duration::from_secs(1));
}

#[tokio::test]
async fn a_server_error_maps_to_upstream_error() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(502))
        .mount(&server)
        .await;

    let error = client(policy())
        .get(server.uri())
        .send(in_secs(5))
        .await
        .unwrap_err();

    assert!(matches!(error, UpstreamError::Status { status } if status == 502));
    assert_eq!(error.unavailable_reason(), UnavailableReason::UpstreamError);
}

#[tokio::test]
async fn a_refused_connection_is_a_transport_error() {
    // Bind and drop a listener so the port is (almost certainly) closed.
    // wiremock pools its servers, so dropping a `MockServer` would not do.
    let port = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let uri = format!("http://127.0.0.1:{port}/");

    let error = client(policy())
        .get(uri)
        .send(in_secs(5))
        .await
        .unwrap_err();

    assert!(matches!(error, UpstreamError::Transport(_)), "{error:?}");
    assert_eq!(error.unavailable_reason(), UnavailableReason::UpstreamError);
}

#[tokio::test]
async fn an_undecodable_body_is_a_decode_error() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(200).set_body_string("<html>"))
        .mount(&server)
        .await;

    let response = client(policy())
        .get(server.uri())
        .send(in_secs(5))
        .await
        .unwrap();

    let error = response.json::<Value>().unwrap_err();
    assert!(matches!(error, UpstreamError::Decode(_)), "{error:?}");
}
