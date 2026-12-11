//! The [`Source`] trait every upstream source module implements, and what the
//! engine hands it.

use std::fmt;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use serde::{Serialize, de::DeserializeOwned};
use time::{Date, OffsetDateTime};
use undercroft_cache::{Cache, CacheError, Fetched};
use undercroft_core::{
    Attribution, CardId, CatchCard, Category, Country, Freshness, MatchType, PrecisionFallback,
    Provenance, SourceId, SourceRef, UnavailableReason,
};
use undercroft_upstream::{BreakerState, ErrorChain, Instant, UpstreamError};

use crate::ReportContext;

/// One upstream source: how to fetch its data for a property and how to turn
/// that data into Catch Cards.
///
/// The engine does everything around those two steps, so a source never has
/// to:
///
/// - check its jurisdiction, its configuration or whether the report has a
///   UPRN ([`jurisdictions`](Self::jurisdictions),
///   [`requires`](Self::requires));
/// - enforce its timeout or the report's deadline: it is cancelled when either
///   passes;
/// - build `UNAVAILABLE` cards for timeouts, upstream errors, panics or unmet
///   requirements: it returns a [`SourceError`] (usually with `?`) and the
///   engine turns it into its [`stand_in`](Self::stand_in) card;
/// - set freshness: when the source reads through [`Fetcher::cached`] (or
///   reports a retrieval with [`Fetcher::record`]), the engine restamps every
///   card with how its data was retrieved ([`Retrieval`]). A source that does
///   neither, such as one reading a bulk dataset it does not record, or one
///   stamping each card from its own read
///   ([`Fetcher::cached_with_retrieval`]), keeps the provenance it built.
///
/// A source is constructed once at startup, with its
/// [`UpstreamClient`](undercroft_upstream::UpstreamClient) and any key, and
/// registered with [`EngineBuilder::source`](crate::EngineBuilder::source).
///
/// ```ignore
/// impl Source for PoliceUk {
///     type Payload = Vec<model::Crime>;
///
///     fn id(&self) -> SourceId { SourceId::PoliceUk }
///     fn jurisdictions(&self) -> &'static [Country] { coverage::ENGLAND_WALES_AND_NI }
///     fn ttl(&self) -> Duration { Duration::from_days(30) }
///     fn timeout(&self) -> Duration { Duration::from_secs(4) }
///     fn breakers(&self) -> Vec<BreakerState> { vec![self.client.breaker_state()] }
///     fn stand_in(&self) -> StandIn { StandIn::new(CRIME, Category::Neighbourhood, "Crime", source_ref()) }
///
///     async fn fetch(&self, ctx: &ReportContext, fx: &Fetcher) -> Result<Self::Payload, SourceError> {
///         let client = self.client.clone();
///         let point = ctx.coordinates.wgs84;
///         fx.cached(&cache_key(point), move |deadline| async move {
///             let response = client.get(URL).query(&[..]).send(deadline).await?;
///             Ok(response.json::<Vec<model::Crime>>()?.into())
///         })
///         .await
///     }
///
///     fn classify(&self, ctx: &ReportContext, crimes: Self::Payload, retrieval: &Retrieval) -> Vec<CatchCard> {
///         classify::crimes(ctx, &crimes, retrieval)
///     }
/// }
/// ```
pub trait Source: Send + Sync + 'static {
    /// What [`fetch`](Self::fetch) hands to [`classify`](Self::classify): the
    /// decoded upstream payloads.
    type Payload: Send + 'static;

    /// Which source this is. Each registered source has its own id.
    fn id(&self) -> SourceId;

    /// The countries this source covers. Elsewhere the engine shows its
    /// stand-in card as `UNAVAILABLE` / `OUT_OF_JURISDICTION` without calling
    /// it. See [`coverage`](crate::coverage) for the common sets.
    fn jurisdictions(&self) -> &'static [Country];

    /// What the source needs beyond the property's coordinates, which every
    /// report has. Read once, at registration.
    fn requires(&self) -> Requirements {
        Requirements::coordinates()
    }

    /// How long its data may be cached, before any ceiling the source's terms
    /// impose (the cache applies those). [`Fetcher::cached`] uses it.
    fn ttl(&self) -> Duration;

    /// How long a report waits on the source: [`Fetcher::deadline`] is at
    /// most this far from the start of the report, and at most the report's
    /// deadline less the engine's [grace](crate::EngineBuilder::grace). The
    /// source is cancelled a grace period after that. Cached fetches carry on
    /// past it, under the engine's
    /// [flight timeout](crate::EngineBuilder::flight_timeout).
    fn timeout(&self) -> Duration;

    /// The card shown in place of this source's findings when it cannot
    /// answer. Its source must be this source.
    ///
    /// Sources for different nations may share a stand-in id (EA, NRW and
    /// SEPA all stand in for `flood.zone`) as long as their jurisdictions do
    /// not overlap; the builder rejects an overlap. In a report, the source
    /// that covers the country then supplies that card, and the others'
    /// `OUT_OF_JURISDICTION` stand-ins are dropped. Where none covers it, one
    /// `OUT_OF_JURISDICTION` card is shown.
    fn stand_in(&self) -> StandIn;

    /// Attributions the source's licence requires whenever its data is shown.
    /// The report carries them when at least one of its cards is rated.
    fn attributions(&self) -> Vec<Attribution> {
        Vec::new()
    }

    /// Where each of the source's upstream clients' circuit breakers is now,
    /// for `GET /v1/sources`. One per [`UpstreamClient`](undercroft_upstream::UpstreamClient)
    /// (flood risk has one per dataset); the engine shows the worst. Empty for
    /// a source that calls no upstream, such as one reading a bulk dataset.
    ///
    /// Required, so a source that calls an upstream cannot forget it and be
    /// listed without a circuit state.
    fn breakers(&self) -> Vec<BreakerState>;

    /// Fetches the source's data for the property, through `fx` so that it is
    /// cached and bounded by the source's deadline.
    ///
    /// Return an error (usually with `?`) rather than building an
    /// `UNAVAILABLE` card: the engine shows the stand-in card with the error's
    /// [reason](SourceError::unavailable_reason).
    fn fetch(
        &self,
        ctx: &ReportContext,
        fx: &Fetcher,
    ) -> impl Future<Output = Result<Self::Payload, SourceError>> + Send;

    /// Turns the payload into cards. Keep it pure, so it can be unit-tested
    /// without HTTP. A source that answered with nothing adverse returns a
    /// `CLEAR` card, never an empty list.
    ///
    /// Build each card's [`Provenance`] with [`Retrieval::provenance`].
    /// `retrieval` covers every [`Fetcher::cached`] fetch and
    /// [`Fetcher::record`] call the source made, and the engine restamps the
    /// cards' retrieval time and freshness from it. If the source made none,
    /// `retrieval` just says "fetched live, now", and the cards' provenance
    /// is kept exactly as built here.
    fn classify(
        &self,
        ctx: &ReportContext,
        payload: Self::Payload,
        retrieval: &Retrieval,
    ) -> Vec<CatchCard>;
}

