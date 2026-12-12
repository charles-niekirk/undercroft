//! The fan-out: every applicable source runs concurrently, under its own
//! timeout and the report's deadline.

use std::any::Any;
use std::collections::HashMap;
use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use tokio::task::JoinSet;
use tracing::Instrument as _;
use undercroft_cache::{Cache, Clock};
use undercroft_core::{
    Attribution, CardId, CatchCard, CircuitState, Country, Freshness, PropertyReport, SourceId,
    SourceInfo, UnavailableReason,
};
use undercroft_upstream::{BreakerState, ErrorChain, Instant};

use crate::assemble::{SourcedCard, assemble};
use crate::source::DynSource;
use crate::ttl::{DEFAULT_MAX_REPORT_TTL, SourceRun, report_ttl};
use crate::{CapabilityMap, Fetcher, ReportContext, Requirements, Source, StandIn};

/// Metric names. Labels are `source` (a [`SourceId`] wire name) and `outcome`:
/// `ok`, or the lower-case [`UnavailableReason`]. Nothing about the property.
mod metric {
    /// Counter: how each registered source ended in a report, by `source` and
    /// `outcome`. Sources that did not run (out of jurisdiction, not
    /// configured) count too, so the outcomes of a source sum to the reports.
    pub(super) const SOURCE_RUNS: &str = "undercroft_source_runs_total";
    /// Histogram (seconds): how long a source that ran took, by `source`.
    pub(super) const SOURCE_DURATION: &str = "undercroft_source_duration_seconds";
    /// Counter: reports built.
    pub(super) const REPORTS: &str = "undercroft_reports_total";
    /// Histogram (seconds): how long the fan-out took.
    pub(super) const REPORT_DURATION: &str = "undercroft_report_duration_seconds";
}

/// The `outcome` label for an unavailable source.
const fn outcome_label(reason: UnavailableReason) -> &'static str {
    match reason {
        UnavailableReason::UpstreamError => "upstream_error",
        UnavailableReason::Timeout => "timeout",
        UnavailableReason::RateLimited => "rate_limited",
        UnavailableReason::OutOfJurisdiction => "out_of_jurisdiction",
        UnavailableReason::NotConfigured => "not_configured",
        UnavailableReason::NoPropertyMatch => "no_property_match",
    }
}

/// How long a report may take, from the start of the fan-out, unless
/// configured otherwise.
pub const DEFAULT_DEADLINE: Duration = Duration::from_secs(6);

/// How long before the report deadline sources must stop calling upstream,
/// unless configured otherwise. See [`EngineBuilder::grace`].
pub const DEFAULT_GRACE: Duration = Duration::from_millis(150);

/// How long a cached fetch may take upstream, from when its flight starts,
/// unless configured otherwise. See [`EngineBuilder::flight_timeout`].
pub const DEFAULT_FLIGHT_TIMEOUT: Duration = Duration::from_secs(30);

/// The report engine. Cheap to clone; clones share their sources and cache.
///
/// ```ignore
/// let engine = Engine::builder(cache)
///     .deadline(Duration::from_secs(6))
///     .source(PlanningData::new(&upstream)?)
///     .source(PoliceUk::new(&upstream)?)
///     .build()?;
/// let report = engine.report(ctx).await;
/// ```
#[derive(Clone)]
pub struct Engine {
    inner: Arc<Inner>,
}

struct Inner {
    cache: Cache,
    deadline: Duration,
    grace: Duration,
    flight_timeout: Duration,
    max_report_ttl: Duration,
    sources: Vec<Registered>,
    capabilities: CapabilityMap,
}

/// A source and what it declared at registration.
struct Registered {
    id: SourceId,
    jurisdictions: &'static [Country],
    requires: Requirements,
    ttl: Duration,
    timeout: Duration,
    stand_in: StandIn,
    attributions: Vec<Attribution>,
    source: Arc<dyn DynSource>,
}

impl fmt::Debug for Engine {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Engine")
            .field("deadline", &self.inner.deadline)
            .field(
                "sources",
                &self.inner.sources.iter().map(|s| s.id).collect::<Vec<_>>(),
            )
            .finish_non_exhaustive()
    }
}

/// Configures an [`Engine`].
pub struct EngineBuilder {
    cache: Cache,
    deadline: Duration,
    grace: Duration,
    flight_timeout: Duration,
    max_report_ttl: Duration,
    sources: Vec<Registered>,
}

