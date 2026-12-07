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
use utoipa::ToSchema;

/// The media type of every error body.
pub const PROBLEM_JSON: &str = "application/problem+json";

/// An RFC 9457 problem details object.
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
    /// The postcode in the request is not a syntactically valid UK postcode.
    #[error("{0}")]
    InvalidPostcode(String),
    /// The postcode is well formed but unknown or terminated.
    #[error("{0}")]
    PostcodeNotFound(String),
    /// The request exceeded the server's time limit.
    #[error("the request took too long")]
    Timeout,
    /// A dependency the endpoint needs is not available.
    #[error("{0}")]
    NotReady(String),
    /// Something went wrong that the client cannot fix. Details stay in the logs.
    #[error("internal error")]
    Internal,
}

impl ApiError {
    /// The HTTP status for this error.
    #[must_use]
    pub fn status(&self) -> StatusCode {
        match self {
            Self::RouteNotFound | Self::PostcodeNotFound(_) => StatusCode::NOT_FOUND,
            Self::MethodNotAllowed => StatusCode::METHOD_NOT_ALLOWED,
            Self::InvalidPostcode(_) => StatusCode::UNPROCESSABLE_ENTITY,
            Self::Timeout => StatusCode::GATEWAY_TIMEOUT,
            Self::NotReady(_) => StatusCode::SERVICE_UNAVAILABLE,
            Self::Internal => StatusCode::INTERNAL_SERVER_ERROR,
        }
    }

    /// The stable slug that ends the problem `type` URI.
    fn slug(&self) -> &'static str {
        match self {
            Self::RouteNotFound => "route-not-found",
            Self::MethodNotAllowed => "method-not-allowed",
            Self::InvalidPostcode(_) => "invalid-postcode",
            Self::PostcodeNotFound(_) => "postcode-not-found",
            Self::Timeout => "timeout",
            Self::NotReady(_) => "not-ready",
            Self::Internal => "internal",
        }
    }

    fn title(&self) -> &'static str {
        match self {
            Self::RouteNotFound => "Not found",
            Self::MethodNotAllowed => "Method not allowed",
            Self::InvalidPostcode(_) => "Invalid postcode",
            Self::PostcodeNotFound(_) => "Postcode not found",
            Self::Timeout => "Request timed out",
            Self::NotReady(_) => "Service not ready",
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

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let mut response = (self.status(), Json(self.problem())).into_response();
        response
            .headers_mut()
            .insert(header::CONTENT_TYPE, HeaderValue::from_static(PROBLEM_JSON));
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
}
