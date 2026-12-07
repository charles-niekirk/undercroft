//! The planning.data workflow end to end, on the Bath fixtures.

use geo::{Destination, Geodesic, Geometry, Point};
use undercroft_geo::bbox::point_bbox;
use undercroft_geo::buffer::{
    DEFAULT_VERTICES, circle_buffer, circle_buffer_wkt, covering_radius_metres,
};
use undercroft_geo::convert::{from_geojson, parse_wkt};
use undercroft_geo::grid::grid_key;
use undercroft_geo::measure::{contains_point, distance_metres};
use undercroft_geo::simplify::to_geojson_within_budget;

const AREA: &str = include_str!("../../../fixtures/geo/bath-conservation-area.wkt");
const ABBEY: &str = include_str!("../../../fixtures/geo/bath-abbey-listed-building.wkt");
const FLOOD_AREA: &str = include_str!("../../../fixtures/geo/flood-area.geojson");

fn abbey() -> Point<f64> {
    let Geometry::Point(p) = parse_wkt(ABBEY).unwrap() else {
        panic!("point fixture")
    };
    p
}

#[test]
fn conservation_area_becomes_small_valid_geojson() {
    let area = parse_wkt(AREA).unwrap();
    let json = to_geojson_within_budget(&area, 400).unwrap();
    assert!(json.to_string().len() <= 400);
    assert_eq!(json["type"], "Polygon");
    // It reads back as a polygon that still contains the Abbey.
    assert!(contains_point(&from_geojson(&json).unwrap(), abbey()));
}

#[test]
fn listed_building_within_thirty_metres_of_a_property() {
    // A property 25 m north-east of the listed point, and one 45 m away.
    let near = Geodesic.destination(abbey(), 45.0, 25.0);
    let far = Geodesic.destination(abbey(), 45.0, 45.0);
    let listed = Geometry::Point(abbey());

    for (property, within) in [(near, true), (far, false)] {
        // Query with the covering buffer, then apply the exact threshold.
        let radius = covering_radius_metres(30.0, DEFAULT_VERTICES);
        let buffer = Geometry::Polygon(circle_buffer(property, radius, DEFAULT_VERTICES).unwrap());
        let candidate = contains_point(&buffer, abbey());
        let exact = distance_metres(property, &listed).unwrap() <= 30.0;
        assert_eq!(exact, within);
        assert!(
            candidate || !exact,
            "the covering buffer must not miss a hit"
        );
    }
}

#[test]
fn query_parameters_for_a_property() {
    let wkt = circle_buffer_wkt(abbey(), 30.0, DEFAULT_VERTICES).unwrap();
    assert!(wkt.starts_with("POLYGON(("));
    assert!(parse_wkt(&wkt).is_ok());
    let bbox = point_bbox(abbey(), 50.0).unwrap().to_query_value();
    assert_eq!(bbox.split(',').count(), 4);
    assert_eq!(grid_key(abbey()).unwrap().to_string(), "g250v1:22836:-654");
}

#[test]
fn flood_area_geojson_contains_the_abbey() {
    let value: serde_json::Value = serde_json::from_str(FLOOD_AREA).unwrap();
    let area = from_geojson(&value).unwrap();
    assert!(contains_point(&area, abbey()));
}

/// A real planning.data conservation-area boundary: thousands of vertices.
const REAL_AREA: &str =
    include_str!("../../../fixtures/geo/planning-data-bath-conservation-area.wkt");

#[test]
fn real_conservation_area_parses_and_is_valid() {
    use geo::Validation;
    let area = parse_wkt(REAL_AREA).unwrap();
    assert!(matches!(area, Geometry::MultiPolygon(_)));
    assert!(area.is_valid());
    assert!(contains_point(&area, abbey()));
    // Bristol is not in Bath, and is some kilometres away.
    let bristol = Point::new(-2.5879, 51.4545);
    assert!(!contains_point(&area, bristol));
    let d = distance_metres(bristol, &area).unwrap();
    assert!((5_000.0..25_000.0).contains(&d), "{d}");
}

#[test]
fn real_conservation_area_simplifies_to_a_card_sized_outline() {
    use geo::Validation;
    let area = parse_wkt(REAL_AREA).unwrap();
    let full = undercroft_geo::simplify::geojson_size(&area);
    assert!(full > 50_000, "{full}");
    let budget = 8_000;
    let json = to_geojson_within_budget(&area, budget).unwrap();
    assert!(json.to_string().len() <= budget);
    let outline = from_geojson(&json).unwrap();
    assert!(outline.is_valid());
    // Still a usable picture: the Abbey is inside the simplified outline too.
    assert!(contains_point(&outline, abbey()));
}
