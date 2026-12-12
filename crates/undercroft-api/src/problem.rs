//! RFC 9457 `application/problem+json` errors.
//!
//! [`Problem`] is the wire shape and the OpenAPI schema. [`ApiError`] is what handlers
//! return: each variant fixes a status, a stable `type` URI and a title, so every
//! failure of a kind looks the same to clients. Later PRs add variants here rather
//! than building ad-hoc error bodies.

use axum::{
    Json,
    http::{HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
};
use serde::Serialize;
use undercroft_sources::postcodes::GeocodeError;
use utoipa::ToSchema;

/// The media type of every error body.
pub const PROBLEM_JSON: &str = "application/problem+json";

/// An RFC 9457 problem details object.
///
/// `type` is `urn:undercroft:problem:<slug>`, where the slug is one of:
///
/// - `invalid-postcode` (422): the postcode is missing or not a UK postcode.
/// - `invalid-uprn` (422): the UPRN is not 1 to 12 digits.
/// - `unsupported-territory` (422): the postcode is in the Channel Islands or
///   the Isle of Man.
/// - `postcode-not-found` (404): the postcode is unknown, terminated, or has
///   no location yet.
/// - `unauthorized` (401): `/v1` needs `Authorization: Bearer <key>` with a
///   live API key. Missing, malformed, unknown and revoked keys all get the
///   same body.
/// - `rate-limited` (429): this API key has used its requests for now;
///   `Retry-After` says how many seconds to wait.
/// - `saved-report-limit` (429): this API key holds as many unexpired saved
///   reports as it may; `Retry-After` says when enough expire to save again.
/// - `invalid-body` (400): a request body that is not the JSON the endpoint
///   takes.
/// - `saved-report-not-found` (404): no saved report has this id, or it has
///   expired. The two are not told apart.
/// - `route-not-found` (404) and `method-not-allowed` (405).
/// - `geocoder-unavailable` (503): the postcode lookup service is down.
/// - `not-ready` (503): a dependency the endpoint needs is not available.
/// - `overloaded` (503): too many API key checks are running; `Retry-After`
///   says when to try again.
/// - `report-expiring` (503): a report to save holds data that may be kept
///   for less than an hour more; `Retry-After` says when fresh data can be
///   fetched.
/// - `timeout` (504): the postcode lookup, or the request as a whole, took too
///   long.
/// - `internal` (500): an unexpected error; details stay in the server's logs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct Problem {
    /// A URI reference that identifies the problem type. Stable: safe to match on.
    #[serde(rename = "type")]
    #[schema(example = "urn:undercroft:problem:invalid-postcode")]
    pub type_uri: String,
    /// A short, human-readable summary of the problem type.
    #[schema(example = "Invalid postcode")]
    pub title: String,
    /// The HTTP status code.
    #[schema(example = 422)]
    pub status: u16,
    /// A human-readable explanation specific to this occurrence.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

/// An error a handler can return. It renders as a [`Problem`].
#[derive(Debug, thiserror::Error)]
pub enum ApiError {
    /// No route matches the request path.
    #[error("no route for this path")]
    RouteNotFound,
    /// The path exists but not for this method.
    #[error("method not allowed")]
    MethodNotAllowed,
    /// No live API key was given. Deliberately one message for every cause, so
    /// a response never says whether a key exists or was revoked.
    #[error("send a valid API key as `Authorization: Bearer <key>`")]
    Unauthorized,
    /// The API key has used its quota. `Retry-After` carries the wait.
    #[error("this API key's rate limit is used up; retry after {retry_after_secs} s")]
    RateLimited {
        /// Whole seconds until a request will be accepted, rounded up.
        retry_after_secs: u64,
    },
    /// The API key already holds as many unexpired saved reports as it may.
    /// `Retry-After` carries the wait until enough of them expire to save again.
    #[error(
        "this API key holds {limit} unexpired saved reports, as many as it may; retry after \
         {retry_after_secs} s, when enough have expired"
    )]
    SavedReportLimit {
        /// The most unexpired saved reports a key may hold.
        limit: u32,
        /// Whole seconds until enough of the key's saved reports expire for
        /// one more, rounded up.
        retry_after_secs: u64,
    },
    /// The request body is not the JSON the endpoint takes.
    #[error("{0}")]
    InvalidBody(String),
    /// The postcode in the request is not a syntactically valid UK postcode.
    #[error("{0}")]
    InvalidPostcode(String),
    /// The UPRN in the request is not a valid UPRN.
    #[error("{0}")]
    InvalidUprn(String),
    /// The postcode is well formed but unknown, terminated, or has no location.
    #[error("{0}")]
    PostcodeNotFound(String),
    /// No saved report has this id, or it has expired. Deliberately one
    /// message for both, so a response never says whether an id existed.
    #[error("no saved report has this id; saved reports expire, after 30 days at most")]
    SavedReportNotFound,
    /// The postcode is valid but outside the UK nations Undercroft covers
    /// (the Channel Islands and the Isle of Man).
    #[error("{0}")]
    UnsupportedTerritory(String),
    /// The postcode lookup service failed, so no report can be built. Details
    /// stay in the logs.
    #[error("the postcode lookup service is unavailable; try again shortly")]
    GeocoderUnavailable,
    /// The request exceeded the server's time limit.
    #[error("the request took too long")]
    Timeout,
    /// A dependency the endpoint needs is not available.
    #[error("{0}")]
    NotReady(String),
    /// The report to save holds data that must be deleted too soon for the
    /// snapshot to be worth keeping. `Retry-After` carries the wait until the
    /// data is fetched afresh.
    #[error(
        "this report holds data that may be kept for less than an hour more, so it is not \
         saved; retry after {retry_after_secs} s, when it will be fetched afresh"
    )]
    ReportExpiring {
        /// Whole seconds until the data's limit has passed, rounded up.
        retry_after_secs: u64,
    },
    /// Too many API key checks are in progress to start another now.
    #[error("the server is busy checking API keys; retry shortly")]
    Overloaded,
    /// Something went wrong that the client cannot fix. Details stay in the logs.
    #[error("internal error")]
    Internal,
}

