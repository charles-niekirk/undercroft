//! The fan-out with fake sources: fast, slow, failing, panicking, unconfigured
//! and out of jurisdiction. Time is paused, so deadlines are exact.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use time::OffsetDateTime;
use time::macros::{date, datetime};
use tokio::sync::Notify;
use undercroft_cache::{Cache, Fetched};
use undercroft_core::{
    Attribution, CardId, CatchCard, Category, Coordinates, Country, Freshness, MatchType, OGL_V3,
    Precision, PrecisionFallback, PrecisionNote, PropertyReport, Provenance, Rating, ReportQuery,
    Severity, SourceId, SourceRef, UnavailableReason, Wgs84,
};
use undercroft_engine::{
    DEFAULT_GRACE, DEFAULT_MAX_REPORT_TTL, Engine, EngineBuilder, EngineError, Fetcher,
    ReportContext, Requirements, Retrieval, Source, SourceError, StandIn, coverage,
};
use undercroft_upstream::{BreakerState, Instant, StatusCode, UpstreamError};

const DEADLINE: Duration = Duration::from_secs(6);

/// Counts `error` events logged on this thread while installed. The tests run
/// on a current-thread runtime, so this sees every source task's events too.
#[derive(Clone, Default)]
struct ErrorCounter(Arc<AtomicUsize>);

impl ErrorCounter {
    fn install() -> (Self, tracing::subscriber::DefaultGuard) {
        let counter = Self::default();
        let guard = tracing::subscriber::set_default(counter.clone());
        (counter, guard)
    }

    fn count(&self) -> usize {
        self.0.load(Ordering::SeqCst)
    }
}

impl tracing::Subscriber for ErrorCounter {
    fn enabled(&self, _: &tracing::Metadata<'_>) -> bool {
        true
    }
    fn new_span(&self, _: &tracing::span::Attributes<'_>) -> tracing::span::Id {
        tracing::span::Id::from_u64(1)
    }
    fn record(&self, _: &tracing::span::Id, _: &tracing::span::Record<'_>) {}
    fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}
    fn event(&self, event: &tracing::Event<'_>) {
        if *event.metadata().level() == tracing::Level::ERROR {
            self.0.fetch_add(1, Ordering::SeqCst);
        }
    }
    fn enter(&self, _: &tracing::span::Id) {}
    fn exit(&self, _: &tracing::span::Id) {}
}

/// A card a fake source answers with: its id and rating (0 RED … 3 CLEAR).
#[derive(Debug, Clone, Serialize, Deserialize)]
struct Answer {
    id: String,
    rating: u8,
}

fn answer(id: &str, rating: Rating) -> Answer {
    let rating = match rating {
        Rating::Red => 0,
        Rating::Amber => 1,
        Rating::Info => 2,
        Rating::Clear => 3,
    };
    Answer {
        id: id.to_owned(),
        rating,
    }
}

/// Records whether a fake source's work was dropped before it completed.
#[derive(Debug, Default)]
struct Probe {
    completed: AtomicBool,
    dropped: AtomicBool,
    notify: Notify,
}

struct DropGuard(Arc<Probe>);

impl Drop for DropGuard {
    fn drop(&mut self) {
        self.0.dropped.store(true, Ordering::SeqCst);
        self.0.notify.notify_one();
    }
}

impl Probe {
    fn cancelled(&self) -> bool {
        self.dropped.load(Ordering::SeqCst) && !self.completed.load(Ordering::SeqCst)
    }

    /// Waits (in paused time) for the work to be dropped. A source that was
    /// not cancelled would sleep on past the 1 s wait instead.
    async fn wait_dropped(&self) {
        let dropped = tokio::time::timeout(Duration::from_secs(1), async {
            while !self.dropped.load(Ordering::SeqCst) {
                self.notify.notified().await;
            }
        })
        .await;
        assert!(dropped.is_ok(), "the late source was left running");
    }
}

#[derive(Clone)]
enum Behaviour {
    /// Answers through the cache.
    Answer(Vec<Answer>),
    /// Sleeps, then answers.
    Sleep(Duration, Arc<Probe>),
    /// Fails without the cache.
    Fail(fn() -> UpstreamError),
    /// Answers through the cache the first time, then fails.
    AnswerOnce(Vec<Answer>),
    /// Answers through the cache the first time; after that the upstream
    /// hangs until the deadline it was given, then times out, as
    /// `UpstreamClient` does.
    AnswerThenHang(Vec<Answer>),
    /// Answers through the cache, and says its findings are incomplete.
    Incomplete(Vec<Answer>),
    /// Answers through the cache, every time live (its TTL is zero), after a
    /// supporting read that does not stamp the cards: it answers the first
    /// time, then fails, so it is served stale.
    WithSideRead(Vec<Answer>),
    /// Answers through the cache after the upstream takes this long, or times
    /// out at the deadline it was given if that comes first.
    SlowUpstream(Duration, Vec<Answer>),
    /// Answers without the cache, like a read of a bulk dataset, recording
    /// this retrieval if there is one.
    Bulk(Vec<Answer>, Option<Retrieval>),
    PanicInFetch,
    PanicInClassify,
    /// Answers with no cards at all.
    Empty,
}

#[derive(Clone)]
struct Fake {
    id: SourceId,
    jurisdictions: &'static [Country],
    requires: Requirements,
    ttl: Duration,
    timeout: Duration,
    attributions: Vec<Attribution>,
    behaviour: Behaviour,
    /// The stand-in card's id; by default `<source>.main`.
    stand_in: Option<&'static str>,
    calls: Arc<AtomicUsize>,
}

impl Fake {
    fn new(id: SourceId, behaviour: Behaviour) -> Self {
        Self {
            id,
            jurisdictions: coverage::UNITED_KINGDOM,
            requires: Requirements::coordinates(),
            ttl: Duration::from_secs(3600),
            timeout: Duration::from_secs(5),
            attributions: Vec::new(),
            behaviour,
            stand_in: None,
            calls: Arc::default(),
        }
    }

    fn answering(id: SourceId, cards: &[(&str, Rating)]) -> Self {
        Self::new(
            id,
            Behaviour::Answer(cards.iter().map(|&(id, r)| answer(id, r)).collect()),
        )
    }

    fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }

    fn stand_in_id(&self) -> String {
        self.stand_in
            .map_or_else(|| stand_in_id(self.id), str::to_owned)
    }

    fn source_ref(&self) -> SourceRef {
        SourceRef::new(self.id, "fake", "https://example.org/", OGL_V3)
    }
}

fn stand_in_id(source: SourceId) -> String {
    format!("{}.main", source.as_str().to_lowercase().replace('_', "-"))
}

impl Source for Fake {
    type Payload = Vec<Answer>;

    fn id(&self) -> SourceId {
        self.id
    }

