//! EA OGC API Features payloads: the raw page, and the matches the cache
//! keeps.
//!
//! The upstream's `bbox` filter matches features by their *envelope*, not
//! their shape: a 2 m box in Tewkesbury returns Flood Zone 2 and 3 polygons
//! and High, Medium and Low risk bands at once. So every feature on a page is
//! tested for containment here, and only the features that really contain the
//! point are kept. Their geometry is dropped (the polygons are national tiles,
//! often hundreds of kilobytes each), and their key property is checked, so a
//! payload that cannot be classified is an error and is never cached.

use geo::{BoundingRect, Point};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use undercroft_geo::convert::from_geojson;
use undercroft_geo::measure::contains_point;

/// One page of `…/items`, as far as it is read. Unknown members are ignored.
#[derive(Debug, Deserialize)]
pub(super) struct Page {
    /// Required: a body without it is not a feature collection.
    pub features: Vec<Feature>,
    #[serde(rename = "numberMatched")]
    pub number_matched: Option<u64>,
    #[serde(default)]
    pub links: Vec<Link>,
}

impl Page {
    /// Whether the upstream says there are features after this page.
    pub fn has_next(&self, seen: u64) -> bool {
        self.links
            .iter()
            .any(|link| link.rel.as_deref() == Some("next"))
            || self.number_matched.is_some_and(|matched| seen < matched)
    }
}

#[derive(Debug, Deserialize)]
pub(super) struct Feature {
    pub id: Option<Value>,
    pub geometry: Option<Value>,
    pub properties: Option<Map<String, Value>>,
}

#[derive(Debug, Deserialize)]
pub(super) struct Link {
    pub rel: Option<String>,
}

/// A feature that cannot be read. Each one is a fetch error: a feature whose
/// shape or key property is unknown might be the one that holds the point.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum FeatureError {
    #[error("feature {feature} has no geometry")]
    NoGeometry { feature: String },
    #[error("feature {feature} has an unreadable geometry: {reason}")]
    BadGeometry { feature: String, reason: String },
    #[error(
        "feature {feature} has coordinates outside longitude/latitude ranges; \
         the response is not in CRS84"
    )]
    NotLonLat { feature: String },
    #[error("feature {feature} contains the point but has no `{key}`")]
    MissingKey { feature: String, key: &'static str },
    #[error("feature {feature} contains the point but its `{key}` is {value}, which is not known")]
    UnknownValue {
        feature: String,
        key: &'static str,
        value: String,
    },
}

/// A Flood Map for Planning flood zone. Flood Zone 1 is the absence of a
/// match.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum FloodZone {
    Zone2,
    Zone3,
}

impl FloodZone {
    /// The upstream's own code, `FZ2` or `FZ3`.
    pub const fn code(self) -> &'static str {
        match self {
            Self::Zone2 => "FZ2",
            Self::Zone3 => "FZ3",
        }
    }

    /// `FZ2`, `FZ3` and their spelled-out forms, in any case and spacing.
    /// The sub-zones 3a and 3b that some councils use are Flood Zone 3.
    fn parse(value: &str) -> Option<Self> {
        let compact: String = value
            .chars()
            .filter(|c| !c.is_whitespace() && *c != '_' && *c != '-')
            .flat_map(char::to_uppercase)
            .collect();
        let number = compact
            .strip_prefix("FLOODZONE")
            .or_else(|| compact.strip_prefix("FZ"))
            .or_else(|| compact.strip_prefix("ZONE"))
            .unwrap_or(&compact);
        match number {
            "2" => Some(Self::Zone2),
            "3" | "3A" | "3B" => Some(Self::Zone3),
            _ => None,
        }
    }
}

/// A NaFRA2 likelihood band, lowest first.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum RiskBand {
    /// Less than 0.1% (1 in 1,000) a year.
    VeryLow,
    /// 0.1% to 1% (1 in 1,000 to 1 in 100) a year.
    Low,
    /// 1% to 3.3% (1 in 100 to 1 in 30) a year.
    Medium,
    /// 3.3% (1 in 30) or more a year.
    High,
}

impl RiskBand {
    /// The upstream's own wording, e.g. `Very low`.
    pub const fn label(self) -> &'static str {
        match self {
            Self::VeryLow => "Very low",
            Self::Low => "Low",
            Self::Medium => "Medium",
            Self::High => "High",
        }
    }

    /// `High`, `Medium`, `Low` and `Very low`, in any case, with spaces,
    /// hyphens or underscores (or none) inside `Very low`.
    fn parse(value: &str) -> Option<Self> {
        let compact: String = value
            .chars()
            .filter(|c| !c.is_whitespace() && *c != '_' && *c != '-')
            .flat_map(char::to_lowercase)
            .collect();
        match compact.as_str() {
            "verylow" => Some(Self::VeryLow),
            "low" => Some(Self::Low),
            "medium" => Some(Self::Medium),
            "high" => Some(Self::High),
            _ => None,
        }
    }
}

