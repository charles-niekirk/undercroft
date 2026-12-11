//! EA payloads: the raw OGC API Features page and WFS answer, and the
//! matches the cache keeps.
//!
//! As for the flood datasets (see `flood_risk::model`), the upstream's `bbox`
//! filter matches feature *envelopes*, not shapes, so every feature on a page
//! is measured here against the property's point. A feature whose geometry
//! cannot be read, or which lies nowhere near the point (a response in another
//! CRS or axis order), is an error and never a quiet non-match: an unreadable
//! feature might be the one that matters.

use geo::{BoundingRect, Point, Rect, coord};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use undercroft_geo::convert::from_geojson;
use undercroft_geo::measure::distance_metres;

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
    /// Whether the page links to a next one.
    pub fn has_next_link(&self) -> bool {
        self.links
            .iter()
            .any(|link| link.rel.as_deref() == Some("next"))
    }
}

#[derive(Debug, Deserialize)]
pub(super) struct Feature {
    pub id: Option<Value>,
    /// The feature's own envelope, `[minX, minY, maxX, maxY]` (or 3D).
    pub bbox: Option<Value>,
    pub geometry: Option<Value>,
    pub properties: Option<Map<String, Value>>,
}

impl Feature {
    /// The feature's `id` as text, used to spot a feature sent twice.
    pub fn key(&self) -> Option<String> {
        match &self.id {
            Some(Value::String(id)) => Some(id.clone()),
            Some(Value::Number(id)) => Some(id.to_string()),
            _ => None,
        }
    }
}

#[derive(Debug, Deserialize)]
pub(super) struct Link {
    pub rel: Option<String>,
}

/// A WFS 2.0 GeoJSON answer. Both members are required, so an XML exception
/// report, an HTML error page or a bare `{}` never reads as "no features".
#[derive(Debug, Deserialize)]
pub(super) struct WfsAnswer {
    pub features: Vec<WfsFeature>,
    #[serde(rename = "numberMatched")]
    pub number_matched: u64,
}

#[derive(Debug, Deserialize)]
pub(super) struct WfsFeature {
    pub properties: Option<Map<String, Value>>,
}

/// A feature that cannot be read.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum FeatureError {
    #[error("feature {feature} has no geometry")]
    NoGeometry { feature: String },
    #[error("feature {feature} has an unreadable geometry: {reason}")]
    BadGeometry { feature: String, reason: String },
    #[error("feature {feature} has an unreadable bbox: {bbox}")]
    BadBbox { feature: String, bbox: String },
    #[error(
        "feature {feature} lies nowhere near the query point; the response is not \
         longitude/latitude (CRS84), or its axes are swapped"
    )]
    Elsewhere { feature: String },
}

/// A historic landfill site within the search radius.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LandfillSite {
    /// The EA's reference, e.g. `EAHLD00782`.
    pub reference: Option<String>,
    pub name: Option<String>,
    pub address: Option<String>,
    /// Geodesic metres from the property's point to the site's boundary;
    /// zero when the point is on the site.
    pub distance_metres: f64,
    /// When waste was first and last deposited, as `YYYY-MM-DD`.
    pub first_input: Option<String>,
    pub last_input: Option<String>,
    /// What the site took, in the dataset's own categories (`inert`,
    /// `industrial`, `commercial`, `household`, `special`, `liquid sludge`,
    /// `unknown`).
    pub waste: Vec<String>,
    /// The dataset marks the site as a point with a buffer drawn round it,
    /// not a surveyed boundary.
    pub approximate_extent: bool,
}

/// A polygon of the coastal erosion map that contains the point.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ErosionZone {
    /// The shoreline management plan's name for the stretch of coast.
    pub frontage: Option<String>,
    /// The defence type there, e.g. `Natural` or `Revetment - Permeable`.
    pub defence: Option<String>,
    /// How far, in metres, erosion is mapped to reach inland by the epoch.
    pub erosion_metres: Option<f64>,
    /// The shoreline management plan policy for the epoch, for the
    /// plan-delivered scenario only.
    pub policy: Option<String>,
}