impl fmt::Debug for EngineBuilder {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("EngineBuilder")
            .field("deadline", &self.deadline)
            .field(
                "sources",
                &self.sources.iter().map(|s| s.id).collect::<Vec<_>>(),
            )
            .finish_non_exhaustive()
    }
}

/// The engine's sources do not fit together.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum EngineError {
    /// Two registered sources have the same id; they would share cache keys.
    #[error("source {0} is registered more than once")]
    DuplicateSource(SourceId),
    /// A source's stand-in card names a different source.
    #[error("source {registered}'s stand-in card names source {stand_in}")]
    StandInMismatch {
        registered: SourceId,
        stand_in: SourceId,
    },
    /// Two sources share a stand-in card id and both cover a country. Sources
    /// for different nations may share one (EA, NRW and SEPA all stand in for
    /// `flood.zone`), but their coverage must not overlap.
    #[error("sources {first} and {second} share stand-in card {id} and both cover {country:?}")]
    SharedStandIn {
        id: CardId,
        first: SourceId,
        second: SourceId,
        country: Country,
    },
}

impl EngineBuilder {
    /// How long a report may take. Default [`DEFAULT_DEADLINE`]. Sources still
    /// running when it passes are cancelled and shown as `TIMEOUT`.
    #[must_use]
    pub fn deadline(mut self, deadline: Duration) -> Self {
        self.deadline = deadline;
        self
    }

    /// How long before the report deadline sources must stop calling
    /// upstream. Default [`DEFAULT_GRACE`].
    ///
    /// A source's upstream requests get the deadline
    /// `min(start + its timeout, report deadline - grace)`. The source is
    /// cancelled only `grace` after that (and never after the report
    /// deadline), which leaves time for the cache to serve a stale entry when
    /// the upstream times out, and for `classify` to run. Without it, a stale
    /// fallback and the report deadline would fire together and the stale
    /// data would be lost to a `TIMEOUT`.
    #[must_use]
    pub fn grace(mut self, grace: Duration) -> Self {
        self.grace = grace;
        self
    }

    /// How long a cached fetch may take upstream, from when its flight starts.
    /// Default [`DEFAULT_FLIGHT_TIMEOUT`]; never less than the source's own
    /// [`timeout`](Source::timeout).
    ///
    /// A flight is detached from the reports waiting on it, which stop waiting
    /// at their own deadlines. It needs a budget of its own, longer than a
    /// report's: it includes queueing for the client's concurrency slots and
    /// rate-limit tokens, so a cold cell (a dense crime month, say) can still
    /// land in the cache for the next report. The cache abandons any flight
    /// after its [maximum](undercroft_cache::CacheBuilder::max_flight)
    /// regardless.
    #[must_use]
    pub fn flight_timeout(mut self, timeout: Duration) -> Self {
        self.flight_timeout = timeout;
        self
    }

    /// The longest a report may be cached ([`Run::cache_for`]). Default
    /// [`DEFAULT_MAX_REPORT_TTL`].
    #[must_use]
    pub fn max_report_ttl(mut self, max: Duration) -> Self {
        self.max_report_ttl = max;
        self
    }

    /// Registers a source. Sources run concurrently; the registration order
    /// only breaks ties between cards with the same id (see
    /// [`Engine::report`]).
    #[must_use]
    pub fn source<S: Source>(mut self, source: S) -> Self {
        let requires = source.requires();
        if let Some(env) = requires.missing_key() {
            tracing::warn!(
                source = %source.id(),
                env,
                "source not configured; its card will be UNAVAILABLE / NOT_CONFIGURED",
            );
        }
        self.sources.push(Registered {
            id: source.id(),
            jurisdictions: source.jurisdictions(),
            requires,
            ttl: source.ttl(),
            timeout: source.timeout(),
            stand_in: source.stand_in(),
            attributions: source.attributions(),
            source: Arc::new(source),
        });
        self
    }

