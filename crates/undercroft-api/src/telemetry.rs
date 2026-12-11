//! `tracing` subscriber setup: logs, and OTLP trace export when configured.

use tracing_subscriber::{EnvFilter, Layer as _, Registry, fmt, layer::SubscriberExt as _};

use crate::{
    Telemetry,
    config::{Config, LogFormat},
    otel,
};

/// Installs the global subscriber for logs only. Filtering follows `RUST_LOG`,
/// defaulting to `info`.
///
/// Calling it twice is harmless: the second call is ignored.
pub fn init_tracing(format: LogFormat) {
    init(format, None);
}

/// Installs the global subscriber for logs, plus OTLP trace export if `config`
/// enables it. Flush the returned [`Telemetry`] at shutdown.
///
/// Never fails and never waits on a collector: export runs on its own thread.
pub fn init_telemetry(config: &Config) -> Telemetry {
    init(config.log_format, Some(config))
}

fn init(format: LogFormat, config: Option<&Config>) -> Telemetry {
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));
    // `RUST_LOG` filters the logs only; the exporter has its own filter, so
    // quietening the logs does not silence traces.
    let logs = match format {
        LogFormat::Json => fmt::layer().json().with_filter(filter).boxed(),
        LogFormat::Pretty => fmt::layer().pretty().with_filter(filter).boxed(),
    };
    let (traces, telemetry) = match config {
        Some(config) => otel::layer(&config.otel),
        None => (None, Telemetry::default()),
    };
    let subscriber = Registry::default().with(logs).with(traces);
    if tracing::subscriber::set_global_default(subscriber).is_err() {
        // A subscriber is already installed (a second call); keep it, and do not
        // leave an exporter running that nothing feeds.
        return Telemetry::default();
    }
    telemetry
}
