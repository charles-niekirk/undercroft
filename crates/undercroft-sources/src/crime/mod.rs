//! Street-level crime from data.police.uk: England, Wales and Northern Ireland
//! (Police Scotland publishes nothing there, so Scotland is out of
//! jurisdiction, never "zero crime").
//!
//! One card, `crime.street`, always `INFO` until the neighbourhood baselines of
//! roadmap 4.3 exist: the 12-month total, counts by category, the month-by-month
//! trend and the share of concluded cases that ended with no further action.
//!
//! # What is asked
//!
//! `crimes-street-dates` gives the latest month. Then `crimes-street/all-crime`
//! is asked once for each of the 12 months ending there. The API answers with
//! every crime within a mile of the point it is given, so the point is the
//! centre of the property's 250 m grid cell, which lets neighbouring properties
//! share cache entries. The card says the area is a statistic around that
//! cell, not the property.
//!
//! | Request | Key | TTL |
//! | --- | --- | --- |
//! | `crimes-street-dates` | one for everyone | 24 hours |
//! | `crimes-street/all-crime` | 250 m grid cell and month | 30 days (24 hours for the newest month, which forces fill in late) |
//!
//! The requests are paced at 3 a second for the whole service (the API's real
//! limit is far below the 15 it documents, see SOURCES.md), so a cold report
//! takes about 4 s. One that runs out of time shows the months it did finish
//! (see below). They stay cached, and the months still in flight at its
//! deadline carry on (each cache flight has the engine's flight timeout, 30 s
//! by default, which covers queueing for the pace and a dense month's slow
//! answer) and are cached when they land, so a repeat finishes the rest.
//!
//! What is cached for a month is its tally by category and outcome, not its
//! crimes: a busy cell has thousands a month.
//!
//! # Never a lower total that looks like a full one
//!
//! A total with a month missing is lower than the truth, so the card never
//! shows one without saying so:
//!
//! - **A month that is wrong fails the source.** A 503 (the API's answer to
//!   more than 10,000 crimes, and to outages), a 404, a truncated or misshapen
//!   body, a response for the wrong month: the engine shows `UNAVAILABLE`.
//! - **A month that ran out of time is named.** If the deadline arrives, our
//!   own rate limit holds a request back, or the API has answered 429, the
//!   months already counted are shown with `months_missing`, a caveat, and a
//!   summary that says it is `k` of 12 months, never "the 12 months". Months
//!   are fetched newest first and stop being started at the first such
//!   failure; the latest month must be counted, or the source fails.
//! - **A month the API does not list** is named the same way (`unpublished`).
//!
//! Every month that finishes is cached on its own, so a repeat report asks only
//! for the ones that did not.
//!

mod classify;
mod client;
mod model;

use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use futures_util::stream::{self, StreamExt};
use geo::Point;
use undercroft_cache::Fetched;
use undercroft_core::{
    Attribution, CardId, CatchCard, Category, Country, OGL_V3, SourceId, SourceRef,
};
use undercroft_engine::{
    Fetcher, ReportContext, Retrieval, Source, SourceError, StandIn, coverage,
};
use undercroft_geo::grid::{GridKey, grid_key};
use undercroft_upstream::{BuildError, RateLimit, UpstreamConfig, UpstreamError, Url};

pub use classify::{AREA_CAVEAT, UNRATED_CAVEAT};
use client::PoliceClient;
pub use client::{DEFAULT_BASE_URL, DEFAULT_RATE_LIMIT};
pub use model::{Crimes, MonthTally, Tally, YearMonth};

/// The card this source produces, and the one that stands in for it.
pub const CRIME_CARD: CardId = CardId::from_static("crime.street");

const CARD_TITLE: &str = "Crime nearby";

/// How many months a card covers.
pub const MONTHS: usize = 12;

/// The API's radius, a mile, in whole metres.
pub const RADIUS_METRES: u32 = 1609;

/// How long a month's tally for a cell is kept. Police data for a month is
/// revised only as outcomes are added to it.
pub const TTL: Duration = Duration::from_hours(30 * 24);