/// Which of the EA's two reservoir failure scenarios an extent is for.
/// Neither is known to contain the other everywhere, so both are read.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum Extent {
    /// Failure while the local rivers have already overflowed.
    WetDay,
    /// Failure with the rivers at normal levels.
    DryDay,
}

impl Extent {
    /// The WFS type name, which also names the cache key.
    pub const fn type_name(self) -> &'static str {
        match self {
            Self::WetDay => "Reservoir_Flood_Extents_Wet_Day",
            Self::DryDay => "Reservoir_Flood_Extents_Dry_Day",
        }
    }

    /// The dataset's id on the platform.
    pub const fn dataset(self) -> &'static str {
        match self {
            Self::WetDay => "d81646cf-37e5-4e71-bbcf-b7d5b9ca3a1c",
            Self::DryDay => "c66ee97f-49d2-454e-9a19-d48a47bd22ad",
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::WetDay => "wet day",
            Self::DryDay => "dry day",
        }
    }
}

/// A reservoir whose flood extent contains the point. The undertaker is
/// not kept: small or private reservoirs can be owned by individuals.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Reservoir {
    pub name: String,
    /// The lead local flood authority.
    pub council: Option<String>,
    /// `High-risk` or the like, the Reservoirs Act designation.
    pub designation: Option<String>,
}

/// How a feature of one dataset becomes a stored match.
pub(super) trait Read: Sized {
    /// `distance` is zero when the point is on the feature.
    fn read(properties: &Map<String, Value>, distance: f64) -> Self;
}

impl Read for LandfillSite {
    fn read(p: &Map<String, Value>, distance: f64) -> Self {
        let yes = |key: &str| matches!(p.get(key), Some(Value::String(v)) if v.eq_ignore_ascii_case("yes"));
        let waste = [
            ("inert", "inert"),
            ("industrial", "industrial"),
            ("commercial", "commercial"),
            ("household", "household"),
            ("special", "special"),
            ("liqsludge", "liquid sludge"),
            ("wasteunk", "unknown"),
        ]
        .into_iter()
        .filter(|(key, _)| yes(key))
        .map(|(_, label)| label.to_owned())
        .collect();
        Self {
            reference: text(p, "hld_ref"),
            name: text(p, "site_name"),
            address: text(p, "site_add"),
            distance_metres: distance,
            first_input: date(p, "firstinput"),
            last_input: date(p, "lastinput"),
            waste,
            // `buff_point` is `Yes` for the 962 sites drawn as a buffer round
            // a point, not a surveyed boundary.
            approximate_extent: yes("buff_point"),
        }
    }
}

/// Which erosion collection a zone came from decides which fields hold its
/// distance and policy.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub enum Scenario {
    /// Shoreline management plan policies delivered.
    Plan,
    /// No further intervention: defences are not maintained.
    NoIntervention,
}

/// The end of an NCERM period.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub enum Epoch {
    /// Medium term, up to 2055.
    By2055,
    /// Long term, up to 2105.
    By2105,
}

impl Epoch {
    pub const fn year(self) -> u16 {
        match self {
            Self::By2055 => 2055,
            Self::By2105 => 2105,
        }
    }
}