    fn jurisdictions(&self) -> &'static [Country] {
        self.jurisdictions
    }

    fn requires(&self) -> Requirements {
        self.requires.clone()
    }

    fn ttl(&self) -> Duration {
        self.ttl
    }

    fn timeout(&self) -> Duration {
        self.timeout
    }

    fn breakers(&self) -> Vec<BreakerState> {
        Vec::new()
    }

    fn stand_in(&self) -> StandIn {
        StandIn::new(
            self.stand_in_id().parse().unwrap(),
            Category::Neighbourhood,
            "Fake",
            self.source_ref(),
        )
    }

    fn attributions(&self) -> Vec<Attribution> {
        self.attributions.clone()
    }

    async fn fetch(&self, _ctx: &ReportContext, fx: &Fetcher) -> Result<Vec<Answer>, SourceError> {
        let call = self.calls.fetch_add(1, Ordering::SeqCst);
        match &self.behaviour {
            Behaviour::Answer(answers) => {
                let answers = answers.clone();
                fx.cached(
                    "key",
                    move |_deadline| async move { Ok(Fetched::new(answers)) },
                )
                .await
            }
            Behaviour::AnswerOnce(answers) => {
                let answers = answers.clone();
                fx.cached("key", move |_deadline| async move {
                    if call == 0 {
                        Ok(Fetched::new(answers))
                    } else {
                        Err(UpstreamError::Status {
                            status: StatusCode::SERVICE_UNAVAILABLE,
                        }
                        .into())
                    }
                })
                .await
            }
            Behaviour::AnswerThenHang(answers) => {
                let answers = answers.clone();
                fx.cached("key", move |deadline| async move {
                    if call == 0 {
                        Ok(Fetched::new(answers))
                    } else {
                        tokio::time::sleep_until(deadline).await;
                        Err(UpstreamError::Timeout.into())
                    }
                })
                .await
            }
            Behaviour::Incomplete(answers) => {
                fx.mark_incomplete();
                let answers = answers.clone();
                fx.cached(
                    "key",
                    move |_deadline| async move { Ok(Fetched::new(answers)) },
                )
                .await
            }
            Behaviour::WithSideRead(answers) => {
                let (side, _retrieval) = fx
                    .cached_with_retrieval("side", Duration::ZERO, move |_| async move {
                        if call == 0 {
                            Ok(Fetched::new(1_u8))
                        } else {
                            Err(UpstreamError::Timeout.into())
                        }
                    })
                    .await?;
                assert_eq!(side, 1);
                let answers = answers.clone();
                fx.cached_for("key", Duration::ZERO, move |_| async move {
                    Ok(Fetched::new(answers))
                })
                .await
            }
            Behaviour::SlowUpstream(takes, answers) => {
                let (takes, answers) = (*takes, answers.clone());
                fx.cached("key", move |deadline| async move {
                    if Instant::now() + takes > deadline {
                        tokio::time::sleep_until(deadline).await;
                        return Err(UpstreamError::Timeout.into());
                    }
                    tokio::time::sleep(takes).await;
                    Ok(Fetched::new(answers))
                })
                .await
            }
            Behaviour::Sleep(duration, probe) => {
                let _guard = DropGuard(Arc::clone(probe));
                tokio::time::sleep(*duration).await;
                probe.completed.store(true, Ordering::SeqCst);
                Ok(vec![answer(&self.stand_in_id(), Rating::Info)])
            }
            Behaviour::Bulk(answers, retrieval) => {
                if let Some(retrieval) = retrieval {
                    fx.record(*retrieval);
                }
                Ok(answers.clone())
            }
            Behaviour::Fail(error) => Err(error().into()),
            Behaviour::PanicInFetch => panic!("fake source panicked in fetch"),
            Behaviour::PanicInClassify => Ok(vec![answer(&self.stand_in_id(), Rating::Info)]),
            Behaviour::Empty => Ok(Vec::new()),
        }
    }

    fn classify(
        &self,
        _ctx: &ReportContext,
        answers: Vec<Answer>,
        _retrieval: &Retrieval,
    ) -> Vec<CatchCard> {
        assert!(
            !matches!(self.behaviour, Behaviour::PanicInClassify),
            "fake source panicked in classify"
        );
        answers
            .into_iter()
            .map(|answer| {
                let rating = match answer.rating {
                    0 => Rating::Red,
                    1 => Rating::Amber,
                    2 => Rating::Info,
                    3 => Rating::Clear,
                    // A card the source itself marks unavailable, beside
                    // its others, as flood risk does for one failed layer.
                    _ => {
                        return CatchCard::unavailable(
                            answer.id.parse::<CardId>().unwrap(),
                            Category::Neighbourhood,
                            UnavailableReason::Timeout,
                            self.source_ref(),
                            "Fake",
                            "One part of the fake failed.",
                        );
                    }
                };
                // A careless source: wrong retrieval time, freshness left
                // live. The engine must restamp both.
                let provenance = Provenance::new(
                    self.source_ref(),
                    MatchType::ContainedInPolygon,
                    OffsetDateTime::UNIX_EPOCH,
                );
                CatchCard::rated(
                    answer.id.parse::<CardId>().unwrap(),
                    Category::Neighbourhood,
                    rating,
                    provenance,
                    "Fake",
                    "A fake finding.",
                )
            })
            .collect()
    }
}

fn context(country: Country) -> ReportContext {
    ReportContext::new(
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
        country,
    )
}

fn engine(sources: impl IntoIterator<Item = Fake>) -> Engine {
    builder(sources).build().unwrap()
}

fn builder(sources: impl IntoIterator<Item = Fake>) -> EngineBuilder {
    sources.into_iter().fold(
        Engine::builder(Cache::builder().build()).deadline(DEADLINE),
        EngineBuilder::source,
    )
}

/// The report, and how long it took in (paused) time.
async fn timed_report(engine: &Engine, ctx: ReportContext) -> (PropertyReport, Duration) {
    let start = Instant::now();
    let report = engine.report(ctx).await;
    (report, start.elapsed())
}

fn card<'a>(report: &'a PropertyReport, id: &str) -> &'a CatchCard {
    report
        .cards
        .iter()
        .find(|card| card.id().as_str() == id)
        .unwrap_or_else(|| panic!("no card {id} in {:#?}", report.cards))
}

fn reason(report: &PropertyReport, source: SourceId) -> Option<UnavailableReason> {
    card(report, &stand_in_id(source)).unavailable_reason()
}

fn sleeper(id: SourceId, duration: Duration) -> (Fake, Arc<Probe>) {
    let probe = Arc::new(Probe::default());
    (
        Fake::new(id, Behaviour::Sleep(duration, Arc::clone(&probe))),
        probe,
    )
}

#[tokio::test(start_paused = true)]
async fn fast_sources_do_not_wait_for_the_deadline() {
    let engine = engine([
        Fake::answering(SourceId::PlanningData, &[("planning.main", Rating::Red)]),
        Fake::answering(SourceId::PoliceUk, &[("police-uk.main", Rating::Clear)]),
    ]);

    let (report, elapsed) = timed_report(&engine, context(Country::England)).await;

    assert_eq!(elapsed, Duration::ZERO);
    let ids: Vec<_> = report.cards.iter().map(|c| c.id().as_str()).collect();
    assert_eq!(ids, ["planning.main", "police-uk.main"]);
    assert_eq!(report.summary.red, 1);
    assert_eq!(report.summary.clear, 1);
    assert_eq!(report.jurisdiction.country, Country::England);
    assert_eq!(report.jurisdiction.banner_message, None);
}

#[tokio::test(start_paused = true)]
async fn a_source_past_the_deadline_is_cancelled_and_times_out() {
    let (mut slow, probe) = sleeper(SourceId::PoliceUk, Duration::from_secs(60));
    slow.timeout = Duration::from_secs(120);
    let engine = engine([
        slow,
        Fake::answering(SourceId::PlanningData, &[("planning.main", Rating::Amber)]),
    ]);

    let (report, elapsed) = timed_report(&engine, context(Country::England)).await;

    assert_eq!(elapsed, DEADLINE);
    assert_eq!(
        reason(&report, SourceId::PoliceUk),
        Some(UnavailableReason::Timeout)
    );
    assert_eq!(card(&report, "planning.main").severity(), Severity::Amber);
    probe.wait_dropped().await;
    assert!(probe.cancelled());
}

#[tokio::test(start_paused = true)]
async fn a_source_past_its_own_timeout_is_cancelled_before_the_deadline() {
    let (mut slow, probe) = sleeper(SourceId::PoliceUk, Duration::from_secs(3));
    slow.timeout = Duration::from_secs(1);
    let engine = engine([
        slow,
        Fake::answering(SourceId::PlanningData, &[("planning.main", Rating::Amber)]),
    ]);

    let (report, elapsed) = timed_report(&engine, context(Country::England)).await;

    // It ignored its 1 s deadline, so it is cancelled a grace period later.
    assert_eq!(elapsed, Duration::from_secs(1) + DEFAULT_GRACE);
    assert_eq!(
        reason(&report, SourceId::PoliceUk),
        Some(UnavailableReason::Timeout)
    );
    assert!(probe.cancelled());
}