/// What a source needs to run, beyond the property's coordinates.
///
/// ```
/// # use undercroft_engine::Requirements;
/// # let token: Option<String> = None;
/// let requires = Requirements::coordinates()
///     .uprn()
///     .key("UNDERCROFT_EPC_TOKEN", token.is_some());
/// ```
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Requirements {
    uprn: bool,
    key: Option<Key>,
}

/// A key or setting a source needs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Key {
    env: &'static str,
    configured: bool,
}

impl Requirements {
    /// Just the coordinates every report has: the source always runs.
    pub const fn coordinates() -> Self {
        Self {
            uprn: false,
            key: None,
        }
    }

    /// Needs the property's UPRN. Without one (a postcode-only report, or a
    /// UPRN that did not resolve) the source is `UNAVAILABLE` /
    /// `NO_PROPERTY_MATCH`.
    #[must_use]
    pub const fn uprn(mut self) -> Self {
        self.uprn = true;
        self
    }

    /// Needs a key or setting, read from the environment variable `env`.
    /// When `configured` is false the source is `UNAVAILABLE` /
    /// `NOT_CONFIGURED` and never called, and startup carries on.
    #[must_use]
    pub const fn key(mut self, env: &'static str, configured: bool) -> Self {
        self.key = Some(Key { env, configured });
        self
    }