    pub fn build(self) -> Result<Engine, EngineError> {
        let mut capabilities = CapabilityMap::default();
        for registered in &self.sources {
            if registered.stand_in.source.id != registered.id {
                return Err(EngineError::StandInMismatch {
                    registered: registered.id,
                    stand_in: registered.stand_in.source.id,
                });
            }
            if capabilities.countries(registered.id).is_some() {
                return Err(EngineError::DuplicateSource(registered.id));
            }
            capabilities.insert(registered.id, registered.jurisdictions);
        }
        for (i, first) in self.sources.iter().enumerate() {
            for second in &self.sources[i + 1..] {
                if first.stand_in.id != second.stand_in.id {
                    continue;
                }
                if let Some(&country) = first
                    .jurisdictions
                    .iter()
                    .find(|country| second.jurisdictions.contains(country))
                {
                    return Err(EngineError::SharedStandIn {
                        id: first.stand_in.id.clone(),
                        first: first.id,
                        second: second.id,
                        country,
                    });
                }
            }
        }
        Ok(Engine {
            inner: Arc::new(Inner {
                cache: self.cache,
                deadline: self.deadline,
                grace: self.grace,
                flight_timeout: self.flight_timeout,
                max_report_ttl: self.max_report_ttl,
                sources: self.sources,
                capabilities,
            }),
        })
    }
}

/// How one source's run ended.
#[derive(Clone)]
enum Outcome {
    /// Its cards, and whether it marked them incomplete.
    Cards(Vec<CatchCard>, bool),
    Unavailable(UnavailableReason),
}

/// A report, and how long it may be cached.
#[derive(Debug, Clone, PartialEq)]
pub struct Run {
    pub report: PropertyReport,
    /// How long the report may be served again, or `None` if it must not be
    /// cached at all, decided from its cards: see [`Engine::run_until`].
    pub cache_for: Option<Duration>,
}

impl Engine {
    /// Starts configuring an engine whose sources read through `cache`.
    pub fn builder(cache: Cache) -> EngineBuilder {
        EngineBuilder {
            cache,
            deadline: DEFAULT_DEADLINE,
            grace: DEFAULT_GRACE,
            flight_timeout: DEFAULT_FLIGHT_TIMEOUT,
            max_report_ttl: DEFAULT_MAX_REPORT_TTL,
            sources: Vec::new(),
        }
    }

    /// The report deadline.
    pub fn deadline(&self) -> Duration {
        self.inner.deadline
    }

    /// The cache's clock, which dates reports and times their TTL
    /// ([`Run::cache_for`]).
    pub fn clock(&self) -> &Clock {
        self.inner.cache.clock()
    }

    /// For a source whose terms limit how long its data may be held (it has
    /// a cache [ceiling](Cache::ceiling)), the longest the cache keeps it,
    /// from when it was fetched: its TTL and stale window, within the ceiling
    /// ([`Cache::retention`]). `None` for a source whose terms set no limit.
    ///
    /// A copy kept outside the cache, such as a saved report, must not
    /// outlive it. For Ofcom that is 14 days, well inside its 30-day
    /// ceiling; for EPC, 30 days, its TTL.
    pub fn retention_limit(&self, source: SourceId) -> Option<Duration> {
        let ceiling = self.inner.cache.ceiling(source)?;
        Some(
            self.inner
                .sources
                .iter()
                .find(|registered| registered.id == source)
                .map_or(ceiling, |registered| {
                    self.inner.cache.retention(source, registered.ttl)
                }),
        )
    }

    /// Which registered source covers which country.
    pub fn capabilities(&self) -> &CapabilityMap {
        &self.inner.capabilities
    }

    /// Every registered source, in registration order, as `GET /v1/sources`
    /// lists it: what it covers, how long it is cached, its terms, and where
    /// its circuit breaker is now (the worst of its upstream clients').
    pub fn sources(&self) -> Vec<SourceInfo> {
        self.inner
            .sources
            .iter()
            .map(|registered| SourceInfo {
                id: registered.id,
                name: registered.id.name().to_owned(),
                coverage: registered.jurisdictions.to_vec(),
                ttl_seconds: self
                    .inner
                    .cache
                    .ttl_for(registered.id, registered.ttl)
                    .as_secs(),
                licence: registered.stand_in.source.licence.clone(),
                url: registered.stand_in.source.url.clone(),
                attributions: registered.attributions.clone(),
                circuit: circuit(&registered.source.breakers()),
            })
            .collect()
    }

