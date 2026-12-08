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
use time::format_description::well_known::Rfc3339;
use time::macros::format_description;
use time::{Date, Duration, Month, OffsetDateTime, PrimitiveDateTime, Time};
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
/// The three times are RFC 3339 in UTC. The EA sends UK local time with no
/// offset; see [`uk_local_to_utc`].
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
            time_raised: raw.time_raised.as_deref().and_then(uk_local_to_utc),
            time_severity_changed: raw
                .time_severity_changed
                .as_deref()
                .and_then(uk_local_to_utc),
            time_message_changed: raw
                .time_message_changed
                .as_deref()
                .and_then(uk_local_to_utc),
        })
    }
}

/// The EA's `2026-07-01T12:00:00` (UK local time, no offset) as RFC 3339 in
/// UTC (`2026-07-01T11:00:00Z`), so a client does not have to guess the zone.
/// `None` if the text is not a time: the time is information, not something a
/// card depends on, so it is left out rather than failing the decode.
///
/// There is no time zone database here, so British Summer Time is worked out
/// from its rule: it runs from 01:00 UTC on the last Sunday in March to 01:00
/// UTC on the last Sunday in October. A local time in the hour that does not
/// exist in spring is read as GMT, and one in the hour that happens twice in
/// autumn as BST.
pub(super) fn uk_local_to_utc(local: &str) -> Option<String> {
    let format = format_description!("[year]-[month]-[day]T[hour]:[minute]:[second]");
    // The EA sometimes sends fractional seconds or a zone; only the plain form
    // is trusted.
    let local = PrimitiveDateTime::parse(local, format).ok()?;
    let year = local.year();
    // Local times at which BST starts (01:00 GMT = 02:00 BST) and ends.
    let starts = PrimitiveDateTime::new(
        last_sunday(year, Month::March)?,
        Time::from_hms(2, 0, 0).ok()?,
    );
    let ends = PrimitiveDateTime::new(
        last_sunday(year, Month::October)?,
        Time::from_hms(2, 0, 0).ok()?,
    );
    let utc = if local >= starts && local < ends {
        local - Duration::hours(1)
    } else {
        local
    };
    utc.assume_utc().format(&Rfc3339).ok()
}

fn last_sunday(year: i32, month: Month) -> Option<Date> {
    // March and October both have 31 days.
    let last = Date::from_calendar_date(year, month, 31).ok()?;
    last.checked_sub(Duration::days(i64::from(
        last.weekday().number_days_from_sunday(),
    )))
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
        assert_eq!(warning.time_raised.as_deref(), Some("2026-12-07T16:30:08Z"));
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

    #[test]
    fn uk_local_times_become_utc() {
        for (local, utc) in [
            // Winter: GMT, unchanged.
            ("2026-12-07T09:12:09", "2026-12-07T09:12:09Z"),
            // Summer: BST, an hour ahead.
            ("2026-07-01T12:00:00", "2026-07-01T11:00:00Z"),
            // 2026: BST starts on 29 March and ends on 25 October.
            ("2026-03-29T01:30:00", "2026-03-29T01:30:00Z"),
            ("2026-03-29T02:00:00", "2026-03-29T01:00:00Z"),
            ("2026-10-25T00:30:00", "2026-10-24T23:30:00Z"),
            ("2026-10-25T01:30:00", "2026-10-25T00:30:00Z"),
            ("2026-10-25T02:00:00", "2026-10-25T02:00:00Z"),
            // A leap year, and a year that starts its months on other weekdays.
            ("2028-08-15T00:00:00", "2028-08-14T23:00:00Z"),
        ] {
            assert_eq!(uk_local_to_utc(local).as_deref(), Some(utc), "{local}");
        }
    }

    #[test]
    fn times_that_are_not_times_are_left_out() {
        for bad in [
            "",
            "yesterday",
            "2026-12-07",
            "2026-13-07T09:12:09",
            "2026-12-07T09:12:09Z",
        ] {
            assert_eq!(uk_local_to_utc(bad), None, "{bad}");
        }
    }
}
