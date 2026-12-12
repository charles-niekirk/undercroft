//! Undercroft tiered cache: in-process L1 and Postgres L2.
//!
//! Every upstream source reads through [`Cache::get_or_fetch`]. It caches the
//! decoded upstream payload as JSON, not the cards built from it, so classifier
//! changes take effect without refetching.
//!
//! - **L1** is in-process (`moka`), bounded in size.
//! - **L2** is the Postgres `cache_entries` table, shared across instances and
//!   kept across restarts. Optional; L2 failures and slow L2 calls (past
//!   [`DEFAULT_L2_TIMEOUT`] by default) degrade to L1 alone.
//! - **TTL ceilings.** A source's terms may cap how long its data is kept
//!   ([`DEFAULT_MAX_TTLS`]). The ceiling is hard: a longer TTL is clamped, and
//!   an entry is never served, fresh or stale, past it.
//! - **Single flight.** Concurrent calls for the same key share one fetch,
//!   which runs on its own task: a caller that gives up does not cancel it,
//!   so a slow upstream still warms the cache for the next caller.
//! - **Stale-if-error.** An expired entry is kept for a stale window and served,
//!   marked [`Freshness::Stale`], only when the upstream fetch fails.
//! - **Purge.** [`Cache::spawn_purge_job`] deletes L2 rows that can no longer
//!   be served.
//!
//! [`Freshness::Stale`]: undercroft_core::Freshness::Stale

mod cache;
mod clock;
mod l2;
mod policy;

pub use cache::{
    Cache, CacheBuilder, CacheError, Cached, DEFAULT_L1_BYTES, DEFAULT_L2_TIMEOUT,
    DEFAULT_MAX_FLIGHT, Fetched, json_weight,
};
pub use clock::Clock;
pub use policy::{DEFAULT_MAX_TTLS, DEFAULT_STALE_WINDOW};