#[tokio::test(start_paused = true)]
async fn a_slow_source_inside_the_deadline_still_answers() {
    let (slow, probe) = sleeper(SourceId::PoliceUk, Duration::from_secs(4));
    let engine = engine([slow]);

    let (report, elapsed) = timed_report(&engine, context(Country::England)).await;

    assert_eq!(elapsed, Duration::from_secs(4));
    assert_eq!(card(&report, "police-uk.main").severity(), Severity::Info);
    assert!(probe.completed.load(Ordering::SeqCst));
}

#[tokio::test(start_paused = true)]
async fn failing_sources_show_their_reason() {
    let engine = engine([
        Fake::new(
            SourceId::PoliceUk,
            Behaviour::Fail(|| UpstreamError::Status {
                status: StatusCode::SERVICE_UNAVAILABLE,
            }),
        ),
        Fake::new(
            SourceId::Planit,
            Behaviour::Fail(|| UpstreamError::RateLimited { retry_after: None }),
        ),
        Fake::new(SourceId::Epc, Behaviour::Fail(|| UpstreamError::Timeout)),
        Fake::answering(SourceId::PlanningData, &[("planning.main", Rating::Clear)]),
    ]);

    let (report, elapsed) = timed_report(&engine, context(Country::England)).await;

    assert_eq!(elapsed, Duration::ZERO);
    assert_eq!(
        reason(&report, SourceId::PoliceUk),
        Some(UnavailableReason::UpstreamError)
    );
    assert_eq!(
        reason(&report, SourceId::Planit),
        Some(UnavailableReason::RateLimited)
    );
    assert_eq!(
        reason(&report, SourceId::Epc),
        Some(UnavailableReason::Timeout)
    );
    assert_eq!(card(&report, "planning.main").severity(), Severity::Clear);
    assert_eq!(report.summary.unavailable, 3);
    let failed = card(&report, "police-uk.main");
    assert_eq!(failed.title(), "Fake");
    assert_ne!(failed.summary(), "");
}

#[tokio::test(start_paused = true)]
async fn a_panicking_source_is_an_upstream_error() {
    let engine = engine([
        Fake::new(SourceId::PoliceUk, Behaviour::PanicInFetch),
        Fake::new(SourceId::Epc, Behaviour::PanicInClassify),
        Fake::answering(SourceId::PlanningData, &[("planning.main", Rating::Red)]),
    ]);

    let (report, _) = timed_report(&engine, context(Country::England)).await;

    assert_eq!(
        reason(&report, SourceId::PoliceUk),
        Some(UnavailableReason::UpstreamError)
    );
    assert_eq!(
        reason(&report, SourceId::Epc),
        Some(UnavailableReason::UpstreamError)
    );
    assert_eq!(card(&report, "planning.main").severity(), Severity::Red);
}

#[tokio::test(start_paused = true)]
async fn a_source_with_no_cards_is_an_upstream_error_not_a_silent_green() {
    let engine = engine([Fake::new(SourceId::PoliceUk, Behaviour::Empty)]);

    let (report, _) = timed_report(&engine, context(Country::England)).await;

    assert_eq!(report.cards.len(), 1);
    assert_eq!(
        reason(&report, SourceId::PoliceUk),
        Some(UnavailableReason::UpstreamError)
    );
}

#[tokio::test(start_paused = true)]
async fn an_unconfigured_source_is_never_called() {
    let mut epc = Fake::answering(SourceId::Epc, &[("epc.main", Rating::Amber)]);
    epc.requires = Requirements::coordinates().key("UNDERCROFT_EPC_TOKEN", false);
    let engine = engine([epc.clone()]);

    let (report, _) = timed_report(&engine, context(Country::England)).await;

    assert_eq!(
        reason(&report, SourceId::Epc),
        Some(UnavailableReason::NotConfigured)
    );
    assert_eq!(epc.calls(), 0);
}

#[tokio::test(start_paused = true)]
async fn a_source_needing_a_uprn_runs_only_with_one() {
    let mut epc = Fake::answering(SourceId::Epc, &[("epc.main", Rating::Amber)]);
    epc.requires = Requirements::coordinates().uprn();
    let engine = engine([epc.clone()]);

    let (report, _) = timed_report(&engine, context(Country::England)).await;
    assert_eq!(
        reason(&report, SourceId::Epc),
        Some(UnavailableReason::NoPropertyMatch)
    );
    let summary = card(&report, &stand_in_id(SourceId::Epc)).summary();
    assert!(summary.contains("Choose the address"), "{summary}");
    assert_eq!(epc.calls(), 0);

    // A UPRN was asked for but not used: the card says why, not "choose".
    let mut ctx = context(Country::England);
    ctx.precision_note = Some(PrecisionNote {
        reason: PrecisionFallback::UprnNotInPostcode,
        message: "This UPRN is not in this postcode.".to_owned(),
    });
    let (report, _) = timed_report(&engine, ctx).await;
    let summary = card(&report, &stand_in_id(SourceId::Epc)).summary();
    assert!(!summary.contains("Choose"), "{summary}");
    assert!(
        summary.contains("could not be tied to this postcode"),
        "{summary}"
    );
    assert_eq!(epc.calls(), 0);

    let mut ctx = context(Country::England);
    ctx.uprn = Some("100120991537".parse().unwrap());
    ctx.precision = Precision::BuildingUprn;
    let (report, _) = timed_report(&engine, ctx).await;
    assert_eq!(card(&report, "epc.main").severity(), Severity::Amber);
    assert_eq!(epc.calls(), 1);
}

#[tokio::test(start_paused = true)]
async fn a_source_out_of_jurisdiction_is_never_called() {
    let mut planning = Fake::answering(SourceId::PlanningData, &[("planning.main", Rating::Red)]);
    planning.jurisdictions = coverage::ENGLAND;
    let mut police = Fake::answering(SourceId::PoliceUk, &[("police-uk.main", Rating::Info)]);
    police.jurisdictions = coverage::ENGLAND_WALES_AND_NI;
    let ofcom = Fake::answering(
        SourceId::OfcomBroadband,
        &[("ofcom-broadband.main", Rating::Clear)],
    );
    let engine = engine([planning.clone(), police.clone(), ofcom]);

    let (report, _) = timed_report(&engine, context(Country::Scotland)).await;

    assert_eq!(
        reason(&report, SourceId::PlanningData),
        Some(UnavailableReason::OutOfJurisdiction)
    );
    assert_eq!(
        reason(&report, SourceId::PoliceUk),
        Some(UnavailableReason::OutOfJurisdiction)
    );
    assert!(
        card(&report, "planning-data.main")
            .summary()
            .contains("Scotland")
    );
    assert_eq!(
        card(&report, "ofcom-broadband.main").severity(),
        Severity::Clear
    );
    assert_eq!((planning.calls(), police.calls()), (0, 0));
    assert_eq!(report.jurisdiction.country, Country::Scotland);
    assert_eq!(
        report.jurisdiction.unsupported_sources,
        [SourceId::PlanningData, SourceId::PoliceUk]
    );
    assert!(
        report
            .jurisdiction
            .banner_message
            .unwrap()
            .contains("Scotland")
    );
}

