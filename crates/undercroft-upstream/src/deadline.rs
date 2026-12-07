//! Overflow-safe arithmetic on [`Instant`]s. Durations come from policies and
//! upstream headers, so they can be absurdly large.

use std::time::Duration;

use tokio::time::Instant;

/// Whether a wait of `wait` starting now ends strictly before `deadline`.
/// False when the end cannot even be represented.
pub(crate) fn ends_before(wait: Duration, deadline: Instant) -> bool {
    Instant::now()
        .checked_add(wait)
        .is_some_and(|end| end < deadline)
}

/// Whether a wait of `wait` starting now ends no later than `deadline`.
pub(crate) fn ends_by(wait: Duration, deadline: Instant) -> bool {
    Instant::now()
        .checked_add(wait)
        .is_some_and(|end| end <= deadline)
}

/// `now + wait`, saturating at a year from now when that overflows.
pub(crate) fn after(wait: Duration) -> Instant {
    const FAR: Duration = Duration::from_hours(365 * 24);
    let now = Instant::now();
    now.checked_add(wait.min(FAR)).unwrap_or(now)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(start_paused = true)]
    async fn huge_waits_never_fit_and_never_panic() {
        let deadline = Instant::now() + Duration::from_secs(5);
        assert!(ends_before(Duration::from_secs(4), deadline));
        assert!(!ends_before(Duration::from_secs(5), deadline));
        assert!(ends_by(Duration::from_secs(5), deadline));
        assert!(!ends_before(Duration::MAX, deadline));
        assert!(!ends_by(Duration::MAX, deadline));
        assert!(after(Duration::MAX) > deadline);
    }
}
