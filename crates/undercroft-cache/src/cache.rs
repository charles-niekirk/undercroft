//! The cache itself: L1 lookups, single-flight fetches and stale-if-error.

use std::{
    any::Any,
    collections::HashMap,
    error::Error,
    fmt, io,
    panic::AssertUnwindSafe,
    sync::{
        Arc, Mutex, PoisonError,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

use futures_util::future::{BoxFuture, FutureExt, Shared};
use serde::{Serialize, de::DeserializeOwned};
use sqlx::PgPool;
use time::{Date, OffsetDateTime};
use tracing::Instrument as _;
use undercroft_core::{Freshness, SourceId};

use crate::{
    Clock, l2,
    policy::{Age, Policy, Timing},
};

/// The default byte budget of the in-process L1, weighed as each entry's
/// payload length as JSON (see [`json_weight`]). A decoded
/// `serde_json::Value` takes roughly three to four times its JSON length, so
/// this keeps the L1 to a few hundred megabytes however large single
/// payloads (planning geometries, police archive months) get.
pub const DEFAULT_L1_BYTES: u64 = 96 * 1024 * 1024;

/// How many bytes `value` takes as compact JSON, saturating at `u32::MAX`
/// (which no byte budget admits). The weight byte-budgeted caches give an
/// entry: it counts without allocating, and it tracks what a payload costs
/// in memory far better than counting entries does.
pub fn json_weight<T: Serialize + ?Sized>(value: &T) -> u32 {
    /// Counts what is written and keeps none of it.
    struct Count(usize);

    impl io::Write for Count {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            self.0 = self.0.saturating_add(buf.len());
            Ok(buf.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    let mut count = Count(0);
    match serde_json::to_writer(&mut count, value) {
        Ok(()) => u32::try_from(count.0).unwrap_or(u32::MAX),
        Err(_) => u32::MAX,
    }
}

/// How long an L2 read or write may take before it is abandoned (a read
/// becomes a miss). Well inside a report's deadline, so a hung database or an
/// exhausted pool degrades the cache to L1 instead of timing out every source.
pub const DEFAULT_L2_TIMEOUT: Duration = Duration::from_millis(250);

/// The longest a flight may run before it is abandoned as failed. A flight
/// runs on its own task, past every caller that gives up on it, so a fetch
/// that never ends would otherwise hold its key for good. Fetches should
/// bound themselves far sooner (an upstream request's own deadline).
pub const DEFAULT_MAX_FLIGHT: Duration = Duration::from_secs(60);

/// A successful upstream fetch: the decoded payload and the data's own date.
#[derive(Debug, Clone, PartialEq)]
pub struct Fetched<T> {
    pub value: T,
    /// The data's own date (crime month, dataset release), if it has one.
    pub data_as_of: Option<Date>,
}

impl<T> Fetched<T> {
    pub fn new(value: T) -> Self {
        Self {
            value,
            data_as_of: None,
        }
    }

    #[must_use]
    pub fn with_data_as_of(mut self, date: Date) -> Self {
        self.data_as_of = Some(date);
        self
    }
}

impl<T> From<T> for Fetched<T> {
    fn from(value: T) -> Self {
        Self::new(value)
    }
}

/// A payload served by [`Cache::get_or_fetch`], with what
/// [`Provenance`](undercroft_core::Provenance) needs to describe it.
#[derive(Debug, Clone, PartialEq)]
pub struct Cached<T> {
    pub value: T,
    /// Live for a fetch made for this call (or one it shared), cached within
    /// the TTL, stale after a failed fetch.
    pub freshness: Freshness,
    /// When the payload was fetched from the upstream: `provenance.retrieved_at`.
    pub retrieved_at: OffsetDateTime,
    pub data_as_of: Option<Date>,
}

/// Why [`Cache::get_or_fetch`] produced no payload.
///
/// Errors are shared by every caller of a coalesced fetch, so they are behind
/// an [`Arc`].
pub enum CacheError<E> {
    /// The upstream fetch failed and there was no stale entry to serve instead.
    Fetch(Arc<E>),
    /// The upstream fetch panicked, with this message, and there was no stale
    /// entry to serve instead.
    Panicked(Arc<str>),
    /// The caller stopped waiting (see [`Cache::get_or_fetch_until`]), or the
    /// fetch ran past the cache's [maximum flight time](CacheBuilder::max_flight),
    /// and there was no stale entry to serve instead. In the first case the
    /// fetch carries on, and its result is cached for the next caller.
    TimedOut,
}

impl<E> Clone for CacheError<E> {
    fn clone(&self) -> Self {
        match self {
            Self::Fetch(err) => Self::Fetch(Arc::clone(err)),
            Self::Panicked(message) => Self::Panicked(Arc::clone(message)),
            Self::TimedOut => Self::TimedOut,
        }
    }
}

impl<E: fmt::Debug> fmt::Debug for CacheError<E> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Fetch(err) => f.debug_tuple("Fetch").field(err).finish(),
            Self::Panicked(message) => f.debug_tuple("Panicked").field(message).finish(),
            Self::TimedOut => f.write_str("TimedOut"),
        }
    }
}

impl<E> fmt::Display for CacheError<E> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Fetch(_) => f.write_str("upstream fetch failed and no stale entry was cached"),
            Self::Panicked(message) => write!(
                f,
                "upstream fetch panicked ({message}) and no stale entry was cached"
            ),
            Self::TimedOut => {
                f.write_str("upstream fetch did not finish in time and no stale entry was cached")
            }
        }
    }
}

