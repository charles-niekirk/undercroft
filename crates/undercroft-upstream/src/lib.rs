//! Undercroft's one HTTP egress to upstream data sources.
//!
//! Every source module sends its requests through an [`UpstreamClient`], so the
//! User-Agent, timeouts, deadlines and retries live in one place.
//!
//! Callers pass an absolute deadline ([`Instant`]) to every request. Nothing the
//! client does, whether an attempt, a retry or a wait, runs past it.

mod client;
mod error;
mod policy;
mod retry;

pub use client::{BuildError, USER_AGENT, UpstreamClient, UpstreamRequest, UpstreamResponse};
pub use error::UpstreamError;
pub use policy::{RetryPolicy, SourcePolicy};
pub use reqwest::{Method, StatusCode, Url, header};
pub use tokio::time::Instant;
