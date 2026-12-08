//! The two data.police.uk requests, on one client: one rate limit, one circuit
//! breaker, one "blocked until" after a 429 and one in-flight bound, shared by
//! every report the service makes.

use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use geo::Point;
use undercroft_core::SourceId;
use undercroft_upstream::{
    BreakerPolicy, BuildError, Instant, RateLimit, RetryPolicy, SourcePolicy, UpstreamClient,
    UpstreamConfig, UpstreamError, UpstreamRequest, UpstreamResponse, Url,
};

use super::model::{Crime, DateEntry, MonthTally, YearMonth};

/// The public API.
pub const DEFAULT_BASE_URL: &str = "https://data.police.uk";

/// Months in flight at once **for one report**, kept by the fan-out in
/// [`PoliceUk`](super::PoliceUk). The rate limit below sets the pace; this
/// only stops one slow dense-area report from using every slot of the
/// client-wide bound ([`MAX_IN_FLIGHT`]) that all reports share.
pub(super) const CONCURRENCY: usize = 3;

/// Requests in flight at once **across the whole service**. Well above
/// [`CONCURRENCY`] so that one report whose months take 4-7 s (central London)
/// cannot hold the slots other reports need: the token bucket, not this, is
/// what paces requests.
const MAX_IN_FLIGHT: usize = 12;

/// What a refusal by our own token bucket looks like next to a real 429: it
/// waits at most one token interval (a third of a second), where the API says
/// 30 seconds. A `RateLimited` wait of at least this long is the API's.
const OWN_BUCKET_MAX_WAIT: Duration = Duration::from_secs(1);

/// How long to stay away after a 429 that did not say (the API says 30 s in
/// its `Retry-After` header and its JSON body).
const DEFAULT_BLOCK: Duration = Duration::from_secs(30);

/// Our own limit: 3 requests a second, no burst. The API documents 15 a second
/// (burst 30), but measured from one address (December 2026, see SOURCES.md)
/// 4 a second was clean once and drew a 429 once, and 5 a second, bursts of 5
/// or three at a time every 0.3 s drew 429s with `Retry-After: 30`. 3 a second
/// with no burst was clean in three runs. A cold report is 13 requests, so
/// this paces it over about 4 s.
pub const DEFAULT_RATE_LIMIT: RateLimit = RateLimit::per_second(3).with_burst(1);

/// A [`UpstreamClient`] for data.police.uk.
#[derive(Debug, Clone)]
pub(super) struct PoliceClient {
    http: UpstreamClient,
    base: String,
    /// Until when the API has asked every client of ours to stay away, after
    /// a 429. Shared by clones, so by every report.
    blocked_until: Arc<Mutex<Option<Instant>>>,
}

impl PoliceClient {
    /// Where this client's circuit breaker is.
    pub(super) fn breaker_state(&self) -> undercroft_upstream::BreakerState {
        self.http.breaker_state()
    }

    pub fn new(
        config: &UpstreamConfig,
        base_url: Option<&Url>,
        rate_limit: RateLimit,
    ) -> Result<Self, BuildError> {
        let policy = SourcePolicy {
            // A dense area answers one month in 4-7 s (central London), a
            // town in under a second.
            timeout: Duration::from_secs(8),
            // No retries. A 503 is also what the API sends for more than
            // 10,000 crimes, which asking again cannot fix, and every retry
            // spends a token that the report's other months need. A failed
            // month is not cached, so the next report asks for just that
            // month again.
            retry: RetryPolicy::NONE,
            rate_limit: Some(rate_limit),
            max_concurrency: MAX_IN_FLIGHT,
            // A dense cell can answer every one of its months with that
            // deterministic 503. A report stops at the first one, so it adds
            // at most `CONCURRENCY` failures, and a threshold above the
            // default 5 stops two such reports opening the breaker for
            // everyone else.
            breaker: BreakerPolicy {
                failure_threshold: 10,
                ..BreakerPolicy::default()
            },
            ..SourcePolicy::default()
        };
        let base = base_url
            .map_or(DEFAULT_BASE_URL, Url::as_str)
            .trim_end_matches('/')
            .to_owned();
        Ok(Self {
            http: UpstreamClient::new(SourceId::PoliceUk, policy, config)?,
            base,
            blocked_until: Arc::default(),
        })
    }