/// Reads an erosion zone from the collection for `scenario` and `epoch`.
pub(super) fn erosion_zone(
    properties: &Map<String, Value>,
    scenario: Scenario,
    epoch: Epoch,
) -> ErosionZone {
    let distance_key = match (scenario, epoch) {
        (Scenario::Plan, Epoch::By2055) => "smp2055_0",
        (Scenario::Plan, Epoch::By2105) => "smp2105_0",
        (Scenario::NoIntervention, Epoch::By2055) => "nfi2055_0",
        (Scenario::NoIntervention, Epoch::By2105) => "nfi2105_0",
    };
    let policy_key = match (scenario, epoch) {
        (Scenario::Plan, Epoch::By2055) => Some("mt_smp"),
        (Scenario::Plan, Epoch::By2105) => Some("lt_smp"),
        (Scenario::NoIntervention, _) => None,
    };
    ErosionZone {
        frontage: text(properties, "smp_name"),
        defence: text(properties, "def_type"),
        erosion_metres: properties.get(distance_key).and_then(Value::as_f64),
        policy: policy_key.and_then(|key| text(properties, key)),
    }
}

/// A reservoir from a WFS feature's properties. `None` when it has no name:
/// it still counts as a match, so the caller keeps a placeholder.
pub(super) fn reservoir(properties: Option<&Map<String, Value>>) -> Reservoir {
    let empty = Map::new();
    let p = properties.unwrap_or(&empty);
    Reservoir {
        name: text(p, "reservoir").unwrap_or_else(|| "an unnamed reservoir".to_owned()),
        council: text(p, "llfa_name"),
        designation: text(p, "risk_designation"),
    }
}

/// A feature of a point query, with its distance from the point.
pub(super) struct Near<'a> {
    pub properties: &'a Map<String, Value>,
    pub distance_metres: f64,
}

/// How far, in degrees, a feature's envelope may lie from the point. The
/// upstream matched it by envelope against a box around the point, so the
/// envelope reaches the box; the slack (about a kilometre) absorbs the box's
/// size and reprojection. A swapped axis order is tens of degrees out.
const BBOX_SLACK_DEGREES: f64 = 0.01;

/// The `features` within `max_metres` of `point`. Zero asks for the features
/// that contain it.
pub(super) fn within<'a>(
    features: &[&'a Feature],
    point: Point<f64>,
    max_metres: f64,
) -> Result<Vec<Near<'a>>, FeatureError> {
    static NO_PROPERTIES: std::sync::LazyLock<Map<String, Value>> =
        std::sync::LazyLock::new(Map::new);
    let mut near = Vec::new();
    for (index, feature) in features.iter().enumerate() {
        let name = feature.key().unwrap_or_else(|| format!("#{index}"));
        let geometry = match &feature.geometry {
            None | Some(Value::Null) => return Err(FeatureError::NoGeometry { feature: name }),
            Some(value) => from_geojson(value).map_err(|e| FeatureError::BadGeometry {
                feature: name.clone(),
                reason: e.to_string(),
            })?,
        };
        let elsewhere = || FeatureError::Elsewhere {
            feature: name.clone(),
        };
        if let Some(bbox) = &feature.bbox {
            let rect = bbox_rect(bbox).ok_or_else(|| FeatureError::BadBbox {
                feature: name.clone(),
                bbox: bbox.to_string(),
            })?;
            if !close(rect, point) {
                return Err(elsewhere());
            }
        }
        // Looser than for the envelope, because recorded fixtures keep only
        // some parts of a feature's geometry.
        match geometry.bounding_rect() {
            Some(rect) if close(rect, point) => {}
            _ => return Err(elsewhere()),
        }
        let distance =
            distance_metres(point, &geometry).map_err(|e| FeatureError::BadGeometry {
                feature: name.clone(),
                reason: e.to_string(),
            })?;
        if distance <= max_metres {
            near.push(Near {
                properties: feature.properties.as_ref().unwrap_or(&NO_PROPERTIES),
                distance_metres: distance,
            });
        }
    }
    Ok(near)
}

