//! Environment Agency real-time flood monitoring: live warnings and alerts.
//!
//! One card, `flood.live`:
//!
//! - a warning or alert in force for an area that contains the point is `RED`
//!   (severe warning, warning) or `AMBER` (alert);
//! - the point inside a warning area with nothing in force is `INFO`, as are
//!   warnings in force nearby that do not cover it;
//! - nothing in force is `CLEAR`, with the open-data caveat.
//!
//! Whether an area contains the point is a point-in-polygon test against the
//! area's boundary, so a report is up to three kinds of request: the warnings
//! list, the areas list and the boundaries of the areas that matter. They age
//! differently, so each is cached on its own:
//!
//! | Request | Key | TTL |
//! | --- | --- | --- |
//! | `/id/floods` | 250 m grid cell | 15 minutes |
//! | `/id/floodAreas` | 250 m grid cell | 7 days |
//! | `/id/floodAreas/{id}/polygon` | area | 7 days |
//!
//! Requests are made at the centre of the point's grid cell, so nearby
//! properties share entries. An area that contains the point is always within
//! the cell's half-diagonal of the centre, so it is still found.
//!
//! The service is England only and a beta with no service level, so the card
//! says so.

mod check;
mod classify;
mod client;
mod model;

use std::time::Duration;

use futures_util::future::{join_all, try_join};
use geo::Point;
use serde_json::Value;
use time::OffsetDateTime;
use undercroft_cache::Fetched;
use undercroft_core::{
    Attribution, CardId, Category, Country, Freshness, OGL_V3, SourceId, SourceRef,
};
use undercroft_engine::{
    Fetcher, ReportContext, Retrieval, Source, SourceError, StandIn, coverage,
};
use undercroft_geo::grid::{GridKey, grid_key};
use undercroft_geo::{convert, simplify};
use undercroft_upstream::{ErrorChain, UpstreamError, Url};

use crate::{SourcesConfig, SourcesError};
use check::{Candidate, Checked, MAX_BOUNDARIES, Payload, Status};
use client::EaClient;
pub use client::{AREAS_RADIUS_KM, DEFAULT_BASE_URL, WARNINGS_RADIUS_KM};
use model::{Areas, Boundary, Display, Floods};

/// The card this source produces, and the stand-in for it.
pub const LIVE_CARD: CardId = CardId::from_static("flood.live");

const CARD_TITLE: &str = "Live flood warnings";

/// How long the list of warnings is kept. The EA updates about every 15
/// minutes, and its own CDN keeps a response for 5.
pub const WARNINGS_TTL: Duration = Duration::from_mins(15);

/// How long the list of warning areas, and each area's boundary, is kept.
/// Areas change a few times a year.
pub const AREAS_TTL: Duration = Duration::from_hours(7 * 24);

/// How old the warnings list may be and still be shown. The cache serves an
/// expired entry when a refresh fails, for a week by default; for live
/// warnings an hour-old list is the most that is still honest. Older than
/// this, the card is `UNAVAILABLE` instead.
pub const WARNINGS_MAX_AGE: Duration = Duration::from_hours(1);

/// A report is two list requests, then boundaries. The engine cancels the
/// source a grace period after this.
const TIMEOUT: Duration = Duration::from_secs(4);

/// The most bytes of GeoJSON attached to a card.
const GEOMETRY_BUDGET_BYTES: usize = 20_000;

const DOC_URL: &str = "https://environment.data.gov.uk/flood-monitoring/doc/reference";

/// Environment Agency live flood warnings. Cheap to clone.
#[derive(Debug, Clone)]
pub struct FloodLive {
    client: EaClient,
    areas_ttl: Duration,
}

impl FloodLive {
    pub fn new(config: &SourcesConfig) -> Result<Self, SourcesError> {
        Self::build(config, None)
    }

    /// Reads from `base_url` instead of the EA (a wiremock server in tests).
    pub fn with_base_url(config: &SourcesConfig, base_url: &Url) -> Result<Self, SourcesError> {
        Self::build(config, Some(base_url))
    }

    fn build(config: &SourcesConfig, base_url: Option<&Url>) -> Result<Self, SourcesError> {
        Ok(Self {
            client: EaClient::new(&config.upstream, base_url)?,
            areas_ttl: AREAS_TTL,
        })
    }

    /// Keeps warning areas and their boundaries for `ttl` instead of
    /// [`AREAS_TTL`]. For tests that need them to expire before the warnings.
    #[must_use]
    pub fn with_areas_ttl(mut self, ttl: Duration) -> Self {
        self.areas_ttl = ttl;
        self
    }

    async fn warnings(&self, fx: &Fetcher, cell: GridKey) -> Result<Floods, SourceError> {
        let client = self.client.clone();
        // The radius is in the key: a change to it must not read old entries.
        let key = format!("floods/d{WARNINGS_RADIUS_KM}/{cell}");
        fx.cached_for(&key, WARNINGS_TTL, move |deadline| async move {
            Ok(Fetched::new(client.floods(cell.centre(), deadline).await?))
        })
        .await
    }

