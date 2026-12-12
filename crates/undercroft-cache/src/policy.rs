//! How long entries stay fresh, how long they may be served stale, and the
//! per-source ceilings that bound both.

use std::{collections::HashMap, time::Duration};

use time::{Date, OffsetDateTime};
use undercroft_core::SourceId;

const fn days(n: u64) -> Duration {
    Duration::from_hours(n * 24)
}

/// How long past its TTL an entry may still be served when the upstream fetch
/// fails, unless the source's ceiling is shorter.
pub const DEFAULT_STALE_WINDOW: Duration = days(7);

/// Retention ceilings that come from a source's terms (see `docs/SOURCES.md`).
///
/// A ceiling bounds both the TTL and the stale window: an entry is never served,
/// fresh or stale, more than this long after it was fetched.
pub const DEFAULT_MAX_TTLS: &[(SourceId, Duration)] = &[
    // Ofcom's terms limit any cache to one month.
    (SourceId::OfcomBroadband, days(30)),
    // EPC data is personal data under UK GDPR: keep retention to the cache TTL.
    (SourceId::Epc, days(30)),
];

/// When an entry was fetched, until when it is fresh, and until when it may be
/// served stale.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Timing {
    pub(crate) fetched_at: OffsetDateTime,
    pub(crate) expires_at: OffsetDateTime,
    pub(crate) stale_until: OffsetDateTime,
}

/// Where an entry stands at a given instant.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Age {
    /// Within its TTL: served without fetching.
    Fresh,
    /// Past its TTL but within its stale window: served only if the fetch fails.
    Stale,
    /// Past its stale window: never served.
    Dead,
}

impl Timing {
    pub(crate) fn age(&self, now: OffsetDateTime) -> Age {
        if now < self.expires_at {
            Age::Fresh
        } else if now < self.stale_until {
            Age::Stale
        } else {
            Age::Dead
        }
    }
}

/// TTL ceilings and the stale window.
#[derive(Debug, Clone)]
pub(crate) struct Policy {
    max_ttls: HashMap<SourceId, Duration>,
    stale_window: Duration,
}

impl Default for Policy {
    fn default() -> Self {
        Self {
            max_ttls: DEFAULT_MAX_TTLS.iter().copied().collect(),
            stale_window: DEFAULT_STALE_WINDOW,
        }
    }
}

impl Policy {
    /// Lowers `source`'s ceiling to `max_ttl`. A ceiling is never raised, so
    /// configuration cannot lift a limit that a source's terms impose.
    pub(crate) fn tighten(&mut self, source: SourceId, max_ttl: Duration) {
        self.max_ttls
            .entry(source)
            .and_modify(|current| *current = (*current).min(max_ttl))
            .or_insert(max_ttl);
    }

    pub(crate) fn set_stale_window(&mut self, stale_window: Duration) {
        self.stale_window = stale_window;
    }

    pub(crate) fn max_ttl(&self, source: SourceId) -> Option<Duration> {
        self.max_ttls.get(&source).copied()
    }

    /// Every source that has a ceiling.
    pub(crate) fn ceilings(&self) -> impl Iterator<Item = (SourceId, Duration)> + '_ {
        self.max_ttls.iter().map(|(&source, &max)| (source, max))
    }

    /// `requested`, clamped to `source`'s ceiling.
    pub(crate) fn ttl(&self, source: SourceId, requested: Duration) -> Duration {
        self.max_ttl(source)
            .map_or(requested, |max| requested.min(max))
    }

    /// The timing of an entry for `source` fetched at `fetched_at` and cached
    /// for `ttl` (clamped to the ceiling).
    pub(crate) fn timing(
        &self,
        source: SourceId,
        fetched_at: OffsetDateTime,
        ttl: Duration,
    ) -> Timing {
        let expires_at = add(fetched_at, self.ttl(source, ttl));
        self.clamp(
            source,
            Timing {
                fetched_at,
                expires_at,
                stale_until: add(expires_at, self.stale_window),
            },
        )
    }

    /// The longest an entry for `source` cached for `ttl` is kept, from when
    /// it was fetched: its TTL and stale window, within the ceiling. Worked
    /// out by [`timing`](Self::timing), so it is what the cache does.
    pub(crate) fn retention(&self, source: SourceId, ttl: Duration) -> Duration {
        let fetched_at = OffsetDateTime::UNIX_EPOCH;
        let timing = self.timing(source, fetched_at, ttl);
        (timing.stale_until - fetched_at)
            .try_into()
            .unwrap_or(Duration::MAX)
    }

    /// Re-applies `source`'s ceiling to a stored timing, so entries written
    /// before a ceiling was lowered still respect it.
    pub(crate) fn clamp(&self, source: SourceId, timing: Timing) -> Timing {
        let Some(max) = self.max_ttl(source) else {
            return timing;
        };
        let limit = add(timing.fetched_at, max);
        Timing {
            fetched_at: timing.fetched_at,
            expires_at: timing.expires_at.min(limit),
            stale_until: timing.stale_until.min(limit),
        }
    }
}