    /// A [`Fetcher`] for `source`'s data outside a report's fan-out, such as
    /// the address picker reading the EPC register.
    ///
    /// - It reads through the engine's cache, so it shares entries and
    ///   in-flight fetches with the sources, and keeps entries for `ttl`
    ///   (within the cache's ceiling for `source`).
    /// - As in the fan-out, it stops waiting on upstream work the engine's
    ///   [grace](EngineBuilder::grace) before `deadline`
    ///   ([`Fetcher::deadline`]), to leave time to answer.
    /// - A fetch it starts runs as a cache flight that can outlive that
    ///   deadline, by at most the engine's
    ///   [flight timeout](EngineBuilder::flight_timeout), and caches its
    ///   result. Once the deadline has passed it starts no more flights: a
    ///   read then gets what the cache holds, or `TIMEOUT`.
    /// - What it read is for the caller to use: nothing stamps it on cards.
    ///   [`Fetcher::recorded`] says how fresh the reads made through
    ///   [`cached`](Fetcher::cached) were, and
    ///   [`Fetcher::is_incomplete`] whether the caller marked its data
    ///   incomplete; or read each retrieval with
    ///   [`cached_with_retrieval`](Fetcher::cached_with_retrieval).
    pub fn fetcher(&self, source: SourceId, ttl: Duration, deadline: Instant) -> Fetcher {
        let now = Instant::now();
        let fetch_by = deadline
            .checked_sub(self.inner.grace)
            .map_or(now, |by| by.max(now));
        Fetcher::new(
            source,
            self.inner.cache.clone(),
            ttl,
            self.inner.flight_timeout,
            fetch_by,
        )
    }

    /// The report for `ctx`, ready within the engine's
    /// [deadline](EngineBuilder::deadline) from now.
    pub async fn report(&self, ctx: ReportContext) -> PropertyReport {
        let deadline = after(self.inner.deadline);
        self.report_until(ctx, deadline).await
    }

    /// The report for `ctx`, ready by `deadline`, for a caller that has
    /// already spent part of the request's time budget (e.g. on geocoding).
    ///
    /// Every registered source contributes at least one card:
    ///
    /// - A source that does not cover the property's country, lacks its key,
    ///   or needs a UPRN the report lacks is not called; its stand-in card is
    ///   `UNAVAILABLE` with `OUT_OF_JURISDICTION`, `NOT_CONFIGURED` or
    ///   `NO_PROPERTY_MATCH`.
    /// - Every other source runs concurrently. A source that fails shows its
    ///   stand-in with the error's reason; one that panics, or returns no
    ///   cards, with `UPSTREAM_ERROR`; one still running at its own timeout or
    ///   at `deadline` is cancelled and shows `TIMEOUT`.
    ///
    /// Cards are ordered `RED` first and `UNAVAILABLE` last, then by id. Ids
    /// are unique:
    ///
    /// - An `OUT_OF_JURISDICTION` stand-in whose id a source covering the
    ///   country also has is dropped silently; that source's card, whatever
    ///   its outcome, is shown. Of several such stand-ins with no covering
    ///   source, the earliest-registered one is shown.
    /// - Of two cards with one id from sources that cover the country, which
    ///   is a source bug, the more severe is kept (between equals, the
    ///   earlier-registered source's) and the other is logged as an error and
    ///   dropped.
    ///
    /// Dropping the returned future cancels every source still running.
    pub async fn report_until(&self, ctx: ReportContext, deadline: Instant) -> PropertyReport {
        self.run_until(ctx, deadline).await.report
    }

    /// [`report_until`](Self::report_until), with how long the report may be
    /// cached ([`Run::cache_for`]). It is decided from the cards, not from
    /// whether each source returned without error, because a source may answer
    /// with an `UNAVAILABLE` card of its own beside others. The report is not
    /// cached when:
    ///
    /// - any card is `UNAVAILABLE` with `UPSTREAM_ERROR`, `TIMEOUT` or
    ///   `RATE_LIMITED`, which the next request may put right;
    /// - any card was served stale, or the geocode was
    ///   ([`ReportContext::geocode`]);
    /// - a source [marked its findings incomplete](crate::Fetcher::mark_incomplete).
    ///
    /// Otherwise it is cached for the shortest TTL among the sources that ran
    /// (15 minutes while live flood warnings are among them), for no longer
    /// than any card's data has left (its `retrieved_at` plus its source's
    /// TTL), and for at most the [maximum](EngineBuilder::max_report_ttl).
    pub async fn run_until(&self, ctx: ReportContext, deadline: Instant) -> Run {
        self.run(ctx, deadline, None).await
    }

