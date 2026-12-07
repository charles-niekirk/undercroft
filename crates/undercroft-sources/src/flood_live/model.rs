//! Environment Agency flood-monitoring payloads: the raw responses, and the
//! decoded records the cache keeps.
//!
//! The raw types read only the fields we use and tolerate everything else
//! (the service is a beta and adds fields). What a card's severity depends on
//! is not tolerated when missing: a warning without a level or an area, or
//! with a level outside 1 to 4, fails the decode. That fails the fetch, so the
//! response is not cached and the card becomes `UNAVAILABLE`, instead of a
//! warning being quietly dropped.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use time::OffsetDateTime;
use undercroft_upstream::UpstreamError;

/// `{"items": [...]}`, the shape of every list endpoint.
#[derive(Debug, Deserialize)]
pub(super) struct List<T> {
    pub items: Vec<T>,
}

/// One entry of `/id/floods`.
#[derive(Debug, Deserialize)]
pub(super) struct RawWarning {
    #[serde(rename = "floodAreaID")]
    flood_area_id: Option<String>,
    #[serde(rename = "floodArea")]
    flood_area: Option<RawWarningArea>,
    description: Option<String>,
    severity: Option<String>,
    #[serde(rename = "severityLevel")]
    severity_level: Option<i64>,
    message: Option<String>,
    #[serde(rename = "isTidal")]
    is_tidal: Option<bool>,
    #[serde(rename = "timeRaised")]
    time_raised: Option<String>,
    #[serde(rename = "timeSeverityChanged")]
    time_severity_changed: Option<String>,
    #[serde(rename = "timeMessageChanged")]
    time_message_changed: Option<String>,
}

#[derive(Debug, Deserialize)]
struct RawWarningArea {
    notation: Option<String>,
}

/// One entry of `/id/floodAreas`.
#[derive(Debug, Deserialize)]
pub(super) struct RawArea {
    notation: Option<String>,
    label: Option<String>,
    description: Option<String>,
    lat: Option<f64>,
    long: Option<f64>,
}

/// A flood warning or alert, as the cache keeps it.
///
/// The three times are the EA's own, as sent: UK local time with no offset.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Warning {
    /// The flood area it applies to (`notation`, e.g. `061WAF23ThmsTrbs`).
    pub area: String,
    /// The area's description, e.g. "Clanfield Brook for Clanfield Village".
    pub description: Option<String>,
    /// 1 severe warning, 2 warning, 3 alert, 4 no longer in force.
    pub level: u8,
    pub severity: Option<String>,
    pub message: Option<String>,
    pub is_tidal: Option<bool>,
    pub time_raised: Option<String>,
    pub time_severity_changed: Option<String>,
    pub time_message_changed: Option<String>,
}

impl Warning {
    /// Whether the warning is in force. Level 4 stays in the list for a while
    /// after a warning is withdrawn.
    pub fn is_active(&self) -> bool {
        (1..=3).contains(&self.level)
    }
}

impl TryFrom<RawWarning> for Warning {
    type Error = UpstreamError;

    fn try_from(raw: RawWarning) -> Result<Self, Self::Error> {
        let area = raw
            .flood_area_id
            .or_else(|| raw.flood_area.and_then(|a| a.notation))
            .ok_or_else(|| UpstreamError::decode("a flood warning has no flood area"))?;
        check_notation(&area)?;
        let level = raw
            .severity_level
            .ok_or_else(|| UpstreamError::decode(format!("warning for {area} has no level")))?;
        let level = u8::try_from(level)
            .ok()
            .filter(|level| (1..=4).contains(level))
            .ok_or_else(|| {
                UpstreamError::decode(format!("warning for {area} has an unknown level {level}"))
            })?;
        Ok(Self {
            area,
            description: raw.description,
            level,
            severity: raw.severity,
            message: raw.message,
            is_tidal: raw.is_tidal,
            time_raised: raw.time_raised,
            time_severity_changed: raw.time_severity_changed,
            time_message_changed: raw.time_message_changed,
        })
    }
}

/// What `/id/floods` answered, and when.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Floods {
    /// When the list was fetched from the EA (not when it was read from the
    /// cache). The source refuses to answer from a list that is too old.
    #[serde(with = "time::serde::rfc3339")]
    pub fetched_at: OffsetDateTime,
    pub warnings: Vec<Warning>,
}

