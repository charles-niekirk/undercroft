//! Prometheus metrics: the recorder, `/metrics`, and the gauges read at scrape time.
//!
//! Counters and histograms are recorded where the work happens, in the upstream
//! client, the cache and the engine, through the `metrics` facade; this module
//! only installs the recorder that collects them and renders it. Labels across
//! the service are a closed set: `source`, `outcome`, `tier`, `result`, `state`.
//! No postcode, UPRN, coordinate, URL or key is ever a label.

use std::time::Duration;

use axum::{
    extract::State,
    http::{HeaderValue, header},
    response::{IntoResponse, Response},
};
use metrics_exporter_prometheus::{BuildError, Matcher, PrometheusBuilder, PrometheusHandle};
use undercroft_core::{CircuitState, SourceInfo};

use crate::AppState;

/// Latency buckets for every `*_seconds` histogram, from a cache read to the
/// slowest upstream timeout.
const SECONDS_BUCKETS: &[f64] = &[
    0.001, 0.005, 0.01, 0.025, 0.05, 0.1, 0.25, 0.5, 1.0, 2.5, 5.0, 10.0, 30.0,
];

/// How often the recorder prunes what it no longer needs.
const UPKEEP_EVERY: Duration = Duration::from_secs(5);

/// The Prometheus text format's content type.
const CONTENT_TYPE: &str = "text/plain; version=0.0.4; charset=utf-8";

/// Where `/metrics` is served.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MetricsMode {
    /// Not served; no recorder is installed.
    Off,
    /// `/metrics` on the public listener, unauthenticated.
    Public,
    /// `/metrics` on its own listener, so the public one never serves it.
    Separate(std::net::SocketAddr),
}

/// The installed recorder's handle. Cheap to clone.
#[derive(Debug, Clone)]
pub struct Metrics {
    handle: PrometheusHandle,
}

impl Metrics {
    /// Installs the process-wide recorder, and starts a task that keeps it tidy,
    /// so it must run inside a Tokio runtime. Fails if a recorder is already
    /// installed.
    pub fn install() -> Result<Self, BuildError> {
        let handle = PrometheusBuilder::new()
            .set_buckets_for_metric(Matcher::Suffix("_seconds".to_owned()), SECONDS_BUCKETS)?
            .install_recorder()?;
        let upkeep = handle.clone();
        tokio::spawn(async move {
            let mut ticks = tokio::time::interval(UPKEEP_EVERY);
            loop {
                ticks.tick().await;
                upkeep.run_upkeep();
            }
        });
        Ok(Self { handle })
    }

    /// The metrics in the Prometheus text format.
    #[must_use]
    pub fn render(&self) -> String {
        self.handle.render()
    }
}

/// Sets `undercroft_circuit_state{source,state}` to 1 for each source's current
/// breaker state and 0 for the others. Read at scrape time, because a breaker
/// goes from open to half-open by the clock, not by an event.
pub(crate) fn record_circuit_states(sources: &[SourceInfo]) {
    for source in sources {
        let Some(current) = source.circuit else {
            continue;
        };
        for (state, label) in [
            (CircuitState::Closed, "closed"),
            (CircuitState::HalfOpen, "half_open"),
            (CircuitState::Open, "open"),
        ] {
            metrics::gauge!(
                "undercroft_circuit_state",
                "source" => source.id.as_str(),
                "state" => label,
            )
            .set(f64::from(u8::from(state == current)));
        }
    }
}

/// `GET /metrics`. Not part of the OpenAPI contract.
pub(crate) async fn scrape(State(state): State<AppState>) -> Response {
    let Some(metrics) = &state.metrics else {
        return axum::http::StatusCode::NOT_FOUND.into_response();
    };
    if let Some(reports) = &state.reports {
        record_circuit_states(&reports.sources());
    }
    (
        [(header::CONTENT_TYPE, HeaderValue::from_static(CONTENT_TYPE))],
        metrics.render(),
    )
        .into_response()
}

/// A router that serves only `/metrics`, for [`MetricsMode::Separate`].
pub fn metrics_router(state: AppState) -> axum::Router {
    axum::Router::new()
        .route("/metrics", axum::routing::get(scrape))
        .with_state(state)
}

#[cfg(test)]
mod tests {
    use metrics_util::debugging::{DebugValue, DebuggingRecorder};
    use undercroft_core::{CircuitState, SourceId, SourceInfo};

    use super::record_circuit_states;

    fn info(id: SourceId, circuit: Option<CircuitState>) -> SourceInfo {
        SourceInfo {
            id,
            name: id.name().to_owned(),
            coverage: Vec::new(),
            ttl_seconds: 0,
            licence: String::new(),
            url: String::new(),
            attributions: Vec::new(),
            circuit,
        }
    }

    #[test]
    fn the_current_breaker_state_is_one_and_the_rest_zero() {
        let recorder = DebuggingRecorder::new();
        let snapshotter = recorder.snapshotter();

        metrics::with_local_recorder(&recorder, || {
            record_circuit_states(&[
                info(SourceId::Epc, Some(CircuitState::Open)),
                info(SourceId::Radon, None),
            ]);
        });

        let mut gauges: Vec<_> = snapshotter
            .snapshot()
            .into_vec()
            .into_iter()
            .map(|(key, _, _, value)| {
                let labels: Vec<_> = key
                    .key()
                    .labels()
                    .map(|l| format!("{}={}", l.key(), l.value()))
                    .collect();
                let DebugValue::Gauge(value) = value else {
                    panic!("{value:?}");
                };
                (
                    key.key().name().to_owned(),
                    labels.join(","),
                    value.into_inner(),
                )
            })
            .collect();
        gauges.sort_by(|a, b| a.1.cmp(&b.1));

        // A source with no breaker has no series.
        assert_eq!(
            gauges,
            [
                (
                    "undercroft_circuit_state".to_owned(),
                    "source=EPC,state=closed".to_owned(),
                    0.0
                ),
                (
                    "undercroft_circuit_state".to_owned(),
                    "source=EPC,state=half_open".to_owned(),
                    0.0
                ),
                (
                    "undercroft_circuit_state".to_owned(),
                    "source=EPC,state=open".to_owned(),
                    1.0
                ),
            ]
        );
    }
}
