//! Undercroft HTTP API: router, handlers, errors and OpenAPI.
//!
//! [`router`] builds the application; [`serve`] runs it with graceful shutdown;
//! [`openapi`] returns the generated OpenAPI document. Failures are RFC 9457
//! problem+json through [`ApiError`].

mod addresses;
mod auth;
mod config;
mod health;
pub mod keys;
mod metrics;
mod openapi;
mod otel;
mod problem;
mod reports;
mod router;
pub mod saved;
mod serve;
mod state;
mod stream;
mod telemetry;
mod uprn;

pub use addresses::{
    AddressList, AddressNotice, PickerAddress, SourceStatus, Unchecked, UprnConfidence,
};
pub use config::{Config, ConfigError, CorsOrigins, LogFormat};
pub use metrics::{Metrics, MetricsMode, metrics_router};
pub use openapi::openapi;
pub use otel::{OtelConfig, Telemetry, layer as otel_layer};
pub use problem::{ApiError, PROBLEM_JSON, Problem};
pub use reports::{DEFAULT_REPORT_CAPACITY, DEFAULT_STREAM_KEEP_ALIVE, Reports, SourceList};
pub use router::router;
pub use saved::SavedReport;
pub use serve::{serve, serve_until};
pub use state::AppState;
pub use stream::ReportSummary;
pub use telemetry::{init_telemetry, init_tracing};