/// How long the list of months is kept: a new month appears about once a
/// month, so this only decides how soon it is noticed.
pub const DATES_TTL: Duration = Duration::from_hours(24);

const DATES_KEY: &str = "street-dates/v1";

const API_URL: &str = "https://data.police.uk/docs/method/crime-street/";

/// The data.police.uk crime source.
#[derive(Debug, Clone)]
pub struct PoliceUk {
    client: PoliceClient,
    ttl: Duration,
}

impl PoliceUk {
    pub fn new(config: &UpstreamConfig) -> Result<Self, BuildError> {
        Self::build(config, None, DEFAULT_RATE_LIMIT)
    }

    /// Calls `base_url` instead of [`DEFAULT_BASE_URL`], e.g. a mock server
    /// in tests.
    pub fn with_base_url(config: &UpstreamConfig, base_url: &Url) -> Result<Self, BuildError> {
        Self::build(config, Some(base_url), DEFAULT_RATE_LIMIT)
    }

    /// Like [`with_base_url`](Self::with_base_url), with its own rate limit
    /// instead of [`DEFAULT_RATE_LIMIT`]. For tests of a mock server that do
    /// not want to wait about 4 s for every cold report.
    pub fn with_base_url_and_rate_limit(
        config: &UpstreamConfig,
        base_url: &Url,
        rate_limit: RateLimit,
    ) -> Result<Self, BuildError> {
        Self::build(config, Some(base_url), rate_limit)
    }

    fn build(
        config: &UpstreamConfig,
        base_url: Option<&Url>,
        rate_limit: RateLimit,
    ) -> Result<Self, BuildError> {
        Ok(Self {
            client: PoliceClient::new(config, base_url, rate_limit)?,
            ttl: TTL,
        })
    }

    /// Keeps tallies for `ttl` instead of [`TTL`] (the cache's own ceilings
    /// still apply). For tests that need entries to expire.
    #[must_use]
    pub fn with_ttl(mut self, ttl: Duration) -> Self {
        self.ttl = ttl;
        self
    }

    /// One month's tally for a cell, through the cache.
    async fn read_month(
        &self,
        fx: &Fetcher,
        cell: GridKey,
        centre: Point<f64>,
        month: YearMonth,
        ttl: Duration,
    ) -> Result<MonthTally, SourceError> {
        // Everything that changes the answer: the query shape (all crime in
        // the API's radius around a point, not a polygon or a category), the
        // cell, the month, and a version for the shape of what is stored.
        let key = format!("street/all-crime/radius/v1/{cell}/{month}");
        let client = self.client.clone();
        fx.cached_for(&key, ttl, move |deadline| async move {
            Ok(Fetched::new(client.month(centre, month, deadline).await?))
        })
        .await
    }
}

impl Source for PoliceUk {
    type Payload = Crimes;

    fn id(&self) -> SourceId {
        SourceId::PoliceUk
    }