    /// The environment variable of a key this deployment lacks, for the log.
    pub(crate) fn missing_key(&self) -> Option<&'static str> {
        self.key.filter(|key| !key.configured).map(|key| key.env)
    }

    /// The reason and summary for the first requirement `ctx` does not meet.
    pub(crate) fn unmet(&self, ctx: &ReportContext) -> Option<(UnavailableReason, String)> {
        if let Some(key) = self.key
            && !key.configured
        {
            return Some((
                UnavailableReason::NotConfigured,
                NOT_CONFIGURED_SUMMARY.to_owned(),
            ));
        }
        if self.uprn && ctx.uprn.is_none() {
            return Some((UnavailableReason::NoPropertyMatch, no_property_summary(ctx)));
        }
        None
    }
}

/// Why a check that needs the property's UPRN was not made: none was
/// asked for, or the one asked for was not used (the report's
/// `precision_note` says why, and so does this).
fn no_property_summary(ctx: &ReportContext) -> String {
    let Some(note) = &ctx.precision_note else {
        return "This check needs the specific property (its UPRN). Choose the \
                address to see it."
            .to_owned();
    };
    let why = match note.reason {
        PrecisionFallback::UprnNotFound => "OS Open UPRN has no location for the chosen UPRN",
        PrecisionFallback::UprnNotInPostcode => {
            "the chosen UPRN could not be tied to this postcode"
        }
        PrecisionFallback::OutsideGreatBritain => "UPRNs cannot be looked up outside Great Britain",
        PrecisionFallback::UprnLookupUnavailable => {
            "the chosen UPRN could not be checked against this postcode just now"
        }
    };
    format!(
        "This check needs the specific property (its UPRN), and {why}, so it was not made. \
         See the report's precision note."
    )
}

const NOT_CONFIGURED_SUMMARY: &str =
    "This service is not set up to use this source, so this check was not made.";

/// The card that stands in for a source's findings when it cannot answer: an
/// `UNAVAILABLE` card with this id, category, title and source.
///
/// Use the id of the source's main card, so a client can replace it in place.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StandIn {
    pub id: CardId,
    pub category: Category,
    /// A short heading, e.g. "Planning constraints".
    pub title: String,
    pub source: SourceRef,
}

impl StandIn {
    pub fn new(
        id: CardId,
        category: Category,
        title: impl Into<String>,
        source: SourceRef,
    ) -> Self {
        Self {
            id,
            category,
            title: title.into(),
            source,
        }
    }

    /// The `UNAVAILABLE` card for `reason`, with `summary` as its text.
    pub(crate) fn card(&self, reason: UnavailableReason, summary: impl Into<String>) -> CatchCard {
        CatchCard::unavailable(
            self.id.clone(),
            self.category,
            reason,
            self.source.clone(),
            self.title.clone(),
            summary,
        )
    }

    /// The `UNAVAILABLE` card for `reason`, with the engine's standard text.
    pub(crate) fn card_for(&self, reason: UnavailableReason, country: Country) -> CatchCard {
        let summary = match reason {
            UnavailableReason::Timeout => {
                "The source did not answer in time, so this check could not be made. \
                 Try again later."
            }
            UnavailableReason::RateLimited => {
                "The source is busy, or this service is holding requests back to stay \
                 within the source's limits, so this check could not be made. Try \
                 again later."
            }
            UnavailableReason::UpstreamError => {
                "The source failed or sent a response that could not be read, so this \
                 check could not be made. Try again later."
            }
            UnavailableReason::NotConfigured => NOT_CONFIGURED_SUMMARY,
            UnavailableReason::NoPropertyMatch => "The source has no record for this property.",
            UnavailableReason::OutOfJurisdiction => {
                return self.card(
                    reason,
                    format!(
                        "This source does not cover {}, so this check was not made.",
                        country_name(country)
                    ),
                );
            }
        };
        self.card(reason, summary)
    }
}

fn country_name(country: Country) -> &'static str {
    match country {
        Country::England => "England",
        Country::Wales => "Wales",
        Country::Scotland => "Scotland",
        Country::NorthernIreland => "Northern Ireland",
    }
}