#[tokio::test(start_paused = true)]
async fn the_report_completes_by_the_deadline_whatever_the_sources_do() {
    let (stuck, stuck_probe) = sleeper(SourceId::PoliceUk, Duration::from_secs(3600));
    let (mut slow, slow_probe) = sleeper(SourceId::Planit, Duration::from_secs(10));
    slow.timeout = Duration::from_secs(30);
    let mut unconfigured = Fake::answering(SourceId::Epc, &[("epc.main", Rating::Red)]);
    unconfigured.requires = Requirements::coordinates().key("UNDERCROFT_EPC_TOKEN", false);
    let mut foreign = Fake::answering(SourceId::PlanningData, &[("planning.main", Rating::Red)]);
    foreign.jurisdictions = coverage::ENGLAND;
    let engine = engine([
        stuck,
        slow,
        unconfigured,
        foreign,
        Fake::new(SourceId::OfcomBroadband, Behaviour::PanicInFetch),
        Fake::new(
            SourceId::HmlrPricePaid,
            Behaviour::Fail(|| UpstreamError::CircuitOpen),
        ),
        Fake::answering(SourceId::EaFloodRisk, &[("flood.zone", Rating::Amber)]),
    ]);

    let (report, elapsed) = timed_report(&engine, context(Country::Wales)).await;

    assert!(elapsed <= DEADLINE, "{elapsed:?}");
    assert_eq!(report.cards.len(), 7, "every source has a card");
    let reasons: Vec<_> = report
        .cards
        .iter()
        .map(|c| (c.source().id, c.unavailable_reason()))
        .collect();
    assert_eq!(
        reasons,
        [
            (SourceId::EaFloodRisk, None),
            (SourceId::Epc, Some(UnavailableReason::NotConfigured)),
            (
                SourceId::HmlrPricePaid,
                Some(UnavailableReason::UpstreamError)
            ),
            (
                SourceId::OfcomBroadband,
                Some(UnavailableReason::UpstreamError)
            ),
            (SourceId::Planit, Some(UnavailableReason::Timeout)),
            (
                SourceId::PlanningData,
                Some(UnavailableReason::OutOfJurisdiction)
            ),
            (SourceId::PoliceUk, Some(UnavailableReason::Timeout)),
        ]
    );
    stuck_probe.wait_dropped().await;
    slow_probe.wait_dropped().await;
    assert!(stuck_probe.cancelled() && slow_probe.cancelled());
}

#[tokio::test(start_paused = true)]
async fn dropping_the_report_cancels_its_sources() {
    let (slow, probe) = sleeper(SourceId::PoliceUk, Duration::from_secs(60));
    let engine = engine([slow]);

    let report = tokio::spawn({
        let engine = engine.clone();
        async move { engine.report(context(Country::England)).await }
    });
    tokio::time::sleep(Duration::from_secs(1)).await;
    report.abort();

    probe.wait_dropped().await;
    assert!(probe.cancelled());
}

#[tokio::test(start_paused = true)]
async fn report_until_honours_a_deadline_already_part_spent() {
    let (slow, _probe) = sleeper(SourceId::PoliceUk, Duration::from_secs(4));
    let engine = engine([slow]);

    let start = Instant::now();
    let report = engine
        .report_until(context(Country::England), start + Duration::from_secs(2))
        .await;

    assert_eq!(start.elapsed(), Duration::from_secs(2));
    assert_eq!(
        reason(&report, SourceId::PoliceUk),
        Some(UnavailableReason::Timeout)
    );
}

#[tokio::test(start_paused = true)]
async fn a_slow_upstream_warms_the_cache_for_the_next_report() {
    // The upstream takes 3 s and the source may take 5 s, but this report has
    // only 2 s left.
    let police = Fake::new(
        SourceId::PoliceUk,
        Behaviour::SlowUpstream(
            Duration::from_secs(3),
            vec![answer("police-uk.main", Rating::Amber)],
        ),
    );
    let engine = engine([police.clone()]);

    let start = Instant::now();
    let first = engine
        .report_until(context(Country::England), start + Duration::from_secs(2))
        .await;
    assert_eq!(
        reason(&first, SourceId::PoliceUk),
        Some(UnavailableReason::Timeout)
    );

    // The fetch finished after the first report gave up, and was cached.
    tokio::time::sleep(Duration::from_secs(2)).await;
    let (second, took) = timed_report(&engine, context(Country::England)).await;
    assert_eq!(took, Duration::ZERO);
    let card = card(&second, "police-uk.main");
    assert_eq!(card.severity(), Severity::Amber);
    assert_eq!(card.provenance().unwrap().freshness, Freshness::Cached);
}

#[tokio::test(start_paused = true)]
async fn a_fetch_slower_than_the_source_timeout_still_lands_for_the_next_report() {
    // The source gives up after its 5 s timeout, but the fetch takes 8 s:
    // within the flight's own budget, so it lands in the cache.
    let police = Fake::new(
        SourceId::PoliceUk,
        Behaviour::SlowUpstream(
            Duration::from_secs(8),
            vec![answer("police-uk.main", Rating::Amber)],
        ),
    );
    let engine = builder([police])
        .deadline(Duration::from_secs(6))
        .flight_timeout(Duration::from_secs(10))
        .build()
        .unwrap();

    let (first, took) = timed_report(&engine, context(Country::England)).await;
    assert_eq!(took, Duration::from_secs(5));
    assert_eq!(
        reason(&first, SourceId::PoliceUk),
        Some(UnavailableReason::Timeout)
    );

    tokio::time::sleep(Duration::from_secs(4)).await;
    let (second, took) = timed_report(&engine, context(Country::England)).await;
    assert_eq!(took, Duration::ZERO);
    assert_eq!(card(&second, "police-uk.main").severity(), Severity::Amber);
}

#[tokio::test(start_paused = true)]
async fn a_flight_is_still_bounded_by_its_own_budget() {
    let police = Fake::new(
        SourceId::PoliceUk,
        Behaviour::SlowUpstream(
            Duration::from_secs(8),
            vec![answer("police-uk.main", Rating::Amber)],
        ),
    );
    let engine = builder([police])
        .flight_timeout(Duration::from_secs(7))
        .build()
        .unwrap();

    engine.report(context(Country::England)).await;
    tokio::time::sleep(Duration::from_secs(10)).await;
    let second = engine.report(context(Country::England)).await;

    assert_eq!(
        reason(&second, SourceId::PoliceUk),
        Some(UnavailableReason::Timeout),
        "the 8 s fetch ran out of its 7 s budget and was not cached"
    );
}

#[tokio::test(start_paused = true)]
async fn a_report_with_time_left_is_not_failed_by_a_flight_from_one_without() {
    let police = Fake::new(
        SourceId::PoliceUk,
        Behaviour::SlowUpstream(
            Duration::from_secs(3),
            vec![answer("police-uk.main", Rating::Amber)],
        ),
    );
    let engine = engine([police]);

    // A report with 1 s left starts the flight; one with the full 6 s joins
    // it. The flight has its own budget, so the second report gets the answer
    // rather than the first report's timeout.
    let start = Instant::now();
    let (hurried, patient) = tokio::join!(
        engine.report_until(context(Country::England), start + Duration::from_secs(1)),
        async {
            tokio::task::yield_now().await;
            engine.report(context(Country::England)).await
        },
    );
    assert_eq!(
        reason(&hurried, SourceId::PoliceUk),
        Some(UnavailableReason::Timeout)
    );
    let card = card(&patient, "police-uk.main");
    assert_eq!(card.severity(), Severity::Amber);
    assert_eq!(card.provenance().unwrap().freshness, Freshness::Live);
    assert_eq!(start.elapsed(), Duration::from_secs(3));
}

#[tokio::test(start_paused = true)]
async fn the_engine_stamps_freshness_from_the_cache() {
    let police = Fake::answering(SourceId::PoliceUk, &[("police-uk.main", Rating::Info)]);
    let engine = engine([police.clone()]);

    let (first, _) = timed_report(&engine, context(Country::England)).await;
    let live = card(&first, "police-uk.main").provenance().unwrap().clone();
    assert_eq!(live.freshness, Freshness::Live);
    assert_ne!(live.retrieved_at, OffsetDateTime::UNIX_EPOCH, "restamped");

    let (second, _) = timed_report(&engine, context(Country::England)).await;
    let cached = card(&second, "police-uk.main").provenance().unwrap();
    assert_eq!(cached.freshness, Freshness::Cached);
    assert_eq!(cached.retrieved_at, live.retrieved_at);
    assert_eq!(police.calls(), 2, "fetch ran, the upstream did not");
}

