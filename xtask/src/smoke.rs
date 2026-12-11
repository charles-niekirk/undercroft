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
//! It runs twice, [`WARM_UP`] apart, so that a source which only timed out
//! is still decoded once. It prints a Markdown summary, for the workflow's
//! step summary and issue, with every warning's full error chain.

use std::{
    fmt::{self, Write as _},
    sync::{Arc, Mutex, PoisonError},
    time::Duration,
};

use tracing::{
    Event, Level, Subscriber,
    field::{Field, Visit},
};
use tracing_subscriber::{
    layer::{Context, SubscriberExt as _},
    util::SubscriberInitExt as _,
};
use undercroft_core::{CatchCard, Severity};
use undercroft_sources::{SourcesConfig, postcodes::GeocodeError};
use undercroft_upstream::ErrorChain;

use crate::{fixtures::describe, pipeline::Pipeline};

/// England with every source (dense planning data), England with features
/// in every flood layer, Northern Ireland's police, and two canaries each for
/// NRW and SEPA (rivers and sea, surface water): few enough to keep the live
/// calls to about 100, most of them the police's 12 months each.
pub const POSTCODES: &[&str] = &[
    "BA1 1LN",
    "GL20 5SL",
    "BT1 5GS",
    COAL_CANARY,
    NRW_CANARY,
    NRW_SURFACE_WATER_CANARY,
    SEPA_CANARY,
    SEPA_SURFACE_WATER_CANARY,
];

/// A postcode whose centre is inside a Coal Authority Development High Risk
/// Area (checked December 2026). An `ArcGIS` layer that is renamed, emptied or
/// moved answers "nothing here" everywhere without failing to decode, so
/// this one must stay AMBER: if it does not, every "outside the reporting
/// area" is in doubt.
const COAL_CANARY: &str = "WN6 7TN";

/// A Cardiff postcode whose centre is inside NRW's Low risk rivers and sea
/// polygons (checked December 2026). A WFS layer that is renamed, emptied or
/// queried with the axes swapped answers "nothing here" without failing to
/// decode, so its rivers and sea card must name a band.
const NRW_CANARY: &str = "CF11 6HX";

/// A postcode near Stirling whose centre is inside SEPA's coastal High, Medium
/// and Low likelihood extents (checked December 2026), for the same reason.
const SEPA_CANARY: &str = "FK7 7LF";

/// A Newport postcode whose centre is inside NRW's Medium risk surface water
/// polygon (checked December 2026). The surface water layer is its own
/// layer, so it can go quiet on its own.
const NRW_SURFACE_WATER_CANARY: &str = "NP20 4DZ";

/// A Dundee postcode whose centre is inside SEPA's Medium and Low surface
/// water extents (checked December 2026), for the same reason.
const SEPA_SURFACE_WATER_CANARY: &str = "DD1 2EE";

/// Fails the smoke check when a warning says this.
fn is_drift(text: &str) -> bool {
    // `UpstreamError::Decode`, and `UpstreamError::Status` with a 4xx.
    text.contains("could not decode the upstream response") || text.contains("answered HTTP 4")
}

/// How long to wait before the second pass: an upstream that timed out on
/// a cold cache of its own (the EA's flood monitoring takes up to 27 s on a
/// miss; we give up at 3 s) has warmed by then.
const WARM_UP: Duration = Duration::from_secs(30);

/// Runs [`POSTCODES`] twice and judges the second pass, as recording does:
/// a source that only timed out the first time is decoded on the second, so
/// a timeout cannot hide drift. The second pass reads what the first cached,
/// so only what failed is asked again. Drift seen in either pass counts.
pub fn run() -> anyhow::Result<bool> {
    let warnings = Warnings::default();
    tracing_subscriber::registry()
        .with(warnings.clone())
        .try_init()?;
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    let pipeline = Pipeline::new(&SourcesConfig::default())?;

    let first = runtime.block_on(pass(&pipeline))?;
    let first_warnings = warnings.take();
    std::thread::sleep(WARM_UP);
    let second = runtime.block_on(pass(&pipeline))?;
    let second_warnings = warnings.take();

    let drift = first.drift
        || second.drift
        || first_warnings
            .iter()
            .chain(&second_warnings)
            .any(|warning| is_drift(warning));
    let verdict = if drift {
        "Upstream drift: a response no longer decodes, or is refused"
    } else {
        "Every response decoded"
    };
    let mut summary = format!("## Live smoke: {verdict}\n\n");
    let _ = writeln!(
        summary,
        "Two passes, {} s apart; the cards are the second pass's.\n",
        WARM_UP.as_secs()
    );
    summary.push_str(&second.cards);
    warnings_section(&mut summary, "Warnings, first pass", &first_warnings);
    warnings_section(&mut summary, "Warnings, second pass", &second_warnings);
    println!("{}", neutralise(&summary));
    Ok(!drift)
}

