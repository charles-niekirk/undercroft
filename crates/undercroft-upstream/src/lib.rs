//! Undercroft's one HTTP egress to upstream data sources.
//!
//! Every source module sends its requests through an [`UpstreamClient`], so the
//! User-Agent, timeouts, deadlines, retries, rate limits and the circuit breaker
//! live in one place.
//!
//! Callers pass an absolute deadline ([`Instant`]) to every request. Nothing the
//! client does, whether an attempt, a retry or a wait, runs past it.

mod breaker;
mod client;
mod error;
mod policy;
mod rate;
mod retry;

pub use breaker::BreakerState;
pub use client::{BuildError, USER_AGENT, UpstreamClient, UpstreamRequest, UpstreamResponse};
pub use error::UpstreamError;
pub use policy::{BreakerPolicy, RateLimit, RetryPolicy, SourcePolicy};
pub use reqwest::{Method, StatusCode, Url, header};
pub use tokio::time::Instant;
