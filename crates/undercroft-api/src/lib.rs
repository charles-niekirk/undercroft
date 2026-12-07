//! Undercroft HTTP API: router, handlers, errors and OpenAPI.

mod config;
mod telemetry;

pub use config::{Config, ConfigError, CorsOrigins, LogFormat};
pub use telemetry::init_tracing;