impl ApiError {
    /// The HTTP status for this error.
    #[must_use]
    pub fn status(&self) -> StatusCode {
        match self {
            Self::Unauthorized => StatusCode::UNAUTHORIZED,
            Self::RateLimited { .. } | Self::SavedReportLimit { .. } => {
                StatusCode::TOO_MANY_REQUESTS
            }
            Self::InvalidBody(_) => StatusCode::BAD_REQUEST,
            Self::RouteNotFound | Self::PostcodeNotFound(_) | Self::SavedReportNotFound => {
                StatusCode::NOT_FOUND
            }
            Self::MethodNotAllowed => StatusCode::METHOD_NOT_ALLOWED,
            Self::InvalidPostcode(_) | Self::InvalidUprn(_) | Self::UnsupportedTerritory(_) => {
                StatusCode::UNPROCESSABLE_ENTITY
            }
            Self::Timeout => StatusCode::GATEWAY_TIMEOUT,
            Self::NotReady(_)
            | Self::GeocoderUnavailable
            | Self::Overloaded
            | Self::ReportExpiring { .. } => StatusCode::SERVICE_UNAVAILABLE,
            Self::Internal => StatusCode::INTERNAL_SERVER_ERROR,
        }
    }

    /// The stable slug that ends the problem `type` URI.
    fn slug(&self) -> &'static str {
        match self {
            Self::RouteNotFound => "route-not-found",
            Self::MethodNotAllowed => "method-not-allowed",
            Self::Unauthorized => "unauthorized",
            Self::RateLimited { .. } => "rate-limited",
            Self::SavedReportLimit { .. } => "saved-report-limit",
            Self::InvalidBody(_) => "invalid-body",
            Self::InvalidPostcode(_) => "invalid-postcode",
            Self::InvalidUprn(_) => "invalid-uprn",
            Self::PostcodeNotFound(_) => "postcode-not-found",
            Self::SavedReportNotFound => "saved-report-not-found",
            Self::UnsupportedTerritory(_) => "unsupported-territory",
            Self::GeocoderUnavailable => "geocoder-unavailable",
            Self::Timeout => "timeout",
            Self::NotReady(_) => "not-ready",
            Self::Overloaded => "overloaded",
            Self::ReportExpiring { .. } => "report-expiring",
            Self::Internal => "internal",
        }
    }

    fn title(&self) -> &'static str {
        match self {
            Self::RouteNotFound => "Not found",
            Self::MethodNotAllowed => "Method not allowed",
            Self::Unauthorized => "Unauthorized",
            Self::RateLimited { .. } => "Too many requests",
            Self::SavedReportLimit { .. } => "Saved report limit reached",
            Self::InvalidBody(_) => "Invalid request body",
            Self::InvalidPostcode(_) => "Invalid postcode",
            Self::InvalidUprn(_) => "Invalid UPRN",
            Self::PostcodeNotFound(_) => "Postcode not found",
            Self::SavedReportNotFound => "Saved report not found",
            Self::UnsupportedTerritory(_) => "Unsupported territory",
            Self::GeocoderUnavailable => "Postcode lookup unavailable",
            Self::Timeout => "Request timed out",
            Self::NotReady(_) => "Service not ready",
            Self::Overloaded => "Server busy",
            Self::ReportExpiring { .. } => "Report data expiring",
            Self::Internal => "Internal server error",
        }
    }

    /// The problem details body for this error.
    #[must_use]
    pub fn problem(&self) -> Problem {
        Problem {
            type_uri: format!("urn:undercroft:problem:{}", self.slug()),
            title: self.title().to_owned(),
            status: self.status().as_u16(),
            detail: match self {
                Self::Internal => None,
                other => Some(other.to_string()),
            },
        }
    }
}

