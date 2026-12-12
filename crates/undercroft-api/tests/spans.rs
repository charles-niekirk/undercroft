//! What the HTTP span records. A request's path holds the postcode, and EPC data
//! is personal data, so the span carries the route template, never the path.

use std::sync::{Arc, Mutex};

use axum::{
    body::Body,
    http::{Request, StatusCode},
};
use tower::ServiceExt as _;
use tracing::field::{Field, Visit};
use tracing::span::Attributes;
use tracing_subscriber::layer::{Context, SubscriberExt as _};
use tracing_subscriber::{Layer, Registry};
use undercroft_api::{AppState, Config, router};

type Spans = Arc<Mutex<Vec<(String, Vec<(String, String)>)>>>;

struct Capture(Spans);

struct Visitor(Vec<(String, String)>);

impl Visit for Visitor {
    fn record_str(&mut self, field: &Field, value: &str) {
        self.0.push((field.name().to_owned(), value.to_owned()));
    }

    fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
        self.0.push((field.name().to_owned(), format!("{value:?}")));
    }
}

impl<S: tracing::Subscriber> Layer<S> for Capture {
    fn on_new_span(&self, attrs: &Attributes<'_>, _: &tracing::span::Id, _: Context<'_, S>) {
        let mut visitor = Visitor(Vec::new());
        attrs.record(&mut visitor);
        self.0
            .lock()
            .unwrap()
            .push((attrs.metadata().name().to_owned(), visitor.0));
    }
}

/// A well-formed saved report id: a capability, so never recorded either.
const SAVED_ID: &str = "rpt_5a1d5a1d5a1d5a1d5a1d5a1d5a1d5a1d5a1d5a1d5a1d5a1d";

#[tokio::test]
async fn the_http_span_names_the_route_not_the_postcode() {
    let spans = Spans::default();
    let subscriber = Registry::default().with(Capture(Arc::clone(&spans)));
    let _guard = tracing::subscriber::set_default(subscriber);
    let app = router(AppState::new(None), &Config::default());

    for uri in [
        "/v1/postcodes/SW1A1AA/addresses",
        "/v1/report?postcode=SW1A+1AA&uprn=100023336956",
        "/v1/report/stream?postcode=SW1A+1AA&uprn=100023336956",
        &format!("/v1/reports/{SAVED_ID}"),
        "/no/such/SW1A1AA",
    ] {
        let response = app
            .clone()
            .oneshot(Request::get(uri).body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_ne!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);
    }

    let spans = spans.lock().unwrap();
    let paths: Vec<_> = spans
        .iter()
        .filter(|(name, _)| name == "http")
        .map(|(_, fields)| {
            fields
                .iter()
                .find(|(name, _)| name == "path")
                .map(|(_, value)| value.as_str())
                .unwrap()
        })
        .collect();
    assert_eq!(
        paths,
        [
            "/v1/postcodes/{postcode}/addresses",
            "/v1/report",
            "/v1/report/stream",
            "/v1/reports/{id}",
            "unmatched"
        ]
    );
    for (_, fields) in spans.iter() {
        for (name, value) in fields {
            for secret in ["SW1A", "1AA", "100023336956", &SAVED_ID[4..]] {
                assert!(!value.contains(secret), "span field {name}={value}");
            }
        }
    }
}