impl<E: Error + 'static> Error for CacheError<E> {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Fetch(err) => Some(&**err),
            Self::Panicked(_) | Self::TimedOut => None,
        }
    }
}

/// Metric names. Labels: `source` (a [`SourceId`] wire name), `tier` (`l1`,
/// `l2`) and `result` (`hit`, `stale`, `miss`, and for L2 `error` when the read
/// failed or timed out, so a database outage shows; for fetches `ok`,
/// `stale`, `error`). Never the cache key, which holds postcodes and UPRNs.
mod metric {
    /// Counter: reads of a tier, by `source`, `tier` and `result`. A cache hit
    /// ratio is `result="hit"` over all results for `tier="l1"`.
    pub(super) const LOOKUPS: &str = "undercroft_cache_lookups_total";
    /// Counter: callers that joined a fetch already in flight, by `source`.
    pub(super) const COALESCED: &str = "undercroft_cache_coalesced_total";
    /// Counter: upstream fetches the cache ran, by `source` and `result`:
    /// `ok`, `stale` (failed, stale entry served) or `error`.
    pub(super) const FETCHES: &str = "undercroft_cache_fetches_total";
}

fn lookup_failed(source: SourceId, tier: &'static str) {
    metrics::counter!(
        metric::LOOKUPS,
        "source" => source.as_str(),
        "tier" => tier,
        "result" => "error",
    )
    .increment(1);
}

fn lookup(source: SourceId, tier: &'static str, entry: Option<&Entry>, now: OffsetDateTime) {
    let result = match entry.map(|entry| entry.timing.age(now)) {
        Some(Age::Fresh) => "hit",
        Some(Age::Stale) => "stale",
        Some(Age::Dead) | None => "miss",
    };
    metrics::counter!(
        metric::LOOKUPS,
        "source" => source.as_str(),
        "tier" => tier,
        "result" => result,
    )
    .increment(1);
}

/// One cached payload.
#[derive(Debug)]
pub(crate) struct Entry {
    pub(crate) payload: serde_json::Value,
    pub(crate) timing: Timing,
    pub(crate) data_as_of: Option<Date>,
}

