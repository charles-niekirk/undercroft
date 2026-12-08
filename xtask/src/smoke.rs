//! `cargo xtask smoke`: the nightly check that the live upstreams still
//! answer in the shape the sources read.
//!
//! It runs [`POSTCODES`] through the real pipeline against the live APIs and
//! fails only on drift: a response that no longer decodes, or an HTTP 4xx
//! (an endpoint that moved, or a query the API now rejects). An upstream that
//! is slow, down or rate limiting is reported, but passes: that is weather,
//! not drift, and the reports already show it as `UNAVAILABLE`.
//!
//! What sources log at WARN and above is how drift is found: every failure
//! path logs its `UpstreamError`, whose text says which kind it is.
//!
//! It prints a Markdown summary, for the workflow's step summary and issue.

use std::{
    fmt::{self, Write as _},
    sync::{Arc, Mutex, PoisonError},
};

use tracing::{
    Event, Level, Subscriber,
    field::{Field, Visit},
};
use tracing_subscriber::{
    layer::{Context, SubscriberExt as _},
    util::SubscriberInitExt as _,
};
use undercroft_sources::{SourcesConfig, postcodes::GeocodeError};

use crate::{fixtures::describe, pipeline::Pipeline};

/// England with every source (dense planning data), England with features
/// in every flood layer, and Northern Ireland's police: few enough to keep
/// the live calls to about 50, most of them the police's 12 months each.
pub const POSTCODES: &[&str] = &["BA1 1LN", "GL20 5SL", "BT1 5GS"];

/// Fails the smoke check when a warning says this.
fn is_drift(text: &str) -> bool {
    // `UpstreamError::Decode`, and `UpstreamError::Status` with a 4xx.
    text.contains("could not decode the upstream response") || text.contains("answered HTTP 4")
}

pub fn run() -> anyhow::Result<bool> {
    let warnings = Warnings::default();
    tracing_subscriber::registry()
        .with(warnings.clone())
        .try_init()?;
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    let pipeline = Pipeline::new(&SourcesConfig::default())?;

    let mut summary = String::new();
    let mut drift = false;
    for postcode in POSTCODES {
        let _ = writeln!(summary, "### {postcode}\n");
        match runtime.block_on(pipeline.report(postcode))? {
            Ok(run) => {
                for card in &run.report.cards {
                    let _ = writeln!(summary, "- `{}`", describe(card));
                }
            }
            Err(err) => {
                drift |= geocode_drift(&err);
                let _ = writeln!(summary, "- geocoding failed: {err}");
            }
        }
        summary.push('\n');
    }

    let warnings = warnings.take();
    drift |= warnings.iter().any(|warning| is_drift(warning));
    summary.push_str("### Warnings\n\n");
    if warnings.is_empty() {
        summary.push_str("None.\n");
    }
    for warning in &warnings {
        let mark = if is_drift(warning) { "**drift**: " } else { "" };
        let _ = writeln!(summary, "- {mark}`{warning}`");
    }

    let verdict = if drift {
        "Upstream drift: a response no longer decodes, or is refused"
    } else {
        "Every response decoded"
    };
    println!("## Live smoke: {verdict}\n\n{summary}");
    Ok(!drift)
}

/// The smoke postcodes all exist, so only a slow or failing postcodes.io is
/// weather; anything else is drift.
fn geocode_drift(err: &GeocodeError) -> bool {
    match err {
        GeocodeError::Timeout => false,
        GeocodeError::Upstream(err) => is_drift(&err.to_string()),
        _ => true,
    }
}

/// Every event at WARN or above, as `target: message field=value …`.
#[derive(Clone, Default)]
struct Warnings(Arc<Mutex<Vec<String>>>);

impl Warnings {
    fn take(&self) -> Vec<String> {
        std::mem::take(&mut *self.0.lock().unwrap_or_else(PoisonError::into_inner))
    }
}

impl<S: Subscriber> tracing_subscriber::Layer<S> for Warnings {
    fn on_event(&self, event: &Event<'_>, _: Context<'_, S>) {
        // More verbose levels compare greater.
        if *event.metadata().level() > Level::WARN {
            return;
        }
        let mut line = Line(format!("{}:", event.metadata().target()));
        event.record(&mut line);
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(line.0);
    }
}

struct Line(String);

impl Visit for Line {
    fn record_debug(&mut self, field: &Field, value: &dyn fmt::Debug) {
        if field.name() == "message" {
            let _ = write!(self.0, " {value:?}");
        } else {
            let _ = write!(self.0, " {}={value:?}", field.name());
        }
    }

    fn record_str(&mut self, field: &Field, value: &str) {
        if field.name() == "message" {
            let _ = write!(self.0, " {value}");
        } else {
            let _ = write!(self.0, " {}={value}", field.name());
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use undercroft_upstream::UpstreamError;

    use super::*;

    #[test]
    fn decode_errors_and_4xx_are_drift() {
        let decode = UpstreamError::decode("missing field `items`").to_string();
        assert!(is_drift(&format!(
            "undercroft_engine: source failed error={decode}"
        )));
        assert!(is_drift("the upstream answered HTTP 404 Not Found"));
    }

    #[test]
    fn slowness_and_outages_are_not() {
        for weather in [
            UpstreamError::Timeout.to_string(),
            "the upstream answered HTTP 503 Service Unavailable".to_owned(),
            "rate limited".to_owned(),
            "could not reach the upstream".to_owned(),
        ] {
            assert!(!is_drift(&weather), "{weather}");
        }
        assert!(!geocode_drift(&GeocodeError::Timeout));
        assert!(!geocode_drift(&GeocodeError::Upstream(Arc::new(
            UpstreamError::Timeout
        ))));
        assert!(geocode_drift(&GeocodeError::Upstream(Arc::new(
            UpstreamError::decode("bad")
        ))));
    }

    #[test]
    fn warnings_are_captured_with_their_fields() {
        let warnings = Warnings::default();
        let subscriber = tracing_subscriber::registry().with(warnings.clone());
        tracing::subscriber::with_default(subscriber, || {
            tracing::info!("not this");
            tracing::warn!(source = "POLICE_UK", error = %"could not decode the upstream response", "source failed");
        });

        let taken = warnings.take();

        assert_eq!(taken.len(), 1, "{taken:?}");
        assert!(taken[0].contains("source failed"), "{taken:?}");
        assert!(is_drift(&taken[0]), "{taken:?}");
    }
}
