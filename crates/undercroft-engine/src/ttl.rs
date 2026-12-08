//! How long an assembled report may be cached: decided from its cards.

use std::time::Duration;

use time::OffsetDateTime;
use undercroft_core::{Freshness, UnavailableReason};

use crate::assemble::SourcedCard;

/// The longest a report is cached, whatever its sources' TTLs. Without live
/// flood warnings (15 minutes) the shortest TTL is a day or more, and a
/// report is cheap to rebuild from the source caches.
pub const DEFAULT_MAX_REPORT_TTL: Duration = Duration::from_hours(1);

/// What the engine knows about one registered source's run, for the TTL.
#[derive(Debug, Clone, Copy)]
pub(crate) struct SourceRun {
    /// Its TTL, clamped to the cache's ceiling for it.
    pub(crate) ttl: Duration,
    /// Whether it was called for this report (in jurisdiction, configured,
    /// with what it requires).
    pub(crate) ran: bool,
    /// Whether it said its cards were built from incomplete data that a later
    /// report may complete ([`Fetcher::mark_incomplete`](crate::Fetcher::mark_incomplete)).
    pub(crate) incomplete: bool,
}

/// Whether an `UNAVAILABLE` reason may change on the next request. Those
/// that may not (out of jurisdiction, not configured, no property match)
/// are as true in an hour as now.
fn is_transient(reason: UnavailableReason) -> bool {
    match reason {
        UnavailableReason::UpstreamError
        | UnavailableReason::Timeout
        | UnavailableReason::RateLimited => true,
        UnavailableReason::OutOfJurisdiction
        | UnavailableReason::NotConfigured
        | UnavailableReason::NoPropertyMatch => false,
    }
}

/// How long a report built from `cards` may be cached, or `None` if it must
/// not be.
///
/// A report is not cached when any part of it is a passing failure that the
/// next request could put right:
///
/// - a card is `UNAVAILABLE` for a transient reason (`UPSTREAM_ERROR`,
///   `TIMEOUT`, `RATE_LIMITED`), whether the engine built it or the source
///   did alongside other cards;
/// - a card was served stale after an upstream failure;
/// - a source marked its findings incomplete (e.g. crime months that ran out
///   of time);
/// - the geocode itself was served stale (`geocode_stale`).
///
/// Otherwise it is cached for the shortest TTL among the sources that ran,
/// and no longer than any rated card's data has left (`retrieved_at` plus its
/// source's TTL), so a report never outlives the data on it. `max` caps it.
pub(crate) fn report_ttl(
    cards: &[SourcedCard],
    runs: &[SourceRun],
    geocode_stale: bool,
    max: Duration,
    now: OffsetDateTime,
) -> Option<Duration> {
    if geocode_stale || runs.iter().any(|run| run.ran && run.incomplete) {
        return None;
    }
    let mut ttl = runs
        .iter()
        .filter(|run| run.ran)
        .map(|run| run.ttl)
        .fold(max, Duration::min);
    for sourced in cards {
        let card = &sourced.card;
        if card.unavailable_reason().is_some_and(is_transient) {
            return None;
        }
        let Some(provenance) = card.provenance() else {
            continue;
        };
        if provenance.freshness == Freshness::Stale {
            return None;
        }
        let expires = provenance.retrieved_at + runs[sourced.source].ttl;
        let left = Duration::try_from(expires - now).unwrap_or(Duration::ZERO);
        ttl = ttl.min(left);
    }
    (!ttl.is_zero()).then_some(ttl)
}

#[cfg(test)]
mod tests {
    use time::macros::datetime;
    use undercroft_core::{
        CardId, CatchCard, Category, MatchType, OGL_V3, Provenance, Rating, SourceId, SourceRef,
    };

    use super::*;

    const NOW: OffsetDateTime = datetime!(2026-12-08 12:00 UTC);
    const HOUR: Duration = Duration::from_hours(1);
    const MINUTE: Duration = Duration::from_mins(1);

    fn source_ref() -> SourceRef {
        SourceRef::new(
            SourceId::PoliceUk,
            "dataset",
            "https://example.org/",
            OGL_V3,
        )
    }

