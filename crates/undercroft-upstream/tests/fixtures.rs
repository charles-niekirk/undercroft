//! Record against a local wiremock server, then replay with no server at all.

use std::fs;
use std::path::Path;
use std::time::Duration;

use serde_json::{Value, json};
use undercroft_core::{SourceId, UnavailableReason};
use undercroft_upstream::{
    FixtureMode, Instant, REDACTED, RetryPolicy, SourcePolicy, StatusCode, UpstreamClient,
    UpstreamConfig, UpstreamError, header,
};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn client(mode: FixtureMode, dir: &Path) -> UpstreamClient {
    let policy = SourcePolicy {
        retry: RetryPolicy::NONE,
        ..SourcePolicy::default()
    };
    let config = UpstreamConfig {
        fixtures: mode,
        fixtures_dir: dir.to_owned(),
    };
    UpstreamClient::new(SourceId::Epc, policy, &config).unwrap()
}

fn deadline() -> Instant {
    Instant::now() + Duration::from_secs(5)
}

fn fixture_files(dir: &Path) -> Vec<String> {
    let Ok(entries) = fs::read_dir(dir.join("epc")) else {
        return Vec::new();
    };
    let mut files: Vec<_> = entries
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
    files.sort();
    files
}

#[tokio::test]
async fn records_with_secrets_redacted_then_replays_with_other_secrets() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/domestic/search"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("set-cookie", "session=abc")
                .insert_header("location", "/next?page=2&access_token=location-secret")
                .set_body_json(json!({"rows": [{"certificateNumber": "0000-1111"}]})),
        )
        .expect(1)
        .mount(&server)
        .await;
    let dir = tempfile::tempdir().unwrap();
    let url = format!("{}/api/domestic/search", server.uri());

    let recorded = client(FixtureMode::Record, dir.path())
        .get(&url)
        .query(&[("postcode", "BA1 1LN"), ("api_key", "live-secret")])
        .bearer_auth("bearer-secret")
        .header(
            header::HeaderName::from_static("ocp-apim-subscription-key"),
            header::HeaderValue::from_static("header-secret"),
        )
        .send(deadline())
        .await
        .unwrap();

    let files = fixture_files(dir.path());
    assert_eq!(files.len(), 1, "{files:?}");
    let text = fs::read_to_string(dir.path().join("epc").join(&files[0])).unwrap();
    for secret in [
        "live-secret",
        "bearer-secret",
        "header-secret",
        "session=abc",
    ] {
        assert!(
            !text.contains(secret),
            "{secret} leaked into the fixture:\n{text}"
        );
    }
    let fixture: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(fixture["request"]["headers"]["authorization"], REDACTED);
    assert_eq!(
        fixture["request"]["headers"]["ocp-apim-subscription-key"],
        REDACTED
    );
    assert_eq!(
        fixture["response"]["headers"]["location"],
        format!("{}/next?access_token=REDACTED&page=2", server.uri())
    );
    assert_eq!(
        fixture["response"]["body"]["json"]["rows"][0]["certificateNumber"],
        "0000-1111"
    );
    assert_eq!(
        fixture["key"],
        format!("GET {url}?api_key=REDACTED&postcode=BA1+1LN")
    );

    // Different secrets, reordered query: the same fixture, and no request
    // reaches the server (it expects exactly the one recorded above).
    let replayed = client(FixtureMode::Replay, dir.path())
        .get(&url)
        .query(&[("api_key", "other-secret"), ("postcode", "BA1 1LN")])
        .bearer_auth("other-bearer")
        .send(deadline())
        .await
        .unwrap();

    assert_eq!(replayed.status(), StatusCode::OK);
    assert_eq!(
        replayed.json::<Value>().unwrap(),
        recorded.json::<Value>().unwrap()
    );
    assert_eq!(
        replayed.headers()[header::CONTENT_TYPE],
        recorded.headers()[header::CONTENT_TYPE]
    );
}

#[tokio::test]
async fn a_replay_miss_names_the_key_to_record() {
    let dir = tempfile::tempdir().unwrap();

    let error = client(FixtureMode::Replay, dir.path())
        .get("https://epc.example.com/api/domestic/search?postcode=BA1%201LN&token=abc")
        .send(deadline())
        .await
        .unwrap_err();

    let UpstreamError::FixtureMiss { key, path } = &error else {
        panic!("expected a fixture miss, got {error:?}");
    };
    assert_eq!(
        key,
        "GET https://epc.example.com/api/domestic/search?postcode=BA1+1LN&token=REDACTED"
    );
    assert!(
        path.starts_with(dir.path().join("epc")),
        "{}",
        path.display()
    );
    assert!(
        path.file_name()
            .unwrap()
            .to_str()
            .unwrap()
            .starts_with("get-epc-example-com-api-domestic-search-"),
        "{}",
        path.display()
    );
    let message = error.to_string();
    assert!(message.contains(key.as_str()), "{message}");
    assert!(message.contains("UNDERCROFT_FIXTURES=record"), "{message}");
    assert_eq!(error.unavailable_reason(), UnavailableReason::UpstreamError);
}

#[tokio::test]
async fn bodies_are_part_of_the_key() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(200).set_body_string("first"))
        .mount(&server)
        .await;
    let dir = tempfile::tempdir().unwrap();
    let url = format!("{}/sparql", server.uri());

    client(FixtureMode::Record, dir.path())
        .post(&url)
        .body("query=one")
        .send(deadline())
        .await
        .unwrap();

    let replay = client(FixtureMode::Replay, dir.path());
    let hit = replay
        .post(&url)
        .body("query=one")
        .send(deadline())
        .await
        .unwrap();
    assert_eq!(hit.text().unwrap(), "first");

    let miss = replay
        .post(&url)
        .body("query=two")
        .send(deadline())
        .await
        .unwrap_err();
    assert!(
        matches!(&miss, UpstreamError::FixtureMiss { key, .. } if key.contains(" sha256:")),
        "{miss:?}"
    );
}

#[tokio::test]
async fn a_recorded_server_error_replays_as_an_error() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(503).set_body_string("maintenance"))
        .mount(&server)
        .await;
    let dir = tempfile::tempdir().unwrap();

    let recorded = client(FixtureMode::Record, dir.path())
        .get(server.uri())
        .send(deadline())
        .await
        .unwrap_err();
    let replayed = client(FixtureMode::Replay, dir.path())
        .get(server.uri())
        .send(deadline())
        .await
        .unwrap_err();

    for error in [recorded, replayed] {
        assert!(matches!(error, UpstreamError::Status { status } if status == 503));
    }
}

#[tokio::test]
async fn a_fixture_for_another_request_is_rejected() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(200))
        .mount(&server)
        .await;
    let dir = tempfile::tempdir().unwrap();
    client(FixtureMode::Record, dir.path())
        .get(server.uri())
        .send(deadline())
        .await
        .unwrap();
    let file = dir.path().join("epc").join(&fixture_files(dir.path())[0]);
    let mut fixture: Value = serde_json::from_str(&fs::read_to_string(&file).unwrap()).unwrap();
    fixture["key"] = json!("GET https://elsewhere.example.com/");
    fs::write(&file, fixture.to_string()).unwrap();

    let error = client(FixtureMode::Replay, dir.path())
        .get(server.uri())
        .send(deadline())
        .await
        .unwrap_err();

    assert!(matches!(error, UpstreamError::Fixture { .. }), "{error:?}");
}