/// `at + duration`, saturating at the end of year 9999.
pub(crate) fn add(at: OffsetDateTime, duration: Duration) -> OffsetDateTime {
    time::Duration::try_from(duration)
        .ok()
        .and_then(|duration| at.checked_add(duration))
        .unwrap_or_else(|| Date::MAX.midnight().assume_utc())
}

/// `at - duration`, saturating at the start of year -9999.
pub(crate) fn sub(at: OffsetDateTime, duration: Duration) -> OffsetDateTime {
    time::Duration::try_from(duration)
        .ok()
        .and_then(|duration| at.checked_sub(duration))
        .unwrap_or_else(|| Date::MIN.midnight().assume_utc())
}

#[cfg(test)]
mod tests {
    use time::macros::datetime;

    use super::*;

    const DAY: Duration = days(1);

    const T0: OffsetDateTime = datetime!(2026-12-07 12:00 UTC);

    #[test]
    fn retention_is_the_ttl_and_stale_window_within_the_ceiling() {
        let policy = Policy::default();

        assert_eq!(
            policy.retention(SourceId::OfcomBroadband, 7 * DAY),
            14 * DAY
        );
        assert_eq!(
            policy.retention(SourceId::OfcomBroadband, 28 * DAY),
            30 * DAY
        );
        assert_eq!(policy.retention(SourceId::Epc, 30 * DAY), 30 * DAY);
        assert_eq!(policy.retention(SourceId::PlanningData, 7 * DAY), 14 * DAY);
    }

    #[test]
    fn ofcom_ttl_is_clamped_to_30_days() {
        let policy = Policy::default();
        let year = days(365);

        assert_eq!(policy.ttl(SourceId::OfcomBroadband, year), 30 * DAY);
        assert_eq!(policy.ttl(SourceId::OfcomBroadband, DAY), DAY);
        assert_eq!(policy.ttl(SourceId::PlanningData, year), year);
    }

    #[test]
    fn stale_window_follows_the_ttl() {
        let timing = Policy::default().timing(SourceId::PlanningData, T0, 7 * DAY);

        assert_eq!(timing.fetched_at, T0);
        assert_eq!(timing.expires_at, datetime!(2026-12-14 12:00 UTC));
        assert_eq!(timing.stale_until, datetime!(2026-12-21 12:00 UTC));
    }

    #[test]
    fn ceiling_bounds_the_stale_window_too() {
        let policy = Policy::default();

        let short = policy.timing(SourceId::OfcomBroadband, T0, 28 * DAY);
        assert_eq!(short.expires_at, datetime!(2027-01-04 12:00 UTC));
        assert_eq!(short.stale_until, datetime!(2027-01-06 12:00 UTC));

        let long = policy.timing(SourceId::OfcomBroadband, T0, 90 * DAY);
        assert_eq!(long.expires_at, datetime!(2027-01-06 12:00 UTC));
        assert_eq!(long.stale_until, long.expires_at);
    }

    #[test]
    fn ceilings_can_only_be_tightened() {
        let mut policy = Policy::default();

        policy.tighten(SourceId::OfcomBroadband, 90 * DAY);
        assert_eq!(policy.max_ttl(SourceId::OfcomBroadband), Some(30 * DAY));

        policy.tighten(SourceId::OfcomBroadband, DAY);
        assert_eq!(policy.max_ttl(SourceId::OfcomBroadband), Some(DAY));

        policy.tighten(SourceId::Planit, DAY);
        assert_eq!(policy.max_ttl(SourceId::Planit), Some(DAY));
    }

    #[test]
    fn clamp_applies_a_lowered_ceiling_to_old_timings() {
        let stored = Policy::default().timing(SourceId::PlanningData, T0, 7 * DAY);
        let mut policy = Policy::default();
        policy.tighten(SourceId::PlanningData, DAY);

        let clamped = policy.clamp(SourceId::PlanningData, stored);
        assert_eq!(clamped.expires_at, datetime!(2026-12-08 12:00 UTC));
        assert_eq!(clamped.stale_until, clamped.expires_at);
    }

    #[test]
    fn age_moves_from_fresh_to_stale_to_dead() {
        let timing = Policy::default().timing(SourceId::PlanningData, T0, DAY);

        assert_eq!(timing.age(T0), Age::Fresh);
        assert_eq!(timing.age(datetime!(2026-12-08 12:00 UTC)), Age::Stale);
        assert_eq!(timing.age(datetime!(2026-12-15 11:59 UTC)), Age::Stale);
        assert_eq!(timing.age(datetime!(2026-12-15 12:00 UTC)), Age::Dead);
    }

    #[test]
    fn zero_ttl_is_immediately_stale() {
        let timing = Policy::default().timing(SourceId::PlanningData, T0, Duration::ZERO);

        assert_eq!(timing.age(T0), Age::Stale);
    }

    #[test]
    fn huge_durations_saturate() {
        assert_eq!(add(T0, Duration::MAX).year(), 9999);
        assert_eq!(sub(T0, Duration::MAX).year(), -9999);
    }
}