/// A Flood Zones 2 and 3 polygon that contains the point.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ZoneMatch {
    pub zone: FloodZone,
    /// `river`, `sea` or `river and sea`.
    pub flood_source: Option<String>,
    /// How the extent was derived, e.g. `modelled and recorded`.
    pub origin: Option<String>,
}

/// A NaFRA2 risk polygon that contains the point.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BandMatch {
    pub band: RiskBand,
    /// The surface water layer's `confidence`, when it is set (it is null
    /// throughout the December 2026 data).
    pub confidence: Option<String>,
}

/// Which property a dataset is classified by, and how its matches are read.
pub(super) trait Matched: Sized {
    /// The key property, e.g. `flood_zone`.
    const KEY: &'static str;

    fn read(feature: &str, properties: &Map<String, Value>) -> Result<Self, FeatureError>;
}

impl Matched for ZoneMatch {
    const KEY: &'static str = "flood_zone";

    fn read(feature: &str, properties: &Map<String, Value>) -> Result<Self, FeatureError> {
        let value = key_value(feature, properties, Self::KEY)?;
        let zone = FloodZone::parse(value)
            .ok_or_else(|| unknown(feature, Self::KEY, &Value::from(value)))?;
        Ok(Self {
            zone,
            flood_source: text(properties, "flood_source"),
            origin: text(properties, "origin"),
        })
    }
}

impl Matched for BandMatch {
    const KEY: &'static str = "risk_band";

    fn read(feature: &str, properties: &Map<String, Value>) -> Result<Self, FeatureError> {
        let value = key_value(feature, properties, Self::KEY)?;
        let band = RiskBand::parse(value)
            .ok_or_else(|| unknown(feature, Self::KEY, &Value::from(value)))?;
        Ok(Self {
            band,
            confidence: text(properties, "confidence"),
        })
    }
}

/// The features on `page` that contain `point`, read as `M`.
///
/// A feature without a readable geometry is an error whether or not it would
/// have contained the point, because there is no telling. A feature that
/// does not contain the point is not read further, so drift in its
/// properties does not matter.
pub(super) fn contained<M: Matched>(
    page: &Page,
    point: Point<f64>,
) -> Result<Vec<M>, FeatureError> {
    let mut matches = Vec::new();
    for (index, feature) in page.features.iter().enumerate() {
        let name = feature_name(feature, index);
        if !contains(feature, &name, point)? {
            continue;
        }
        let empty = Map::new();
        let properties = feature.properties.as_ref().unwrap_or(&empty);
        matches.push(M::read(&name, properties)?);
    }
    Ok(matches)
}

fn contains(feature: &Feature, name: &str, point: Point<f64>) -> Result<bool, FeatureError> {
    let geometry = match &feature.geometry {
        None | Some(Value::Null) => {
            return Err(FeatureError::NoGeometry {
                feature: name.to_owned(),
            });
        }
        Some(value) => from_geojson(value).map_err(|e| FeatureError::BadGeometry {
            feature: name.to_owned(),
            reason: e.to_string(),
        })?,
    };
    // A response in British National Grid (or any projected CRS) would put
    // every polygon far from a longitude/latitude point, and every check would
    // silently come back clear. Refuse it instead.
    if let Some(rect) = geometry.bounding_rect() {
        let (min, max) = (rect.min(), rect.max());
        if !(min.x >= -180.0 && max.x <= 180.0 && min.y >= -90.0 && max.y <= 90.0) {
            return Err(FeatureError::NotLonLat {
                feature: name.to_owned(),
            });
        }
    }
    Ok(contains_point(&geometry, point))
}

/// The feature's `id`, or its position on the page.
fn feature_name(feature: &Feature, index: usize) -> String {
    match &feature.id {
        Some(Value::String(id)) => id.clone(),
        Some(Value::Number(id)) => id.to_string(),
        _ => format!("#{index}"),
    }
}

/// A non-blank string property.
fn key_value<'a>(
    feature: &str,
    properties: &'a Map<String, Value>,
    key: &'static str,
) -> Result<&'a str, FeatureError> {
    match properties.get(key) {
        Some(Value::String(value)) if !value.trim().is_empty() => Ok(value),
        None | Some(Value::Null) => Err(FeatureError::MissingKey {
            feature: feature.to_owned(),
            key,
        }),
        Some(other) => Err(unknown(feature, key, other)),
    }
}

