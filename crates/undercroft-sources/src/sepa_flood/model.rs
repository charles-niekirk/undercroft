//! The `ArcGIS` REST query answer, and the matches read from it.
//!
//! `ArcGIS` reports a failed query as `{"error": …}` with HTTP 200, and cuts
//! a long answer off with `exceededTransferLimit`. Both are errors here, as is
//! any feature whose band or scenario is not the one the layer is for: an
//! answer that cannot be trusted is never "none". The query tests the point
//! against the polygons on the server (an exact intersection, not an envelope
//! match; the polygons themselves run to tens of megabytes, so they are not
//! fetched).

use serde::Deserialize;
use serde_json::{Map, Value};
use time::{Date, OffsetDateTime};

use crate::devolved_flood::{Band, BandMatch, Layer};

/// An `ArcGIS` `query` answer: either an `error` or `features`.
#[derive(Debug, Deserialize)]
pub(super) struct Answer {
    pub error: Option<Value>,
    pub features: Option<Vec<Feature>>,
    #[serde(rename = "exceededTransferLimit", default)]
    pub exceeded_transfer_limit: bool,
}

#[derive(Debug, Deserialize)]
pub(super) struct Feature {
    pub attributes: Option<Map<String, Value>>,
}

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub(super) enum ReadError {
    #[error("the service answered with an error: {0}")]
    Service(String),
    #[error("the answer has no `features`")]
    NoFeatures,
    #[error("the answer was cut off (`exceededTransferLimit`)")]
    Truncated,
    #[error("a feature has no attributes")]
    NoAttributes,
    #[error("a feature has `PROB` {found}, but this layer holds {expected:?} likelihood")]
    WrongBand { found: String, expected: Band },
    #[error("a feature has `SOURCE` {found}, but this layer holds {expected} flooding")]
    WrongSource {
        found: String,
        expected: &'static str,
    },
    #[error("a feature is for the scenario {0}, not the present day")]
    WrongScenario(String),
}

/// What `SOURCE` holds on every feature of a layer for `layer`. The layers are
/// asked for by number, so this is what notices SEPA renumbering them: an
/// inland point read from a coastal layer would come back clear.
const fn source_of(layer: Layer) -> &'static str {
    match layer {
        Layer::Rivers => "River",
        Layer::Sea => "Coastal",
        Layer::SurfaceWater => "Surface Water",
    }
}

impl Answer {
    /// The matches this answer holds, for a layer of `layer` and `expected`
    /// likelihood, and the latest issue date among them.
    pub fn matches(
        &self,
        layer: Layer,
        expected: Band,
    ) -> Result<(Vec<BandMatch>, Option<Date>), ReadError> {
        if let Some(error) = &self.error {
            return Err(ReadError::Service(error.to_string()));
        }
        let features = self.features.as_ref().ok_or(ReadError::NoFeatures)?;
        if self.exceeded_transfer_limit {
            return Err(ReadError::Truncated);
        }
        let mut matches = Vec::with_capacity(features.len());
        let mut issued = None;
        for feature in features {
            let attributes = feature.attributes.as_ref().ok_or(ReadError::NoAttributes)?;
            let text = |key: &str| attributes.get(key).and_then(Value::as_str);
            let found = text("PROB").unwrap_or("").trim();
            if parse_prob(found) != Some(expected) {
                return Err(ReadError::WrongBand {
                    found: found.to_owned(),
                    expected,
                });
            }
            let source = text("SOURCE").unwrap_or("").trim();
            if !source.eq_ignore_ascii_case(source_of(layer)) {
                return Err(ReadError::WrongSource {
                    found: source.to_owned(),
                    expected: source_of(layer),
                });
            }
            let scenario = text("SCENARIO").unwrap_or("").trim();
            if !scenario.eq_ignore_ascii_case("present day") {
                return Err(ReadError::WrongScenario(scenario.to_owned()));
            }
            if let Some(date) = attributes
                .get("ISSUE_DATE")
                .and_then(Value::as_i64)
                .and_then(date_of)
            {
                issued = issued.max(Some(date));
            }
            matches.push(BandMatch {
                band: expected,
                layer,
                reference: text("REFERENCE").map(str::to_owned),
            });
        }
        Ok((matches, issued))
    }
}