    fn jurisdictions(&self) -> &'static [Country] {
        coverage::ENGLAND_WALES_AND_NI
    }

    fn ttl(&self) -> Duration {
        self.ttl
    }

    fn timeout(&self) -> Duration {
        Duration::from_secs(6)
    }

    fn breakers(&self) -> Vec<undercroft_upstream::BreakerState> {
        vec![self.client.breaker_state()]
    }

    fn stand_in(&self) -> StandIn {
        StandIn::new(
            CRIME_CARD,
            Category::Neighbourhood,
            CARD_TITLE,
            source_ref(),
        )
    }

    fn attributions(&self) -> Vec<Attribution> {
        vec![Attribution {
            text: "Contains public sector information from data.police.uk licensed under the \
                   Open Government Licence v3.0."
                .into(),
            url: Some(
                "https://www.nationalarchives.gov.uk/doc/open-government-licence/version/3/".into(),
            ),
        }]
    }

    async fn fetch(&self, ctx: &ReportContext, fx: &Fetcher) -> Result<Crimes, SourceError> {
        let wgs84 = ctx.coordinates.wgs84;
        let cell =
            grid_key(Point::new(wgs84.longitude, wgs84.latitude)).map_err(UpstreamError::decode)?;
        let centre = cell.centre();

        let client = self.client.clone();
        let listed = fx
            .cached_for(DATES_KEY, DATES_TTL, move |deadline| async move {
                Ok(Fetched::new(client.dates(deadline).await?))
            })
            .await?;
        // `dates` never returns an empty list, and sorts newest first.
        let latest = listed[0];
        let listed: HashSet<YearMonth> = listed.into_iter().collect();

        // The 12 calendar months ending at the latest, newest first.
        let mut window = vec![latest];
        while window.len() < MONTHS {
            let previous = window[window.len() - 1].previous();
            window.push(previous);
        }
        let (months, mut unpublished): (Vec<_>, Vec<_>) =
            window.into_iter().partition(|month| listed.contains(month));
        unpublished.reverse();

        // Newest first, at most `CONCURRENCY` at a time for this report; the
        // client's token bucket paces them and every request is cut off at
        // the fetcher's deadline.
        //
        // A month that is wrong (503, 404, unreadable, wrong month) ends the
        // work at once: its answer is not one to count around. A month that
        // only ran out of time or tokens (our bucket, a 429, the deadline) is
        // `missing`: no more months are started, but those already in flight
        // are waited for, and every month that finishes is cached for the
        // next report.
        let out_of_time = AtomicBool::new(false);
        let mut fetches = stream::iter(months)
            .map(|month| {
                let out_of_time = &out_of_time;
                async move {
                    if out_of_time.load(Ordering::Relaxed) {
                        return (month, Ok(None));
                    }
                    let ttl = if month == latest {
                        self.ttl.min(DATES_TTL)
                    } else {
                        self.ttl
                    };
                    match self.read_month(fx, cell, centre, month, ttl).await {
                        Ok(tally) => (month, Ok(Some(tally))),
                        Err(error) => {
                            if ran_out_of_time(&error) {
                                out_of_time.store(true, Ordering::Relaxed);
                            }
                            (month, Err(error))
                        }
                    }
                }
            })
            .buffer_unordered(client::CONCURRENCY);

        let mut counted = Vec::new();
        let mut missing = Vec::new();
        let mut first_shortfall = None;
        while let Some((month, result)) = fetches.next().await {
            match result {
                Ok(Some(tally)) => counted.push(tally),
                Ok(None) => missing.push(month),
                Err(error) if ran_out_of_time(&error) => {
                    missing.push(month);
                    first_shortfall.get_or_insert(error);
                }
                Err(error) => return Err(error),
            }
        }
        counted.sort_by_key(|tally| tally.month);
        missing.sort_unstable();

        // The latest month is the one the card is dated by, and is started
        // first: without it there is nothing to show.
        if counted.last().is_none_or(|tally| tally.month != latest) {
            return Err(first_shortfall.unwrap_or_else(|| UpstreamError::Timeout.into()));
        }
        // Months that ran out of time are named on the card; the next report
        // can count them, so this one must not be cached.
        if !missing.is_empty() {
            fx.mark_incomplete();
        }
        Ok(Crimes {
            latest,
            months: counted,
            unpublished,
            missing,
        })
    }

    fn classify(
        &self,
        ctx: &ReportContext,
        crimes: Crimes,
        retrieval: &Retrieval,
    ) -> Vec<CatchCard> {
        classify::classify(ctx, &crimes, retrieval, &source_ref())
    }
}

/// Whether a month failed only because time or tokens ran out: the deadline,
/// our own rate limit holding a request back, or the API's 429. Anything else
/// is a month that came back wrong, which no total can be shown around.
fn ran_out_of_time(error: &SourceError) -> bool {
    matches!(
        error,
        SourceError::Upstream(error)
            if matches!(**error, UpstreamError::Timeout | UpstreamError::RateLimited { .. })
    )
}

fn source_ref() -> SourceRef {
    SourceRef::new(
        SourceId::PoliceUk,
        "Street-level crime (data.police.uk)",
        API_URL,
        OGL_V3,
    )
}
