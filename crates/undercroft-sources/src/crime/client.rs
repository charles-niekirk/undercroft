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

/// Months in flight at once for one report. 13 requests a report, so two
/// waves at most; the rate limit below is what keeps the pace polite.
pub(super) const CONCURRENCY: usize = 6;

/// Our own limit: 10 requests a second, with no burst beyond that, against
/// the 15 a second (burst 30) the API allows.
const RATE_LIMIT: RateLimit = RateLimit::per_second(10);

/// A [`UpstreamClient`] for data.police.uk.
#[derive(Debug, Clone)]
pub(super) struct PoliceClient {
    http: UpstreamClient,
    base: String,
}

impl PoliceClient {
    pub fn new(config: &UpstreamConfig, base_url: Option<&Url>) -> Result<Self, BuildError> {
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
            rate_limit: Some(RATE_LIMIT),
            max_concurrency: CONCURRENCY,
            // A report can, by design, make ~12 of those 503s in a row for
            // one dense cell. Fail fast limits it to a wave, and a higher
            // threshold than the default 5 stops one such cell opening the
            // breaker for everyone else.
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