/// Why a source produced no cards. The engine shows its stand-in card with the
/// matching [`UnavailableReason`].
///
/// `?` converts an [`UpstreamError`] into one.
#[derive(Debug, Clone, thiserror::Error)]
pub enum SourceError {
    /// An upstream call failed. The reason follows
    /// [`UpstreamError::unavailable_reason`].
    #[error(transparent)]
    Upstream(Arc<UpstreamError>),
    /// The source has no record for this property.
    #[error("the source has no record for this property")]
    NoPropertyMatch,
    /// The source needs a key or setting this deployment does not have.
    #[error("the source is not configured")]
    NotConfigured,
    /// A cached fetch panicked and there was no stale entry to serve instead.
    #[error("the upstream fetch panicked: {0}")]
    Panicked(Arc<str>),
}

impl SourceError {
    /// The reason on the stand-in card.
    pub fn unavailable_reason(&self) -> UnavailableReason {
        match self {
            Self::Upstream(err) => err.unavailable_reason(),
            Self::NoPropertyMatch => UnavailableReason::NoPropertyMatch,
            Self::NotConfigured => UnavailableReason::NotConfigured,
            Self::Panicked(_) => UnavailableReason::UpstreamError,
        }
    }
}

impl From<UpstreamError> for SourceError {
    fn from(err: UpstreamError) -> Self {
        Self::Upstream(Arc::new(err))
    }
}

impl From<CacheError<Self>> for SourceError {
    fn from(err: CacheError<Self>) -> Self {
        match err {
            CacheError::Fetch(err) => (*err).clone(),
            CacheError::Panicked(message) => Self::Panicked(message),
            CacheError::TimedOut => Self::from(UpstreamError::Timeout),
        }
    }
}

/// How a source's data was retrieved: when, and whether from cache.
///
/// Over several cached fetches it is the most conservative account: the
/// stalest freshness, the earliest retrieval and the earliest data date.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Retrieval {
    /// When the data was fetched from the upstream.
    pub retrieved_at: OffsetDateTime,
    pub freshness: Freshness,
    /// The data's own date, when the fetch gave one.
    pub data_as_of: Option<Date>,
}

impl Retrieval {
    /// Data fetched live, now.
    pub fn live_now() -> Self {
        Self {
            retrieved_at: OffsetDateTime::now_utc(),
            freshness: Freshness::Live,
            data_as_of: None,
        }
    }

    /// Provenance for a card built from this retrieval.
    pub fn provenance(&self, source: SourceRef, match_type: MatchType) -> Provenance {
        let provenance =
            Provenance::new(source, match_type, self.retrieved_at).with_freshness(self.freshness);
        match self.data_as_of {
            Some(date) => provenance.with_data_as_of(date),
            None => provenance,
        }
    }

    /// The more conservative account of two retrievals.
    fn merge(self, other: Self) -> Self {
        Self {
            retrieved_at: self.retrieved_at.min(other.retrieved_at),
            freshness: stalest(self.freshness, other.freshness),
            data_as_of: match (self.data_as_of, other.data_as_of) {
                (Some(a), Some(b)) => Some(a.min(b)),
                (a, b) => a.or(b),
            },
        }
    }
}

fn stalest(a: Freshness, b: Freshness) -> Freshness {
    let rank = |f| match f {
        Freshness::Live => 0,
        Freshness::Cached => 1,
        Freshness::Stale => 2,
    };
    if rank(a) >= rank(b) { a } else { b }
}

/// A source's handle on the cache and its deadline, for one report.
pub struct Fetcher {
    source: SourceId,
    cache: Cache,
    ttl: Duration,
    flight_timeout: Duration,
    deadline: Instant,
    retrieval: Mutex<Option<Retrieval>>,
    incomplete: AtomicBool,
}

impl fmt::Debug for Fetcher {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Fetcher")
            .field("source", &self.source)
            .field("ttl", &self.ttl)
            .field("deadline", &self.deadline)
            .finish_non_exhaustive()
    }
}

impl Fetcher {
    pub(crate) fn new(
        source: SourceId,
        cache: Cache,
        ttl: Duration,
        flight_timeout: Duration,
        deadline: Instant,
    ) -> Self {
        Self {
            source,
            cache,
            ttl,
            flight_timeout,
            deadline,
            retrieval: Mutex::new(None),
            incomplete: AtomicBool::new(false),
        }
    }

