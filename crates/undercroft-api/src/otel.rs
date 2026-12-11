//! OTLP trace export, off unless configured.
//!
//! Only spans leave the process, never events: an event's fields (an upstream
//! error, a cache key) are free-form and can carry a postcode or a UPRN, whereas
//! span fields are the fixed set the code declares (source id, host, status,
//! outcome, route). Only spans from `undercroft_*` targets are exported.
//!
//! Export happens on a background thread, so a missing or slow collector never
//! delays startup or a request; spans are dropped if it cannot keep up.

use std::time::Duration;

use opentelemetry::trace::TracerProvider as _;
use opentelemetry_otlp::{Protocol, SpanExporter, WithExportConfig as _};
use opentelemetry_sdk::{
    Resource,
    trace::{Sampler, SdkTracerProvider},
};
use tracing_subscriber::{Layer, filter::filter_fn, registry::LookupSpan};

/// The path an OTLP/HTTP collector takes traces on, appended to a base URL.
const TRACES_PATH: &str = "/v1/traces";

/// How long one export may take before it is abandoned.
const EXPORT_TIMEOUT: Duration = Duration::from_secs(3);

/// How long shutdown waits to flush spans still queued.
pub const FLUSH_TIMEOUT: Duration = Duration::from_secs(2);

/// OTLP export settings, from `UNDERCROFT_OTEL_*` and the standard `OTEL_*` variables.
#[derive(Debug, Clone, PartialEq)]
pub struct OtelConfig {
    /// Whether to export at all: an endpoint is configured, and the SDK is not
    /// disabled (`OTEL_SDK_DISABLED=true`).
    pub enabled: bool,
    /// `UNDERCROFT_OTEL_ENDPOINT`: the collector's base URL, e.g.
    /// `http://localhost:4318`. When unset but `OTEL_EXPORTER_OTLP_ENDPOINT` (or
    /// `OTEL_EXPORTER_OTLP_TRACES_ENDPOINT`) is set, the exporter reads that
    /// itself, and so reads the standard `OTEL_EXPORTER_OTLP_HEADERS`.
    pub endpoint: Option<String>,
    /// `UNDERCROFT_OTEL_SERVICE_NAME` or `OTEL_SERVICE_NAME`. Default `undercroft`.
    pub service_name: String,
    /// `UNDERCROFT_OTEL_SAMPLE_RATIO`: the share of new traces recorded, 0 to 1.
    /// Default 1. Traces always start here: an incoming `traceparent` is not read.
    pub sample_ratio: f64,
}

impl Default for OtelConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            endpoint: None,
            service_name: "undercroft".to_owned(),
            sample_ratio: 1.0,
        }
    }
}

impl OtelConfig {
    /// Reads the settings through `get`, which returns a trimmed, non-empty value
    /// or `None`. The error is `(variable, reason)`.
    pub(crate) fn from_lookup(
        get: &dyn Fn(&str) -> Option<String>,
    ) -> Result<Self, (&'static str, String)> {
        let defaults = Self::default();
        let endpoint = get("UNDERCROFT_OTEL_ENDPOINT");
        let standard = get("OTEL_EXPORTER_OTLP_ENDPOINT")
            .or_else(|| get("OTEL_EXPORTER_OTLP_TRACES_ENDPOINT"));
        let sdk_disabled = get("OTEL_SDK_DISABLED").is_some_and(|v| v.eq_ignore_ascii_case("true"));
        let sample_ratio = match get("UNDERCROFT_OTEL_SAMPLE_RATIO") {
            None => defaults.sample_ratio,
            Some(v) => match v.parse::<f64>() {
                Ok(ratio) if (0.0..=1.0).contains(&ratio) => ratio,
                _ => {
                    return Err((
                        "UNDERCROFT_OTEL_SAMPLE_RATIO",
                        format!("expected a number from 0 to 1, got `{v}`"),
                    ));
                }
            },
        };
        Ok(Self {
            enabled: !sdk_disabled && (endpoint.is_some() || standard.is_some()),
            endpoint,
            service_name: get("UNDERCROFT_OTEL_SERVICE_NAME")
                .or_else(|| get("OTEL_SERVICE_NAME"))
                .unwrap_or(defaults.service_name),
            sample_ratio,
        })
    }
}

/// The base URL with the OTLP/HTTP traces path, unless it already has it.
fn traces_url(base: &str) -> String {
    let base = base.trim_end_matches('/');
    if base.ends_with(TRACES_PATH) {
        base.to_owned()
    } else {
        format!("{base}{TRACES_PATH}")
    }
}

/// Builds the exporter and its tracer provider. Does no network I/O: the
/// background thread connects when it has spans to send.
fn provider(
    config: &OtelConfig,
) -> Result<SdkTracerProvider, opentelemetry_otlp::ExporterBuildError> {
    // The exporter's HTTP client needs the process-wide TLS provider (`ring`,
    // as for the upstream clients) before it is built.
    undercroft_upstream::install_crypto_provider();
    let mut exporter = SpanExporter::builder()
        .with_http()
        .with_protocol(Protocol::HttpBinary)
        .with_timeout(EXPORT_TIMEOUT);
    if let Some(endpoint) = &config.endpoint {
        exporter = exporter.with_endpoint(traces_url(endpoint));
    }
    let exporter = exporter.build()?;
    Ok(SdkTracerProvider::builder()
        .with_batch_exporter(exporter)
        .with_sampler(Sampler::ParentBased(Box::new(Sampler::TraceIdRatioBased(
            config.sample_ratio,
        ))))
        .with_resource(
            Resource::builder()
                .with_service_name(config.service_name.clone())
                .with_attribute(opentelemetry::KeyValue::new(
                    "service.version",
                    env!("CARGO_PKG_VERSION"),
                ))
                .build(),
        )
        .build())
}

