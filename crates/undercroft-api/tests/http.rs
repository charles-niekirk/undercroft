//! Handler tests: drive the router in-process with `tower::ServiceExt::oneshot`.

use axum::{
    Router,
    body::{Body, to_bytes},
    http::{HeaderValue, Method, Request, Response, StatusCode, header},
};
use sqlx::{PgPool, postgres::PgPoolOptions};
use tower::ServiceExt as _;
use undercroft_api::{AppState, Config, CorsOrigins, PROBLEM_JSON, router};

/// Open mode, as local development runs: these tests are not about API keys
/// (`tests/auth.rs` is).
fn open() -> Config {
    Config {
        require_api_key: false,
        ..Config::default()
    }
}

fn app(state: AppState) -> Router {
    router(state, &open())
}

async fn get(app: Router, uri: &str) -> Response<Body> {
    app.oneshot(Request::get(uri).body(Body::empty()).unwrap())
        .await
        .unwrap()
}

async fn json(response: Response<Body>) -> serde_json::Value {
    let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    serde_json::from_slice(&body).unwrap()
}

/// A pool that never connects successfully: nothing listens on port 1.
fn dead_pool() -> PgPool {
    PgPoolOptions::new()
        .acquire_timeout(std::time::Duration::from_millis(500))
        .connect_lazy("postgres://u:p@127.0.0.1:1/undercroft")
        .unwrap()
}

fn assert_problem(response: &Response<Body>, status: StatusCode) {
    assert_eq!(response.status(), status);
    assert_eq!(response.headers()[header::CONTENT_TYPE], PROBLEM_JSON);
}

#[tokio::test]
async fn healthz_works_without_a_database() {
    let response = get(app(AppState::new(None)), "/healthz").await;

    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(json(response).await, serde_json::json!({"status": "ok"}));
}

#[tokio::test]
async fn readyz_is_not_ready_without_a_database_url() {
    let response = get(app(AppState::new(None)), "/readyz").await;

    assert_problem(&response, StatusCode::SERVICE_UNAVAILABLE);
    let body = json(response).await;
    assert_eq!(body["type"], "urn:undercroft:problem:not-ready");
    assert_eq!(body["status"], 503);
}

#[tokio::test]
async fn readyz_is_503_when_the_database_is_down() {
    let response = get(app(AppState::new(Some(dead_pool()))), "/readyz").await;

    assert_problem(&response, StatusCode::SERVICE_UNAVAILABLE);
    let body = json(response).await;
    assert_eq!(body["detail"], "the database is not reachable");
}

#[sqlx::test]
async fn readyz_is_ok_when_the_database_answers(pool: PgPool) {
    let response = get(app(AppState::new(Some(pool))), "/readyz").await;

    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(json(response).await, serde_json::json!({"status": "ok"}));
}

#[tokio::test]
async fn unknown_routes_are_problem_json_404s() {
    for uri in ["/nope", "/v1", "/v1/anything"] {
        let response = get(app(AppState::default()), uri).await;

        assert_problem(&response, StatusCode::NOT_FOUND);
        assert_eq!(
            json(response).await["type"],
            "urn:undercroft:problem:route-not-found",
            "{uri}"
        );
    }
}

#[tokio::test]
async fn wrong_method_is_a_problem_json_405() {
    let response = app(AppState::default())
        .oneshot(Request::post("/healthz").body(Body::empty()).unwrap())
        .await
        .unwrap();

    assert_problem(&response, StatusCode::METHOD_NOT_ALLOWED);
}

#[tokio::test]
async fn every_response_carries_a_request_id() {
    let response = get(app(AppState::default()), "/healthz").await;
    let generated = response.headers()["x-request-id"]
        .to_str()
        .unwrap()
        .to_owned();
    assert_eq!(generated.len(), 36, "expected a UUID, got {generated}");

    let response = app(AppState::default())
        .oneshot(
            Request::get("/healthz")
                .header("x-request-id", "abc-123")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.headers()["x-request-id"], "abc-123");
}