    /// [`run_until`](Self::run_until), handing each card to `on_card` as soon
    /// as it is known, for a client that shows cards as they arrive.
    ///
    /// The run, and so the returned [`Run`], is exactly `run_until`'s: the
    /// same sources, stand-ins, deadline and cache rule. `on_card` sees every
    /// card of the report before this returns, and nothing else:
    ///
    /// - A card from a source that covers the property's country is sent when
    ///   its source finishes (or at once, for a stand-in such as
    ///   `NOT_CONFIGURED`), the first time its id is seen.
    /// - Out-of-jurisdiction stand-ins, and `TIMEOUT` stand-ins for sources
    ///   cancelled at the deadline, are sent after the fan-out, once the
    ///   report is assembled.
    /// - When the assembled report's card for an id differs from the one sent
    ///   (two sources sent one id, which is a source bug), the report's card
    ///   is sent again, so the last card sent for each id is the report's.
    ///
    /// Dropping the returned future cancels every source still running, as
    /// for `run_until`.
    pub async fn run_streaming(
        &self,
        ctx: ReportContext,
        deadline: Instant,
        on_card: &mut (dyn FnMut(&CatchCard) + Send),
    ) -> Run {
        let mut emitter = Emitter {
            send: on_card,
            sent: HashMap::new(),
        };
        self.run(ctx, deadline, Some(&mut emitter)).await
    }

    async fn run(
        &self,
        ctx: ReportContext,
        deadline: Instant,
        mut emitter: Option<&mut Emitter<'_>>,
    ) -> Run {
        let ctx = Arc::new(ctx);
        let started = Instant::now();
        let outcomes = self.fan_out(&ctx, deadline, emitter.as_deref_mut()).await;
        metrics::counter!(metric::REPORTS).increment(1);
        metrics::histogram!(metric::REPORT_DURATION).record(started.elapsed().as_secs_f64());

        let sources = &self.inner.sources;
        let country = ctx.country;
        let mut cards: Vec<SourcedCard> = Vec::new();
        let mut runs: Vec<SourceRun> = Vec::with_capacity(sources.len());
        for (index, (registered, outcome)) in sources.iter().zip(outcomes).enumerate() {
            let mut incomplete = false;
            let label = match &outcome {
                Ran::Skipped(card) => card.unavailable_reason().map_or("ok", outcome_label),
                Ran::Finished(Outcome::Cards(cards, _)) if !cards.is_empty() => "ok",
                Ran::Finished(Outcome::Cards(..)) => {
                    outcome_label(UnavailableReason::UpstreamError)
                }
                Ran::Finished(Outcome::Unavailable(reason)) => outcome_label(*reason),
                Ran::Late => outcome_label(UnavailableReason::Timeout),
            };
            metrics::counter!(
                metric::SOURCE_RUNS,
                "source" => registered.id.as_str(),
                "outcome" => label,
            )
            .increment(1);
            let ran = !matches!(outcome, Ran::Skipped(_));
            match &outcome {
                Ran::Finished(Outcome::Cards(source_cards, marked)) if !source_cards.is_empty() => {
                    incomplete = *marked;
                }
                Ran::Finished(Outcome::Cards(..)) => {
                    tracing::error!(
                        source = %registered.id,
                        "source returned no cards; a source with nothing to report must say CLEAR",
                    );
                }
                _ => {}
            }
            let source_cards = registered.cards(outcome, country);
            runs.push(SourceRun {
                ttl: self.inner.cache.ttl_for(registered.id, registered.ttl),
                ran,
                incomplete,
            });
            let in_jurisdiction = registered.jurisdictions.contains(&country);
            cards.extend(source_cards.into_iter().map(|card| SourcedCard {
                source: index,
                in_jurisdiction,
                card,
            }));
        }

        let now = self.inner.cache.clock().now();
        let geocode_stale = ctx
            .geocode
            .is_some_and(|geocode| geocode.freshness == Freshness::Stale);
        let cache_for = report_ttl(&cards, &runs, geocode_stale, self.inner.max_report_ttl, now);
        let report = assemble(
            Arc::unwrap_or_clone(ctx),
            self.inner.capabilities.jurisdiction(country),
            cards,
            |index| &sources[index].attributions,
            now,
        );
        if let Some(emitter) = emitter {
            emitter.reconcile(&report.cards);
        }
        Run { report, cache_for }
    }