/// `H`, `M` and `L`, as `PROB` holds them.
fn parse_prob(value: &str) -> Option<Band> {
    match value.to_ascii_uppercase().as_str() {
        "H" => Some(Band::High),
        "M" => Some(Band::Medium),
        "L" => Some(Band::Low),
        _ => None,
    }
}

/// An `ArcGIS` date: milliseconds since the Unix epoch.
fn date_of(millis: i64) -> Option<Date> {
    OffsetDateTime::from_unix_timestamp(millis.div_euclid(1000))
        .ok()
        .map(OffsetDateTime::date)
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use time::macros::date;

    use super::*;

    fn answer(value: Value) -> Answer {
        serde_json::from_value(value).unwrap()
    }

    fn feature(prob: &str) -> Value {
        json!({"attributes": {
            "PROB": prob, "SOURCE": "River", "SCENARIO": "Present Day", "BAND_DESC": "Appropriate",
            "REFERENCE": "HA_015", "ISSUE_DATE": 1_740_441_600_000_i64,
        }})
    }

    #[test]
    fn reads_the_band_reference_and_issue_date() {
        let (matches, issued) = answer(json!({"features": [feature("M")]}))
            .matches(Layer::Rivers, Band::Medium)
            .unwrap();
        assert_eq!(matches.len(), 1);
        assert_eq!(matches[0].band, Band::Medium);
        assert_eq!(matches[0].reference.as_deref(), Some("HA_015"));
        assert_eq!(issued, Some(date!(2025 - 02 - 25)));
    }

    #[test]
    fn no_features_is_an_empty_answer_but_a_missing_list_is_not() {
        let (matches, issued) = answer(json!({"features": []}))
            .matches(Layer::Sea, Band::High)
            .unwrap();
        assert_eq!(matches.len(), 0);
        assert_eq!(issued, None);
        assert_eq!(
            answer(json!({"fields": []})).matches(Layer::Sea, Band::High),
            Err(ReadError::NoFeatures)
        );
    }

    #[test]
    fn an_error_with_a_200_is_an_error() {
        let result = answer(json!({"error": {"code": 400, "message": "Failed to execute query."}}))
            .matches(Layer::Rivers, Band::High);
        assert!(matches!(result, Err(ReadError::Service(m)) if m.contains("Failed to execute")));
    }

    #[test]
    fn a_cut_off_answer_is_an_error_not_a_shorter_one() {
        assert_eq!(
            answer(json!({"features": [feature("H")], "exceededTransferLimit": true}))
                .matches(Layer::Rivers, Band::High),
            Err(ReadError::Truncated)
        );
    }

    #[test]
    fn a_feature_of_the_wrong_band_source_or_scenario_is_an_error() {
        assert!(matches!(
            answer(json!({"features": [feature("L")]})).matches(Layer::Rivers, Band::High),
            Err(ReadError::WrongBand { .. })
        ));
        assert!(matches!(
            answer(json!({"features": [feature("")]})).matches(Layer::Rivers, Band::High),
            Err(ReadError::WrongBand { .. })
        ));
        let mut other = feature("H");
        other["attributes"]["SOURCE"] = json!("Coastal");
        assert!(matches!(
            answer(json!({"features": [other]})).matches(Layer::Rivers, Band::High),
            Err(ReadError::WrongSource { .. })
        ));
        let mut unlabelled = feature("H");
        unlabelled["attributes"]["SOURCE"] = Value::Null;
        assert!(matches!(
            answer(json!({"features": [unlabelled]})).matches(Layer::Rivers, Band::High),
            Err(ReadError::WrongSource { .. })
        ));
        let mut future = feature("M");
        future["attributes"]["SCENARIO"] = json!("Climate Change");
        assert!(matches!(
            answer(json!({"features": [future]})).matches(Layer::Rivers, Band::Medium),
            Err(ReadError::WrongScenario(_))
        ));
        assert_eq!(
            answer(json!({"features": [{}]})).matches(Layer::Rivers, Band::Medium),
            Err(ReadError::NoAttributes)
        );
    }

    #[test]
    fn a_null_issue_date_is_fine() {
        let mut undated = feature("H");
        undated["attributes"]["ISSUE_DATE"] = Value::Null;
        let (matches, issued) = answer(json!({"features": [undated]}))
            .matches(Layer::Rivers, Band::High)
            .unwrap();
        assert_eq!(matches.len(), 1);
        assert_eq!(issued, None);
    }
}