#[tokio::test(start_paused = true)]
async fn the_engine_stamps_stale_data_after_an_upstream_failure() {
    let mut police = Fake::new(
        SourceId::PoliceUk,
        Behaviour::AnswerOnce(vec![answer("police-uk.main", Rating::Amber)]),
    );
    police.ttl = Duration::ZERO;
    let engine = engine([police]);

    let (first, _) = timed_report(&engine, context(Country::England)).await;
    let live = card(&first, "police-uk.main").provenance().unwrap().clone();

    let (second, _) = timed_report(&engine, context(Country::England)).await;
    let stale = card(&second, "police-uk.main");
    assert_eq!(stale.severity(), Severity::Amber);
    let provenance = stale.provenance().unwrap();
    assert_eq!(provenance.freshness, Freshness::Stale);
    assert_eq!(provenance.retrieved_at, live.retrieved_at);
}

#[tokio::test(start_paused = true)]
async fn a_read_with_its_own_retrieval_is_not_stamped_on_the_cards() {
    let flood = Fake::new(
        SourceId::EaFloodWarnings,
        Behaviour::WithSideRead(vec![answer("ea-flood-warnings.main", Rating::Info)]),
    );
    let engine = engine([flood]);

    timed_report(&engine, context(Country::England)).await;
    let (second, _) = timed_report(&engine, context(Country::England)).await;

    // The side read was served stale the second time; the card is dated by
    // the recorded read alone, which was fetched live.
    let provenance = card(&second, "ea-flood-warnings.main")
        .provenance()
        .unwrap();
    assert_eq!(provenance.freshness, Freshness::Live);
}

#[tokio::test(start_paused = true)]
async fn a_source_that_records_nothing_keeps_its_own_provenance() {
    let radon = Fake::new(
        SourceId::Radon,
        Behaviour::Bulk(vec![answer("radon.potential", Rating::Amber)], None),
    );
    let engine = engine([radon]);

    let (report, _) = timed_report(&engine, context(Country::England)).await;

    // The fake's classify set these; nothing overwrote them with "live, now".
    let provenance = card(&report, "radon.potential").provenance().unwrap();
    assert_eq!(provenance.retrieved_at, OffsetDateTime::UNIX_EPOCH);
    assert_eq!(provenance.freshness, Freshness::Live);
    assert_eq!(provenance.data_as_of, None);
}

#[tokio::test(start_paused = true)]
async fn a_recorded_retrieval_is_stamped_on_the_cards() {
    let loaded = Retrieval {
        retrieved_at: datetime!(2026-11-02 03:00 UTC),
        freshness: Freshness::Cached,
        data_as_of: Some(date!(2026 - 10 - 01)),
    };
    let radon = Fake::new(
        SourceId::Radon,
        Behaviour::Bulk(vec![answer("radon.potential", Rating::Amber)], Some(loaded)),
    );
    let engine = engine([radon]);

    let (report, _) = timed_report(&engine, context(Country::England)).await;

    let provenance = card(&report, "radon.potential").provenance().unwrap();
    assert_eq!(provenance.retrieved_at, loaded.retrieved_at);
    assert_eq!(provenance.freshness, Freshness::Cached);
    assert_eq!(provenance.data_as_of, loaded.data_as_of);
}

#[tokio::test(start_paused = true)]
async fn stale_data_is_served_when_the_upstream_hangs_to_the_deadline() {
    let mut police = Fake::new(
        SourceId::PoliceUk,
        Behaviour::AnswerThenHang(vec![answer("police-uk.main", Rating::Amber)]),
    );
    police.ttl = Duration::ZERO;
    // Its own timeout is past the report deadline, so the report deadline
    // (less the grace period) is what bounds the upstream.
    police.timeout = Duration::from_secs(30);
    let engine = engine([police]);

    let (first, _) = timed_report(&engine, context(Country::England)).await;
    let live = card(&first, "police-uk.main").provenance().unwrap().clone();

    let start = Instant::now();
    let second = engine
        .report_until(context(Country::England), start + DEADLINE)
        .await;
    assert_eq!(Some(start.elapsed()), DEADLINE.checked_sub(DEFAULT_GRACE));
    let stale = card(&second, "police-uk.main");
    assert_eq!(stale.severity(), Severity::Amber);
    let provenance = stale.provenance().unwrap();
    assert_eq!(provenance.freshness, Freshness::Stale);
    assert_eq!(provenance.retrieved_at, live.retrieved_at);
}

#[tokio::test(start_paused = true)]
async fn duplicate_card_ids_keep_the_most_severe_card() {
    let engine = engine([
        Fake::answering(
            SourceId::EaFloodRisk,
            &[
                ("flood.zone", Rating::Clear),
                ("flood.surface", Rating::Info),
            ],
        ),
        Fake::answering(SourceId::NrwFlood, &[("flood.zone", Rating::Red)]),
        Fake::answering(SourceId::SepaFlood, &[("flood.zone", Rating::Red)]),
    ]);

    let (errors, _guard) = ErrorCounter::install();
    let (report, _) = timed_report(&engine, context(Country::England)).await;
    assert_eq!(errors.count(), 2, "both dropped duplicates are logged");

    let cards: Vec<_> = report
        .cards
        .iter()
        .map(|c| (c.id().as_str(), c.severity(), c.source().id))
        .collect();
    assert_eq!(
        cards,
        [
            ("flood.zone", Severity::Red, SourceId::NrwFlood),
            ("flood.surface", Severity::Info, SourceId::EaFloodRisk),
        ]
    );
    assert_eq!(report.summary.red, 1);
    assert_eq!(report.summary.clear, 0);
}

/// EA, NRW and SEPA, one per nation, all standing in for `flood.zone`.
fn flood_sources(nrw: Fake) -> [Fake; 3] {
    let mut ea = Fake::answering(SourceId::EaFloodRisk, &[("flood.zone", Rating::Amber)]);
    ea.jurisdictions = coverage::ENGLAND;
    ea.stand_in = Some("flood.zone");
    let mut nrw = nrw;
    nrw.jurisdictions = coverage::WALES;
    nrw.stand_in = Some("flood.zone");
    let mut sepa = Fake::answering(SourceId::SepaFlood, &[("flood.zone", Rating::Clear)]);
    sepa.jurisdictions = coverage::SCOTLAND;
    sepa.stand_in = Some("flood.zone");
    [ea, nrw, sepa]
}

fn flood_zone_cards(report: &PropertyReport) -> Vec<(SourceId, Option<UnavailableReason>)> {
    report
        .cards
        .iter()
        .filter(|card| card.id().as_str() == "flood.zone")
        .map(|card| (card.source().id, card.unavailable_reason()))
        .collect()
}

#[tokio::test(start_paused = true)]
async fn a_failing_covering_source_is_not_hidden_by_foreign_stand_ins() {
    let (mut nrw, _probe) = sleeper(SourceId::NrwFlood, Duration::from_secs(60));
    nrw.timeout = Duration::from_secs(1);
    let engine = engine(flood_sources(nrw));

    let (errors, _guard) = ErrorCounter::install();
    let (report, _) = timed_report(&engine, context(Country::Wales)).await;

    assert_eq!(
        flood_zone_cards(&report),
        [(SourceId::NrwFlood, Some(UnavailableReason::Timeout))]
    );
    assert_eq!(report.cards.len(), 1);
    assert_eq!(errors.count(), 0);
}

#[tokio::test(start_paused = true)]
async fn foreign_stand_ins_are_dropped_silently_where_a_source_answers() {
    let nrw = Fake::answering(SourceId::NrwFlood, &[("flood.zone", Rating::Red)]);
    let engine = engine(flood_sources(nrw));

    let (errors, _guard) = ErrorCounter::install();
    let (report, _) = timed_report(&engine, context(Country::England)).await;

    assert_eq!(flood_zone_cards(&report), [(SourceId::EaFloodRisk, None)]);
    assert_eq!(card(&report, "flood.zone").severity(), Severity::Amber);
    assert_eq!(report.cards.len(), 1);
    assert_eq!(errors.count(), 0);
}