impl Entry {
    /// The entry decoded as `T`, or `None` if it does not decode (the payload
    /// type changed since it was written).
    fn hit<T: DeserializeOwned>(&self, freshness: Freshness) -> Option<Hit<T>> {
        let value = T::deserialize(&self.payload).ok()?;
        Some(Hit {
            value: Arc::new(value),
            freshness,
            retrieved_at: self.timing.fetched_at,
            data_as_of: self.data_as_of,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) struct Key {
    pub(crate) source: SourceId,
    pub(crate) key: String,
}

/// Keeps each L1 entry until its stale window closes; freshness is checked on
/// read.
struct UntilStale(Clock);

impl moka::Expiry<Key, Arc<Entry>> for UntilStale {
    fn expire_after_create(&self, _: &Key, entry: &Arc<Entry>, _: Instant) -> Option<Duration> {
        let left = entry.timing.stale_until - self.0.now();
        Some(left.try_into().unwrap_or(Duration::ZERO))
    }

    fn expire_after_update(
        &self,
        key: &Key,
        entry: &Arc<Entry>,
        at: Instant,
        _: Option<Duration>,
    ) -> Option<Duration> {
        self.expire_after_create(key, entry, at)
    }
}

/// What a flight resolves to, shared by every caller waiting on it. Live
/// values are handed over as fetched, never round-tripped through JSON.
struct Hit<T> {
    value: Arc<T>,
    freshness: Freshness,
    retrieved_at: OffsetDateTime,
    data_as_of: Option<Date>,
}

impl<T> Clone for Hit<T> {
    fn clone(&self) -> Self {
        Self {
            value: Arc::clone(&self.value),
            freshness: self.freshness,
            retrieved_at: self.retrieved_at,
            data_as_of: self.data_as_of,
        }
    }
}

impl<T: Clone> Hit<T> {
    fn into_cached(self) -> Cached<T> {
        Cached {
            value: Arc::unwrap_or_clone(self.value),
            freshness: self.freshness,
            retrieved_at: self.retrieved_at,
            data_as_of: self.data_as_of,
        }
    }
}

type FlightFuture<T, E> = BoxFuture<'static, Result<Hit<T>, CacheError<E>>>;
type Flight<T, E> = Shared<FlightFuture<T, E>>;

/// An in-flight fetch, as the in-flight map holds it until the flight's own
/// task removes it on finishing.
trait Slot: Send + Sync {
    fn id(&self) -> u64;
    fn as_any(&self) -> &dyn Any;
}

struct TypedSlot<T, E> {
    id: u64,
    flight: Flight<T, E>,
}

impl<T: Send + Sync + 'static, E: Send + Sync + 'static> Slot for TypedSlot<T, E> {
    fn id(&self) -> u64 {
        self.id
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

pub(crate) struct Inner {
    l1: moka::future::Cache<Key, Arc<Entry>>,
    l2: Option<PgPool>,
    l2_timeout: Duration,
    max_flight: Duration,
    policy: Policy,
    clock: Clock,
    inflight: Mutex<HashMap<Key, Box<dyn Slot>>>,
    next_flight: AtomicU64,
}

impl Inner {
    /// The entry to cache for a value fetched at `fetched_at`, or `None` if
    /// the value would not survive the trip through JSON (e.g. a NaN becomes
    /// `null`). Such a value is still served, just not cached.
    fn entry<T: Serialize + DeserializeOwned>(
        &self,
        key: &Key,
        ttl: Duration,
        value: &T,
        fetched_at: OffsetDateTime,
        data_as_of: Option<Date>,
    ) -> Option<Entry> {
        let payload = match serde_json::to_value(value) {
            Ok(payload) => payload,
            Err(err) => {
                tracing::warn!(source = %key.source, key = %key.key, error = %err, "payload is not serialisable; not caching it");
                return None;
            }
        };
        if let Err(err) = T::deserialize(&payload) {
            tracing::warn!(source = %key.source, key = %key.key, error = %err, "payload does not round-trip through JSON; not caching it");
            return None;
        }
        Some(Entry {
            payload,
            timing: self.policy.timing(key.source, fetched_at, ttl),
            data_as_of,
        })
    }

    /// The L2 entry for `key`, with the current ceiling applied, if it can
    /// still be served. An L2 failure or timeout is logged and treated as a
    /// miss.
    async fn l2_get(&self, key: &Key) -> Option<Arc<Entry>> {
        let pool = self.l2.as_ref()?;
        let now = self.clock.now();
        let Ok(read) = tokio::time::timeout(self.l2_timeout, l2::get(pool, key, now)).await else {
            lookup_failed(key.source, "l2");
            tracing::warn!(source = %key.source, key = %key.key, timeout = ?self.l2_timeout, "L2 cache read timed out");
            return None;
        };
        match read {
            Ok(entry) => {
                let entry = entry.map(|mut entry| {
                    entry.timing = self.policy.clamp(key.source, entry.timing);
                    entry
                });
                lookup(key.source, "l2", entry.as_ref(), now);
                entry
                    .filter(|entry| entry.timing.age(now) != Age::Dead)
                    .map(Arc::new)
            }
            Err(err) => {
                lookup_failed(key.source, "l2");
                tracing::warn!(source = %key.source, key = %key.key, error = %err, "L2 cache read failed");
                None
            }
        }
    }

    /// Writes `entry` to L2, within the L2 timeout. A failure is logged: the
    /// entry is still served and kept in L1.
    async fn l2_put(&self, key: &Key, entry: &Entry) {
        let Some(pool) = &self.l2 else {
            return;
        };
        match tokio::time::timeout(self.l2_timeout, l2::put(pool, key, entry)).await {
            Ok(Ok(())) => {}
            Ok(Err(err)) => {
                tracing::warn!(source = %key.source, key = %key.key, error = %err, "L2 cache write failed");
            }
            Err(_) => {
                tracing::warn!(source = %key.source, key = %key.key, timeout = ?self.l2_timeout, "L2 cache write timed out");
            }
        }
    }

    /// Removes flight `id` from the in-flight map, if it is still the one
    /// there.
    fn land(&self, key: &Key, id: u64) {
        let mut inflight = self.lock_inflight();
        if inflight.get(key).is_some_and(|slot| slot.id() == id) {
            inflight.remove(key);
        }
    }

    /// The L1 entry for `key`, if it can still be served: [`Freshness::Cached`]
    /// while fresh, [`Freshness::Stale`] within its stale window. For a caller
    /// that stopped waiting on a flight.
    async fn l1_fallback<T: DeserializeOwned>(&self, key: &Key) -> Option<Hit<T>> {
        let entry = self.l1.get(key).await?;
        match entry.timing.age(self.clock.now()) {
            Age::Fresh => entry.hit(Freshness::Cached),
            Age::Stale => entry.hit(Freshness::Stale),
            Age::Dead => None,
        }
    }

    /// Whether a flight for `key`, with this payload type, is in progress.
    fn in_flight<T: Send + Sync + 'static, E: Send + Sync + 'static>(&self, key: &Key) -> bool {
        self.lock_inflight()
            .get(key)
            .is_some_and(|slot| slot.as_any().is::<TypedSlot<T, E>>())
    }

    /// What L1, then L2, holds for `key` that can still be served, without
    /// fetching. For a caller past its deadline.
    async fn held<T: DeserializeOwned>(&self, key: &Key) -> Option<Hit<T>> {
        if let Some(hit) = self.l1_fallback(key).await {
            return Some(hit);
        }
        let entry = self.l2_get(key).await?;
        let freshness = match entry.timing.age(self.clock.now()) {
            Age::Fresh => Freshness::Cached,
            Age::Stale => Freshness::Stale,
            Age::Dead => return None,
        };
        let hit = entry.hit(freshness)?;
        self.l1.insert(key.clone(), entry).await;
        Some(hit)
    }

    fn lock_inflight(&self) -> std::sync::MutexGuard<'_, HashMap<Key, Box<dyn Slot>>> {
        // The map stays consistent even if a holder panicked: every critical
        // section is a single get, insert or remove.
        self.inflight.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// The tiered cache. Cheap to clone; clones share their state.
#[derive(Clone)]
pub struct Cache {
    inner: Arc<Inner>,
}

impl fmt::Debug for Cache {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Cache")
            .field("l1_entries", &self.inner.l1.entry_count())
            .field("l2", &self.inner.l2.is_some())
            .field("policy", &self.inner.policy)
            .finish_non_exhaustive()
    }
}

/// Configures a [`Cache`].
#[derive(Debug, Default)]
pub struct CacheBuilder {
    l1_max_bytes: Option<u64>,
    policy: Policy,
    l2: Option<PgPool>,
    l2_timeout: Option<Duration>,
    max_flight: Option<Duration>,
    clock: Clock,
}

impl CacheBuilder {
    /// The in-process L1's byte budget, each entry weighed as its key plus
    /// its payload's [`json_weight`]. An entry larger than the whole budget
    /// is not kept in L1 (L2 still has it). Default [`DEFAULT_L1_BYTES`].
    #[must_use]
    pub fn l1_max_bytes(mut self, bytes: u64) -> Self {
        self.l1_max_bytes = Some(bytes);
        self
    }

    /// How long past its TTL an entry may be served when the fetch fails.
    /// Default [`DEFAULT_STALE_WINDOW`](crate::DEFAULT_STALE_WINDOW).
    #[must_use]
    pub fn stale_window(mut self, window: Duration) -> Self {
        self.policy.set_stale_window(window);
        self
    }

    /// Caps `source`'s TTL and retention at `max_ttl`. Ceilings only ever
    /// tighten: this cannot raise one of [`DEFAULT_MAX_TTLS`](crate::DEFAULT_MAX_TTLS).
    #[must_use]
    pub fn max_ttl(mut self, source: SourceId, max_ttl: Duration) -> Self {
        self.policy.tighten(source, max_ttl);
        self
    }

    /// Adds the shared Postgres L2 (`cache_entries`). Without it the cache is
    /// in-process only.
    #[must_use]
    pub fn postgres(mut self, pool: PgPool) -> Self {
        self.l2 = Some(pool);
        self
    }

    /// How long an L2 read or write may take before it is abandoned. Default
    /// [`DEFAULT_L2_TIMEOUT`].
    #[must_use]
    pub fn l2_timeout(mut self, timeout: Duration) -> Self {
        self.l2_timeout = Some(timeout);
        self
    }

    /// The longest a fetch may run before it is abandoned as failed (and a
    /// stale entry served, if there is one). Default [`DEFAULT_MAX_FLIGHT`].
    #[must_use]
    pub fn max_flight(mut self, max: Duration) -> Self {
        self.max_flight = Some(max);
        self
    }

    /// The clock entries are timed by. Default [`Clock::system`]; a
    /// [`Clock::manual`] lets tests cross a TTL without waiting.
    #[must_use]
    pub fn clock(mut self, clock: Clock) -> Self {
        self.clock = clock;
        self
    }

    pub fn build(self) -> Cache {
        let l1 = moka::future::Cache::builder()
            .max_capacity(self.l1_max_bytes.unwrap_or(DEFAULT_L1_BYTES))
            .weigher(|key: &Key, entry: &Arc<Entry>| {
                let key = u32::try_from(key.key.len()).unwrap_or(u32::MAX);
                json_weight(&entry.payload).saturating_add(key)
            })
            .expire_after(UntilStale(self.clock.clone()))
            .build();
        Cache {
            inner: Arc::new(Inner {
                l1,
                l2: self.l2,
                l2_timeout: self.l2_timeout.unwrap_or(DEFAULT_L2_TIMEOUT),
                max_flight: self.max_flight.unwrap_or(DEFAULT_MAX_FLIGHT),
                policy: self.policy,
                clock: self.clock,
                inflight: Mutex::default(),
                next_flight: AtomicU64::new(0),
            }),
        }
    }
}

impl Cache {
    pub fn builder() -> CacheBuilder {
        CacheBuilder::default()
    }

    /// The clock entries are timed by.
    pub fn clock(&self) -> &Clock {
        &self.inner.clock
    }

    /// The TTL an entry for `source` actually gets when `requested` is asked
    /// for: `requested`, clamped to the source's ceiling.
    pub fn ttl_for(&self, source: SourceId, requested: Duration) -> Duration {
        self.inner.policy.ttl(source, requested)
    }

    /// `source`'s ceiling: the longest its data may be kept, from when it was
    /// fetched, under its terms ([`DEFAULT_MAX_TTLS`](crate::DEFAULT_MAX_TTLS),
    /// or tighter if configured). `None` if its terms set no limit.
    pub fn ceiling(&self, source: SourceId) -> Option<Duration> {
        self.inner.policy.max_ttl(source)
    }

    /// The longest an entry for `source` cached for `ttl` is kept, from when
    /// it was fetched, fresh or stale: the TTL plus the stale window, within
    /// the source's [ceiling](Self::ceiling).
    pub fn retention(&self, source: SourceId, ttl: Duration) -> Duration {
        self.inner.policy.retention(source, ttl)
    }

    /// Deletes every L2 row that can no longer be served: past its stale
    /// window, or older than its source's ceiling. Returns how many rows were
    /// deleted; always 0 without an L2. L1 expires its own entries.
    pub async fn purge_expired(&self) -> Result<u64, sqlx::Error> {
        let Some(pool) = &self.inner.l2 else {
            return Ok(0);
        };
        l2::purge(pool, self.inner.clock.now(), self.inner.policy.ceilings()).await
    }

    /// How many fetches are in flight now.
    pub fn flights(&self) -> usize {
        self.inner.lock_inflight().len()
    }

    /// Waits for the fetches in flight to land, for at most `within`. For
    /// shutdown: flights are detached from their callers, so a server that
    /// has stopped answering requests may still have some caching what they
    /// fetched. Returns how many were still in flight when it gave up (0 if
    /// they all landed).
    pub async fn drain(&self, within: Duration) -> usize {
        let give_up = tokio::time::Instant::now() + within;
        loop {
            let flights = self.flights();
            if flights == 0 || tokio::time::Instant::now() >= give_up {
                return flights;
            }
            tokio::time::sleep(Duration::from_millis(20).min(within)).await;
        }
    }

    /// Spawns a task that calls [`purge_expired`](Self::purge_expired) now and
    /// then every `every`, logging the outcome. Abort the handle to stop it.
    ///
    /// Must be called within a Tokio runtime.
    pub fn spawn_purge_job(&self, every: Duration) -> tokio::task::JoinHandle<()> {
        let cache = self.clone();
        tokio::spawn(async move {
            let mut ticks = tokio::time::interval(every);
            ticks.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            loop {
                ticks.tick().await;
                match cache.purge_expired().await {
                    Ok(deleted) => tracing::debug!(deleted, "purged expired cache entries"),
                    Err(err) => tracing::warn!(error = %err, "cache purge failed"),
                }
            }
        })
    }

    /// Returns the payload cached for `(source, key)`, or fetches, caches and
    /// returns it.
    ///
    /// - A fresh entry, from L1 or else L2, is served without fetching
    ///   ([`Freshness::Cached`]).
    /// - Otherwise `fetch` runs, and its result is cached in both tiers for
    ///   `ttl`, clamped to the source's ceiling ([`Freshness::Live`]).
    /// - Concurrent calls for the same key share one fetch (a flight), and the
    ///   first caller's `ttl`. The flight runs on its own task: a caller that
    ///   is dropped, or stops waiting, does not cancel it, so it still
    ///   finishes and caches its result for the next caller. It is abandoned
    ///   only after the [maximum flight time](CacheBuilder::max_flight).
    /// - If the fetch fails, an expired entry still within its stale window is
    ///   served instead ([`Freshness::Stale`]); failing that, the error is
    ///   returned.
    ///
    /// An L2 failure never fails the call: it is logged, and the cache carries
    /// on with L1 alone. Each L2 read and write is bounded by the L2 timeout.
    ///
    /// A key must always hold the same payload type `T`; an entry that no
    /// longer decodes as `T` is treated as a miss. Live values are returned as
    /// fetched; one that would not survive the trip through JSON is served but
    /// not cached.
    ///
    /// Must be called within a Tokio runtime.
    pub async fn get_or_fetch<T, E, F, Fut>(
        &self,
        source: SourceId,
        key: &str,
        ttl: Duration,
        fetch: F,
    ) -> Result<Cached<T>, CacheError<E>>
    where
        T: Serialize + DeserializeOwned + Clone + Send + Sync + 'static,
        E: Send + Sync + 'static,
        F: FnOnce() -> Fut + Send + 'static,
        Fut: Future<Output = Result<Fetched<T>, E>> + Send + 'static,
    {
        self.read(source, key, ttl, None, fetch).await
    }

    /// Like [`get_or_fetch`](Self::get_or_fetch), but waits for a flight only
    /// until `until`. Then it serves the entry the cache still holds, stale if
    /// need be (as when a fetch fails), or else returns
    /// [`CacheError::TimedOut`]. Either way the flight carries on, and caches
    /// its result for the next caller.
    ///
    /// The fetch's own deadline can be later than `until`: that is what lets
    /// a slow upstream warm the cache for later callers when this one cannot
    /// wait for it.
    ///
    /// A caller whose `until` has already passed joins a flight in progress
    /// but never starts one: it is served what L1 or L2 holds, or
    /// [`CacheError::TimedOut`]. So every flight was started by a caller that
    /// could still use it, and a flight outlives its caller's deadline only
    /// by the fetch's own time limit (the cache's maximum flight time).
    pub async fn get_or_fetch_until<T, E, F, Fut>(
        &self,
        source: SourceId,
        key: &str,
        ttl: Duration,
        until: tokio::time::Instant,
        fetch: F,
    ) -> Result<Cached<T>, CacheError<E>>
    where
        T: Serialize + DeserializeOwned + Clone + Send + Sync + 'static,
        E: Send + Sync + 'static,
        F: FnOnce() -> Fut + Send + 'static,
        Fut: Future<Output = Result<Fetched<T>, E>> + Send + 'static,
    {
        self.read(source, key, ttl, Some(until), fetch).await
    }

    async fn read<T, E, F, Fut>(
        &self,
        source: SourceId,
        key: &str,
        ttl: Duration,
        until: Option<tokio::time::Instant>,
        fetch: F,
    ) -> Result<Cached<T>, CacheError<E>>
    where
        T: Serialize + DeserializeOwned + Clone + Send + Sync + 'static,
        E: Send + Sync + 'static,
        F: FnOnce() -> Fut + Send + 'static,
        Fut: Future<Output = Result<Fetched<T>, E>> + Send + 'static,
    {
        let key = Key {
            source,
            key: key.to_owned(),
        };

        let l1 = self.inner.l1.get(&key).await;
        lookup(source, "l1", l1.as_deref(), self.inner.clock.now());
        if let Some(entry) = l1
            && entry.timing.age(self.inner.clock.now()) == Age::Fresh
            && let Some(hit) = entry.hit::<T>(Freshness::Cached)
        {
            return Ok(hit.into_cached());
        }

        // A caller already past its deadline may join a flight in progress
        // but never starts one: nothing would wait for it, and it would still
        // take upstream capacity (a rate-limit slot, a connection) from
        // callers that can.
        if let Some(until) = until
            && until <= tokio::time::Instant::now()
            && !self.inner.in_flight::<T, E>(&key)
        {
            return match self.inner.held::<T>(&key).await {
                Some(hit) => Ok(hit.into_cached()),
                None => Err(CacheError::TimedOut),
            };
        }

        let flight = self.join::<T, E, F, Fut>(key.clone(), ttl, fetch);
        let Some(until) = until else {
            return flight.await.map(Hit::into_cached);
        };
        if let Ok(result) = tokio::time::timeout_at(until, flight).await {
            return result.map(Hit::into_cached);
        }
        // The flight carries on without us. Serve what L1 holds: the flight
        // copies a stale L2 entry there before it fetches.
        match self.inner.l1_fallback::<T>(&key).await {
            Some(hit) => {
                tracing::warn!(
                    source = %key.source,
                    key = %key.key,
                    fetched_at = %hit.retrieved_at,
                    "upstream fetch still running at the caller's deadline; serving the cached entry",
                );
                Ok(hit.into_cached())
            }
            None => Err(CacheError::TimedOut),
        }
    }

    /// Joins the flight in progress for `key`, or starts one on its own task.
    fn join<T, E, F, Fut>(&self, key: Key, ttl: Duration, fetch: F) -> Flight<T, E>
    where
        T: Serialize + DeserializeOwned + Clone + Send + Sync + 'static,
        E: Send + Sync + 'static,
        F: FnOnce() -> Fut + Send + 'static,
        Fut: Future<Output = Result<Fetched<T>, E>> + Send + 'static,
    {
        let mut inflight = self.inner.lock_inflight();

        if let Some(slot) = inflight.get(&key)
            && let Some(typed) = slot.as_any().downcast_ref::<TypedSlot<T, E>>()
        {
            metrics::counter!(metric::COALESCED, "source" => key.source.as_str()).increment(1);
            return typed.flight.clone();
        }

        let id = self.inner.next_flight.fetch_add(1, Ordering::Relaxed);
        let inner = Arc::clone(&self.inner);
        let task_key = key.clone();
        // The flight runs on its own task, which would start a new trace: carry
        // the first caller's span over, so what the fetch does (an upstream
        // call's span) nests under the caller's (its source's). Callers that
        // join the flight share that parent.
        let parent = tracing::Span::current();
        let task = tokio::spawn(
            async move {
                // A panic inside a `Shared` future poisons it without waking the
                // other waiters, and a panicking task would never land, so no
                // panic may escape. `resolve` catches the fetch's own panics; this
                // catches any other.
                let outcome = AssertUnwindSafe(resolve::<T, E, F, Fut>(
                    Arc::clone(&inner),
                    task_key.clone(),
                    ttl,
                    fetch,
                ))
                .catch_unwind()
                .await
                .unwrap_or_else(|panic| Err(CacheError::Panicked(panic_message(&*panic))));
                inner.land(&task_key, id);
                outcome
            }
            .instrument(parent),
        );
        let flight = async move {
            task.await.unwrap_or_else(|err| {
                // Only a runtime shutting down cancels the task.
                Err(CacheError::Panicked(
                    format!("cache flight did not finish: {err}").into(),
                ))
            })
        }
        .boxed()
        .shared();
        // A different payload type under the same key replaces the slot; the
        // old flight still lands, and `land` leaves the new one alone.
        inflight.insert(
            key,
            Box::new(TypedSlot::<T, E> {
                id,
                flight: flight.clone(),
            }),
        );
        flight
    }
}

/// The body of a flight: shared by every caller waiting on the key.
#[allow(clippy::too_many_lines)]
async fn resolve<T, E, F, Fut>(
    inner: Arc<Inner>,
    key: Key,
    ttl: Duration,
    fetch: F,
) -> Result<Hit<T>, CacheError<E>>
where
    T: Serialize + DeserializeOwned + Send + Sync,
    F: FnOnce() -> Fut,
    Fut: Future<Output = Result<Fetched<T>, E>>,
{
    // Check L1 again: a flight that finished after this caller's own lookup
    // may have just filled it.
    let l1 = inner.l1.get(&key).await;
    if let Some(entry) = &l1
        && entry.timing.age(inner.clock.now()) == Age::Fresh
        && let Some(hit) = entry.hit(Freshness::Cached)
    {
        return Ok(hit);
    }

    let l2 = inner.l2_get(&key).await;
    if let Some(entry) = &l2
        && entry.timing.age(inner.clock.now()) == Age::Fresh
        && let Some(hit) = entry.hit(Freshness::Cached)
    {
        inner.l1.insert(key, Arc::clone(entry)).await;
        return Ok(hit);
    }
    // A stale L2 entry newer than L1's goes into L1 too, so a caller that
    // stops waiting on this flight can still be served it.
    if let Some(entry) = &l2
        && l1
            .as_ref()
            .is_none_or(|old| old.timing.fetched_at < entry.timing.fetched_at)
    {
        inner.l1.insert(key.clone(), Arc::clone(entry)).await;
    }

    // A panicking fetch is a failed fetch: it falls through to stale-if-error,
    // and so is one that outlives the maximum flight time.
    let fetched = match tokio::time::timeout(
        inner.max_flight,
        AssertUnwindSafe(async move { fetch().await }).catch_unwind(),
    )
    .await
    {
        Ok(Ok(Ok(fetched))) => Ok(fetched),
        Ok(Ok(Err(err))) => Err(Failure::Error(err)),
        Ok(Err(panic)) => Err(Failure::Panic(panic_message(&*panic))),
        Err(_) => {
            tracing::error!(
                source = %key.source,
                key = %key.key,
                max_flight = ?inner.max_flight,
                "upstream fetch ran past the maximum flight time; abandoned",
            );
            Err(Failure::TimedOut)
        }
    };
    let fetch_result = |result: &'static str| {
        metrics::counter!(metric::FETCHES, "source" => key.source.as_str(), "result" => result)
            .increment(1);
    };
    match fetched {
        Ok(Fetched { value, data_as_of }) => {
            fetch_result("ok");
            // Postgres keeps microseconds; truncate so L1 and L2 agree.
            let now = inner.clock.now();
            let fetched_at = now
                .replace_nanosecond(now.nanosecond() / 1_000 * 1_000)
                .expect("truncating keeps the nanosecond in range");
            if let Some(entry) = inner.entry(&key, ttl, &value, fetched_at, data_as_of) {
                let entry = Arc::new(entry);
                inner.l2_put(&key, &entry).await;
                inner.l1.insert(key, entry).await;
            }
            Ok(Hit {
                value: Arc::new(value),
                freshness: Freshness::Live,
                retrieved_at: fetched_at,
                data_as_of,
            })
        }
        Err(failure) => {
            let now = inner.clock.now();
            let mut candidates: Vec<_> = l1
                .into_iter()
                .chain(l2)
                .filter(|entry| entry.timing.age(now) != Age::Dead)
                .collect();
            candidates.sort_by_key(|entry| std::cmp::Reverse(entry.timing.fetched_at));
            let stale = candidates
                .iter()
                .find_map(|entry| entry.hit(Freshness::Stale));
            fetch_result(if stale.is_some() { "stale" } else { "error" });
            match stale {
                Some(hit) => {
                    tracing::warn!(
                        source = %key.source,
                        key = %key.key,
                        fetched_at = %hit.retrieved_at,
                        panicked = matches!(failure, Failure::Panic(_)),
                        "upstream fetch failed; serving stale cache entry",
                    );
                    Ok(hit)
                }
                None => Err(match failure {
                    Failure::Error(err) => CacheError::Fetch(Arc::new(err)),
                    Failure::Panic(message) => CacheError::Panicked(message),
                    Failure::TimedOut => CacheError::TimedOut,
                }),
            }
        }
    }
}

/// Why a fetch produced no payload.
enum Failure<E> {
    Error(E),
    Panic(Arc<str>),
    TimedOut,
}

/// The message of a caught panic, logged as an error.
fn panic_message(panic: &(dyn Any + Send)) -> Arc<str> {
    let message: Arc<str> = if let Some(message) = panic.downcast_ref::<&str>() {
        (*message).into()
    } else if let Some(message) = panic.downcast_ref::<String>() {
        message.as_str().into()
    } else {
        "non-string panic payload".into()
    };
    tracing::error!(panic = %message, "cache flight panicked");
    message
}

#[cfg(test)]
mod tests {
    use std::convert::Infallible;

    use serde_json::{Value, json};

    use super::*;

    const SOURCE: SourceId = SourceId::PlanningData;
    const DAY: Duration = Duration::from_hours(24);

    fn text(bytes: usize) -> Value {
        json!({ "text": "x".repeat(bytes) })
    }

    async fn put(cache: &Cache, key: &str, payload: Value) {
        cache
            .get_or_fetch(SOURCE, key, DAY, move || async move {
                Ok::<_, Infallible>(Fetched::new(payload))
            })
            .await
            .unwrap();
        cache.inner.l1.run_pending_tasks().await;
    }

    #[test]
    fn json_weight_is_the_compact_json_length() {
        let payload = json!({ "a": [1, 2, 3], "b": "café" });
        assert_eq!(
            json_weight(&payload) as usize,
            serde_json::to_vec(&payload).unwrap().len()
        );
        assert_eq!(json_weight(&()), 4); // null
    }

    #[tokio::test]
    async fn the_l1_holds_payloads_by_their_size_not_their_number() {
        let cache = Cache::builder().l1_max_bytes(10_000).build();

        for key in ["a", "b", "c"] {
            put(&cache, key, text(1_000)).await;
        }
        assert_eq!(cache.inner.l1.entry_count(), 3);
        let weight = json_weight(&text(1_000)) + 1;
        assert_eq!(cache.inner.l1.weighted_size(), 3 * u64::from(weight));

        // A payload larger than the whole budget is never kept, and the small
        // ones are not pushed out to make room for it.
        put(&cache, "huge", text(20_000)).await;
        assert!(!cache.inner.l1.contains_key(&Key {
            source: SOURCE,
            key: "huge".into(),
        }));
        assert_eq!(cache.inner.l1.entry_count(), 3);

        // Filling past the budget evicts until it fits again.
        for key in ["d", "e", "f", "g", "h", "i", "j", "k"] {
            put(&cache, key, text(1_000)).await;
        }
        assert!(cache.inner.l1.weighted_size() <= 10_000);
    }
}