    /// A fetcher for reading `source`'s data on this one's behalf, through the
    /// same cache and by the same [`deadline`](Self::deadline): e.g. a source
    /// that needs the property's address from the EPC register.
    ///
    /// Its reads are keyed, and kept, as `source`'s own (within the cache's
    /// ceiling for `source`), so they share entries and flights with `source`
    /// itself and its retention terms hold. `ttl` is how long
    /// [`cached`](Self::cached) keeps an entry; a read through
    /// [`cached_for`](Self::cached_for) keeps it for the TTL given there
    /// instead, as `source`'s own client may do. Nothing read through it is
    /// recorded on this fetcher: the caller's cards are not dated by it.
    #[must_use]
    pub fn for_source(&self, source: SourceId, ttl: Duration) -> Self {
        Self::new(
            source,
            self.cache.clone(),
            ttl,
            self.flight_timeout,
            self.deadline,
        )
    }

    /// When the source must stop waiting on upstream work: its own timeout or
    /// the report's deadline less the grace period, whichever is sooner. Pass
    /// it to any upstream request made outside [`cached`](Self::cached), and
    /// bound any other wait by it.
    pub fn deadline(&self) -> Instant {
        self.deadline
    }

    /// The engine clock's now (the cache's clock, which tests can fix).
    pub fn now(&self) -> OffsetDateTime {
        self.cache.clock().now()
    }

    /// The payload cached under `key`, or fetched with `fetch` and cached for
    /// the source's [`ttl`](Source::ttl).
    ///
    /// The fetch runs as a cache flight, shared with any other report asking
    /// for `key` at the same time, and detached from this report: `fetch` is
    /// given the flight's own deadline (the engine's
    /// [flight timeout](crate::EngineBuilder::flight_timeout) from when the
    /// flight starts), not the report's. This call waits for it only until [`deadline`](Self::deadline);
    /// then it serves the entry the cache still holds, stale if need be, or
    /// fails with `TIMEOUT`. The flight carries on and caches its result, so a
    /// slow upstream still warms the cache for the next report.
    ///
    /// Put everything that changes the request into `key` (the point, the
    /// postcode, the UPRN); the source is already part of it. A key must always
    /// hold the same payload type.
    pub async fn cached<T, F, Fut>(&self, key: &str, fetch: F) -> Result<T, SourceError>
    where
        T: Serialize + DeserializeOwned + Clone + Send + Sync + 'static,
        F: FnOnce(Instant) -> Fut + Send + 'static,
        Fut: Future<Output = Result<Fetched<T>, SourceError>> + Send + 'static,
    {
        self.cached_for(key, self.ttl, fetch).await
    }

    /// Like [`cached`](Self::cached), with its own TTL, for a source whose
    /// requests age at different rates (e.g. live warnings and warning areas).
    pub async fn cached_for<T, F, Fut>(
        &self,
        key: &str,
        ttl: Duration,
        fetch: F,
    ) -> Result<T, SourceError>
    where
        T: Serialize + DeserializeOwned + Clone + Send + Sync + 'static,
        F: FnOnce(Instant) -> Fut + Send + 'static,
        Fut: Future<Output = Result<Fetched<T>, SourceError>> + Send + 'static,
    {
        let (value, retrieval) = self.cached_with_retrieval(key, ttl, fetch).await?;
        self.record(retrieval);
        Ok(value)
    }

    /// Like [`cached_for`](Self::cached_for), but returns how this one read
    /// was retrieved instead of recording it, so the engine does not stamp it
    /// on the source's cards.
    ///
    /// For a source whose cards come from different reads: it builds each
    /// card's provenance from that card's own retrieval (one stale dataset
    /// must not mark the others' cards stale), or reads supporting data this
    /// way so that only the data a card reports dates it (a live warnings
    /// list, not the boundary it was tested against). A source that reads
    /// only this way keeps the provenance its `classify` builds.
    pub async fn cached_with_retrieval<T, F, Fut>(
        &self,
        key: &str,
        ttl: Duration,
        fetch: F,
    ) -> Result<(T, Retrieval), SourceError>
    where
        T: Serialize + DeserializeOwned + Clone + Send + Sync + 'static,
        F: FnOnce(Instant) -> Fut + Send + 'static,
        Fut: Future<Output = Result<Fetched<T>, SourceError>> + Send + 'static,
    {
        let flight_timeout = self.flight_timeout;
        let (source, flight_key) = (self.source, key.to_owned());
        let cached = self
            .cache
            .get_or_fetch_until(self.source, key, ttl, self.deadline, move || {
                // The flight's deadline, from when it starts: not this report's.
                let fetching = fetch(crate::engine::after(flight_timeout));
                async move {
                    let fetched = fetching.await;
                    // Logged here, with every cause, because a flight can
                    // fail after the report that started it stopped waiting.
                    if let Err(err) = &fetched {
                        tracing::warn!(
                            %source,
                            key = %flight_key,
                            error = %ErrorChain(err),
                            "upstream fetch failed",
                        );
                    }
                    fetched
                }
            })
            .await?;
        let retrieval = Retrieval {
            retrieved_at: cached.retrieved_at,
            freshness: cached.freshness,
            data_as_of: cached.data_as_of,
        };
        Ok((cached.value, retrieval))
    }