    fn rated(source: usize, retrieved_at: OffsetDateTime, freshness: Freshness) -> SourcedCard {
        SourcedCard {
            source,
            in_jurisdiction: true,
            card: CatchCard::rated(
                CardId::from_static("crime.street"),
                Category::Neighbourhood,
                Rating::Info,
                Provenance::new(source_ref(), MatchType::AreaStatistic, retrieved_at)
                    .with_freshness(freshness),
                "",
                "",
            ),
        }
    }

    fn unavailable(source: usize, reason: UnavailableReason) -> SourcedCard {
        SourcedCard {
            source,
            in_jurisdiction: reason != UnavailableReason::OutOfJurisdiction,
            card: CatchCard::unavailable(
                CardId::from_static("flood.zone"),
                Category::FloodRisk,
                reason,
                source_ref(),
                "",
                "",
            ),
        }
    }

    fn ran(ttl: Duration) -> SourceRun {
        SourceRun {
            ttl,
            ran: true,
            incomplete: false,
        }
    }

    #[test]
    fn the_shortest_ttl_among_the_sources_that_ran() {
        let runs = [
            ran(Duration::from_mins(15)),
            ran(Duration::from_hours(24)),
            SourceRun {
                ran: false,
                ..ran(Duration::from_secs(1))
            },
        ];
        let cards = [
            rated(0, NOW, Freshness::Live),
            rated(1, NOW, Freshness::Live),
            unavailable(2, UnavailableReason::OutOfJurisdiction),
        ];
        assert_eq!(
            report_ttl(&cards, &runs, false, HOUR, NOW),
            Some(Duration::from_mins(15))
        );
    }

    #[test]
    fn capped_at_the_maximum() {
        let runs = [ran(Duration::from_hours(30 * 24))];
        let cards = [rated(0, NOW, Freshness::Cached)];
        assert_eq!(report_ttl(&cards, &runs, false, HOUR, NOW), Some(HOUR));
    }

    #[test]
    fn no_longer_than_the_data_on_it_has_left() {
        // Live warnings fetched 10 minutes ago, cached for 15.
        let runs = [ran(Duration::from_mins(15))];
        let cards = [rated(0, NOW - Duration::from_mins(10), Freshness::Cached)];
        assert_eq!(
            report_ttl(&cards, &runs, false, HOUR, NOW),
            Some(5 * MINUTE)
        );

        let expired = [rated(0, NOW - Duration::from_mins(20), Freshness::Cached)];
        assert_eq!(report_ttl(&expired, &runs, false, HOUR, NOW), None);
    }

    #[test]
    fn a_transient_unavailable_card_is_never_cached() {
        let runs = [ran(HOUR), ran(HOUR)];
        for reason in [
            UnavailableReason::Timeout,
            UnavailableReason::UpstreamError,
            UnavailableReason::RateLimited,
        ] {
            // Whether the engine built it or the source did, beside a rated
            // card of its own.
            let cards = [rated(0, NOW, Freshness::Live), unavailable(0, reason)];
            assert_eq!(
                report_ttl(&cards, &runs, false, HOUR, NOW),
                None,
                "{reason:?}"
            );
        }
    }

    #[test]
    fn a_lasting_unavailable_card_is_cached() {
        let runs = [ran(HOUR), ran(HOUR)];
        for reason in [
            UnavailableReason::OutOfJurisdiction,
            UnavailableReason::NotConfigured,
            UnavailableReason::NoPropertyMatch,
        ] {
            let cards = [rated(0, NOW, Freshness::Live), unavailable(1, reason)];
            assert_eq!(
                report_ttl(&cards, &runs, false, HOUR, NOW),
                Some(HOUR),
                "{reason:?}"
            );
        }
    }

    #[test]
    fn stale_or_incomplete_data_or_a_stale_geocode_is_never_cached() {
        let runs = [ran(HOUR)];
        let stale = [rated(0, NOW - MINUTE, Freshness::Stale)];
        assert_eq!(report_ttl(&stale, &runs, false, HOUR, NOW), None);

        let live = [rated(0, NOW, Freshness::Live)];
        let incomplete = [SourceRun {
            incomplete: true,
            ..ran(HOUR)
        }];
        assert_eq!(report_ttl(&live, &incomplete, false, HOUR, NOW), None);

        assert_eq!(report_ttl(&live, &runs, true, HOUR, NOW), None);
    }
}
