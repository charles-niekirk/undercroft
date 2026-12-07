//! planning.data.gov.uk's `entity.json` payload, and the reduced form that is
//! cached.
//!
//! Raw boundaries can run to megabytes (a New Forest Article 4 area is 370 KB
//! of WKT), far too much to keep in the cache for every point. So each
//! response is reduced as soon as it arrives, while the full geometry is in
//! hand: the distance from the property's point to the entity is measured on
//! the full geometry, and only a simplified outline is kept for the card.

use std::borrow::Cow;

use geo::{CoordsIter, Geometry, Point, SimplifyVwPreserve};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use time::Date;
use time::macros::format_description;
use undercroft_geo::convert::parse_wkt;
use undercroft_geo::measure::distance_metres;
use undercroft_geo::simplify::to_geojson_within_budget;

/// GeoJSON size budget for one entity's outline, in bytes. A card shows at
/// most a handful of entities, so this keeps cards small while staying
/// recognisable on a map.
pub(super) const OUTLINE_BUDGET_BYTES: usize = 8 * 1024;

/// The fields asked for with `field=`, so responses carry nothing else.
///
/// The dates must be spelt with underscores: `field=end-date` answers `""`
/// for every entity, while `field=end_date` gives the date (under the key
/// `end-date` all the same). Other fields accept either spelling.
pub(super) const FIELDS: &[&str] = &[
    "entity",
    "dataset",
    "name",
    "reference",
    "start_date",
    "end_date",
    "entry_date",
    "documentation-url",
    "listed-building-grade",
    "site-address",
    "geometry",
    "point",
];

/// What the three queries found around one point.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Findings {
    /// Area designations returned for the point itself.
    pub areas: Vec<Designation>,
    /// Listed buildings, listed building outlines and Heritage at Risk sites
    /// returned for the buffer around the point.
    pub nearby: Vec<Designation>,
    /// Brownfield land returned for the wider buffer around the point.
    pub brownfield: Vec<Designation>,
}

/// The body of `GET /entity.json`.
#[derive(Debug, Clone, Deserialize)]
pub(super) struct Response {
    pub entities: Vec<RawEntity>,
    /// How many entities matched, which can exceed `entities.len()` when the
    /// `limit` cut the list short.
    #[serde(default)]
    pub count: Option<u64>,
    /// Whether `count` itself stopped counting (at 10,000).
    #[serde(default)]
    pub count_is_capped: Option<bool>,
}

/// One entity as planning.data sends it. Every text field may be `""`, which
/// is read as absent.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub(super) struct RawEntity {
    pub entity: u64,
    pub dataset: String,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub reference: Option<String>,
    #[serde(default)]
    pub start_date: Option<String>,
    #[serde(default)]
    pub end_date: Option<String>,
    /// When planning.data last took the entity in.
    #[serde(default)]
    pub entry_date: Option<String>,
    #[serde(default)]
    pub documentation_url: Option<String>,
    #[serde(default)]
    pub listed_building_grade: Option<String>,
    /// For brownfield land, whose names are often just codes.
    #[serde(default)]
    pub site_address: Option<String>,
    /// WKT. Empty for point datasets such as `listed-building`.
    #[serde(default)]
    pub geometry: Option<String>,
    /// WKT `POINT`: the entity's representative point.
    #[serde(default)]
    pub point: Option<String>,
}

/// One planning.data entity, reduced for caching: everything a card needs,
/// with the distance from the queried point already measured.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Designation {
    /// planning.data's entity number.
    pub entity: u64,
    /// The dataset, e.g. `conservation-area`.
    pub dataset: String,
    pub name: Option<String>,
    /// The publisher's own reference, e.g. a National Heritage List number.
    pub reference: Option<String>,
    /// `YYYY-MM-DD` as published (not validated).
    pub start_date: Option<String>,
    /// `YYYY-MM-DD` as published. A designation that has ended no longer
    /// applies.
    pub end_date: Option<String>,
    /// When planning.data last took the entity in: the card's `data_as_of`.
    pub entry_date: Option<Date>,
    pub documentation_url: Option<String>,
    /// The listing grade (`I`, `II*`, `II`), for listed buildings.
    pub grade: Option<String>,
    /// The site's address, for brownfield land.
    pub site_address: Option<String>,
    /// Geodesic metres from the queried point to the entity's full geometry:
    /// `0` inside it. `None` when its geometry could not be read, in which
    /// case planning.data's own match is all there is to go on.
    pub distance_metres: Option<f64>,
    /// The outline simplified to [`OUTLINE_BUDGET_BYTES`] of GeoJSON, for
    /// drawing only. `None` when it could not be read or simplified.
    pub outline: Option<Value>,
}

