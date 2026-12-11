//! The London Planning Datahub's application search.
//!
//! The GLA's Planning London Datahub fronts an Elasticsearch index of
//! applications that the boroughs send it daily. Its guest endpoint
//! (`/api-guest/applications/_search`) takes an Elasticsearch query as a
//! `POST` body. It publishes no limits or licence, so the client is
//! conservative: a few requests a second, a bounded query, and every answer
//! checked for the partial results Elasticsearch gives when it times out.

use std::time::Duration;

use geo::Point;
use serde_json::json;
use time::Date;
use time::macros::format_description;
use undercroft_core::SourceId;
use undercroft_upstream::{
    BreakerState, BuildError, Instant, RateLimit, SourcePolicy, StatusCode, UpstreamClient,
    UpstreamConfig, UpstreamError, Url, header,
};

use super::model::{Collected, DatahubResponse, Page, datahub_application};

/// The Datahub's host; the endpoint is at `/api-guest/applications/_search`.
pub const DEFAULT_BASE_URL: &str = "https://planningdata.london.gov.uk";

const PATH: &str = "/api-guest/applications/_search";

/// The most applications asked for at once.
pub const PAGE_SIZE: u32 = 100;

/// The fields asked for: no applicant, agent or case officer details, and no
/// polygons.
const SOURCE_FIELDS: &[&str] = &[
    "lpa_app_no",
    "lpa_name",
    "borough",
    "description",
    "decision",
    "status",
    "decision_date",
    "valid_date",
    "development_type",
    "site_name",
    "site_number",
    "street_name",
    "secondary_street_name",
    "locality",
    "postcode",
    "url_planning_app",
    "centroid",
];

/// The client for the Datahub. Cheap to clone.
#[derive(Debug, Clone)]
pub struct DatahubClient {
    http: UpstreamClient,
    url: String,
}

impl DatahubClient {
    pub fn new(config: &UpstreamConfig) -> Result<Self, BuildError> {
        Self::build(config, DEFAULT_BASE_URL)
    }

    /// Calls `base_url` instead of the Datahub, e.g. a mock server in tests.
    pub fn with_base_url(config: &UpstreamConfig, base_url: &Url) -> Result<Self, BuildError> {
        Self::build(config, base_url.as_str())
    }

    fn build(config: &UpstreamConfig, base_url: &str) -> Result<Self, BuildError> {
        let policy = SourcePolicy {
            timeout: Duration::from_secs(6),
            // No published limit; one report makes at most two requests, and
            // the cache answers repeats for a day.
            rate_limit: Some(RateLimit::per_second(2).with_burst(4)),
            max_body_bytes: 4 * 1024 * 1024,
            ..SourcePolicy::default()
        };
        Ok(Self {
            http: UpstreamClient::new(SourceId::LondonPlanningDatahub, policy, config)?,
            url: format!("{}{PATH}", base_url.trim_end_matches('/')),
        })
    }

    /// Where this client's circuit breaker is.
    pub fn breaker_state(&self) -> BreakerState {
        self.http.breaker_state()
    }

    /// Every application made since `since` within `radius_metres` of
    /// `point`, nearest first, up to [`PAGE_SIZE`].
    pub async fn near(
        &self,
        point: Point<f64>,
        radius_metres: f64,
        since: Date,
        deadline: Instant,
    ) -> Result<Page, UpstreamError> {
        self.search(point, radius_metres, since, false, deadline)
            .await
    }

    /// The same for major developments only (a development type starting
    /// "Major").
    pub async fn majors(
        &self,
        point: Point<f64>,
        radius_metres: f64,
        since: Date,
        deadline: Instant,
    ) -> Result<Page, UpstreamError> {
        self.search(point, radius_metres, since, true, deadline)
            .await
    }

    async fn search(
        &self,
        point: Point<f64>,
        radius_metres: f64,
        since: Date,
        majors_only: bool,
        deadline: Instant,
    ) -> Result<Page, UpstreamError> {
        let centre = json!({"lat": round(point.y()), "lon": round(point.x())});
        let since = since
            .format(format_description!("[day]/[month]/[year]"))
            .map_err(UpstreamError::decode)?;
        let mut filter = vec![
            json!({"geo_distance": {
                "distance": format!("{radius_metres:.0}m"),
                "centroid": centre,
            }}),
            // Made since then, or with no date at all: an application the
            // borough has not dated must not drop out of the search.
            json!({"bool": {
                "should": [
                    {"range": {"valid_date": {"gte": since, "format": "dd/MM/yyyy"}}},
                    {"bool": {"must_not": {"exists": {"field": "valid_date"}}}},
                ],
                "minimum_should_match": 1,
            }}),
        ];
        if majors_only {
            filter.push(json!({"prefix": {"development_type": "Major"}}));
        }
        let body = json!({
            "size": PAGE_SIZE,
            "track_total_hits": true,
            "_source": SOURCE_FIELDS,
            "query": {"bool": {"filter": filter}},
            "sort": [{"_geo_distance": {
                "centroid": centre,
                "order": "asc",
                "unit": "m",
            }}],
        });
        let response = self
            .http
            .post(&self.url)
            .header(
                header::CONTENT_TYPE,
                header::HeaderValue::from_static("application/json"),
            )
            .body(body.to_string())
            .send(deadline)
            .await?
            .error_for_status()?;
        if response.status() != StatusCode::OK {
            return Err(UpstreamError::Status {
                status: response.status(),
            });
        }
        let answer: DatahubResponse = response.json()?;
        // A search that ran out of time, or lost a shard, answers with what
        // it had: that is not "everything nearby".
        if answer.timed_out || answer.shards.is_some_and(|shards| shards.failed > 0) {
            return Err(UpstreamError::decode(
                "the search timed out or a shard failed, so its answer is partial",
            ));
        }
        let mut total = answer.hits.total.value;
        let found = answer.hits.hits.len() as u64;
        if answer.hits.total.relation != "eq" {
            // The count stopped at a limit: there are more than it says.
            total = total.max(found.saturating_add(1));
        }
        let mut collected = Collected::new();
        for hit in answer.hits.hits {
            collected.push(datahub_application(hit.source));
        }
        Page::build(point, collected, total)
    }
}

/// Coordinates to 6 decimal places, about 0.1 m.
fn round(degrees: f64) -> f64 {
    (degrees * 1e6).round() / 1e6
}
