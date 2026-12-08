//! The two data.police.uk requests, on one client: one rate limit, one circuit
//! breaker and one concurrency bound for every call a report makes.

use std::time::Duration;

use geo::Point;
use undercroft_core::SourceId;
use undercroft_upstream::{
    BreakerPolicy, BuildError, Instant, RateLimit, RetryPolicy, SourcePolicy, UpstreamClient,
    UpstreamConfig, UpstreamError, UpstreamResponse, Url,
};

use super::model::{Crime, DateEntry, MonthTally, YearMonth};

/// The public API.
pub const DEFAULT_BASE_URL: &str = "https://data.police.uk";

/// Months in flight at once for one report. The rate limit below sets the
/// pace (3 a second, so about one request a third of a second), and a town's
/// month answers in well under a second, so this only matters for a slow
/// dense area: it keeps one report from holding every connection.
pub(super) const CONCURRENCY: usize = 3;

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
}

impl PoliceClient {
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
            max_concurrency: CONCURRENCY,
            // A dense cell can answer every one of its months with that
            // deterministic 503. Failing fast limits a report to one wave of
            // them (at most `CONCURRENCY`), and a threshold above the default
            // 5 stops two such reports opening the breaker for everyone else.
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
        })
    }

    /// The months the API has crimes for, newest first, each once.
    ///
    /// An empty list is an error, not "no data": the API always has months.
    pub async fn dates(&self, deadline: Instant) -> Result<Vec<YearMonth>, UpstreamError> {
        let response = self
            .http
            .get(format!("{}/api/crimes-street-dates", self.base))
            .send(deadline)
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
        let response = self
            .http
            .get(format!("{}/api/crimes-street/all-crime", self.base))
            .query(&[
                // Six decimal places is about 0.1 m, and the same text goes
                // in the cache key.
                ("lat", format!("{:.6}", centre.y())),
                ("lng", format!("{:.6}", centre.x())),
                ("date", month.to_string()),
            ])
            .send(deadline)
            .await?;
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