impl RawEntity {
    /// `entry-date` as a date, if it is one.
    pub(super) fn entry_date(&self) -> Option<Date> {
        let text = self.entry_date.as_deref()?.trim();
        Date::parse(text, format_description!("[year]-[month]-[day]")).ok()
    }
}

impl Designation {
    /// Reduces `raw`, measuring its distance from `point` on the full
    /// geometry (or its point, for point datasets).
    pub(super) fn reduce(raw: RawEntity, point: Point<f64>) -> Self {
        let entry_date = raw.entry_date();
        let wkt = present(raw.geometry).or_else(|| present(raw.point.clone()));
        let geometry = wkt.as_deref().and_then(|wkt| match parse_wkt(wkt) {
            Ok(geometry) => Some(geometry),
            Err(error) => {
                tracing::warn!(
                    entity = raw.entity,
                    dataset = %raw.dataset,
                    %error,
                    "planning.data entity has unreadable geometry"
                );
                None
            }
        });
        let distance_metres = geometry
            .as_ref()
            .and_then(|g| distance_metres(point, g).ok())
            .filter(|d| d.is_finite());
        let outline = geometry.as_ref().and_then(outline);
        Self {
            entity: raw.entity,
            dataset: raw.dataset,
            name: present(raw.name),
            reference: present(raw.reference),
            start_date: present(raw.start_date),
            end_date: present(raw.end_date),
            entry_date,
            documentation_url: present(raw.documentation_url),
            grade: present(raw.listed_building_grade),
            site_address: present(raw.site_address),
            distance_metres,
            outline,
        }
    }
}

/// The geometry simplified to [`OUTLINE_BUDGET_BYTES`] of GeoJSON.
///
/// The budgeted simplifier starts from a tolerance far below a metre and
/// validates every step, which takes about 300 ms for a boundary of 17,000
/// vertices. So a large boundary is first thinned to about
/// [`THIN_TO_VERTICES`] with a coarser tolerance, still well under what shows
/// at a card's scale; the budget is then met from there.
fn outline(geometry: &Geometry<f64>) -> Option<Value> {
    let mut thinned = Cow::Borrowed(geometry);
    let mut epsilon = THIN_START_EPSILON;
    while thinned.coords_count() > THIN_TO_VERTICES && epsilon <= THIN_MAX_EPSILON {
        thinned = Cow::Owned(thin(&thinned, epsilon));
        epsilon *= 4.0;
    }
    to_geojson_within_budget(&thinned, OUTLINE_BUDGET_BYTES).ok()
}

/// Vertices a boundary is thinned to before the budgeted simplifier runs.
const THIN_TO_VERTICES: usize = 2_000;
/// First thinning tolerance, in square degrees (about 0.8 m² in England).
const THIN_START_EPSILON: f64 = 1e-10;
/// Largest thinning tolerance (about 0.8 km² in England).
const THIN_MAX_EPSILON: f64 = 1e-4;

/// Visvalingam–Whyatt, keeping rings from crossing themselves. Points pass
/// through unchanged.
fn thin(geometry: &Geometry<f64>, epsilon: f64) -> Geometry<f64> {
    match geometry {
        Geometry::Polygon(g) => Geometry::Polygon(g.simplify_vw_preserve(epsilon)),
        Geometry::MultiPolygon(g) => Geometry::MultiPolygon(g.simplify_vw_preserve(epsilon)),
        Geometry::LineString(g) => Geometry::LineString(g.simplify_vw_preserve(epsilon)),
        Geometry::MultiLineString(g) => Geometry::MultiLineString(g.simplify_vw_preserve(epsilon)),
        other => other.clone(),
    }
}

/// planning.data sends `""` for a missing value.
fn present(value: Option<String>) -> Option<String> {
    value.map(|v| v.trim().to_owned()).filter(|v| !v.is_empty())
}

#[cfg(test)]
#[allow(clippy::unreadable_literal)]
mod tests {
    use super::*;

    fn raw(json: &str) -> RawEntity {
        serde_json::from_str(json).unwrap()
    }

