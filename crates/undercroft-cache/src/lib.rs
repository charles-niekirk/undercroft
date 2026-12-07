//! Undercroft tiered cache: in-process L1 and Postgres L2.
//!
//! Every upstream source reads through [`Cache::get_or_fetch`]. It caches the
//! decoded upstream payload as JSON, not the cards built from it, so classifier
//! changes take effect without refetching.
//!
//! - **TTL ceilings.** A source's terms may cap how long its data is kept
//!   ([`DEFAULT_MAX_TTLS`]). The ceiling is hard: a longer TTL is clamped, and
//!   an entry is never served, fresh or stale, past it.
//! - **Single flight.** Concurrent calls for the same key share one fetch.
//! - **Stale-if-error.** An expired entry is kept for a stale window and served,
//!   marked [`Freshness::Stale`], only when the upstream fetch fails.
//!
//! [`Freshness::Stale`]: undercroft_core::Freshness::Stale

mod cache;
mod policy;

pub use cache::{Cache, CacheBuilder, CacheError, Cached, DEFAULT_L1_CAPACITY, Fetched};
pub use policy::{DEFAULT_MAX_TTLS, DEFAULT_STALE_WINDOW};