/// `value` is shown as JSON, e.g. `"Severe"` or `3`.
fn unknown(feature: &str, key: &'static str, value: &Value) -> FeatureError {
    FeatureError::UnknownValue {
        feature: feature.to_owned(),
        key,
        value: value.to_string(),
    }
}

/// An optional descriptive property, as text: a string (trimmed, non-empty)
/// or a number. Anything else is treated as absent.
fn text(properties: &Map<String, Value>, key: &str) -> Option<String> {
    match properties.get(key)? {
        Value::String(value) => Some(value.trim().to_owned()).filter(|v| !v.is_empty()),
        Value::Number(value) => Some(value.to_string()),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    const POINT: (f64, f64) = (-2.0, 52.0);

    fn point() -> Point<f64> {
        Point::new(POINT.0, POINT.1)
    }

    /// A square of side `2 * half` degrees around `centre`.
    fn square(centre: (f64, f64), half: f64) -> Value {
        let (x, y) = centre;
        json!({"type": "Polygon", "coordinates": [[
            [x - half, y - half], [x + half, y - half], [x + half, y + half],
            [x - half, y + half], [x - half, y - half]
        ]]})
    }

    #[allow(clippy::needless_pass_by_value)]
    fn page(features: Value) -> Page {
        serde_json::from_value(json!({"type": "FeatureCollection", "features": features})).unwrap()
    }

    #[allow(clippy::needless_pass_by_value)]
    fn feature(id: &str, geometry: Value, properties: Value) -> Value {
        json!({"type": "Feature", "id": id, "geometry": geometry, "properties": properties})
    }

    #[test]
    fn only_features_containing_the_point_are_kept() {
        // Both envelopes cover the point, as the upstream's bbox filter
        // would report, but only the first polygon contains it: the second
        // is an L whose notch holds the point.
        let l_shape = json!({"type": "Polygon", "coordinates": [[
            [-2.01, 51.99], [-1.99, 51.99], [-1.99, 51.995], [-2.005, 51.995],
            [-2.005, 52.01], [-2.01, 52.01], [-2.01, 51.99]
        ]]});
        let page = page(json!([
            feature(
                "a",
                square(POINT, 0.001),
                json!({"flood_zone": "FZ2", "flood_source": "river", "origin": "modelled"})
            ),
            feature("b", l_shape, json!({"flood_zone": "FZ3"})),
            feature("c", square((-1.0, 52.0), 0.001), json!({})),
        ]));

        let matches: Vec<ZoneMatch> = contained(&page, point()).unwrap();

        assert_eq!(
            matches,
            [ZoneMatch {
                zone: FloodZone::Zone2,
                flood_source: Some("river".into()),
                origin: Some("modelled".into()),
            }]
        );
    }

    #[test]
    fn a_hole_is_outside() {
        let donut = json!({"type": "MultiPolygon", "coordinates": [[
            [[-2.01, 51.99], [-1.99, 51.99], [-1.99, 52.01], [-2.01, 52.01], [-2.01, 51.99]],
            [[-2.001, 51.999], [-1.999, 51.999], [-1.999, 52.001], [-2.001, 52.001], [-2.001, 51.999]]
        ]]});
        let page = page(json!([feature("a", donut, json!({"risk_band": "High"}))]));

        assert_eq!(contained::<BandMatch>(&page, point()).unwrap(), []);
    }

    #[test]
    fn an_empty_page_has_no_matches() {
        assert_eq!(
            contained::<BandMatch>(&page(json!([])), point()).unwrap(),
            []
        );
    }

    #[test]
    fn a_page_without_features_is_not_a_page() {
        assert!(serde_json::from_value::<Page>(json!({"type": "FeatureCollection"})).is_err());
        assert!(serde_json::from_value::<Page>(json!({"features": {}})).is_err());
    }

    #[test]
    fn unknown_members_are_ignored() {
        let page: Page = serde_json::from_value(json!({
            "type": "FeatureCollection",
            "timeStamp": "2026-12-07T20:56:21.119Z",
            "numberMatched": 1, "numberReturned": 1,
            "links": [{"rel": "self", "href": "x", "type": "application/geo+json"}],
            "features": [{
                "type": "Feature", "id": "rofsw.1", "geometry_name": "shape",
                "bbox": [-2.1, 51.9, -1.9, 52.1],
                "geometry": square(POINT, 0.001),
                "properties": {"risk_band": "Medium", "confidence": null, "shape_area": null, "new_field": 1}
            }]
        }))
        .unwrap();

        assert_eq!(
            contained::<BandMatch>(&page, point()).unwrap(),
            [BandMatch {
                band: RiskBand::Medium,
                confidence: None
            }]
        );
        assert!(!page.has_next(1));
    }

    #[test]
    fn a_missing_or_unknown_key_on_a_containing_feature_is_an_error() {
        let cases = [
            (json!({}), "has no `risk_band`"),
            (json!({"risk_band": null}), "has no `risk_band`"),
            (json!({"risk_band": " "}), "is \" \""),
            (json!({"risk_band": "Severe"}), "is \"Severe\""),
            (json!({"risk_band": 3}), "is 3,"),
        ];
        for (properties, message) in cases {
            let page = page(json!([feature(
                "rofsw.9",
                square(POINT, 0.001),
                properties.clone()
            )]));
            let err = contained::<BandMatch>(&page, point()).unwrap_err();
            assert!(err.to_string().contains("rofsw.9"), "{err}");
            assert!(err.to_string().contains(message), "{properties}: {err}");
        }

        let null_properties =
            json!([{"type": "Feature", "geometry": square(POINT, 0.001), "properties": null}]);
        assert_eq!(
            contained::<ZoneMatch>(&page(null_properties), point()).unwrap_err(),
            FeatureError::MissingKey {
                feature: "#0".into(),
                key: "flood_zone"
            }
        );
    }

    #[test]
    fn a_missing_key_elsewhere_does_not_matter() {
        let page = page(json!([feature(
            "far",
            square((-1.0, 52.0), 0.001),
            json!({})
        )]));
        assert_eq!(contained::<ZoneMatch>(&page, point()).unwrap(), []);
    }

    #[test]
    fn an_unreadable_geometry_is_an_error_wherever_it_is() {
        let cases = [
            (json!(null), "has no geometry"),
            (
                json!({"type": "Polygon", "coordinates": "x"}),
                "unreadable geometry",
            ),
        ];
        for (geometry, message) in cases {
            let page = page(json!([feature("f", geometry, json!({"risk_band": "Low"}))]));
            let err = contained::<BandMatch>(&page, point()).unwrap_err();
            assert!(err.to_string().contains(message), "{err}");
        }
        let missing = page(json!([{"type": "Feature", "properties": {"risk_band": "Low"}}]));
        assert!(matches!(
            contained::<BandMatch>(&missing, point()),
            Err(FeatureError::NoGeometry { .. })
        ));
    }

    #[test]
    fn projected_coordinates_are_refused() {
        // Tewkesbury in British National Grid metres.
        let bng = square((389_653.0, 233_630.0), 50.0);
        let page = page(json!([feature("f", bng, json!({"flood_zone": "FZ3"}))]));
        assert!(matches!(
            contained::<ZoneMatch>(&page, point()),
            Err(FeatureError::NotLonLat { .. })
        ));
    }

    #[test]
    fn zones_parse_in_their_usual_spellings() {
        for (value, zone) in [
            ("FZ2", Some(FloodZone::Zone2)),
            ("fz3", Some(FloodZone::Zone3)),
            (" FZ 3 ", Some(FloodZone::Zone3)),
            ("Flood Zone 2", Some(FloodZone::Zone2)),
            ("Zone 3", Some(FloodZone::Zone3)),
            ("FZ3b", Some(FloodZone::Zone3)),
            ("3", Some(FloodZone::Zone3)),
            ("FZ1", None),
            ("FZ4", None),
            ("high", None),
            ("", None),
        ] {
            assert_eq!(FloodZone::parse(value), zone, "{value:?}");
        }
    }

    #[test]
    fn bands_parse_in_their_usual_spellings() {
        for (value, band) in [
            ("High", Some(RiskBand::High)),
            ("MEDIUM", Some(RiskBand::Medium)),
            ("low", Some(RiskBand::Low)),
            ("Very low", Some(RiskBand::VeryLow)),
            ("Very Low", Some(RiskBand::VeryLow)),
            ("very_low", Some(RiskBand::VeryLow)),
            ("Verylow", Some(RiskBand::VeryLow)),
            ("Very high", None),
            ("None", None),
        ] {
            assert_eq!(RiskBand::parse(value), band, "{value:?}");
        }
        assert!(RiskBand::High > RiskBand::Medium);
        assert!(RiskBand::Low > RiskBand::VeryLow);
        assert!(FloodZone::Zone3 > FloodZone::Zone2);
    }

    #[test]
    fn more_pages_are_announced_by_a_next_link_or_the_count() {
        let next: Page = serde_json::from_value(json!({
            "features": [], "links": [{"rel": "next", "href": "x"}]
        }))
        .unwrap();
        assert!(next.has_next(0));

        let counted: Page =
            serde_json::from_value(json!({"features": [], "numberMatched": 30})).unwrap();
        assert!(counted.has_next(25));
        assert!(!counted.has_next(30));
    }
}
