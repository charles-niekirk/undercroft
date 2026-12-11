//! PlanIt's planning application search.
//!
//! PlanIt is run by one person, as a hobby, and asks its users to be gentle
//! (see its FAQ): about one request a minute, at most 300 a day, a fixed
//! identifier in the User-Agent, and a pause when it says 429. This client
//! therefore:
//!
//! - sends at most one request a minute, and spends a daily budget of 300;
//! - never retries, and after a 429 (or a 403, which is what a blocked
//!   client gets) makes no request at all until the `Retry-After` it gave has
//!   passed;
//! - asks only for the fields a card needs, so applicant and agent details
//!   are never even sent to it.

use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use geo::Point;
use undercroft_core::SourceId;
use undercroft_upstream::{
    BreakerState, Budget, BuildError, FixtureMode, Instant, RateLimit, RetryPolicy, SourcePolicy,
    StatusCode, UpstreamClient, UpstreamConfig, UpstreamError, Url,
};

use super::model::{Collected, Page, PlanitResponse, planit_application};

/// PlanIt's site; the API is at `/api/applics/json` under it.
pub const DEFAULT_BASE_URL: &str = "https://www.planit.org.uk";

const PATH: &str = "/api/applics/json";

/// The most applications asked for at once. PlanIt allows 5,000, and asks
/// that bigger pulls be paged.
pub const PAGE_SIZE: u32 = 100;

/// Only applications started in this many days are asked for: an approval
/// lapses after three years if it is not begun, so older ones are history.
pub const RECENT_DAYS: u32 = 1_095;

/// What PlanIt asks of a polite client: one request a minute.
pub const DEFAULT_RATE_LIMIT: RateLimit = RateLimit::per_minute(1);

/// What PlanIt asks of a polite client: at most 300 requests a day, which the
/// budget gives back evenly (one every 4.8 minutes). It holds at most
/// [`DAILY_BURST`] at a time, so a long quiet spell does not store up a day's
/// worth to spend in a run. The one-a-minute pacing, not the budget, is what
/// spaces requests.
const DAILY_REQUESTS: u32 = 300;
const DAILY_BURST: u32 = 20;

/// How long to stay away after a 429 that did not say when to come back.
const DEFAULT_COOLDOWN: Duration = Duration::from_mins(10);
/// How long to stay away after a 403: PlanIt blocks clients it does not like.
const BLOCKED_COOLDOWN: Duration = Duration::from_hours(1);

/// The fields asked for. `distance` is there only because PlanIt will sort
/// on it when it is, and is not read.
const SELECT: &str = "uid,reference,altid,area_name,address,description,app_size,app_state,\
                      start_date,decided_date,location,url,link,distance";

/// The client for PlanIt. Cheap to clone; clones share the budget and the
/// cool-down.
#[derive(Debug, Clone)]
pub struct PlanitClient {
    http: UpstreamClient,
    url: String,
    budget: Budget,
    /// The time between requests.
    interval: Duration,
    /// Whether the limits apply: not when replaying recorded answers, which
    /// asks no one.
    limited: bool,
    /// Not before: when the next request may be sent. Set at each request,
    /// and further out when PlanIt asks us to stop. Checked before the
    /// budget is spent or the client's own limiter is queued on, so a
    /// refused report costs PlanIt nothing and us no budget.
    not_before: Arc<Mutex<Option<Instant>>>,
}

impl PlanitClient {
    pub fn new(config: &UpstreamConfig) -> Result<Self, BuildError> {
        Self::build(config, DEFAULT_BASE_URL, DEFAULT_RATE_LIMIT)
    }

    /// Calls `base_url` instead of PlanIt, e.g. a mock server in tests.
    pub fn with_base_url(config: &UpstreamConfig, base_url: &Url) -> Result<Self, BuildError> {
        Self::build(config, base_url.as_str(), DEFAULT_RATE_LIMIT)
    }

    /// As [`with_base_url`](Self::with_base_url), at another pace. For tests,
    /// which must not wait a minute between requests.
    pub fn with_base_url_and_rate_limit(
        config: &UpstreamConfig,
        base_url: &Url,
        rate_limit: RateLimit,
    ) -> Result<Self, BuildError> {
        Self::build(config, base_url.as_str(), rate_limit)
    }

    fn build(
        config: &UpstreamConfig,
        base_url: &str,
        rate_limit: RateLimit,
    ) -> Result<Self, BuildError> {
        let policy = SourcePolicy {
            timeout: Duration::from_secs(6),
            // A volunteer's service: a failed request is not repeated.
            retry: RetryPolicy::NONE,
            rate_limit: Some(rate_limit),
            max_concurrency: 1,
            // 100 records without their other fields are about 100 kB.
            max_body_bytes: 2 * 1024 * 1024,
            ..SourcePolicy::default()
        };
        Ok(Self {
            http: UpstreamClient::new(SourceId::Planit, policy, config)?,
            url: format!("{}{PATH}", base_url.trim_end_matches('/')),
            budget: Budget::new(
                &RateLimit::new(DAILY_REQUESTS, Duration::from_hours(24)).with_burst(DAILY_BURST),
            ),
            interval: rate_limit.period() / rate_limit.requests().get(),
            limited: config.fixtures != FixtureMode::Replay,
            not_before: Arc::default(),
        })
    }