    /// Runs every source that applies to `ctx` concurrently. Returns each
    /// registered source's outcome, in registration order.
    ///
    /// With an `emitter`, each source's cards are offered to it as the source
    /// finishes: see [`run_streaming`](Self::run_streaming).
    async fn fan_out(
        &self,
        ctx: &Arc<ReportContext>,
        deadline: Instant,
        mut emitter: Option<&mut Emitter<'_>>,
    ) -> Vec<Ran> {
        let sources = &self.inner.sources;
        let country = ctx.country;
        let mut outcomes: Vec<Ran> = sources.iter().map(|_| Ran::Late).collect();
        let mut tasks = JoinSet::new();
        let mut running = HashMap::new();
        let start = Instant::now();

        for (index, registered) in sources.iter().enumerate() {
            if let Some(card) = registered.precheck(ctx) {
                outcomes[index] = Ran::Skipped(Box::new(card));
                Emitter::offer_to(&mut emitter, registered, &outcomes[index], country);
                continue;
            }
            // Upstream calls stop at `fetch_by`; the source is cancelled
            // `grace` later, so a stale fallback and classify can finish.
            let fetch_by = deadline.checked_sub(self.inner.grace).unwrap_or(start);
            let fetch_by = start
                .checked_add(registered.timeout)
                .map_or(fetch_by, |own| own.min(fetch_by));
            let cancel_at = fetch_by
                .checked_add(self.inner.grace)
                .map_or(deadline, |late| late.min(deadline));
            let fetcher = Fetcher::new(
                registered.id,
                self.inner.cache.clone(),
                registered.ttl,
                self.inner.flight_timeout.max(registered.timeout),
                fetch_by,
            );
            let source = Arc::clone(&registered.source);
            let ctx = Arc::clone(ctx);
            let id = registered.id.as_str();
            // The span names the source only: upstream spans nest under it.
            let span = tracing::info_span!("source.run", source = id);
            let task = tasks.spawn(
                async move {
                    let started = Instant::now();
                    let result = tokio::time::timeout_at(cancel_at, async {
                        let cards = source.run(&ctx, &fetcher).await?;
                        Ok::<_, crate::SourceError>((cards, fetcher.is_incomplete()))
                    })
                    .await;
                    metrics::histogram!(metric::SOURCE_DURATION, "source" => id)
                        .record(started.elapsed().as_secs_f64());
                    result
                }
                .instrument(span),
            );
            running.insert(task.id(), index);
        }

        loop {
            let joined = match tokio::time::timeout_at(deadline, tasks.join_next_with_id()).await {
                Ok(Some(joined)) => joined,
                Ok(None) => break,
                Err(_) => {
                    tracing::warn!(
                        late = tasks.len(),
                        "report deadline passed; cancelling the sources still running",
                    );
                    break;
                }
            };
            let (task, outcome) = match joined {
                Ok((task, Ok(Ok((cards, incomplete))))) => {
                    (task, Outcome::Cards(cards, incomplete))
                }
                Ok((task, Ok(Err(err)))) => {
                    tracing::warn!(
                        source = %sources[running[&task]].id,
                        error = %ErrorChain(&err),
                        "source failed",
                    );
                    (task, Outcome::Unavailable(err.unavailable_reason()))
                }
                Ok((task, Err(_elapsed))) => {
                    tracing::warn!(source = %sources[running[&task]].id, "source timed out");
                    (task, Outcome::Unavailable(UnavailableReason::Timeout))
                }
                Err(err) => {
                    let task = err.id();
                    let reason = if err.is_panic() {
                        tracing::error!(
                            source = %sources[running[&task]].id,
                            panic = panic_message(&*err.into_panic()),
                            "source panicked",
                        );
                        UnavailableReason::UpstreamError
                    } else {
                        UnavailableReason::Timeout
                    };
                    (task, Outcome::Unavailable(reason))
                }
            };
            let index = running[&task];
            outcomes[index] = Ran::Finished(outcome);
            Emitter::offer_to(&mut emitter, &sources[index], &outcomes[index], country);
        }
        // Cancels whatever is still running: each late source is dropped at its
        // next await point. Nothing waits for that, so a source stuck in
        // blocking code cannot hold up the report.
        tasks.abort_all();
        outcomes
    }
}

