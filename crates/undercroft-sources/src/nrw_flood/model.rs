//! The WFS GeoJSON answer, and the matches read from it.
//!
//! The query filters on the point on the server (`INTERSECTS`, an exact test,
//! not an envelope match), but every feature sent back is tested again here.
//! A feature that does not hold the point, or lies nowhere near it, means the
//! filter or the axis order is not what the request asked for, and that is an
//! error: an answer that cannot be trusted is never "none".

use geo::{BoundingRect, Point, Rect};
use serde::Deserialize;
use serde_json::{Map, Value};
use time::Date;
use undercroft_geo::convert::from_geojson;
use undercroft_geo::measure::{contains_point, distance_metres};

use crate::devolved_flood::{Band, BandMatch, Layer};

/// A feature may miss the point by this much, in metres, and still count as
/// holding it: the server stores British National Grid and reprojects, so a
/// point on a polygon's edge can fall either side of it here.
const EDGE_SLACK_METRES: f64 = 2.0;

/// How far, in degrees, any part of a feature may be from the point before
/// the answer is taken to be in another CRS or axis order. A swapped
/// latitude and longitude is about 50 degrees out.
const NEAR_DEGREES: f64 = 0.5;

/// A WFS 2.0 GeoJSON answer. `features` is required, so a `GeoServer` exception
/// (XML, or JSON with `exceptions`) is a decode error, not an empty answer.
#[derive(Debug, Deserialize)]
pub(super) struct Answer {
    pub features: Vec<Feature>,
    #[serde(rename = "numberMatched")]
    pub number_matched: Option<u64>,
}

#[derive(Debug, Deserialize)]
pub(super) struct Feature {
    pub id: Option<Value>,
    pub geometry: Option<Value>,
    pub properties: Option<Map<String, Value>>,
}

/// A feature that cannot be read.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub(super) enum ReadError {
    #[error("the answer matched {matched} features but sent {sent}")]
    Truncated { matched: u64, sent: usize },
    #[error("a page of {sent} features is as many as were asked for, and no count says it is all")]
    MaybeTruncated { sent: usize },
    #[error("feature {0} has no usable geometry")]
    Geometry(String),
    #[error("feature {0} lies nowhere near the query point; the answer is not longitude/latitude")]
    Elsewhere(String),
    #[error("feature {0} was sent for the point but does not contain it")]
    NotContained(String),
    #[error("feature {feature} has `risk` {value}, which is not known")]
    UnknownRisk { feature: String, value: String },
}

impl Answer {
    /// The matches this answer holds for `point`, and the latest publication
    /// date among them.
    ///
    /// `asked` is the page size requested. The count the server gives must
    /// equal the features sent; with no count, a full page may be cut off, so
    /// only a short one is accepted.
    pub fn matches(
        &self,
        layer: Layer,
        point: Point<f64>,
        asked: usize,
    ) -> Result<(Vec<BandMatch>, Option<Date>), ReadError> {
        let sent = self.features.len();
        match self.number_matched {
            Some(matched) if matched != sent as u64 => {
                return Err(ReadError::Truncated { matched, sent });
            }
            None if sent >= asked => return Err(ReadError::MaybeTruncated { sent }),
            _ => {}
        }
        let mut matches = Vec::with_capacity(sent);
        let mut published = None;
        for (index, feature) in self.features.iter().enumerate() {
            let name = feature_name(feature, index);
            check_holds(feature, &name, point)?;
            let empty = Map::new();
            let properties = feature.properties.as_ref().unwrap_or(&empty);
            let risk = properties.get("risk").and_then(Value::as_str).unwrap_or("");
            let band = Band::parse_word(risk).ok_or_else(|| ReadError::UnknownRisk {
                feature: name.clone(),
                value: properties
                    .get("risk")
                    .map_or_else(|| "missing".to_owned(), Value::to_string),
            })?;
            let reference = properties
                .get("mm_id")
                .and_then(Value::as_str)
                .map(str::to_owned);
            if let Some(date) = properties
                .get("pub_date")
                .and_then(Value::as_str)
                .and_then(date_of)
            {
                published = published.max(Some(date));
            }
            matches.push(BandMatch {
                band,
                layer,
                reference,
            });
        }
        Ok((matches, published))
    }
}

fn feature_name(feature: &Feature, index: usize) -> String {
    match &feature.id {
        Some(Value::String(id)) => id.clone(),
        Some(other) if !other.is_null() => other.to_string(),
        _ => format!("#{index}"),
    }
}

/// Fails unless the feature's geometry holds `point` (or is within a couple
/// of metres of it) and lies where the query asked.
fn check_holds(feature: &Feature, name: &str, point: Point<f64>) -> Result<(), ReadError> {
    let bad = || ReadError::Geometry(name.to_owned());
    let value = match &feature.geometry {
        None | Some(Value::Null) => return Err(bad()),
        Some(value) => value,
    };
    let geometry = from_geojson(value).map_err(|_| bad())?;
    let rect = geometry.bounding_rect().ok_or_else(bad)?;
    if !near(rect, point) {
        return Err(ReadError::Elsewhere(name.to_owned()));
    }
    if contains_point(&geometry, point) {
        return Ok(());
    }
    match distance_metres(point, &geometry) {
        Ok(metres) if metres <= EDGE_SLACK_METRES => Ok(()),
        _ => Err(ReadError::NotContained(name.to_owned())),
    }
}

fn near(rect: Rect<f64>, point: Point<f64>) -> bool {
    let (min, max) = (rect.min(), rect.max());
    point.x() >= min.x - NEAR_DEGREES
        && point.x() <= max.x + NEAR_DEGREES
        && point.y() >= min.y - NEAR_DEGREES
        && point.y() <= max.y + NEAR_DEGREES
}

