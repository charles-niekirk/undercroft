//! The application router and its middleware stack.

use std::time::Duration;

use axum::{
    Router,
    extract::{MatchedPath, Request, State},
    http::{HeaderName, Method, header},
    middleware::{Next, from_fn_with_state},
    response::{IntoResponse as _, Response},
    routing::get,
};
use tower_http::{
    compression::CompressionLayer,
    cors::{AllowHeaders, Any, CorsLayer},
    propagate_header::PropagateHeaderLayer,
    request_id::{MakeRequestUuid, SetRequestIdLayer},
    sensitive_headers::SetSensitiveRequestHeadersLayer,
    trace::{DefaultOnResponse, TraceLayer},
};
use tracing::Level;
use utoipa_scalar::{Scalar, Servable as _};

use crate::{
    ApiError, AppState, MetricsMode,
    auth::{Authenticator, RateLimits, rate_limit, require_api_key},
    config::{Config, CorsOrigins},
    metrics::scrape,
    openapi::api_router,
};

/// The header that carries the request ID, on the way in and back out.
const REQUEST_ID: HeaderName = HeaderName::from_static("x-request-id");

/// Builds the full application: routes, `/openapi.json`, `/docs`, and middleware.
///
/// Outermost first, a request passes through: sensitive-header marking, request
/// ID, tracing, request-ID echo, compression, CORS, then the timeout. When
/// `config.require_api_key` is set, `/v1` routes then check the bearer key and
/// that key's rate limit; the probes, `/openapi.json` and `/docs` stay open.
pub fn router(mut state: AppState, config: &Config) -> Router {
    state.saved_reports_per_key = config
        .require_api_key
        .then_some(config.saved_reports_per_key);
    let auth = config
        .require_api_key
        .then(|| Authenticator::new(state.db.clone()));
    // Layers added later run first: the key check, then that key's rate limit.
    let (routes, openapi) = api_router(|v1| match auth {
        Some(auth) => v1
            .route_layer(from_fn_with_state(
                RateLimits::new(config.api_key_rate_per_minute),
                rate_limit,
            ))
            .route_layer(from_fn_with_state(auth, require_api_key)),
        None => v1,
    })
    .split_for_parts();
    let spec = openapi.clone();
    // Unauthenticated, and outside the OpenAPI contract. Anything that gates the
    // API (5.1's API keys) must let it through, or serve it on its own listener
    // (`UNDERCROFT_METRICS_LISTEN`).
    let routes = match config.metrics {
        MetricsMode::Public => routes.route("/metrics", get(scrape)),
        MetricsMode::Off | MetricsMode::Separate(_) => routes,
    };

    routes
        .route(
            "/openapi.json",
            get(move || {
                let spec = spec.clone();
                async move { axum::Json(spec) }
            }),
        )
        .merge(Scalar::with_url("/docs", openapi))
        .fallback(|| async { ApiError::RouteNotFound })
        .method_not_allowed_fallback(|| async { ApiError::MethodNotAllowed })
        .with_state(state)
        .layer(from_fn_with_state(config.request_timeout, timeout))
        .layer(CompressionLayer::new())
        .layer(cors(&config.cors_origins))
        .layer(PropagateHeaderLayer::new(REQUEST_ID))
        .layer(
            TraceLayer::new_for_http()
                .make_span_with(|request: &Request| {
                    let request_id = request
                        .headers()
                        .get(&REQUEST_ID)
                        .and_then(|v| v.to_str().ok())
                        .unwrap_or_default();
                    // The route template (`/v1/postcodes/{postcode}/addresses`),
                    // never the path as requested: that holds the postcode.
                    let route = request
                        .extensions()
                        .get::<MatchedPath>()
                        .map_or("unmatched", MatchedPath::as_str);
                    tracing::info_span!(
                        "http",
                        method = %request.method(),
                        path = route,
                        request_id,
                    )
                })
                .on_response(DefaultOnResponse::new().level(Level::INFO)),
        )
        .layer(SetRequestIdLayer::new(REQUEST_ID, MakeRequestUuid))
        // Keys travel in this header: mark it so no layer can log its value.
        .layer(SetSensitiveRequestHeadersLayer::new([header::AUTHORIZATION]))
}

fn cors(origins: &CorsOrigins) -> CorsLayer {
    let layer = CorsLayer::new()
        .allow_methods([Method::GET, Method::HEAD, Method::POST, Method::OPTIONS])
        // Echo the requested headers rather than `*`: browsers never let a
        // `*` cover `Authorization`, which carries the API key.
        .allow_headers(AllowHeaders::mirror_request())
        .expose_headers([
            REQUEST_ID,
            header::LOCATION,
            header::RETRY_AFTER,
            header::WWW_AUTHENTICATE,
        ]);
    match origins {
        CorsOrigins::Any => layer.allow_origin(Any),
        CorsOrigins::List(list) => layer.allow_origin(list.clone()),
    }
}

/// Answers 504 problem+json if the inner service takes longer than `limit`.
async fn timeout(State(limit): State<Duration>, request: Request, next: Next) -> Response {
    tokio::time::timeout(limit, next.run(request))
        .await
        .unwrap_or_else(|_| ApiError::Timeout.into_response())
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use axum::{
        Router,
        body::{Body, to_bytes},
        http::{Request, StatusCode, header},
        middleware::from_fn_with_state,
        routing::get,
    };
    use tower::ServiceExt as _;

    use super::timeout;
    use crate::PROBLEM_JSON;

    #[tokio::test]
    async fn slow_requests_time_out_with_a_504_problem() {
        let app = Router::new()
            .route(
                "/slow",
                get(|| async { tokio::time::sleep(Duration::from_secs(60)).await }),
            )
            .layer(from_fn_with_state(Duration::from_millis(10), timeout));

        let response = app
            .oneshot(Request::get("/slow").body(Body::empty()).unwrap())
            .await
            .unwrap();

        assert_eq!(response.status(), StatusCode::GATEWAY_TIMEOUT);
        assert_eq!(response.headers()[header::CONTENT_TYPE], PROBLEM_JSON);
        let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
        let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(json["type"], "urn:undercroft:problem:timeout");
    }
}
