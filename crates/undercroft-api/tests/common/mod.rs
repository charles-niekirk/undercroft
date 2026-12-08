//! Helpers shared by the report integration tests: building the reports
//! service as `serve` does, calling it, and reading what it answers.

#![allow(dead_code)] // Each test binary uses a different subset.

use std::time::Duration;

use axum::{
    Router,
    body::{Body, to_bytes},
    http::{Request, Response},
};
use serde_json::{Value, json};
use time::OffsetDateTime;
use tower::ServiceExt as _;
use undercroft_api::{AppState, Config, Reports, router};
use undercroft_cache::Cache;
use undercroft_engine::Engine;
use undercroft_sources::{SourcesConfig, postcodes::Geocoder, register};

/// How a test's reports differ from production's.
#[derive(Default)]
pub struct Setup {
    /// The cache, e.g. with a source's TTL capped or a manual clock.
    pub cache: Option<Cache>,
    /// The report deadline, in place of the engine's 6 s.
    pub deadline: Option<Duration>,
    /// How long postcodes are kept, in place of 30 days.
    pub postcode_ttl: Option<Duration>,
}

/// Every registered source and postcodes.io, as `serve` builds them from
/// `config`.
pub fn reports_from(config: &SourcesConfig, setup: Setup) -> Reports {
    let cache = setup.cache.unwrap_or_else(|| Cache::builder().build());
    let mut builder = Engine::builder(cache.clone());
    if let Some(deadline) = setup.deadline {
        builder = builder.deadline(deadline);
    }
    let engine = register(builder, config).unwrap().build().unwrap();
    let mut geocoder = Geocoder::new(cache, config).unwrap();
    if let Some(ttl) = setup.postcode_ttl {
        geocoder = geocoder.with_ttl(ttl);
    }
    Reports::new(engine, geocoder)
}

pub fn app(reports: &Reports) -> Router {
    router(
        AppState::new(None).with_reports(reports.clone()),
        &Config::default(),
    )
}

pub async fn get(reports: &Reports, uri: &str) -> Response<Body> {
    app(reports)
        .oneshot(Request::get(uri).body(Body::empty()).unwrap())
        .await
        .unwrap()
}

pub async fn body(response: Response<Body>) -> Value {
    let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    serde_json::from_slice(&bytes).unwrap()
}

pub fn card<'a>(report: &'a Value, id: &str) -> &'a Value {
    report["cards"]
        .as_array()
        .unwrap()
        .iter()
        .find(|card| card["id"] == id)
        .unwrap_or_else(|| panic!("no {id} card in {report:#}"))
}

/// The report with what changes from run to run replaced: when it was
/// generated and retrieved (or the warnings fetched), and the current year in
/// the attributions.
pub fn stable(mut report: Value) -> Value {
    fn walk(value: &mut Value) {
        match value {
            Value::Object(fields) => {
                for (key, field) in fields.iter_mut() {
                    match key.as_str() {
                        "generated_at" | "retrieved_at" | "warnings_as_of" => {
                            *field = json!("[timestamp]");
                        }
                        _ => walk(field),
                    }
                }
            }
            Value::Array(items) => items.iter_mut().for_each(walk),
            _ => {}
        }
    }
    walk(&mut report);
    let year = OffsetDateTime::now_utc().year().to_string();
    for attribution in report["attributions"].as_array_mut().unwrap() {
        if let Some(Value::String(text)) = attribution.get_mut("text") {
            *text = text.replace(&year, "[year]");
        }
    }
    report
}