/// The date at the start of `2026-11-26` or `2022-11-28T00:00:00Z`.
fn date_of(text: &str) -> Option<Date> {
    let mut parts = text.get(..10)?.split('-');
    let year = parts.next()?.parse().ok()?;
    let month = parts.next()?.parse::<u8>().ok()?.try_into().ok()?;
    let day = parts.next()?.parse().ok()?;
    Date::from_calendar_date(year, month, day).ok()
}

#[cfg(test)]
#[allow(clippy::needless_pass_by_value, clippy::unnecessary_wraps)]
mod tests {
    use serde_json::json;
    use time::macros::date;

    use super::*;

    fn point() -> Point<f64> {
        Point::new(-3.196, 51.4935)
    }

    /// A square around the point, 0.001 degrees a side.
    fn square(risk: &str, id: &str) -> Value {
        json!({
            "type": "Feature", "id": id,
            "geometry": {"type": "MultiPolygon", "coordinates": [[[
                [-3.1965, 51.4930], [-3.1955, 51.4930], [-3.1955, 51.4940],
                [-3.1965, 51.4940], [-3.1965, 51.4930],
            ]]]},
            "properties": {"risk": risk, "mm_id": "Taff_1", "pub_date": "2026-11-26"},
        })
    }

    fn answer(features: Vec<Value>, matched: Option<u64>) -> Answer {
        let mut value = json!({"type": "FeatureCollection", "features": features});
        if let Some(matched) = matched {
            value["numberMatched"] = json!(matched);
        }
        serde_json::from_value(value).unwrap()
    }

    #[test]
    fn reads_the_band_reference_and_date() {
        let answer = answer(vec![square("High", "a.1"), square("Low", "a.2")], Some(2));
        let (matches, published) = answer.matches(Layer::Sea, point(), 500).unwrap();
        assert_eq!(matches.len(), 2);
        assert_eq!(matches[0].band, Band::High);
        assert_eq!(matches[0].layer, Layer::Sea);
        assert_eq!(matches[0].reference.as_deref(), Some("Taff_1"));
        assert_eq!(published, Some(date!(2026 - 11 - 26)));
    }

    #[test]
    fn nothing_matched_is_an_empty_answer() {
        let (matches, published) = answer(vec![], Some(0))
            .matches(Layer::Rivers, point(), 500)
            .unwrap();
        assert_eq!(matches.len(), 0);
        assert_eq!(published, None);
    }

    #[test]
    fn a_short_or_uncounted_answer_is_an_error() {
        // Fewer features than the server says it matched.
        assert_eq!(
            answer(vec![square("High", "a")], Some(3)).matches(Layer::Rivers, point(), 500),
            Err(ReadError::Truncated {
                matched: 3,
                sent: 1
            })
        );
        // No count and a full page: there may be more.
        let full = answer(vec![square("High", "a"), square("Low", "b")], None);
        assert_eq!(
            full.matches(Layer::Rivers, point(), 2),
            Err(ReadError::MaybeTruncated { sent: 2 })
        );
        // No count and a short page is the whole answer.
        assert!(full.matches(Layer::Rivers, point(), 3).is_ok());
    }

    #[test]
    fn an_exception_is_not_an_empty_answer() {
        // A GeoServer exception in JSON has no `features`.
        assert!(
            serde_json::from_value::<Answer>(
                json!({"exceptions": [{"code": "InvalidParameterValue"}]})
            )
            .is_err()
        );
        assert!(serde_json::from_str::<Answer>("<ows:ExceptionReport/>").is_err());
    }

    #[test]
    fn a_feature_that_does_not_hold_the_point_is_an_error() {
        // A feature a long way off: the answer is in another CRS or axis order.
        let mut far = square("High", "far");
        far["geometry"]["coordinates"] = json!([[[
            [51.49, -3.19],
            [51.50, -3.19],
            [51.50, -3.18],
            [51.49, -3.19]
        ]]]);
        assert_eq!(
            answer(vec![far], Some(1)).matches(Layer::Rivers, point(), 500),
            Err(ReadError::Elsewhere("far".into()))
        );
        // Near, but the point is outside it.
        let other = Point::new(-3.1990, 51.4935);
        assert_eq!(
            answer(vec![square("High", "near")], Some(1)).matches(Layer::Rivers, other, 500),
            Err(ReadError::NotContained("near".into()))
        );
        // On the edge counts as inside.
        let edge = Point::new(-3.1965, 51.4935);
        assert!(
            answer(vec![square("High", "edge")], Some(1))
                .matches(Layer::Rivers, edge, 500)
                .is_ok()
        );
    }

    #[test]
    fn an_unreadable_feature_is_an_error() {
        let mut no_geometry = square("High", "g");
        no_geometry["geometry"] = Value::Null;
        assert_eq!(
            answer(vec![no_geometry], Some(1)).matches(Layer::Rivers, point(), 500),
            Err(ReadError::Geometry("g".into()))
        );
        for risk in [json!("Very high"), json!(null), json!(3)] {
            let mut odd = square("High", "r");
            odd["properties"]["risk"] = risk;
            assert!(matches!(
                answer(vec![odd], Some(1)).matches(Layer::Rivers, point(), 500),
                Err(ReadError::UnknownRisk { .. })
            ));
        }
    }

    #[test]
    fn reads_both_date_shapes() {
        assert_eq!(date_of("2026-11-26"), Some(date!(2026 - 11 - 26)));
        assert_eq!(date_of("2022-11-28T00:00:00Z"), Some(date!(2022 - 11 - 28)));
        assert_eq!(date_of("26/11/2026"), None);
        assert_eq!(date_of(""), None);
    }
}