/// What became of one registered source in a report.
#[derive(Clone)]
enum Ran {
    /// It must not run for this report: its stand-in card says why.
    Skipped(Box<CatchCard>),
    Finished(Outcome),
    /// Still running at the report's deadline, and cancelled.
    Late,
}

/// Hands a streaming run's cards to its caller: see
/// [`Engine::run_streaming`].
struct Emitter<'a> {
    send: &'a mut (dyn FnMut(&CatchCard) + Send),
    /// The last card sent for each id.
    sent: HashMap<CardId, CatchCard>,
}

impl Emitter<'_> {
    /// [`offer`](Self::offer)s to `emitter`, if the run has one.
    fn offer_to(
        emitter: &mut Option<&mut Self>,
        registered: &Registered,
        ran: &Ran,
        country: Country,
    ) {
        if let Some(emitter) = emitter.as_deref_mut() {
            emitter.offer(registered, ran, country);
        }
    }

    /// Sends the cards `registered` ended with, if it covers `country`, each
    /// the first time its id is seen. An out-of-jurisdiction stand-in waits
    /// for [`reconcile`](Self::reconcile): whether it is shown depends on
    /// every other source's cards.
    fn offer(&mut self, registered: &Registered, ran: &Ran, country: Country) {
        if !registered.jurisdictions.contains(&country) {
            return;
        }
        for card in registered.cards(ran.clone(), country) {
            if !self.sent.contains_key(card.id()) {
                (self.send)(&card);
                self.sent.insert(card.id().clone(), card);
            }
        }
    }

    /// Sends each of the report's `cards` that was not sent as it stands, so
    /// the last card sent for every id is the report's.
    ///
    /// Every card already sent came from a source covering the country, and
    /// assembly keeps one card for each such id, so nothing sent is missing
    /// from the report.
    fn reconcile(&mut self, cards: &[CatchCard]) {
        for card in cards {
            if self.sent.get(card.id()) != Some(card) {
                (self.send)(card);
                self.sent.insert(card.id().clone(), card.clone());
            }
        }
        debug_assert_eq!(self.sent.len(), cards.len(), "a card was sent but not kept");
    }
}

impl Registered {
    /// The cards this source contributes for `ran`: its own, or its stand-in
    /// with the reason it has none.
    fn cards(&self, ran: Ran, country: Country) -> Vec<CatchCard> {
        let stand_in = |reason| vec![self.stand_in.card_for(reason, country)];
        match ran {
            Ran::Skipped(card) => vec![*card],
            Ran::Finished(Outcome::Cards(cards, _)) if !cards.is_empty() => cards,
            Ran::Finished(Outcome::Cards(..)) => stand_in(UnavailableReason::UpstreamError),
            Ran::Finished(Outcome::Unavailable(reason)) => stand_in(reason),
            Ran::Late => stand_in(UnavailableReason::Timeout),
        }
    }

    /// The stand-in card for a source that must not run for `ctx`.
    fn precheck(&self, ctx: &ReportContext) -> Option<CatchCard> {
        if !self.jurisdictions.contains(&ctx.country) {
            return Some(
                self.stand_in
                    .card_for(UnavailableReason::OutOfJurisdiction, ctx.country),
            );
        }
        self.requires
            .unmet(ctx)
            .map(|(reason, summary)| self.stand_in.card(reason, summary))
    }
}

/// The worst of a source's breakers, or `None` if it has none.
pub fn circuit(breakers: &[BreakerState]) -> Option<CircuitState> {
    breakers
        .iter()
        .map(|state| match state {
            BreakerState::Closed => CircuitState::Closed,
            BreakerState::HalfOpen => CircuitState::HalfOpen,
            BreakerState::Open => CircuitState::Open,
        })
        .reduce(CircuitState::worst)
}

/// `now + wait`, saturating at a year from now.
pub(crate) fn after(wait: Duration) -> Instant {
    const FAR: Duration = Duration::from_hours(365 * 24);
    let now = Instant::now();
    now.checked_add(wait.min(FAR)).unwrap_or(now)
}

fn panic_message(panic: &(dyn Any + Send)) -> &str {
    if let Some(message) = panic.downcast_ref::<&str>() {
        message
    } else if let Some(message) = panic.downcast_ref::<String>() {
        message
    } else {
        "non-string panic payload"
    }
}
