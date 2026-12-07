//! Undercroft HTTP API: router, handlers, errors and OpenAPI.

mod config;
mod problem;
mod telemetry;

pub use config::{Config, ConfigError, CorsOrigins, LogFormat};
pub use problem::{ApiError, PROBLEM_JSON, Problem};
pub use telemetry::init_tracing;