#[tokio::test(start_paused = true)]
async fn with_no_covering_source_one_out_of_jurisdiction_card_is_shown() {
    let nrw = Fake::answering(SourceId::NrwFlood, &[("flood.zone", Rating::Red)]);
    let engine = engine(flood_sources(nrw));

    let (errors, _guard) = ErrorCounter::install();
    let (report, _) = timed_report(&engine, context(Country::NorthernIreland)).await;

    assert_eq!(
        flood_zone_cards(&report),
        [(
            SourceId::EaFloodRisk,
            Some(UnavailableReason::OutOfJurisdiction)
        )]
    );
    assert_eq!(report.summary.unavailable, 1);
    assert_eq!(errors.count(), 0);
}

#[tokio::test(start_paused = true)]
async fn attributions_follow_the_sources_that_answered() {
    let ea = Attribution {
        text: "© Environment Agency copyright and/or database right 2026.".to_owned(),
        url: None,
    };
    let os = Attribution {
        text: "Contains OS data © Crown copyright and database right 2026".to_owned(),
        url: None,
    };
    let mut flood = Fake::answering(SourceId::EaFloodRisk, &[("flood.zone", Rating::Amber)]);
    flood.attributions = vec![ea.clone(), os.clone()];
    let mut down = Fake::new(SourceId::Epc, Behaviour::Fail(|| UpstreamError::Timeout));
    down.attributions = vec![Attribution {
        text: "never shown".to_owned(),
        url: None,
    }];
    let engine = engine([flood, down]);
    let mut ctx = context(Country::England);
    ctx.attributions = vec![os.clone()];

    let (report, _) = timed_report(&engine, ctx).await;

    assert_eq!(report.attributions, [os, ea]);
}

/// A source whose stand-in card names another source.
struct Mislabelled;
impl Source for Mislabelled {
    type Payload = ();
    fn id(&self) -> SourceId {
        SourceId::PoliceUk
    }
    fn jurisdictions(&self) -> &'static [Country] {
        coverage::UNITED_KINGDOM
    }
    fn ttl(&self) -> Duration {
        Duration::ZERO
    }
    fn timeout(&self) -> Duration {
        Duration::ZERO
    }
    fn breakers(&self) -> Vec<BreakerState> {
        Vec::new()
    }
    fn stand_in(&self) -> StandIn {
        StandIn::new(
            CardId::from_static("crime.street"),
            Category::Neighbourhood,
            "Crime",
            SourceRef::new(SourceId::Epc, "", "", OGL_V3),
        )
    }
    fn fetch(
        &self,
        _: &ReportContext,
        _: &Fetcher,
    ) -> impl Future<Output = Result<(), SourceError>> + Send {
        std::future::ready(Ok(()))
    }
    fn classify(&self, _: &ReportContext, (): (), _: &Retrieval) -> Vec<CatchCard> {
        Vec::new()
    }
}

#[test]
fn the_builder_rejects_shared_stand_ins_with_overlapping_coverage() {
    let nrw = Fake::answering(SourceId::NrwFlood, &[]);
    assert!(builder(flood_sources(nrw.clone())).build().is_ok());

    let [ea, mut nrw, sepa] = flood_sources(nrw);
    nrw.jurisdictions = coverage::ENGLAND_AND_WALES;
    assert_eq!(
        builder([ea, nrw, sepa]).build().unwrap_err(),
        EngineError::SharedStandIn {
            id: CardId::from_static("flood.zone"),
            first: SourceId::EaFloodRisk,
            second: SourceId::NrwFlood,
            country: Country::England,
        }
    );
}

#[test]
fn the_builder_rejects_sources_that_do_not_fit() {
    let police = Fake::answering(SourceId::PoliceUk, &[]);
    assert_eq!(
        builder([police.clone(), police]).build().unwrap_err(),
        EngineError::DuplicateSource(SourceId::PoliceUk)
    );

    assert_eq!(
        Engine::builder(Cache::builder().build())
            .source(Mislabelled)
            .build()
            .unwrap_err(),
        EngineError::StandInMismatch {
            registered: SourceId::PoliceUk,
            stand_in: SourceId::Epc,
        }
    );
}

// --- how long a report may be cached ----------------------------------------

async fn cache_for(engine: &Engine, ctx: ReportContext) -> Option<Duration> {
    let start = Instant::now();
    engine.run_until(ctx, start + DEADLINE).await.cache_for
}

#[tokio::test(start_paused = true)]
async fn a_report_is_cached_for_its_shortest_source_ttl() {
    let mut live = Fake::answering(
        SourceId::EaFloodWarnings,
        &[("ea-flood-warnings.main", Rating::Clear)],
    );
    live.ttl = Duration::from_mins(15);
    let mut crime = Fake::answering(SourceId::PoliceUk, &[("police-uk.main", Rating::Info)]);
    crime.ttl = Duration::from_hours(30 * 24);
    let both = engine([live, crime.clone()]);

    let ttl = cache_for(&both, context(Country::England)).await.unwrap();
    // The flood card was fetched a moment ago (wall clock), so it has just
    // under its 15 minutes left.
    assert!(
        ttl <= Duration::from_mins(15) && ttl > Duration::from_mins(14),
        "{ttl:?}"
    );

    // Alone, a long TTL is capped.
    assert_eq!(
        cache_for(&engine([crime]), context(Country::England)).await,
        Some(DEFAULT_MAX_REPORT_TTL)
    );
}

#[tokio::test(start_paused = true)]
async fn a_report_with_an_unavailable_card_from_an_ok_source_is_not_cached() {
    // The source answered Ok, but one of its own cards is UNAVAILABLE.
    let flood = Fake::answering(
        SourceId::EaFloodRisk,
        &[("ea-flood-risk.main", Rating::Red)],
    );
    let mut partial = flood.clone();
    partial.behaviour = Behaviour::Answer(vec![
        answer("ea-flood-risk.main", Rating::Red),
        Answer {
            id: "ea-flood-risk.surface".to_owned(),
            rating: 4,
        },
    ]);
    let engine = engine([partial]);

    let run = engine
        .run_until(context(Country::England), Instant::now() + DEADLINE)
        .await;
    assert_eq!(run.report.summary.unavailable, 1);
    assert_eq!(run.cache_for, None);
}

#[tokio::test(start_paused = true)]
async fn a_report_with_a_failed_source_is_not_cached() {
    let engine = engine([
        Fake::answering(
            SourceId::PlanningData,
            &[("planning-data.main", Rating::Clear)],
        ),
        Fake::new(
            SourceId::PoliceUk,
            Behaviour::Fail(|| UpstreamError::Timeout),
        ),
    ]);
    assert_eq!(cache_for(&engine, context(Country::England)).await, None);
}

#[tokio::test(start_paused = true)]
async fn out_of_jurisdiction_and_unconfigured_sources_do_not_stop_caching() {
    let mut english = Fake::answering(
        SourceId::PlanningData,
        &[("planning-data.main", Rating::Clear)],
    );
    english.jurisdictions = coverage::ENGLAND;
    let mut unconfigured = Fake::answering(SourceId::Epc, &[("epc.main", Rating::Clear)]);
    unconfigured.requires = Requirements::coordinates().key("UNDERCROFT_EPC_TOKEN", false);
    let mut crime = Fake::answering(SourceId::PoliceUk, &[("police-uk.main", Rating::Info)]);
    crime.ttl = Duration::from_hours(24);
    let engine = engine([english, unconfigured, crime]);

    assert_eq!(
        cache_for(&engine, context(Country::Wales)).await,
        Some(DEFAULT_MAX_REPORT_TTL)
    );
}