    /// The areas near `cell`, and whether they were served stale.
    async fn areas(&self, fx: &Fetcher, cell: GridKey) -> Result<(Areas, bool), SourceError> {
        let client = self.client.clone();
        let key = format!("areas/d{AREAS_RADIUS_KM}/{cell}");
        // Not stamped on the card: see `fetch`.
        let (areas, retrieval) = fx
            .cached_with_retrieval(&key, self.areas_ttl, move |deadline| async move {
                Ok(Fetched::new(client.areas(cell.centre(), deadline).await?))
            })
            .await?;
        Ok((areas, retrieval.freshness == Freshness::Stale))
    }

    /// An area's boundary, and whether it was served stale.
    async fn boundary(
        &self,
        fx: &Fetcher,
        notation: &str,
    ) -> Result<(Boundary, bool), SourceError> {
        let client = self.client.clone();
        let owned = notation.to_owned();
        let key = format!("boundary/{notation}");
        // Not stamped on the card: see `fetch`.
        let (boundary, retrieval) = fx
            .cached_with_retrieval(&key, self.areas_ttl, move |deadline| async move {
                Ok(Fetched::new(client.boundary(&owned, deadline).await?))
            })
            .await?;
        Ok((boundary, retrieval.freshness == Freshness::Stale))
    }

    /// `boundary`, simplified to fit on a card (`None` if it cannot be).
    ///
    /// Simplifying a large boundary is slow (about 2 s in a debug build, 120 ms
    /// optimised), so it is done on the blocking pool, where the report's
    /// deadline can still cut the wait short, and once per area, not per
    /// report.
    async fn display(
        &self,
        fx: &Fetcher,
        notation: &str,
        boundary: Value,
    ) -> Result<Option<Value>, SourceError> {
        let key = format!("display/b{GEOMETRY_BUDGET_BYTES}/{notation}");
        let (display, _): (Display, _) = fx
            .cached_with_retrieval(&key, self.areas_ttl, move |_| async move {
                let simplified = tokio::task::spawn_blocking(move || {
                    convert::from_geojson(&boundary)
                        .and_then(|g| simplify::to_geojson_within_budget(&g, GEOMETRY_BUDGET_BYTES))
                        .ok()
                })
                .await
                .map_err(|error| SourceError::Panicked(error.to_string().into()))?;
                Ok(Fetched::new(Display {
                    geometry: simplified,
                }))
            })
            .await?;
        Ok(display.geometry)
    }

    /// Tests the point against `candidate`'s boundary, and says whether the
    /// boundary was stale. A boundary that cannot be had is an error, so the
    /// caller can tell why.
    async fn check(
        &self,
        fx: &Fetcher,
        point: Point<f64>,
        candidate: Candidate,
    ) -> (Checked, bool, Option<SourceError>) {
        match self.boundary(fx, &candidate.notation).await {
            Ok((boundary, stale)) => {
                let status = check::test(&boundary, point, candidate.active);
                let error = matches!(status, Status::Unchecked).then(|| {
                    SourceError::from(UpstreamError::decode(
                        "a cached flood area boundary is unusable",
                    ))
                });
                (Checked::new(candidate, status), stale, error)
            }
            Err(error) => {
                tracing::warn!(area = %candidate.notation, error = %ErrorChain(&error), "flood area boundary not checked");
                (
                    Checked::new(candidate, Status::Unchecked),
                    false,
                    Some(error),
                )
            }
        }
    }
}

impl Source for FloodLive {
    type Payload = Payload;

    fn id(&self) -> SourceId {
        SourceId::EaFloodWarnings
    }