/// One pass over [`POSTCODES`].
struct Pass {
    /// Each postcode's cards, as Markdown.
    cards: String,
    /// Whether geocoding failed in a way that is drift.
    drift: bool,
}

async fn pass(pipeline: &Pipeline) -> anyhow::Result<Pass> {
    let mut cards = String::new();
    let mut drift = false;
    for postcode in POSTCODES {
        let _ = writeln!(cards, "### {postcode}\n");
        match pipeline.report(postcode).await? {
            Ok(run) => {
                for card in &run.report.cards {
                    let _ = writeln!(cards, "- `{}`", describe(card));
                }
                if let Some(problem) = canary_problem(postcode, &run.report.cards) {
                    drift = true;
                    let _ = writeln!(cards, "- **drift**: {problem}");
                }
            }
            Err(err) => {
                drift |= geocode_drift(&err);
                let _ = writeln!(cards, "- geocoding failed: `{}`", ErrorChain(&err));
            }
        }
        cards.push('\n');
    }
    Ok(Pass { cards, drift })
}

/// What is wrong with `postcode`'s cards if it is a canary that no longer
/// finds what it must. A card that is `UNAVAILABLE` is weather, not drift.
fn canary_problem(postcode: &str, cards: &[CatchCard]) -> Option<String> {
    let find = |id: &str| cards.iter().find(|card| card.id().as_str() == id);
    match postcode {
        COAL_CANARY => {
            let card = find("ground.coal-mining")?;
            match card.severity() {
                Severity::Amber | Severity::Unavailable => None,
                other => Some(format!(
                    "{postcode} is in a Development High Risk Area, but the coal mining card is \
                     {other:?}"
                )),
            }
        }
        NRW_CANARY | SEPA_CANARY => {
            named_band(postcode, find("flood.rivers-sea")?, "rivers and sea")
        }
        NRW_SURFACE_WATER_CANARY | SEPA_SURFACE_WATER_CANARY => {
            named_band(postcode, find("flood.surface-water")?, "surface water")
        }
        _ => None,
    }
}

/// A flood canary's card must name a band, unless it is `UNAVAILABLE`.
fn named_band(postcode: &str, card: &CatchCard, hazard: &str) -> Option<String> {
    let named = card
        .details()
        .and_then(|details| details.get("risk_band"))
        .is_some_and(|band| !band.is_null());
    if named || card.severity() == Severity::Unavailable {
        None
    } else {
        Some(format!(
            "{postcode} is inside a mapped flood extent, but its {hazard} card names no band"
        ))
    }
}

fn warnings_section(summary: &mut String, title: &str, warnings: &[String]) {
    let _ = writeln!(summary, "### {title}\n");
    if warnings.is_empty() {
        summary.push_str("None.\n");
    }
    for warning in warnings {
        let mark = if is_drift(warning) { "**drift**: " } else { "" };
        let _ = writeln!(summary, "- {mark}`{}`", warning.replace('`', "'"));
    }
    summary.push('\n');
}

/// Keeps upstream text from mentioning anyone when it lands in an issue:
/// a zero-width space after every `@`.
fn neutralise(text: &str) -> String {
    text.replace('@', "@\u{200B}")
}

/// The smoke postcodes all exist, so only a slow or failing postcodes.io is
/// weather; anything else is drift.
fn geocode_drift(err: &GeocodeError) -> bool {
    match err {
        GeocodeError::Timeout => false,
        GeocodeError::Upstream(err) => is_drift(&ErrorChain(&**err).to_string()),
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
    fn mentions_are_neutralised() {
        let text = neutralise("ask @someone or email a@b.example");

        assert!(!text.contains("@s") && !text.contains("@b"), "{text}");
        assert_eq!(
            text.replace('\u{200B}', ""),
            "ask @someone or email a@b.example"
        );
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