impl From<GeocodeError> for ApiError {
    /// Each variant as its doc comment says. Lookup failures are logged here
    /// and reach the client without their upstream details.
    fn from(error: GeocodeError) -> Self {
        match error {
            GeocodeError::NotFound { .. }
            | GeocodeError::Terminated { .. }
            | GeocodeError::NoLocation { .. } => Self::PostcodeNotFound(error.to_string()),
            GeocodeError::Unsupported { .. } => Self::UnsupportedTerritory(error.to_string()),
            GeocodeError::Timeout => Self::Timeout,
            GeocodeError::Upstream(_) | GeocodeError::Panicked(_) => {
                tracing::error!(%error, "geocoding failed");
                Self::GeocoderUnavailable
            }
        }
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let mut response = (self.status(), Json(self.problem())).into_response();
        let headers = response.headers_mut();
        headers.insert(header::CONTENT_TYPE, HeaderValue::from_static(PROBLEM_JSON));
        match self {
            Self::Unauthorized => {
                headers.insert(
                    header::WWW_AUTHENTICATE,
                    HeaderValue::from_static(r#"Bearer realm="undercroft""#),
                );
            }
            Self::RateLimited { retry_after_secs }
            | Self::ReportExpiring { retry_after_secs }
            | Self::SavedReportLimit {
                retry_after_secs, ..
            } => {
                headers.insert(header::RETRY_AFTER, HeaderValue::from(retry_after_secs));
            }
            Self::Overloaded => {
                headers.insert(header::RETRY_AFTER, HeaderValue::from_static("1"));
            }
            _ => {}
        }
        response
    }
}

#[cfg(test)]
mod tests {
    use axum::{body::to_bytes, http::header, response::IntoResponse as _};

    use super::{ApiError, PROBLEM_JSON};

    #[tokio::test]
    async fn renders_problem_json() {
        let response =
            ApiError::InvalidPostcode("`XYZ` is not a UK postcode".into()).into_response();

        assert_eq!(response.status(), 422);
        assert_eq!(response.headers()[header::CONTENT_TYPE], PROBLEM_JSON);
        let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
        let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(
            json,
            serde_json::json!({
                "type": "urn:undercroft:problem:invalid-postcode",
                "title": "Invalid postcode",
                "status": 422,
                "detail": "`XYZ` is not a UK postcode",
            })
        );
    }