/// A flood warning or alert area near the property.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Area {
    pub notation: String,
    pub label: String,
    /// The area's centre, used only to decide which polygons to fetch first.
    pub lat: Option<f64>,
    pub long: Option<f64>,
}

impl TryFrom<RawArea> for Area {
    type Error = UpstreamError;

    fn try_from(raw: RawArea) -> Result<Self, Self::Error> {
        let notation = raw
            .notation
            .ok_or_else(|| UpstreamError::decode("a flood area has no notation"))?;
        check_notation(&notation)?;
        Ok(Self {
            label: raw
                .label
                .or(raw.description)
                .unwrap_or_else(|| notation.clone()),
            notation,
            lat: raw.lat,
            long: raw.long,
        })
    }
}

/// What `/id/floodAreas` answered.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Areas {
    pub areas: Vec<Area>,
}

/// A flood area's boundary: always a GeoJSON `MultiPolygon` (WGS84), checked
/// when it was fetched so that an unusable boundary is never cached.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Boundary {
    pub geometry: Value,
}

/// An area's boundary reduced to fit on a card, worked out once per area
/// because simplifying a large boundary takes a while. `None` if it would not
/// fit even when simplified as far as it goes.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Display {
    pub geometry: Option<Value>,
}

/// A flood area notation goes into a URL path and a cache key, so it is
/// checked: the EA's are letters, digits, hyphens and underscores.
pub(super) fn check_notation(notation: &str) -> Result<(), UpstreamError> {
    let valid = !notation.is_empty()
        && notation.len() <= 64
        && notation
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_');
    if valid {
        Ok(())
    } else {
        Err(UpstreamError::decode(format!(
            "unexpected flood area notation {notation:?}"
        )))
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn warning(value: &Value) -> Result<Warning, UpstreamError> {
        serde_json::from_value::<RawWarning>(value.clone())
            .unwrap()
            .try_into()
    }

    #[test]
    fn a_warning_reads_the_fields_we_use() {
        let warning = warning(&json!({
            "@id": "http://example/ignored",
            "description": "Clanfield Brook",
            "floodArea": { "notation": "061WAF23ThmsTrbs", "county": "Oxfordshire" },
            "floodAreaID": "061WAF23ThmsTrbs",
            "isTidal": false,
            "message": "High river levels.",
            "severity": "Flood alert",
            "severityLevel": 3,
            "timeRaised": "2026-12-07T16:30:08",
            "somethingNew": [1, 2, 3]
        }))
        .unwrap();
        assert_eq!(warning.area, "061WAF23ThmsTrbs");
        assert_eq!(warning.level, 3);
        assert!(warning.is_active());
        assert_eq!(warning.time_raised.as_deref(), Some("2026-12-07T16:30:08"));
    }

    #[test]
    fn the_area_falls_back_to_the_nested_notation() {
        let warning = warning(&json!({
            "floodArea": { "notation": "122WAC953" },
            "severityLevel": 4
        }))
        .unwrap();
        assert_eq!(warning.area, "122WAC953");
        assert!(!warning.is_active());
    }

    #[test]
    fn a_warning_that_cannot_be_rated_fails_the_decode() {
        for bad in [
            json!({ "floodAreaID": "A1" }),
            json!({ "floodAreaID": "A1", "severityLevel": 0 }),
            json!({ "floodAreaID": "A1", "severityLevel": 5 }),
            json!({ "floodAreaID": "A1", "severityLevel": 256 }),
            json!({ "severityLevel": 3 }),
            json!({ "floodAreaID": "../etc", "severityLevel": 3 }),
        ] {
            assert!(warning(&bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn an_area_needs_a_notation_and_labels_itself() {
        let area = |value: Value| Area::try_from(serde_json::from_value::<RawArea>(value).unwrap());
        let area_with_label = area(json!({ "notation": "A1", "label": "Lower Avon", "lat": 51.4 }));
        assert_eq!(area_with_label.unwrap().label, "Lower Avon");
        assert_eq!(area(json!({ "notation": "A1" })).unwrap().label, "A1");
        assert!(area(json!({ "label": "No notation" })).is_err());
    }
}