#[tokio::test]
async fn cors_allows_any_origin_by_default() {
    let response = app(AppState::default())
        .oneshot(
            Request::builder()
                .method(Method::OPTIONS)
                .uri("/healthz")
                .header(header::ORIGIN, "https://example.com")
                .header(header::ACCESS_CONTROL_REQUEST_METHOD, "GET")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(response.headers()[header::ACCESS_CONTROL_ALLOW_ORIGIN], "*");
}

#[tokio::test]
async fn cors_can_be_restricted_to_listed_origins() {
    let config = Config {
        require_api_key: false,
        cors_origins: CorsOrigins::List(vec![HeaderValue::from_static("https://app.example")]),
        ..Config::default()
    };
    let origin = |value: &'static str| {
        let app = router(AppState::default(), &config);
        async move {
            app.oneshot(
                Request::get("/healthz")
                    .header(header::ORIGIN, value)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap()
        }
    };

    let allowed = origin("https://app.example").await;
    assert_eq!(
        allowed.headers()[header::ACCESS_CONTROL_ALLOW_ORIGIN],
        "https://app.example"
    );
    let denied = origin("https://evil.example").await;
    assert!(
        !denied
            .headers()
            .contains_key(header::ACCESS_CONTROL_ALLOW_ORIGIN)
    );
}

#[tokio::test]
async fn responses_are_gzipped_when_asked() {
    let response = app(AppState::default())
        .oneshot(
            Request::get("/openapi.json")
                .header(header::ACCEPT_ENCODING, "gzip")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(response.headers()[header::CONTENT_ENCODING], "gzip");
}

#[tokio::test]
async fn docs_serve_the_scalar_ui() {
    let response = get(app(AppState::default()), "/docs").await;

    assert_eq!(response.status(), StatusCode::OK);
    let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    assert!(String::from_utf8_lossy(&body).contains("<html"));
}

#[tokio::test]
async fn openapi_json_matches_the_generated_document() {
    let response = get(app(AppState::default()), "/openapi.json").await;

    assert_eq!(response.status(), StatusCode::OK);
    let served = json(response).await;
    assert_eq!(
        served,
        serde_json::to_value(undercroft_api::openapi()).unwrap()
    );
}

#[test]
fn openapi_snapshot() {
    insta::assert_json_snapshot!(undercroft_api::openapi());
}

#[test]
fn openapi_publishes_the_core_schemas_and_the_v1_routes() {
    let doc = serde_json::to_value(undercroft_api::openapi()).unwrap();
    let schemas = doc["components"]["schemas"].as_object().unwrap();

    for name in [
        "PropertyReport",
        "CatchCard",
        "Problem",
        "Health",
        "SourceList",
        "SourceInfo",
    ] {
        assert!(schemas.contains_key(name), "missing schema {name}");
    }
    let paths = doc["paths"].as_object().unwrap();
    assert!(paths.contains_key("/v1/report"));
    assert!(paths.contains_key("/v1/sources"));
}

#[tokio::test]
async fn a_bad_query_is_422_even_without_reports() {
    let response = get(app(AppState::default()), "/v1/report?postcode=NOPE").await;

    assert_problem(&response, StatusCode::UNPROCESSABLE_ENTITY);
}

#[tokio::test]
async fn v1_is_not_ready_without_reports() {
    for uri in ["/v1/report?postcode=BA1%201LN", "/v1/sources"] {
        let response = get(app(AppState::default()), uri).await;

        assert_problem(&response, StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(
            json(response).await["type"],
            "urn:undercroft:problem:not-ready"
        );
    }
}

#[tokio::test]
async fn serve_until_drains_and_stops_on_shutdown() {
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let server = tokio::spawn(undercroft_api::serve_until(
        listener,
        app(AppState::default()),
        async {
            stopped.await.ok();
        },
    ));

    let mut stream = tokio::net::TcpStream::connect(addr).await.unwrap();
    stream
        .write_all(b"GET /healthz HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n")
        .await
        .unwrap();
    let mut reply = String::new();
    stream.read_to_string(&mut reply).await.unwrap();
    assert!(reply.starts_with("HTTP/1.1 200"), "{reply}");

    stop.send(()).unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(5), server)
        .await
        .expect("server stops after the shutdown signal")
        .unwrap()
        .unwrap();
}