#[tokio::test(start_paused = true)]
async fn a_report_with_incomplete_or_stale_findings_is_not_cached() {
    let incomplete = Fake::new(
        SourceId::PoliceUk,
        Behaviour::Incomplete(vec![answer("police-uk.main", Rating::Info)]),
    );
    assert_eq!(
        cache_for(&engine([incomplete]), context(Country::England)).await,
        None
    );

    let mut flaky = Fake::new(
        SourceId::PoliceUk,
        Behaviour::AnswerOnce(vec![answer("police-uk.main", Rating::Info)]),
    );
    flaky.ttl = Duration::ZERO;
    let engine = engine([flaky]);
    cache_for(&engine, context(Country::England)).await;
    // The second time it is served stale.
    assert_eq!(cache_for(&engine, context(Country::England)).await, None);
}

#[tokio::test(start_paused = true)]
async fn a_report_on_a_stale_geocode_is_not_cached() {
    let engine = engine([Fake::answering(
        SourceId::PoliceUk,
        &[("police-uk.main", Rating::Info)],
    )]);
    let mut ctx = context(Country::England);
    ctx.geocode = Some(Retrieval {
        retrieved_at: OffsetDateTime::now_utc(),
        freshness: Freshness::Stale,
        data_as_of: None,
    });
    assert_eq!(cache_for(&engine, ctx).await, None);

    let mut ctx = context(Country::England);
    ctx.geocode = Some(Retrieval {
        freshness: Freshness::Cached,
        ..Retrieval::live_now()
    });
    assert!(cache_for(&engine, ctx).await.is_some());
}

#[test]
fn sources_are_listed_with_their_terms_and_the_worst_breaker() {
    use undercroft_core::CircuitState;
    use undercroft_engine::circuit;

    let mut police = Fake::answering(SourceId::PoliceUk, &[("police-uk.main", Rating::Info)]);
    police.jurisdictions = coverage::ENGLAND_WALES_AND_NI;
    police.ttl = Duration::from_hours(24);
    police.attributions = vec![Attribution {
        text: "data.police.uk".to_owned(),
        url: None,
    }];
    let engine = engine([police]);

    let sources = engine.sources();
    assert_eq!(sources.len(), 1);
    let info = &sources[0];
    assert_eq!(info.id, SourceId::PoliceUk);
    assert_eq!(info.name, "data.police.uk");
    assert_eq!(
        info.coverage,
        [Country::England, Country::Wales, Country::NorthernIreland]
    );
    assert_eq!(info.ttl_seconds, 24 * 3600);
    assert_eq!(info.licence, OGL_V3);
    assert_eq!(info.attributions.len(), 1);
    // The fake calls no upstream, so it has no breaker to show.
    assert_eq!(info.circuit, None);

    assert_eq!(
        circuit(&[
            BreakerState::Closed,
            BreakerState::Open,
            BreakerState::HalfOpen
        ]),
        Some(CircuitState::Open)
    );
    assert_eq!(
        circuit(&[BreakerState::Closed, BreakerState::HalfOpen]),
        Some(CircuitState::HalfOpen)
    );
    assert_eq!(circuit(&[BreakerState::Closed]), Some(CircuitState::Closed));
}

#[tokio::test]
async fn a_fetcher_outside_the_fan_out_shares_the_engines_cache() {
    let engine = engine([]);
    let calls = Arc::new(AtomicUsize::new(0));
    let deadline = Instant::now() + Duration::from_secs(5);
    for expected in [Freshness::Live, Freshness::Cached] {
        let fx = engine.fetcher(SourceId::Epc, Duration::from_secs(60), deadline);
        let counted = Arc::clone(&calls);
        let value: u32 = fx
            .cached("picker/key", move |_| async move {
                counted.fetch_add(1, Ordering::SeqCst);
                Ok(Fetched::new(7))
            })
            .await
            .unwrap();
        assert_eq!(value, 7);
        let recorded = fx.recorded().expect("the caller can read the retrieval");
        assert_eq!(recorded.freshness, expected);
    }
    assert_eq!(calls.load(Ordering::SeqCst), 1);
}

#[tokio::test(start_paused = true)]
async fn a_fetcher_outside_the_fan_out_keeps_the_grace_and_starts_nothing_late() {
    let engine = engine([]);
    let deadline = Instant::now() + Duration::from_secs(1);
    let fx = engine.fetcher(SourceId::Epc, Duration::from_secs(60), deadline);
    assert_eq!(fx.deadline(), deadline - DEFAULT_GRACE);

    // Past its deadline, a read neither waits nor starts an upstream fetch.
    tokio::time::sleep(Duration::from_secs(1)).await;
    let calls = Arc::new(AtomicUsize::new(0));
    let counted = Arc::clone(&calls);
    let late: Result<u32, _> = fx
        .cached("picker/late", move |_| async move {
            counted.fetch_add(1, Ordering::SeqCst);
            Ok(Fetched::new(7))
        })
        .await;
    assert_eq!(
        late.unwrap_err().unavailable_reason(),
        UnavailableReason::Timeout
    );
    tokio::time::sleep(Duration::from_secs(60)).await;
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    assert!(fx.recorded().is_none());
    assert!(!fx.is_incomplete());
}

type Series = (String, Vec<(String, String)>, u64);

/// Every series the recorder holds: name, labels, and the counter's value (a
/// histogram counts as the number of samples).
fn series(snapshotter: &metrics_util::debugging::Snapshotter) -> Vec<Series> {
    use metrics_util::debugging::DebugValue;
    snapshotter
        .snapshot()
        .into_vec()
        .into_iter()
        .map(|(key, _, _, value)| {
            let n = match value {
                DebugValue::Counter(n) => n,
                DebugValue::Histogram(samples) => samples.len() as u64,
                DebugValue::Gauge(_) => 0,
            };
            let mut labels: Vec<_> = key
                .key()
                .labels()
                .map(|l| (l.key().to_owned(), l.value().to_owned()))
                .collect();
            labels.sort();
            (key.key().name().to_owned(), labels, n)
        })
        .collect()
}

#[tokio::test(start_paused = true)]
async fn each_sources_outcome_is_counted_by_source_and_outcome_only() {
    let recorder = metrics_util::debugging::DebuggingRecorder::new();
    let snapshotter = recorder.snapshotter();
    let _guard = metrics::set_default_local_recorder(&recorder);
    let mut england_only =
        Fake::answering(SourceId::PlanningData, &[("planning.main", Rating::Red)]);
    england_only.jurisdictions = coverage::ENGLAND;
    let engine = engine([
        Fake::answering(SourceId::PoliceUk, &[("police-uk.main", Rating::Clear)]),
        Fake::new(SourceId::Epc, Behaviour::Fail(|| UpstreamError::Timeout)),
        Fake::new(SourceId::Planit, Behaviour::PanicInFetch),
        england_only,
    ]);

    let _ = timed_report(&engine, context(Country::Scotland)).await;

    let series = series(&snapshotter);
    let runs = |source: &str, outcome: &str| {
        series
            .iter()
            .find(|(name, labels, _)| {
                name == "undercroft_source_runs_total"
                    && *labels
                        == [
                            ("outcome".to_owned(), outcome.to_owned()),
                            ("source".to_owned(), source.to_owned()),
                        ]
            })
            .map(|(.., n)| *n)
    };
    assert_eq!(runs("POLICE_UK", "ok"), Some(1));
    assert_eq!(runs("EPC", "timeout"), Some(1));
    assert_eq!(runs("PLANIT", "upstream_error"), Some(1));
    assert_eq!(runs("PLANNING_DATA", "out_of_jurisdiction"), Some(1));
    let total = |name: &str| {
        series
            .iter()
            .filter(|(n, ..)| n == name)
            .map(|(.., n)| *n)
            .sum::<u64>()
    };
    assert_eq!(total("undercroft_reports_total"), 1);
    assert_eq!(total("undercroft_report_duration_seconds"), 1);
    // Only sources that ran to the end have a duration: not the one that was
    // skipped, nor the one that panicked.
    assert_eq!(total("undercroft_source_duration_seconds"), 2);
    // The cache's own series (other label keys) are checked in its tests.
    let engines = series.iter().filter(|(name, ..)| {
        name.starts_with("undercroft_source_") || name.starts_with("undercroft_report")
    });
    for (name, labels, _) in engines {
        for (key, value) in labels {
            assert!(
                matches!(key.as_str(), "source" | "outcome"),
                "{name}: {key}"
            );
            assert!(
                !value.contains("BA1") && !value.contains("51.38"),
                "{name}: {key}={value}"
            );
        }
    }
}