    /// Sends `request`, unless the API has asked us to stay away.
    ///
    /// A 429 blocks every report until its `Retry-After`, so that none keeps
    /// going into the penalty. A refusal by our own token bucket does not:
    /// it is told apart by its short wait.
    async fn send(
        &self,
        request: UpstreamRequest,
        deadline: Instant,
    ) -> Result<UpstreamResponse, UpstreamError> {
        let until = *self
            .blocked_until
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if let Some(until) = until {
            let now = Instant::now();
            if until > now {
                return Err(UpstreamError::RateLimited {
                    retry_after: Some(until - now),
                });
            }
        }
        let error = match request.send(deadline).await {
            Ok(response) => return Ok(response),
            Err(error) => error,
        };
        if let UpstreamError::RateLimited { retry_after } = &error
            && retry_after.is_none_or(|wait| wait >= OWN_BUCKET_MAX_WAIT)
        {
            let until = Instant::now() + retry_after.unwrap_or(DEFAULT_BLOCK);
            let mut slot = self
                .blocked_until
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            *slot = Some(slot.map_or(until, |current| current.max(until)));
            tracing::warn!(
                wait_secs = until.saturating_duration_since(Instant::now()).as_secs(),
                "data.police.uk answered 429; not calling it until then",
            );
        }
        Err(error)
    }

    /// The months the API has crimes for, newest first, each once.
    ///
    /// An empty list is an error, not "no data": the API always has months.
    pub async fn dates(&self, deadline: Instant) -> Result<Vec<YearMonth>, UpstreamError> {
        let response = self
            .send(
                self.http
                    .get(format!("{}/api/crimes-street-dates", self.base)),
                deadline,
            )
            .await?;
        let response = ok(response)?;
        let entries: Vec<DateEntry> = response.json()?;
        let mut months: Vec<YearMonth> = entries.into_iter().map(|e| e.date).collect();
        months.sort_unstable_by(|a, b| b.cmp(a));
        months.dedup();
        if months.is_empty() {
            return Err(UpstreamError::decode(
                "crimes-street-dates listed no months",
            ));
        }
        Ok(months)
    }

    /// Every crime within a mile of `centre` in `month`, counted.
    ///
    /// Anything but a 200 whose body is a list of crimes is an error. In
    /// particular a 503 (more than 10,000 crimes, or an outage) and a 404 (a
    /// month the API does not have) are never read as "no crimes".
    pub async fn month(
        &self,
        centre: Point<f64>,
        month: YearMonth,
        deadline: Instant,
    ) -> Result<MonthTally, UpstreamError> {
        let request = self
            .http
            .get(format!("{}/api/crimes-street/all-crime", self.base))
            .query(&[
                // Six decimal places is about 0.1 m. The cache key does not
                // hold these: it holds the grid cell they are the centre of.
                ("lat", format!("{:.6}", centre.y())),
                ("lng", format!("{:.6}", centre.x())),
                ("date", month.to_string()),
            ]);
        let response = self.send(request, deadline).await?;
        let crimes: Vec<Crime> = ok(response)?.json()?;
        MonthTally::count(month, &crimes).map_err(UpstreamError::decode)
    }
}

/// A 200, and nothing else. `UpstreamClient` already turns 429 and 5xx into
/// errors; this turns the remaining 4xx and the odd 204 or 3xx into one too,
/// so that only a real answer is ever counted.
fn ok(response: UpstreamResponse) -> Result<UpstreamResponse, UpstreamError> {
    let response = response.error_for_status()?;
    if response.status().as_u16() == 200 {
        Ok(response)
    } else {
        Err(UpstreamError::Status {
            status: response.status(),
        })
    }
}
