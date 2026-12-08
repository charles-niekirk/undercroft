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
//! | `crimes-street/all-crime` | 250 m grid cell and month | 30 days |
//!
//! The requests are paced at 3 a second for the whole service (the API's real
//! limit is far below the 15 it documents, see SOURCES.md), so a cold report
//! takes about 4 s. One that runs out of time fails whole, but the months it
//! did finish stay cached, so a repeat finishes the rest.
//!
//! What is cached for a month is its tally by category and outcome, not its
//! crimes: a busy cell has thousands a month.
//!
//! # Never a lower total than the truth
//!
//! The total is only worth showing if every month in it was counted, so a
//! report that fails to count any one of its months fails as a whole: the
//! engine shows `UNAVAILABLE` with the reason (timeout, rate limit or upstream
//! error). Months that did succeed stay cached, so asking again only repeats
//! the ones that failed. That covers a 503 (the API's answer to more than
//! 10,000 crimes, and to outages), a truncated body, a response for the wrong
//! month, and a month that did not finish before the deadline. The one case
//! where fewer than 12 months are shown is when data.police.uk's own list of
//! months does not have them; the card then names them and says it is not a
//! full year.

mod classify;
mod client;
mod model;

use std::collections::HashSet;
use std::time::Duration;

use futures_util::stream::{self, StreamExt, TryStreamExt};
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
    ) -> Result<MonthTally, SourceError> {
        // Everything that changes the answer: the query shape (all crime in
        // the API's radius around a point, not a polygon or a category), the
        // cell, the month, and a version for the shape of what is stored.
        let key = format!("street/all-crime/radius/v1/{cell}/{month}");
        let client = self.client.clone();
        fx.cached(&key, move |deadline| async move {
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

        // The 12 calendar months ending at the latest, oldest first.
        let mut window = vec![latest];
        while window.len() < MONTHS {
            let previous = window[window.len() - 1].previous();
            window.push(previous);
        }
        window.reverse();
        let (months, unpublished): (Vec<_>, Vec<_>) =
            window.into_iter().partition(|month| listed.contains(month));

        // Bounded concurrency; the client's token bucket paces the requests
        // and every one is cut off at the fetcher's deadline. The first
        // failure ends the report's crime work: there is no partial answer to
        // keep, and what the other months have already cached stays cached.
        let mut counted: Vec<MonthTally> = stream::iter(months)
            .map(|month| self.read_month(fx, cell, centre, month))
            .buffer_unordered(client::CONCURRENCY)
            .try_collect()
            .await?;
        counted.sort_by_key(|tally| tally.month);

        Ok(Crimes {
            latest,
            months: counted,
            unpublished,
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

fn source_ref() -> SourceRef {
    SourceRef::new(
        SourceId::PoliceUk,
        "Street-level crime (data.police.uk)",
        API_URL,
        OGL_V3,
    )
}
