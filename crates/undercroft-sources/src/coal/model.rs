//! The Coal Authority's `ArcGIS` feature services: what a point query answers,
//! and when that answer can be trusted.
//!
//! `ArcGIS` answers a failed query with HTTP 200 and an `error` body, and one
//! with more matches than it will send with `exceededTransferLimit`. Either
//! must be an error here: an empty answer is what turns into "not in a mining
//! area", so only a well-formed, complete, empty answer may.

use serde::{Deserialize, Serialize};
use undercroft_upstream::UpstreamError;

/// A feature a point query matched. The layers' polygons carry only a label.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Hit {
    /// `FEATURE_TY`, e.g. `Development High Risk Area - Subject to Change`.
    pub feature_type: Option<String>,
}

/// The parts of an `ArcGIS` `query` answer used here.
#[derive(Debug, Deserialize)]
pub(super) struct QueryResponse {
    error: Option<ServiceError>,
    features: Option<Vec<Feature>>,
    #[serde(default, rename = "exceededTransferLimit")]
    exceeded_transfer_limit: bool,
}

#[derive(Debug, Deserialize)]
struct ServiceError {
    code: Option<i64>,
    message: Option<String>,
    details: Option<Vec<String>>,
}

#[derive(Debug, Deserialize)]
struct Feature {
    attributes: Option<Attributes>,
}

#[derive(Debug, Deserialize)]
struct Attributes {
    #[serde(rename = "FEATURE_TY")]
    feature_type: Option<String>,
}

impl QueryResponse {
    /// The matches, if the answer is a complete one for `layer`.
    pub(super) fn hits(self, layer: &str) -> Result<Vec<Hit>, UpstreamError> {
        if let Some(error) = self.error {
            let details = error.details.unwrap_or_default().join("; ");
            return Err(UpstreamError::decode(format!(
                "{layer} answered with an error body: code {}, {:?} {details}",
                error
                    .code
                    .map_or_else(|| "unknown".to_owned(), |c| c.to_string()),
                error.message.unwrap_or_default(),
            )));
        }
        // A layer that cannot say what is at the point has not said that
        // nothing is: `features` must be there, even when it is empty.
        let Some(features) = self.features else {
            return Err(UpstreamError::decode(format!(
                "{layer} answered with neither features nor an error"
            )));
        };
        if self.exceeded_transfer_limit {
            return Err(UpstreamError::decode(format!(
                "{layer} said it had more matches than it sent for one point"
            )));
        }
        Ok(features
            .into_iter()
            .map(|feature| Hit {
                feature_type: feature.attributes.and_then(|a| a.feature_type),
            })
            .collect())
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use undercroft_upstream::ErrorChain;

    use super::*;

    fn hits(body: serde_json::Value) -> Result<Vec<Hit>, UpstreamError> {
        serde_json::from_value::<QueryResponse>(body)
            .unwrap()
            .hits("DevelopmentHighRiskArea")
    }

    #[test]
    fn a_match_is_a_hit_with_its_label() {
        let found = hits(json!({
            "features": [{"attributes": {"FEATURE_TY": "Development High Risk Area - Subject to Change"}}]
        }))
        .unwrap();

        assert_eq!(
            found,
            [Hit {
                feature_type: Some("Development High Risk Area - Subject to Change".into())
            }]
        );
    }

    #[test]
    fn an_empty_complete_answer_is_no_match() {
        assert_eq!(hits(json!({"features": []})).unwrap(), []);
    }

    #[test]
    fn an_error_body_is_an_error_whatever_the_status() {
        let error = hits(json!({
            "error": {"code": 499, "message": "Token Required", "details": []}
        }))
        .unwrap_err();

        let text = ErrorChain(&error).to_string();
        assert!(text.contains("Token Required"), "{text}");
    }

    #[test]
    fn an_answer_with_no_features_is_not_an_empty_one() {
        for body in [json!({}), json!({"features": null}), json!({"count": 0})] {
            assert!(hits(body.clone()).is_err(), "{body}");
        }
    }

    #[test]
    fn an_answer_that_ran_past_the_transfer_limit_is_partial() {
        let error = hits(json!({
            "features": [{"attributes": {"FEATURE_TY": "x"}}],
            "exceededTransferLimit": true
        }))
        .unwrap_err();

        let text = ErrorChain(&error).to_string();
        assert!(text.contains("more matches"), "{text}");
    }

    #[test]
    fn a_feature_without_attributes_still_counts_as_a_match() {
        let found = hits(json!({"features": [{}]})).unwrap();

        assert_eq!(found, [Hit { feature_type: None }]);
    }
}