    /// Where this client's circuit breaker is.
    pub fn breaker_state(&self) -> BreakerState {
        self.http.breaker_state()
    }

    /// Every application started in the last [`RECENT_DAYS`] days within
    /// `radius_metres` of `point`, nearest first, up to [`PAGE_SIZE`].
    pub async fn near(
        &self,
        point: Point<f64>,
        radius_metres: f64,
        deadline: Instant,
    ) -> Result<Page, UpstreamError> {
        self.search(point, radius_metres, None, deadline).await
    }

    /// The same for major developments only (PlanIt's `Large`).
    pub async fn majors(
        &self,
        point: Point<f64>,
        radius_metres: f64,
        deadline: Instant,
    ) -> Result<Page, UpstreamError> {
        self.search(point, radius_metres, Some("Large"), deadline)
            .await
    }

    async fn search(
        &self,
        point: Point<f64>,
        radius_metres: f64,
        size: Option<&str>,
        deadline: Instant,
    ) -> Result<Page, UpstreamError> {
        let slot = if self.limited {
            Some(self.reserve()?)
        } else {
            None
        };
        if self.limited && !self.budget.try_take() {
            // No request is made, so the slot is not used: give it back.
            if let Some(slot) = slot {
                self.release(slot);
            }
            // A token a day's budget comes back every few minutes.
            return Err(UpstreamError::RateLimited {
                retry_after: Some(Duration::from_secs(
                    24 * 60 * 60 / u64::from(DAILY_REQUESTS),
                )),
            });
        }
        let mut request = self.http.get(&self.url).query(&[
            ("lat", format!("{:.5}", point.y())),
            ("lng", format!("{:.5}", point.x())),
            ("krad", format!("{:.3}", radius_metres / 1000.0)),
            ("recent", RECENT_DAYS.to_string()),
            ("pg_sz", PAGE_SIZE.to_string()),
            ("sort", "distance".to_owned()),
            ("select", SELECT.to_owned()),
            ("compress", "on".to_owned()),
        ]);
        if let Some(size) = size {
            request = request.query(&[("app_size", size)]);
        }
        let response = match request.send(deadline).await {
            Ok(response) => response,
            Err(error) => {
                // A 429 says when to come back: do not ask before then.
                if let UpstreamError::RateLimited { retry_after } = &error {
                    self.cool_for(retry_after.unwrap_or(DEFAULT_COOLDOWN));
                }
                return Err(error);
            }
        };
        if response.status() == StatusCode::FORBIDDEN {
            self.cool_for(BLOCKED_COOLDOWN);
        }
        // Any other status than 200 (a 400 carries an `error` message) is
        // not an answer.
        let response = response.error_for_status()?;
        if response.status() != StatusCode::OK {
            return Err(UpstreamError::Status {
                status: response.status(),
            });
        }
        let body: PlanitResponse = response.json()?;
        if body.from != 0 {
            return Err(UpstreamError::decode(format!(
                "asked for the first page, got one from {}",
                body.from
            )));
        }
        let mut collected = Collected::new();
        for record in body.records {
            collected.push(planit_application(record));
        }
        Page::build(point, collected, body.total)
    }

    /// Takes the next slot, or fails at once, without a request, if it is
    /// not time yet: the interval has not passed, or PlanIt has asked us to
    /// wait.
    fn reserve(&self) -> Result<Slot, UpstreamError> {
        let now = Instant::now();
        let mut slot = self
            .not_before
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        match *slot {
            Some(until) if until > now => Err(UpstreamError::RateLimited {
                retry_after: Some(until - now),
            }),
            before => {
                let taken = now + self.interval;
                *slot = Some(taken);
                Ok(Slot { before, taken })
            }
        }
    }

    /// Gives a slot back, when no request was made after all. A cool-down
    /// set since is kept.
    fn release(&self, slot: Slot) {
        let mut not_before = self
            .not_before
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if *not_before == Some(slot.taken) {
            *not_before = slot.before;
        }
    }

    /// Makes no request for `wait`.
    fn cool_for(&self, wait: Duration) {
        let until = Instant::now() + wait;
        let mut slot = self
            .not_before
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if slot.is_none_or(|current| until > current) {
            *slot = Some(until);
        }
    }
}

/// A request slot taken by [`PlanitClient::reserve`].
#[derive(Debug, Clone, Copy)]
struct Slot {
    /// What the gate held before.
    before: Option<Instant>,
    /// What this slot set it to.
    taken: Instant,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn client() -> PlanitClient {
        let url = Url::parse("http://localhost:1").unwrap();
        PlanitClient::with_base_url(&UpstreamConfig::default(), &url).unwrap()
    }

    #[test]
    fn a_slot_is_taken_once_a_minute() {
        let client = client();
        client.reserve().unwrap();
        assert!(matches!(
            client.reserve(),
            Err(UpstreamError::RateLimited { .. })
        ));
    }

    #[test]
    fn a_released_slot_can_be_taken_again() {
        let client = client();
        let slot = client.reserve().unwrap();
        client.release(slot);
        client.reserve().unwrap();
    }

    #[test]
    fn a_cool_down_set_since_is_not_undone_by_releasing() {
        let client = client();
        let slot = client.reserve().unwrap();
        client.cool_for(Duration::from_mins(10));
        client.release(slot);
        assert!(matches!(
            client.reserve(),
            Err(UpstreamError::RateLimited { .. })
        ));
    }
}