/// A running exporter. Flush it at shutdown with [`Telemetry::shutdown`].
#[derive(Debug, Default)]
pub struct Telemetry {
    provider: Option<SdkTracerProvider>,
}

impl Telemetry {
    /// Flushes queued spans and stops exporting, for at most [`FLUSH_TIMEOUT`].
    /// Blocks, so call it from `spawn_blocking` inside a runtime.
    pub fn shutdown(self) {
        if let Some(provider) = self.provider
            && let Err(error) = provider.shutdown_with_timeout(FLUSH_TIMEOUT)
        {
            tracing::warn!(%error, "could not flush traces at shutdown");
        }
    }

    /// Whether spans are being exported.
    #[must_use]
    pub fn is_exporting(&self) -> bool {
        self.provider.is_some()
    }
}

/// The `tracing` layer that exports spans, and what to flush at shutdown. With
/// export off, or if the exporter cannot be built (a bad endpoint, logged as a
/// warning), there is no layer: telemetry must not stop the API starting.
pub fn layer<S>(config: &OtelConfig) -> (Option<impl Layer<S> + Send + Sync + use<S>>, Telemetry)
where
    S: tracing::Subscriber + for<'a> LookupSpan<'a> + Send + Sync,
{
    if !config.enabled {
        return (None, Telemetry::default());
    }
    let provider = match provider(config) {
        Ok(provider) => provider,
        Err(error) => {
            eprintln!("warning: OTLP trace export is off: {error}");
            return (None, Telemetry::default());
        }
    };
    let layer = tracing_opentelemetry::layer()
        .with_tracer(provider.tracer("undercroft"))
        .with_location(false)
        // Spans only, and only ours: see the module docs.
        .with_filter(filter_fn(|meta| {
            meta.is_span() && meta.target().starts_with("undercroft")
        }));
    (
        Some(layer),
        Telemetry {
            provider: Some(provider),
        },
    )
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::{OtelConfig, traces_url};

    fn parse(vars: &[(&str, &str)]) -> Result<OtelConfig, (&'static str, String)> {
        let vars: HashMap<_, _> = vars.iter().copied().collect();
        OtelConfig::from_lookup(&|name| vars.get(name).map(|v| (*v).to_owned()))
    }

    #[test]
    fn export_is_off_unless_an_endpoint_is_configured() {
        let config = parse(&[]).unwrap();

        assert!(!config.enabled);
        assert_eq!(config.endpoint, None);
        assert_eq!(config.service_name, "undercroft");
        assert!((config.sample_ratio - 1.0).abs() < f64::EPSILON);
    }

    #[test]
    fn either_endpoint_variable_turns_it_on() {
        let ours = parse(&[("UNDERCROFT_OTEL_ENDPOINT", "http://collector:4318")]).unwrap();
        assert!(ours.enabled);
        assert_eq!(ours.endpoint.as_deref(), Some("http://collector:4318"));

        for name in [
            "OTEL_EXPORTER_OTLP_ENDPOINT",
            "OTEL_EXPORTER_OTLP_TRACES_ENDPOINT",
        ] {
            let standard = parse(&[(name, "http://collector:4318")]).unwrap();
            assert!(standard.enabled, "{name}");
            // The exporter reads the standard variable itself.
            assert_eq!(standard.endpoint, None, "{name}");
        }
    }

    #[test]
    fn the_sdk_can_be_disabled_whatever_the_endpoint() {
        let config = parse(&[
            ("UNDERCROFT_OTEL_ENDPOINT", "http://collector:4318"),
            ("OTEL_SDK_DISABLED", "true"),
        ])
        .unwrap();

        assert!(!config.enabled);
    }

    #[test]
    fn service_name_and_sampling_are_read() {
        let config = parse(&[
            ("OTEL_SERVICE_NAME", "std"),
            ("UNDERCROFT_OTEL_SAMPLE_RATIO", "0.25"),
        ])
        .unwrap();
        assert_eq!(config.service_name, "std");
        assert!((config.sample_ratio - 0.25).abs() < f64::EPSILON);

        let ours = parse(&[
            ("OTEL_SERVICE_NAME", "std"),
            ("UNDERCROFT_OTEL_SERVICE_NAME", "ours"),
        ])
        .unwrap();
        assert_eq!(ours.service_name, "ours");
    }

    #[test]
    fn a_bad_sample_ratio_is_refused() {
        for bad in ["2", "-0.1", "half", "NaN"] {
            let (name, _) = parse(&[("UNDERCROFT_OTEL_SAMPLE_RATIO", bad)]).unwrap_err();
            assert_eq!(name, "UNDERCROFT_OTEL_SAMPLE_RATIO", "{bad}");
        }
    }

    #[test]
    fn the_traces_path_is_added_once() {
        for base in ["http://c:4318", "http://c:4318/", "http://c:4318/v1/traces"] {
            assert_eq!(traces_url(base), "http://c:4318/v1/traces", "{base}");
        }
    }
}