    /// Records a retrieval made without [`cached`](Self::cached), e.g. a
    /// read of a bulk dataset loaded into `PostGIS`: when it was loaded
    /// (`retrieved_at`), the release's own date (`data_as_of`) and its
    /// freshness. The engine then stamps the source's cards with it, merged
    /// with any cached fetches, as for those.
    ///
    /// A source that neither reads through the cache nor records a retrieval
    /// keeps the provenance its `classify` built, unchanged.
    pub fn record(&self, retrieval: Retrieval) {
        let mut slot = self
            .retrieval
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        *slot = Some(match *slot {
            Some(seen) => seen.merge(retrieval),
            None => retrieval,
        });
    }

    /// Says that this report's cards are built from incomplete data that a
    /// later report may complete: crime months that ran out of time, flood
    /// areas whose boundaries could not be checked. The cards still go out,
    /// saying what is missing, but the report is not cached, so the next
    /// request tries again.
    ///
    /// Not needed for an `UNAVAILABLE` card the source builds itself: a
    /// report with any such card is never cached.
    pub fn mark_incomplete(&self) {
        self.incomplete.store(true, Ordering::Relaxed);
    }

    /// Whether [`mark_incomplete`](Self::mark_incomplete) was called.
    pub fn is_incomplete(&self) -> bool {
        self.incomplete.load(Ordering::Relaxed)
    }

    /// The account of every cached fetch and recorded retrieval so far;
    /// `None` if there were none.
    pub fn recorded(&self) -> Option<Retrieval> {
        *self
            .retrieval
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }
}

/// A boxed, sendable future.
pub(crate) type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// [`Source`] with its payload type erased, so sources of different types can
/// share a list.
pub(crate) trait DynSource: Send + Sync + 'static {
    /// [`Source::breakers`].
    fn breakers(&self) -> Vec<BreakerState>;

    /// Fetches, classifies and restamps the cards.
    fn run<'a>(
        &'a self,
        ctx: &'a ReportContext,
        fx: &'a Fetcher,
    ) -> BoxFuture<'a, Result<Vec<CatchCard>, SourceError>>;
}

impl<S: Source> DynSource for S {
    fn breakers(&self) -> Vec<BreakerState> {
        Source::breakers(self)
    }

    fn run<'a>(
        &'a self,
        ctx: &'a ReportContext,
        fx: &'a Fetcher,
    ) -> BoxFuture<'a, Result<Vec<CatchCard>, SourceError>> {
        Box::pin(async move {
            let payload = self.fetch(ctx, fx).await?;
            let recorded = fx.recorded();
            let retrieval = recorded.unwrap_or_else(Retrieval::live_now);
            let cards = self.classify(ctx, payload, &retrieval);
            // Without a recorded retrieval there is nothing to stamp: the
            // source built its own provenance (e.g. from a bulk dataset).
            let Some(retrieval) = recorded else {
                return Ok(cards);
            };
            Ok(cards
                .into_iter()
                .map(|card| {
                    card.with_retrieval(
                        retrieval.retrieved_at,
                        retrieval.freshness,
                        retrieval.data_as_of,
                    )
                })
                .collect())
        })
    }
}

#[cfg(test)]
mod tests {
    use time::macros::{date, datetime};

    use super::*;