// --- streaming --------------------------------------------------------------

/// What a streaming run sent, in order, with when (in paused time).
async fn streamed(
    engine: &Engine,
    ctx: ReportContext,
) -> (undercroft_engine::Run, Vec<(CatchCard, Duration)>) {
    let start = Instant::now();
    let mut sent = Vec::new();
    let run = engine
        .run_streaming(ctx, Instant::now() + engine.deadline(), &mut |card| {
            sent.push((card.clone(), start.elapsed()));
        })
        .await;
    (run, sent)
}

/// The last card sent for each id, in the report's order.
fn last_sent(report: &PropertyReport, sent: &[(CatchCard, Duration)]) -> Vec<CatchCard> {
    report
        .cards
        .iter()
        .map(|card| {
            sent.iter()
                .rev()
                .find(|(sent, _)| sent.id() == card.id())
                .map_or_else(
                    || panic!("{} was never sent", card.id().as_str()),
                    |(sent, _)| sent.clone(),
                )
        })
        .collect()
}

#[tokio::test(start_paused = true)]
async fn a_streaming_run_sends_each_card_as_its_source_finishes() {
    let (slow, _probe) = sleeper(SourceId::PoliceUk, Duration::from_secs(2));
    let (mut late, late_probe) = sleeper(SourceId::CoalAuthority, Duration::from_secs(60));
    late.timeout = Duration::from_secs(120);
    let mut epc = Fake::answering(SourceId::Epc, &[("epc.main", Rating::Amber)]);
    epc.requires = Requirements::coordinates().key("UNDERCROFT_EPC_TOKEN", false);
    let mut welsh = Fake::answering(SourceId::NrwFlood, &[("nrw-flood.main", Rating::Red)]);
    welsh.jurisdictions = coverage::WALES;
    let engine = engine([
        slow,
        late,
        epc,
        welsh,
        Fake::answering(SourceId::PlanningData, &[("planning.main", Rating::Red)]),
    ]);

    let (run, sent) = streamed(&engine, context(Country::England)).await;

    let when = |id: &str| {
        sent.iter()
            .find(|(card, _)| card.id().as_str() == id)
            .map_or_else(|| panic!("{id} was never sent"), |(_, at)| *at)
    };
    // At once: the fast source and the unconfigured one's stand-in.
    assert_eq!(when("planning.main"), Duration::ZERO);
    assert_eq!(when("epc.main"), Duration::ZERO);
    // When it finished, not at the deadline.
    assert_eq!(when("police-uk.main"), Duration::from_secs(2));
    // Cancelled at the deadline, and still sent before the run returns.
    assert_eq!(when("coal-authority.main"), DEADLINE);
    assert_eq!(
        reason(&run.report, SourceId::CoalAuthority),
        Some(UnavailableReason::Timeout)
    );
    late_probe.wait_dropped().await;
    assert!(late_probe.cancelled());
    // The foreign stand-in waits for the others, then is sent.
    assert_eq!(when("nrw-flood.main"), DEADLINE);

    // Each card exactly once, and exactly the report's.
    assert_eq!(sent.len(), run.report.cards.len());
    assert_eq!(last_sent(&run.report, &sent), run.report.cards);
}

#[tokio::test(start_paused = true)]
async fn a_streaming_run_is_the_same_run_as_run_until() {
    let sources = || {
        let mut incomplete = Fake::new(
            SourceId::PoliceUk,
            Behaviour::Incomplete(vec![answer("police-uk.main", Rating::Info)]),
        );
        incomplete.ttl = Duration::from_secs(60);
        [
            Fake::answering(SourceId::PlanningData, &[("planning.main", Rating::Red)]),
            Fake::new(
                SourceId::CoalAuthority,
                Behaviour::Fail(|| UpstreamError::Status {
                    status: StatusCode::SERVICE_UNAVAILABLE,
                }),
            ),
            incomplete,
        ]
    };
    // One stopped clock, so both runs date their reports and cards alike.
    let clock = undercroft_cache::Clock::manual(datetime!(2026-12-12 09:00 UTC));
    let engine = || {
        sources()
            .into_iter()
            .fold(
                Engine::builder(Cache::builder().clock(clock.clone()).build()).deadline(DEADLINE),
                EngineBuilder::source,
            )
            .build()
            .unwrap()
    };
    let plain = engine()
        .run_until(context(Country::England), Instant::now() + DEADLINE)
        .await;
    let (streaming, sent) = streamed(&engine(), context(Country::England)).await;

    assert_eq!(streaming, plain);
    assert_eq!(plain.cache_for, None, "a failed and an incomplete source");
    assert_eq!(last_sent(&streaming.report, &sent), streaming.report.cards);
}

#[tokio::test(start_paused = true)]
async fn a_duplicate_id_is_sent_again_as_the_report_keeps_it() {
    let engine = engine([
        Fake::answering(SourceId::EaFloodRisk, &[("flood.zone", Rating::Clear)]),
        Fake::new(
            SourceId::NrwFlood,
            Behaviour::SlowUpstream(
                Duration::from_secs(1),
                vec![answer("flood.zone", Rating::Red)],
            ),
        ),
    ]);

    let (errors, _guard) = ErrorCounter::install();
    let (run, sent) = streamed(&engine, context(Country::England)).await;
    assert_eq!(errors.count(), 1, "the duplicate is still logged");

    let zone: Vec<_> = sent
        .iter()
        .map(|(card, at)| (card.id().as_str(), card.severity(), *at))
        .collect();
    assert_eq!(
        zone,
        [
            ("flood.zone", Severity::Clear, Duration::ZERO),
            ("flood.zone", Severity::Red, Duration::from_secs(1)),
        ]
    );
    assert_eq!(last_sent(&run.report, &sent), run.report.cards);
}

#[tokio::test(start_paused = true)]
async fn a_foreign_stand_in_another_source_answers_for_is_never_sent() {
    let nrw = Fake::answering(SourceId::NrwFlood, &[("flood.zone", Rating::Red)]);
    let engine = engine(flood_sources(nrw));

    let (run, sent) = streamed(&engine, context(Country::England)).await;

    let sent: Vec<_> = sent
        .iter()
        .map(|(card, _)| (card.id().as_str(), card.source().id))
        .collect();
    assert_eq!(sent, [("flood.zone", SourceId::EaFloodRisk)]);
    assert_eq!(run.report.cards.len(), 1);
}

#[test]
fn a_limited_source_is_held_no_longer_than_the_cache_keeps_it() {
    const DAY: Duration = Duration::from_hours(24);
    let mut ofcom = Fake::answering(SourceId::OfcomBroadband, &[]);
    ofcom.ttl = 7 * DAY;
    let mut epc = Fake::answering(SourceId::Epc, &[]);
    epc.ttl = 30 * DAY;
    let mut police = Fake::answering(SourceId::PoliceUk, &[]);
    police.ttl = 30 * DAY;
    let engine = engine([ofcom, epc, police]);

    // TTL and stale window: 7 + 7 days, inside Ofcom's 30-day ceiling.
    assert_eq!(
        engine.retention_limit(SourceId::OfcomBroadband),
        Some(14 * DAY)
    );
    // The ceiling leaves EPC no stale window: its TTL.
    assert_eq!(engine.retention_limit(SourceId::Epc), Some(30 * DAY));
    // No limit in its terms.
    assert_eq!(engine.retention_limit(SourceId::PoliceUk), None);
}