    #[test]
    fn a_point_entity_is_measured_from_its_point() {
        // A listed building as planning.data sends it: no geometry, a point.
        let listed = raw(
            r#"{"entity":31849616,"name":"ADVENT CHURCH (ORANGE GROVE HALL)",
            "dataset":"listed-building","reference":"1394058","start-date":"1975-08-05",
            "end-date":"","geometry":"","point":"POINT (-2.358108 51.381266)",
            "documentation-url":"https://historicengland.org.uk/listing/the-list/list-entry/1394058",
            "listed-building-grade":"II"}"#,
        );
        let d = Designation::reduce(listed, Point::new(-2.357863, 51.38115));

        assert_eq!(d.entity, 31_849_616);
        assert_eq!(d.grade.as_deref(), Some("II"));
        assert_eq!(d.end_date, None);
        assert_eq!(d.start_date.as_deref(), Some("1975-08-05"));
        let metres = d.distance_metres.unwrap();
        assert!((20.0..22.0).contains(&metres), "{metres}");
        assert_eq!(d.outline.unwrap()["type"], "Point");
    }

    #[test]
    fn a_point_inside_a_polygon_is_at_distance_zero() {
        let area = raw(
            r#"{"entity":1,"dataset":"conservation-area","name":"Square",
            "geometry":"MULTIPOLYGON (((-2.36 51.38, -2.35 51.38, -2.35 51.39, -2.36 51.39, -2.36 51.38)))",
            "point":"POINT (-2.355 51.385)"}"#,
        );
        let d = Designation::reduce(area, Point::new(-2.355, 51.385));
        assert_eq!(d.distance_metres, Some(0.0));
        assert_eq!(d.outline.unwrap()["type"], "MultiPolygon");
    }

    #[test]
    fn a_large_boundary_is_simplified_to_the_budget() {
        let wkt = include_str!("../../../../fixtures/geo/planning-data-bath-conservation-area.wkt");
        let area = RawEntity {
            entity: 44_006_636,
            dataset: "conservation-area".into(),
            name: Some("Bath".into()),
            reference: None,
            start_date: None,
            end_date: None,
            entry_date: None,
            documentation_url: None,
            listed_building_grade: None,
            site_address: None,
            geometry: Some(wkt.into()),
            point: None,
        };
        let d = Designation::reduce(area, Point::new(-2.357863, 51.38115));
        assert_eq!(d.distance_metres, Some(0.0));
        let outline = d.outline.unwrap();
        assert!(outline.to_string().len() <= OUTLINE_BUDGET_BYTES);
        // Small enough to cache for every point.
        assert!(
            serde_json::to_string(&Designation {
                outline: Some(outline),
                ..d
            })
            .unwrap()
            .len()
                < 10_000
        );
    }

    #[test]
    fn unreadable_geometry_keeps_the_entity_without_a_distance() {
        let broken = raw(
            r#"{"entity":2,"dataset":"heritage-at-risk","name":"","reference":"",
            "geometry":"POLYGON ((nonsense))","point":""}"#,
        );
        let d = Designation::reduce(broken, Point::new(-2.0, 51.0));
        assert_eq!(d.distance_metres, None);
        assert_eq!(d.outline, None);
        assert_eq!(d.name, None);
        assert_eq!(d.reference, None);
    }

    #[test]
    fn missing_fields_default_to_absent() {
        let bare = raw(r#"{"entity":3,"dataset":"green-belt"}"#);
        let d = Designation::reduce(bare, Point::new(-2.0, 51.0));
        assert_eq!(d.distance_metres, None);
        assert_eq!(d.outline, None);
    }

    #[test]
    fn entry_dates_are_read_when_they_are_dates() {
        let dated = raw(r#"{"entity":4,"dataset":"green-belt","entry-date":"2026-10-22"}"#);
        assert_eq!(
            dated.entry_date(),
            Some(time::macros::date!(2026 - 10 - 22))
        );
        for odd in ["", "2026-13-01", "yesterday"] {
            let entity: RawEntity = serde_json::from_value(
                serde_json::json!({"entity": 5, "dataset": "green-belt", "entry-date": odd}),
            )
            .unwrap();
            assert_eq!(entity.entry_date(), None, "{odd}");
        }
    }

    #[test]
    fn responses_decode_with_or_without_a_count() {
        let r: Response =
            serde_json::from_str(r#"{"entities":[],"links":{},"count":0,"count_is_capped":false}"#)
                .unwrap();
        assert_eq!(r.count, Some(0));
        let r: Response = serde_json::from_str(r#"{"entities":[]}"#).unwrap();
        assert_eq!(r.count, None);
    }
}
