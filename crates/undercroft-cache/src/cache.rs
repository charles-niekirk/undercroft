//! The cache itself: L1 lookups, single-flight fetches and stale-if-error.

use std::{
    any::Any,
    collections::HashMap,
    error::Error,
    fmt,
    marker::PhantomData,
    panic::AssertUnwindSafe,
    sync::{
        Arc, Mutex, PoisonError,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

use futures_util::future::{BoxFuture, FutureExt, Shared, WeakShared};
use serde::{Serialize, de::DeserializeOwned};
use sqlx::PgPool;
use time::{Date, OffsetDateTime};
use undercroft_core::{Freshness, SourceId};

use crate::{
    l2,
    policy::{Age, Policy, Timing},
};

/// The default number of entries the in-process L1 holds.
pub const DEFAULT_L1_CAPACITY: u64 = 10_000;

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
    /// The payload could not be converted to or from JSON. A key must always
    /// hold the same payload type.
    Payload(Arc<serde_json::Error>),
}

impl<E> Clone for CacheError<E> {
    fn clone(&self) -> Self {
        match self {
            Self::Fetch(err) => Self::Fetch(Arc::clone(err)),
            Self::Panicked(message) => Self::Panicked(Arc::clone(message)),
            Self::Payload(err) => Self::Payload(Arc::clone(err)),
        }
    }
}

impl<E: fmt::Debug> fmt::Debug for CacheError<E> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Fetch(err) => f.debug_tuple("Fetch").field(err).finish(),
            Self::Panicked(message) => f.debug_tuple("Panicked").field(message).finish(),
            Self::Payload(err) => f.debug_tuple("Payload").field(err).finish(),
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
            Self::Payload(_) => f.write_str("cached payload could not be converted"),
        }
    }
}

impl<E: Error + 'static> Error for CacheError<E> {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Fetch(err) => Some(&**err),
            Self::Panicked(_) => None,
            Self::Payload(err) => Some(&**err),
        }
    }
}

/// One cached payload.
#[derive(Debug)]
pub(crate) struct Entry {
    pub(crate) payload: serde_json::Value,
    pub(crate) timing: Timing,
    pub(crate) data_as_of: Option<Date>,
}

impl Entry {
    fn decode<T: DeserializeOwned>(&self) -> Result<T, serde_json::Error> {
        T::deserialize(&self.payload)
    }

    fn decodes<T: DeserializeOwned>(&self) -> bool {
        self.decode::<T>().is_ok()
    }