    fn jurisdictions(&self) -> &'static [Country] {
        coverage::ENGLAND
    }

    /// The shortest of the three, the warnings list's.
    fn ttl(&self) -> Duration {
        WARNINGS_TTL
    }

    fn timeout(&self) -> Duration {
        TIMEOUT
    }

    fn breakers(&self) -> Vec<undercroft_upstream::BreakerState> {
        vec![self.client.breaker_state()]
    }

    fn stand_in(&self) -> StandIn {
        StandIn::new(LIVE_CARD, Category::FloodRisk, CARD_TITLE, source_ref())
    }

    fn attributions(&self) -> Vec<Attribution> {
        vec![Attribution {
            text: "This uses Environment Agency flood and river level data from the \
                   real-time data API (Beta)"
                .to_owned(),
            url: Some(DOC_URL.to_owned()),
        }]
    }

    /// Only the warnings list is read with [`Fetcher::cached_for`], so only
    /// its retrieval is stamped on the card: the card reports what is in
    /// force, and when that was fetched. The areas and their boundaries,
    /// cached for a week, are read without stamping; their age says nothing
    /// about how current the warnings are. If one of them had to be served
    /// stale, though, the card says so in a caveat and the report is not
    /// cached.
    async fn fetch(&self, ctx: &ReportContext, fx: &Fetcher) -> Result<Payload, SourceError> {
        let wgs84 = ctx.coordinates.wgs84;
        let point = Point::new(wgs84.longitude, wgs84.latitude);
        let cell = grid_key(point).map_err(UpstreamError::decode)?;

        let (floods, (areas, mut areas_stale)) =
            try_join(self.warnings(fx, cell), self.areas(fx, cell)).await?;

        ensure_live(floods.fetched_at, OffsetDateTime::now_utc())?;

        let mut candidates = check::candidates(point, &floods.warnings, &areas.areas);
        let over_cap = candidates.split_off(candidates.len().min(MAX_BOUNDARIES));

        let mut checked = Vec::with_capacity(candidates.len() + over_cap.len());
        let mut active_error: Option<SourceError> = None;
        let results = join_all(candidates.into_iter().map(|c| self.check(fx, point, c))).await;
        for (area, stale, error) in results {
            areas_stale |= stale;
            if area.active && active_error.is_none() {
                active_error = error;
            }
            checked.push(area);
        }
        for candidate in over_cap {
            if candidate.active && active_error.is_none() {
                active_error = Some(UpstreamError::decode("too many flood areas to check").into());
            }
            checked.push(Checked::new(candidate, Status::Unchecked));
        }

        // An area left unchecked is named on the card, and one tested against
        // a stale copy of the areas says so; the next report may do better,
        // so this one must not be cached.
        if areas_stale
            || checked
                .iter()
                .any(|area| matches!(area.status, Status::Unchecked))
        {
            fx.mark_incomplete();
        }

        let mut payload = Payload {
            warnings_as_of: floods.fetched_at,
            warnings: floods.warnings,
            areas: checked,
            display: None,
            areas_stale,
        };

        // A warning in force whose area could not be tested might cover the
        // property. That only matters if it is more severe than the worst one
        // known to cover it (an alert on the large area around a warning's
        // small one, say): then the property cannot honestly be rated, and
        // the card is `UNAVAILABLE`. If every untested warning is no more
        // severe, the card shows and says what was not checked.
        if let Some(error) = active_error
            && payload.is_outranked_by_unchecked()
        {
            return Err(error);
        }

        // The boundary on the card is a nicety: if it cannot be had, the card
        // goes without it rather than failing.
        let shown = payload.shown_area().and_then(|area| match &area.status {
            Status::Inside { geometry } => Some((area.notation.clone(), geometry.clone())),
            _ => None,
        });
        if let Some((notation, geometry)) = shown {
            // The simplification is worth waiting for only until the source's
            // deadline: after that the engine would cancel the whole source and
            // turn a finished RED card into TIMEOUT.
            let display =
                tokio::time::timeout_at(fx.deadline(), self.display(fx, &notation, geometry));
            match display.await {
                Ok(Ok(display)) => payload.display = display,
                Ok(Err(error)) => {
                    tracing::warn!(area = %notation, error = %ErrorChain(&error), "flood area boundary left off the card");
                }
                Err(_) => {
                    tracing::warn!(area = %notation, "flood area boundary left off the card: out of time");
                }
            }
        }
        Ok(payload)
    }

    fn classify(
        &self,
        ctx: &ReportContext,
        payload: Payload,
        retrieval: &Retrieval,
    ) -> Vec<undercroft_core::CatchCard> {
        classify::classify(ctx, &payload, retrieval, &source_ref())
    }
}

/// An expired warnings list is served when a refresh fails (for a week, by
/// the cache's default); past [`WARNINGS_MAX_AGE`] it is no longer "live", so
/// refuse it rather than show it. The report then carries `UNAVAILABLE`.
fn ensure_live(fetched_at: OffsetDateTime, now: OffsetDateTime) -> Result<(), SourceError> {
    let age = now - fetched_at;
    if age <= WARNINGS_MAX_AGE {
        return Ok(());
    }
    tracing::warn!(
        age_minutes = age.whole_minutes(),
        "live flood warnings are too old to show"
    );
    Err(UpstreamError::decode(format!(
        "the flood warnings are {} minutes old and could not be refreshed",
        age.whole_minutes()
    ))
    .into())
}

fn source_ref() -> SourceRef {
    SourceRef::new(
        SourceId::EaFloodWarnings,
        "Environment Agency real-time flood warnings and alerts",
        DOC_URL,
        OGL_V3,
    )
}

#[cfg(test)]
mod tests {
    use time::macros::datetime;

    use super::*;

    #[test]
    fn warnings_older_than_an_hour_are_not_shown() {
        let fetched = datetime!(2026-12-07 12:00 UTC);
        assert!(ensure_live(fetched, datetime!(2026-12-07 12:14 UTC)).is_ok());
        assert!(ensure_live(fetched, datetime!(2026-12-07 13:00 UTC)).is_ok());
        let error = ensure_live(fetched, datetime!(2026-12-07 13:01 UTC)).unwrap_err();
        assert_eq!(
            error.unavailable_reason(),
            undercroft_core::UnavailableReason::UpstreamError
        );
        // A clock a little behind the one that fetched is not "old".
        assert!(ensure_live(fetched, datetime!(2026-12-07 11:59 UTC)).is_ok());
    }
}
