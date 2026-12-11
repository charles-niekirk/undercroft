//! Undercroft's one HTTP egress to upstream data sources.
//!
//! Every source module sends its requests through an [`UpstreamClient`], so the
//! User-Agent, timeouts, deadlines, retries, rate limits, the circuit breaker
//! and fixture record/replay live in one place.
//!
//! Callers pass an absolute deadline ([`Instant`]) to every request. Nothing the
//! client does, whether an attempt, a retry or a wait, runs past it.
//!
//! Bulk dataset files go through a [`Downloader`] instead, which streams them
//! to disk with the same User-Agent.
//!
//! Tests never reach real upstreams: they run with `UNDERCROFT_FIXTURES=replay`,
//! which answers from JSON fixtures under `fixtures/<source>/`, or point the
//! client at a local wiremock server.

mod breaker;
mod client;
mod deadline;
mod download;
mod error;
mod fixtures;
mod policy;
mod rate;
mod retry;

pub use breaker::BreakerState;
pub use client::{
    BuildError, USER_AGENT, UpstreamClient, UpstreamRequest, UpstreamResponse,
    install_crypto_provider,
};
pub use download::{DownloadError, Downloader, Head};
pub use error::{ErrorChain, UpstreamError};
pub use fixtures::{FIXTURES_ENV, FixtureMode, InvalidFixtureMode, REDACTED, UpstreamConfig};
pub use policy::{BreakerPolicy, RateLimit, RetryPolicy, SourcePolicy};
pub use rate::Budget;
pub use reqwest::{Method, StatusCode, Url, header};
pub use tokio::time::Instant;
