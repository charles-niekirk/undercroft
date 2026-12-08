//! The planning.data.gov.uk `entity.json` requests.

use std::time::Duration;

use undercroft_core::SourceId;
use undercroft_upstream::{
    BuildError, Instant, RateLimit, SourcePolicy, StatusCode, UpstreamClient, UpstreamConfig,
    UpstreamError,
};

use super::model::{FIELDS, Response};

/// The public service.
pub const DEFAULT_BASE_URL: &str = "https://www.planning.data.gov.uk";

/// The most entities planning.data returns per request; a larger `limit` is
/// answered with a 422.
pub(super) const MAX_LIMIT: u32 = 500;

/// Where the entities are matched.
#[derive(Debug, Clone, Copy)]
pub(super) enum Filter<'a> {
    /// Entities whose geometry contains the point (`latitude`, `longitude`).
    /// Both are pre-formatted, so the request and its cache key agree.
    Containing {
        latitude: &'a str,
        longitude: &'a str,
    },
    /// Entities whose geometry intersects a WKT polygon.
    Intersecting { wkt: &'a str },
}

#[derive(Debug, Clone)]
pub(super) struct PlanningClient {
    http: UpstreamClient,
    /// Without a trailing slash.
    base: String,
}

impl PlanningClient {
    /// Where this client's circuit breaker is.
    pub(super) fn breaker_state(&self) -> undercroft_upstream::BreakerState {
        self.http.breaker_state()
    }

    pub fn new(config: &UpstreamConfig, base_url: &str) -> Result<Self, BuildError> {
        let policy = SourcePolicy {
            // Answers take 0.1–0.6 s; the report's deadline is 6 s.
            timeout: Duration::from_secs(4),
            // No published limit; the docs ask for polite use. A report makes
            // three requests, and the cache answers repeats for 7 days.
            rate_limit: Some(RateLimit::per_second(10).with_burst(30)),
            ..SourcePolicy::default()
        };
        Ok(Self {
            http: UpstreamClient::new(SourceId::PlanningData, policy, config)?,
            base: base_url.trim_end_matches('/').to_owned(),
        })
    }

    /// `GET /entity.json` for `datasets`, matched by `filter`. Any status
    /// other than 200 is an error: planning.data answers a bad parameter with
    /// a 422, and that must never read as "nothing here". (429 and 5xx are
    /// errors already, after the client's retries.)
    pub async fn entities(
        &self,
        filter: Filter<'_>,
        datasets: &[&str],
        deadline: Instant,
    ) -> Result<Response, UpstreamError> {
        let mut query: Vec<(&str, &str)> = match filter {
            Filter::Containing {
                latitude,
                longitude,
            } => vec![("latitude", latitude), ("longitude", longitude)],
            Filter::Intersecting { wkt } => {
                vec![("geometry", wkt), ("geometry_relation", "intersects")]
            }
        };
        query.extend(datasets.iter().map(|d| ("dataset", *d)));
        query.extend(FIELDS.iter().map(|f| ("field", *f)));
        let limit = MAX_LIMIT.to_string();
        query.push(("limit", &limit));

        let response = self
            .http
            .get(format!("{}/entity.json", self.base))
            .query(&query)
            .send(deadline)
            .await?;
        if response.status() != StatusCode::OK {
            return Err(UpstreamError::Status {
                status: response.status(),
            });
        }
        response.json()
    }
}