    #[tokio::test]
    async fn a_fetcher_for_another_source_shares_its_entries_but_records_nothing_here() {
        let cache = Cache::builder().build();
        let deadline = Instant::now() + Duration::from_secs(5);
        let day = Duration::from_hours(24);
        let ours = Fetcher::new(
            SourceId::HmlrPricePaid,
            cache.clone(),
            day,
            Duration::from_secs(5),
            deadline,
        );
        let theirs = Fetcher::new(SourceId::Epc, cache, day, Duration::from_secs(5), deadline);
        let fetched: u32 = theirs
            .cached("k", |_| async { Ok(Fetched::new(1_u32)) })
            .await
            .unwrap();
        assert_eq!(fetched, 1);

        let borrowed = ours.for_source(SourceId::Epc, day);
        assert_eq!(borrowed.deadline(), ours.deadline());
        // The EPC entry answers: no fetch.
        let read: u32 = borrowed
            .cached("k", |_| async { Ok(Fetched::new(2_u32)) })
            .await
            .unwrap();
        assert_eq!(read, 1);
        assert!(borrowed.recorded().is_some());
        assert!(ours.recorded().is_none());
    }

    #[test]
    fn retrievals_merge_conservatively() {
        let live = Retrieval {
            retrieved_at: datetime!(2026-12-07 10:00 UTC),
            freshness: Freshness::Live,
            data_as_of: None,
        };
        let stale = Retrieval {
            retrieved_at: datetime!(2026-12-01 10:00 UTC),
            freshness: Freshness::Stale,
            data_as_of: Some(date!(2026 - 11 - 01)),
        };
        let cached = Retrieval {
            retrieved_at: datetime!(2026-12-05 10:00 UTC),
            freshness: Freshness::Cached,
            data_as_of: Some(date!(2026 - 10 - 01)),
        };
        assert_eq!(
            live.merge(stale).merge(cached),
            Retrieval {
                retrieved_at: datetime!(2026-12-01 10:00 UTC),
                freshness: Freshness::Stale,
                data_as_of: Some(date!(2026 - 10 - 01)),
            }
        );
        assert_eq!(live.merge(cached).freshness, Freshness::Cached);
        assert_eq!(cached.merge(live).freshness, Freshness::Cached);
    }

    #[test]
    fn source_errors_map_onto_reasons() {
        let cases = [
            (
                SourceError::from(UpstreamError::Timeout),
                UnavailableReason::Timeout,
            ),
            (
                SourceError::from(UpstreamError::RateLimited { retry_after: None }),
                UnavailableReason::RateLimited,
            ),
            (
                SourceError::from(UpstreamError::CircuitOpen),
                UnavailableReason::UpstreamError,
            ),
            (
                SourceError::NoPropertyMatch,
                UnavailableReason::NoPropertyMatch,
            ),
            (SourceError::NotConfigured, UnavailableReason::NotConfigured),
            (
                SourceError::Panicked("boom".into()),
                UnavailableReason::UpstreamError,
            ),
        ];
        for (err, reason) in cases {
            assert_eq!(err.unavailable_reason(), reason, "{err:?}");
        }
    }

    #[test]
    fn requirements_report_the_first_unmet() {
        use undercroft_core::{Coordinates, Precision, ReportQuery, Wgs84};

        let mut ctx = ReportContext::new(
            ReportQuery {
                postcode: "BA1 1LN".parse().unwrap(),
                uprn: None,
            },
            Precision::PostcodeCentroidOnly,
            Coordinates {
                wgs84: Wgs84 {
                    latitude: 51.38,
                    longitude: -2.36,
                },
                bng: None,
            },
            Country::England,
        );

        assert_eq!(Requirements::coordinates().unmet(&ctx), None);
        let uprn = Requirements::coordinates().uprn();
        assert_eq!(
            uprn.unmet(&ctx).map(|(r, _)| r),
            Some(UnavailableReason::NoPropertyMatch)
        );
        let both = uprn.clone().key("UNDERCROFT_EPC_TOKEN", false);
        assert_eq!(
            both.unmet(&ctx).map(|(r, _)| r),
            Some(UnavailableReason::NotConfigured)
        );
        assert_eq!(both.missing_key(), Some("UNDERCROFT_EPC_TOKEN"));

        ctx.uprn = Some("100120991537".parse().unwrap());
        assert_eq!(uprn.unmet(&ctx), None);
        assert_eq!(
            Requirements::coordinates()
                .key("UNDERCROFT_EPC_TOKEN", true)
                .unmet(&ctx),
            None
        );
    }
}