    #[test]
    fn every_problem_type_is_documented_in_the_schema() {
        use utoipa::PartialSchema as _;

        let schema = serde_json::to_string(&super::Problem::schema()).unwrap();
        for error in [
            ApiError::RouteNotFound,
            ApiError::MethodNotAllowed,
            ApiError::Unauthorized,
            ApiError::RateLimited {
                retry_after_secs: 1,
            },
            ApiError::SavedReportLimit {
                limit: 1,
                retry_after_secs: 1,
            },
            ApiError::InvalidBody(String::new()),
            ApiError::SavedReportNotFound,
            ApiError::ReportExpiring {
                retry_after_secs: 1,
            },
            ApiError::InvalidPostcode(String::new()),
            ApiError::InvalidUprn(String::new()),
            ApiError::PostcodeNotFound(String::new()),
            ApiError::UnsupportedTerritory(String::new()),
            ApiError::GeocoderUnavailable,
            ApiError::Timeout,
            ApiError::NotReady(String::new()),
            ApiError::Overloaded,
            ApiError::Internal,
        ] {
            let problem = error.problem();
            let slug = problem
                .type_uri
                .trim_start_matches("urn:undercroft:problem:");
            assert!(
                schema.contains(&format!("`{slug}` ({})", problem.status)),
                "{slug} is not documented"
            );
        }
    }

    #[test]
    fn unauthorized_asks_for_a_bearer_token() {
        let response = ApiError::Unauthorized.into_response();

        assert_eq!(response.status(), 401);
        assert_eq!(
            response.headers()[header::WWW_AUTHENTICATE],
            r#"Bearer realm="undercroft""#
        );
    }

    #[test]
    fn rate_limited_says_when_to_retry() {
        let response = ApiError::RateLimited {
            retry_after_secs: 7,
        }
        .into_response();

        assert_eq!(response.status(), 429);
        assert_eq!(response.headers()[header::RETRY_AFTER], "7");
    }

    #[test]
    fn internal_errors_do_not_leak_detail() {
        assert_eq!(ApiError::Internal.problem().detail, None);
    }

    #[test]
    fn statuses_match_the_architecture() {
        assert_eq!(ApiError::PostcodeNotFound(String::new()).status(), 404);
        assert_eq!(ApiError::InvalidPostcode(String::new()).status(), 422);
        assert_eq!(ApiError::NotReady(String::new()).status(), 503);
        assert_eq!(ApiError::Timeout.status(), 504);
    }

    mod geocode_errors {
        use std::sync::Arc;

        use undercroft_sources::postcodes::{GeocodeError, Territory};
        use undercroft_upstream::UpstreamError;

        use super::super::ApiError;

        fn problem(error: GeocodeError) -> (u16, String) {
            let problem = ApiError::from(error).problem();
            (problem.status, problem.type_uri)
        }

        #[test]
        fn the_postcodes_fault_is_404_or_422() {
            let postcode = || "BA1 1LN".parse().unwrap();
            let not_found = (404, "urn:undercroft:problem:postcode-not-found".to_owned());

            assert_eq!(
                problem(GeocodeError::NotFound {
                    postcode: postcode()
                }),
                not_found
            );
            assert_eq!(
                problem(GeocodeError::NoLocation {
                    postcode: postcode()
                }),
                not_found
            );
            assert_eq!(
                problem(GeocodeError::Unsupported {
                    postcode: "JE2 3AB".parse().unwrap(),
                    territory: Territory::ChannelIslands,
                }),
                (
                    422,
                    "urn:undercroft:problem:unsupported-territory".to_owned()
                )
            );
        }

        #[test]
        fn a_failed_lookup_is_503_or_504_without_upstream_detail() {
            assert_eq!(
                problem(GeocodeError::Timeout),
                (504, "urn:undercroft:problem:timeout".to_owned())
            );

            let failed =
                ApiError::from(GeocodeError::Upstream(Arc::new(UpstreamError::CircuitOpen)))
                    .problem();
            assert_eq!(failed.status, 503);
            assert_eq!(
                failed.type_uri,
                "urn:undercroft:problem:geocoder-unavailable"
            );
            assert!(!failed.detail.unwrap().contains("circuit"));

            assert_eq!(
                problem(GeocodeError::Panicked("boom".into())),
                (
                    503,
                    "urn:undercroft:problem:geocoder-unavailable".to_owned()
                )
            );
        }
    }
}
