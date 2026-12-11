//! `/metrics`: where it is served, and that scraping it works. This binary
//! installs the process-wide recorder, so it holds the only test that does.

use axum::{
    Router,
    body::{Body, to_bytes},
    http::{Request, Response, StatusCode, header},
};
use tower::ServiceExt as _;
use undercroft_api::{AppState, Config, Metrics, MetricsMode, metrics_router, router};

async fn get(app: Router, uri: &str) -> Response<Body> {
    app.oneshot(Request::get(uri).body(Body::empty()).unwrap())
        .await
        .unwrap()
}

fn config(metrics: MetricsMode) -> Config {
    Config {
        metrics,
        ..Config::default()
    }
}

async fn text(response: Response<Body>) -> String {
    let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    String::from_utf8(body.to_vec()).unwrap()
}

#[tokio::test]
async fn metrics_are_served_where_the_config_says() {
    let metrics = Metrics::install().unwrap();
    metrics::counter!("undercroft_upstream_requests_total", "source" => "EPC", "outcome" => "ok")
        .increment(3);
    metrics::histogram!("undercroft_upstream_request_duration_seconds", "source" => "EPC")
        .record(0.2);
    let state = AppState::new(None).with_metrics(metrics);

    // Public: on the API router, in the Prometheus text format.
    let response = get(
        router(state.clone(), &config(MetricsMode::Public)),
        "/metrics",
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    assert!(
        response.headers()[header::CONTENT_TYPE]
            .to_str()
            .unwrap()
            .starts_with("text/plain; version=0.0.4")
    );
    let text = text(response).await;
    assert!(
        text.contains(r#"undercroft_upstream_requests_total{source="EPC",outcome="ok"} 3"#),
        "{text}"
    );
    // `*_seconds` histograms get real buckets, not the summary default.
    assert!(
        text.contains(
            r#"undercroft_upstream_request_duration_seconds_bucket{source="EPC",le="0.25"} 1"#
        ),
        "{text}"
    );

    // Off, or on its own listener: the API router does not serve it.
    let separate = MetricsMode::Separate("127.0.0.1:9090".parse().unwrap());
    for mode in [MetricsMode::Off, separate] {
        let response = get(router(state.clone(), &config(mode)), "/metrics").await;
        assert_eq!(response.status(), StatusCode::NOT_FOUND, "{mode:?}");
    }
    // The separate listener's router does.
    let response = get(metrics_router(state), "/metrics").await;
    assert_eq!(response.status(), StatusCode::OK);
}
