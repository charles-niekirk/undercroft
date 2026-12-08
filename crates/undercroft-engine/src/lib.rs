//! Undercroft report engine: source fan-out, deadlines and report assembly.
//!
//! Every upstream source module implements [`Source`] and is registered with
//! an [`EngineBuilder`]. For each report the [`Engine`] runs every source that
//! applies to the property concurrently, under the source's own timeout and
//! the report's deadline, and assembles what they return into a
//! [`PropertyReport`](undercroft_core::PropertyReport).
//!
//! A source that fails, times out, panics, is not configured, or does not
//! cover the property's country becomes one `UNAVAILABLE` card; the report
//! always completes, on time.

mod assemble;
mod capability;
mod context;
mod engine;
mod source;
mod ttl;

pub use capability::{Capability, CapabilityMap, banner_message, coverage};
pub use context::ReportContext;
pub use engine::{
    DEFAULT_DEADLINE, DEFAULT_FLIGHT_TIMEOUT, DEFAULT_GRACE, Engine, EngineBuilder, EngineError,
    Run, circuit,
};
pub use source::{Fetcher, Requirements, Retrieval, Source, SourceError, StandIn};
pub use ttl::DEFAULT_MAX_REPORT_TTL;