/// A GeoJSON `bbox` member: `[minX, minY, maxX, maxY]` or the 3D form.
fn bbox_rect(bbox: &Value) -> Option<Rect<f64>> {
    let numbers: Vec<f64> = bbox
        .as_array()?
        .iter()
        .map(Value::as_f64)
        .collect::<Option<_>>()?;
    let (min_x, min_y, max_x, max_y) = match numbers[..] {
        [a, b, c, d] => (a, b, c, d),
        [a, b, _, d, e, _] => (a, b, d, e),
        _ => return None,
    };
    if !(min_x <= max_x && min_y <= max_y) {
        return None;
    }
    Some(Rect::new(
        coord! { x: min_x, y: min_y },
        coord! { x: max_x, y: max_y },
    ))
}

/// Whether `rect`, grown by the slack on every side, holds `point`.
fn close(rect: Rect<f64>, point: Point<f64>) -> bool {
    let (min, max) = (rect.min(), rect.max());
    point.x() >= min.x - BBOX_SLACK_DEGREES
        && point.x() <= max.x + BBOX_SLACK_DEGREES
        && point.y() >= min.y - BBOX_SLACK_DEGREES
        && point.y() <= max.y + BBOX_SLACK_DEGREES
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

/// A date property such as `1937-01-01Z`, as `1937-01-01`.
fn date(properties: &Map<String, Value>, key: &str) -> Option<String> {
    let value = text(properties, key)?;
    Some(value.trim_end_matches('Z').to_owned())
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
    fn feature(id: &str, geometry: Value, properties: Value) -> Feature {
        serde_json::from_value(json!({
            "type": "Feature", "id": id, "geometry": geometry, "properties": properties
        }))
        .unwrap()
    }

    fn near(features: &[&Feature], max: f64) -> Vec<(f64, Map<String, Value>)> {
        within(features, point(), max)
            .unwrap()
            .into_iter()
            .map(|n| (n.distance_metres, n.properties.clone()))
            .collect()
    }

    #[test]
    fn containment_is_distance_zero_and_a_notch_is_outside() {
        // Both envelopes cover the point, as the upstream's bbox filter
        // reports, but only the first polygon contains it: the second is an
        // L whose notch holds the point.
        let l_shape = json!({"type": "Polygon", "coordinates": [[
            [-2.01, 51.99], [-1.99, 51.99], [-1.99, 51.995], [-2.005, 51.995],
            [-2.005, 52.01], [-2.01, 52.01], [-2.01, 51.99]
        ]]});
        let a = feature("a", square(POINT, 0.001), json!({"name": "a"}));
        let b = feature("b", l_shape, json!({"name": "b"}));

        let found = near(&[&a, &b], 0.0);

        assert_eq!(found.len(), 1);
        assert_eq!(found[0].0, 0.0);
        assert_eq!(found[0].1["name"], "a");
    }

    #[test]
    fn a_feature_is_kept_within_the_radius_and_dropped_beyond_it() {
        // 0.002° of latitude is about 222 m north of the point's own edge.
        let at_222_m = feature("a", square((-2.0, 52.0 + 0.0025), 0.0005), json!({}));
        let at_333_m = feature("b", square((-2.0, 52.0 + 0.0035), 0.0005), json!({}));

        let found = near(&[&at_222_m, &at_333_m], 250.0);

        assert_eq!(found.len(), 1);
        assert!((190.0..250.0).contains(&found[0].0), "{}", found[0].0);
    }

    #[test]
    fn a_hole_is_outside() {
        let donut = json!({"type": "MultiPolygon", "coordinates": [[
            [[-2.01, 51.99], [-1.99, 51.99], [-1.99, 52.01], [-2.01, 52.01], [-2.01, 51.99]],
            [[-2.001, 51.999], [-1.999, 51.999], [-1.999, 52.001], [-2.001, 52.001], [-2.001, 51.999]]
        ]]});
        let a = feature("a", donut, json!({}));

        assert_eq!(near(&[&a], 0.0).len(), 0);
    }

    #[test]
    fn an_unreadable_or_misplaced_feature_is_an_error() {
        let none: Feature =
            serde_json::from_value(json!({"id": "n", "geometry": null, "properties": {}})).unwrap();
        assert!(matches!(
            within(&[&none], point(), 0.0),
            Err(FeatureError::NoGeometry { .. })
        ));

        // Latitude first: a polygon around (52, -2) read as lon/lat.
        let swapped = feature("s", square((52.0, -2.0), 0.001), json!({}));
        assert!(matches!(
            within(&[&swapped], point(), 0.0),
            Err(FeatureError::Elsewhere { .. })
        ));

        let bad_bbox: Feature = serde_json::from_value(json!({
            "id": "b", "bbox": ["x"], "geometry": square(POINT, 0.001), "properties": {}
        }))
        .unwrap();
        assert!(matches!(
            within(&[&bad_bbox], point(), 0.0),
            Err(FeatureError::BadBbox { .. })
        ));
    }

    #[test]
    fn a_page_needs_features() {
        assert!(serde_json::from_value::<Page>(json!({"type": "FeatureCollection"})).is_err());
        assert!(serde_json::from_value::<Page>(json!({"features": {}})).is_err());
    }

    #[test]
    fn a_wfs_answer_needs_both_members() {
        assert!(serde_json::from_value::<WfsAnswer>(json!({"features": []})).is_err());
        assert!(serde_json::from_value::<WfsAnswer>(json!({"numberMatched": 0})).is_err());
        let ok: WfsAnswer =
            serde_json::from_value(json!({"features": [], "numberMatched": 0, "crs": null}))
                .unwrap();
        assert_eq!(ok.number_matched, 0);
    }

    #[test]
    fn a_landfill_site_is_read_without_the_personal_fields() {
        let props = json!({
            "hld_ref": "EAHLD00782", "site_name": " Luton Airport ", "site_add": "Eaton Green Road",
            "lic_hold": "Luton Borough Council", "siteopname": "Someone", "firstinput": "1937-01-01Z",
            "lastinput": "1978-01-01Z", "inert": "Yes", "household": "Yes", "liqsludge": "Yes",
            "special": null, "buff_point": null
        });
        let site = LandfillSite::read(props.as_object().unwrap(), 12.5);

        assert_eq!(site.reference.as_deref(), Some("EAHLD00782"));
        assert_eq!(site.name.as_deref(), Some("Luton Airport"));
        assert_eq!(site.first_input.as_deref(), Some("1937-01-01"));
        assert_eq!(site.waste, ["inert", "household", "liquid sludge"]);
        assert!(!site.approximate_extent);
        assert_eq!(site.distance_metres, 12.5);
        let buffered = json!({"buff_point": "Yes"});
        assert!(LandfillSite::read(buffered.as_object().unwrap(), 0.0).approximate_extent);
        let stored = serde_json::to_string(&site).unwrap();
        assert!(
            !stored.contains("Someone") && !stored.contains("Borough"),
            "{stored}"
        );
    }

    #[test]
    fn an_erosion_zone_reads_the_fields_of_its_collection() {
        let props = json!({
            "smp_name": "Kelling Hard to Lowestoft", "def_type": "Natural",
            "smp2055_0": 22, "nfi2055_0": 30, "mt_smp": "Managed Realignment",
            "lt_smp": "No Active Intervention"
        });
        let props = props.as_object().unwrap();

        let plan = erosion_zone(props, Scenario::Plan, Epoch::By2055);
        assert_eq!(plan.erosion_metres, Some(22.0));
        assert_eq!(plan.policy.as_deref(), Some("Managed Realignment"));
        assert_eq!(plan.frontage.as_deref(), Some("Kelling Hard to Lowestoft"));

        let nfi = erosion_zone(props, Scenario::NoIntervention, Epoch::By2055);
        assert_eq!(nfi.erosion_metres, Some(30.0));
        assert_eq!(nfi.policy, None);

        // A field the collection does not have is just absent.
        assert_eq!(
            erosion_zone(props, Scenario::Plan, Epoch::By2105).erosion_metres,
            None
        );
    }
}