    fn serve<T: DeserializeOwned>(
        &self,
        freshness: Freshness,
    ) -> Result<Cached<T>, serde_json::Error> {
        Ok(Cached {
            value: self.decode()?,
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
struct UntilStale;

impl moka::Expiry<Key, Arc<Entry>> for UntilStale {
    fn expire_after_create(&self, _: &Key, entry: &Arc<Entry>, _: Instant) -> Option<Duration> {
        let left = entry.timing.stale_until - OffsetDateTime::now_utc();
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

/// What a flight resolves to: the entry to serve, and how fresh it is.
#[derive(Clone)]
struct Hit {
    entry: Arc<Entry>,
    freshness: Freshness,
}

type Flight<E> = Shared<BoxFuture<'static, Result<Hit, CacheError<E>>>>;

/// An in-flight fetch, as the in-flight map holds it: weakly, so the fetch is
/// dropped (cancelled) once every caller waiting on it has gone.
trait Slot: Send + Sync {
    fn id(&self) -> u64;
    fn is_live(&self) -> bool;
    fn as_any(&self) -> &dyn Any;
}

struct TypedSlot<T, E> {
    id: u64,
    flight: WeakShared<BoxFuture<'static, Result<Hit, CacheError<E>>>>,
    payload: PhantomData<fn() -> T>,
}

impl<T: 'static, E: Send + Sync + 'static> Slot for TypedSlot<T, E> {
    fn id(&self) -> u64 {
        self.id
    }

    fn is_live(&self) -> bool {
        self.flight.upgrade().is_some()
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

/// A caller's handle on a flight. On drop it releases its share of the flight,
/// then removes the flight from the map if no caller is left on it.
struct Waiter<'a, E> {
    inner: &'a Inner,
    key: Key,
    id: u64,
    flight: Option<Flight<E>>,
}

impl<E> Drop for Waiter<'_, E> {
    fn drop(&mut self) {
        drop(self.flight.take());
        let mut inflight = self.inner.lock_inflight();
        if inflight
            .get(&self.key)
            .is_some_and(|slot| slot.id() == self.id && !slot.is_live())
        {
            inflight.remove(&self.key);
        }
    }
}

pub(crate) struct Inner {
    l1: moka::future::Cache<Key, Arc<Entry>>,
    l2: Option<PgPool>,
    policy: Policy,
    inflight: Mutex<HashMap<Key, Box<dyn Slot>>>,
    next_flight: AtomicU64,
}

impl Inner {
    /// Builds the entry for a successful fetch. Only the JSON is kept, so `T`
    /// need not be `Send`.
    fn entry<T: Serialize, E>(
        &self,
        source: SourceId,
        ttl: Duration,
        fetched: &Fetched<T>,
    ) -> Result<Entry, CacheError<E>> {
        let payload = serde_json::to_value(&fetched.value)
            .map_err(|err| CacheError::Payload(Arc::new(err)))?;
        // Postgres keeps microseconds; truncate so L1 and L2 agree.
        let now = OffsetDateTime::now_utc();
        let fetched_at = now
            .replace_nanosecond(now.nanosecond() / 1_000 * 1_000)
            .expect("truncating keeps the nanosecond in range");
        Ok(Entry {
            payload,
            timing: self.policy.timing(source, fetched_at, ttl),
            data_as_of: fetched.data_as_of,
        })
    }

    /// The L2 entry for `key`, with the current ceiling applied, if it can
    /// still be served. An L2 failure is logged and treated as a miss.
    async fn l2_get(&self, key: &Key) -> Option<Arc<Entry>> {
        let pool = self.l2.as_ref()?;
        let now = OffsetDateTime::now_utc();
        match l2::get(pool, key, now).await {
            Ok(entry) => entry
                .map(|mut entry| {
                    entry.timing = self.policy.clamp(key.source, entry.timing);
                    entry
                })
                .filter(|entry| entry.timing.age(now) != Age::Dead)
                .map(Arc::new),
            Err(err) => {
                tracing::warn!(source = %key.source, key = %key.key, error = %err, "L2 cache read failed");
                None
            }
        }
    }

    /// Writes `entry` to L2. A failure is logged: the entry is still served
    /// and kept in L1.
    async fn l2_put(&self, key: &Key, entry: &Entry) {
        if let Some(pool) = &self.l2
            && let Err(err) = l2::put(pool, key, entry).await
        {
            tracing::warn!(source = %key.source, key = %key.key, error = %err, "L2 cache write failed");
        }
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
    l1_capacity: Option<u64>,
    policy: Policy,
    l2: Option<PgPool>,
}

impl CacheBuilder {
    /// The most entries the in-process L1 holds. Default
    /// [`DEFAULT_L1_CAPACITY`].
    #[must_use]
    pub fn l1_capacity(mut self, entries: u64) -> Self {
        self.l1_capacity = Some(entries);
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

    pub fn build(self) -> Cache {
        let l1 = moka::future::Cache::builder()
            .max_capacity(self.l1_capacity.unwrap_or(DEFAULT_L1_CAPACITY))
            .expire_after(UntilStale)
            .build();
        Cache {
            inner: Arc::new(Inner {
                l1,
                l2: self.l2,
                policy: self.policy,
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

    /// The TTL an entry for `source` actually gets when `requested` is asked
    /// for: `requested`, clamped to the source's ceiling.
    pub fn ttl_for(&self, source: SourceId, requested: Duration) -> Duration {
        self.inner.policy.ttl(source, requested)
    }

    /// Deletes every L2 row that can no longer be served: past its stale
    /// window, or older than its source's ceiling. Returns how many rows were
    /// deleted; always 0 without an L2. L1 expires its own entries.
    pub async fn purge_expired(&self) -> Result<u64, sqlx::Error> {
        let Some(pool) = &self.inner.l2 else {
            return Ok(0);
        };
        l2::purge(
            pool,
            OffsetDateTime::now_utc(),
            self.inner.policy.ceilings(),
        )
        .await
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
    /// - Concurrent calls for the same key share one fetch, and the first
    ///   caller's `ttl`. The fetch is cancelled only once every caller waiting
    ///   on it has gone.
    /// - If the fetch fails, an expired entry still within its stale window is
    ///   served instead ([`Freshness::Stale`]); failing that, the error is
    ///   returned.
    ///
    /// An L2 failure never fails the call: it is logged, and the cache carries
    /// on with L1 alone. A key must always hold the same payload type `T`.
    pub async fn get_or_fetch<T, E, F, Fut>(
        &self,
        source: SourceId,
        key: &str,
        ttl: Duration,
        fetch: F,
    ) -> Result<Cached<T>, CacheError<E>>
    where
        T: Serialize + DeserializeOwned + 'static,
        E: Send + Sync + 'static,
        F: FnOnce() -> Fut + Send + 'static,
        Fut: Future<Output = Result<Fetched<T>, E>> + Send + 'static,
    {
        let key = Key {
            source,
            key: key.to_owned(),
        };

        if let Some(entry) = self.inner.l1.get(&key).await
            && entry.timing.age(OffsetDateTime::now_utc()) == Age::Fresh
            && let Ok(cached) = entry.serve(Freshness::Cached)
        {
            return Ok(cached);
        }

        let mut waiter = self.join::<T, E, F, Fut>(key, ttl, fetch);
        let flight = waiter.flight.as_mut().expect("set by join");
        let hit = flight.await?;
        drop(waiter);

        hit.entry
            .serve(hit.freshness)
            .map_err(|err| CacheError::Payload(Arc::new(err)))
    }

    /// Joins the flight in progress for `key`, or starts one.
    fn join<T, E, F, Fut>(&self, key: Key, ttl: Duration, fetch: F) -> Waiter<'_, E>
    where
        T: Serialize + DeserializeOwned + 'static,
        E: Send + Sync + 'static,
        F: FnOnce() -> Fut + Send + 'static,
        Fut: Future<Output = Result<Fetched<T>, E>> + Send + 'static,
    {
        let mut inflight = self.inner.lock_inflight();

        if let Some(slot) = inflight.get(&key)
            && let Some(typed) = slot.as_any().downcast_ref::<TypedSlot<T, E>>()
            && let Some(flight) = typed.flight.upgrade()
        {
            return Waiter {
                inner: &self.inner,
                id: typed.id,
                key,
                flight: Some(flight),
            };
        }

        let id = self.inner.next_flight.fetch_add(1, Ordering::Relaxed);
        // A panic inside a `Shared` future poisons it without waking the other
        // waiters, so no panic may escape the flight. `resolve` catches the
        // fetch's own panics; this catches any other.
        let flight = AssertUnwindSafe(resolve::<T, E, F, Fut>(
            Arc::clone(&self.inner),
            key.clone(),
            ttl,
            fetch,
        ))
        .catch_unwind()
        .map(|outcome| {
            outcome.unwrap_or_else(|panic| Err(CacheError::Panicked(panic_message(&*panic))))
        })
        .boxed()
        .shared();
        let slot = TypedSlot::<T, E> {
            id,
            flight: flight.downgrade().expect("a new flight has not completed"),
            payload: PhantomData,
        };
        inflight.insert(key.clone(), Box::new(slot));

        Waiter {
            inner: &self.inner,
            id,
            key,
            flight: Some(flight),
        }
    }
}

/// The body of a flight: shared by every caller waiting on the key.
async fn resolve<T, E, F, Fut>(
    inner: Arc<Inner>,
    key: Key,
    ttl: Duration,
    fetch: F,
) -> Result<Hit, CacheError<E>>
where
    T: Serialize + DeserializeOwned,
    F: FnOnce() -> Fut,
    Fut: Future<Output = Result<Fetched<T>, E>>,
{
    // Check L1 again: a flight that finished after this caller's own lookup
    // may have just filled it.
    let l1 = inner.l1.get(&key).await;
    if let Some(entry) = &l1
        && entry.timing.age(OffsetDateTime::now_utc()) == Age::Fresh
        && entry.decodes::<T>()
    {
        return Ok(Hit {
            entry: Arc::clone(entry),
            freshness: Freshness::Cached,
        });
    }

    let l2 = inner.l2_get(&key).await;
    if let Some(entry) = &l2
        && entry.timing.age(OffsetDateTime::now_utc()) == Age::Fresh
        && entry.decodes::<T>()
    {
        inner.l1.insert(key, Arc::clone(entry)).await;
        return Ok(Hit {
            entry: Arc::clone(entry),
            freshness: Freshness::Cached,
        });
    }

    // A panicking fetch is a failed fetch: it falls through to stale-if-error.
    // Bound in a statement of its own, so the fetched `T` does not live across
    // the awaits below (`T` need not be `Send`).
    let fetched = match AssertUnwindSafe(async move { fetch().await })
        .catch_unwind()
        .await
    {
        Ok(Ok(fetched)) => Ok(inner.entry(key.source, ttl, &fetched)),
        Ok(Err(err)) => Err(Failure::Error(err)),
        Err(panic) => Err(Failure::Panic(panic_message(&*panic))),
    };
    match fetched {
        Ok(entry) => {
            let entry = Arc::new(entry?);
            inner.l2_put(&key, &entry).await;
            inner.l1.insert(key, Arc::clone(&entry)).await;
            Ok(Hit {
                entry,
                freshness: Freshness::Live,
            })
        }
        Err(failure) => {
            let now = OffsetDateTime::now_utc();
            let stale = l1
                .into_iter()
                .chain(l2)
                .filter(|entry| entry.timing.age(now) != Age::Dead && entry.decodes::<T>())
                .max_by_key(|entry| entry.timing.fetched_at);
            match stale {
                Some(entry) => {
                    tracing::warn!(
                        source = %key.source,
                        key = %key.key,
                        fetched_at = %entry.timing.fetched_at,
                        panicked = matches!(failure, Failure::Panic(_)),
                        "upstream fetch failed; serving stale cache entry",
                    );
                    Ok(Hit {
                        entry,
                        freshness: Freshness::Stale,
                    })
                }
                None => Err(match failure {
                    Failure::Error(err) => CacheError::Fetch(Arc::new(err)),
                    Failure::Panic(message) => CacheError::Panicked(message),
                }),
            }
        }
    }
}

/// Why a fetch produced no payload.
enum Failure<E> {
    Error(E),
    Panic(Arc<str>),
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
