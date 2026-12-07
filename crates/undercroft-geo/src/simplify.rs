//! Simplifying geometries to a GeoJSON size budget.
//!
//! planning.data boundaries can run to hundreds of kilobytes; a card only needs
//! an outline a client can draw. [`simplify_to_budget`] keeps as much detail as
//! fits.
//!
//! The algorithm is topology-preserving Visvalingam–Whyatt (`geo`'s
//! `SimplifyVwPreserve`): it repeatedly drops the vertex that contributes the
//! least triangle area, and never produces self-intersections. The area
//! threshold (in square degrees) starts tiny and doubles until the serialised,
//! 6-decimal GeoJSON fits the budget, so the result is within a factor of two of
//! the most detailed outline that fits.

use geo::{Geometry, GeometryCollection, SimplifyVwPreserve};
use serde_json::Value;

use crate::convert::to_geojson;
use crate::error::GeoError;

/// First area threshold tried, in square degrees (roughly 1 m² in the UK).
const START_EPSILON: f64 = 1e-11;
/// Largest threshold tried (roughly 100 km² in the UK). Beyond this a polygon
/// is already a handful of vertices.
const MAX_EPSILON: f64 = 1e-3;

/// Size in bytes of the compact GeoJSON for `geometry`.
#[must_use]
pub fn geojson_size(geometry: &Geometry<f64>) -> usize {
    to_geojson(geometry).to_string().len()
}

/// Simplifies `geometry` until its compact GeoJSON (see [`to_geojson`]) is at
/// most `budget_bytes`. Geometries that already fit are returned unchanged.
///
/// Points are never simplified. Returns [`GeoError::OverBudget`] if even the
/// coarsest simplification does not fit; callers should then omit the geometry
/// (it is optional on a card) rather than send something huge.
pub fn simplify_to_budget(
    geometry: &Geometry<f64>,
    budget_bytes: usize,
) -> Result<Geometry<f64>, GeoError> {
    if geojson_size(geometry) <= budget_bytes {
        return Ok(geometry.clone());
    }
    let mut epsilon = START_EPSILON;
    while epsilon <= MAX_EPSILON {
        let candidate = simplify(geometry, epsilon);
        if geojson_size(&candidate) <= budget_bytes {
            return Ok(candidate);
        }
        epsilon *= 2.0;
    }
    Err(GeoError::OverBudget { budget_bytes })
}

/// [`simplify_to_budget`], returned as a GeoJSON geometry object ready for
/// `CatchCard::with_geometry`.
pub fn to_geojson_within_budget(
    geometry: &Geometry<f64>,
    budget_bytes: usize,
) -> Result<Value, GeoError> {
    simplify_to_budget(geometry, budget_bytes).map(|g| to_geojson(&g))
}

fn simplify(geometry: &Geometry<f64>, epsilon: f64) -> Geometry<f64> {
    match geometry {
        Geometry::LineString(g) => Geometry::LineString(g.simplify_vw_preserve(epsilon)),
        Geometry::MultiLineString(g) => Geometry::MultiLineString(g.simplify_vw_preserve(epsilon)),
        Geometry::Polygon(g) => Geometry::Polygon(g.simplify_vw_preserve(epsilon)),
        Geometry::MultiPolygon(g) => Geometry::MultiPolygon(g.simplify_vw_preserve(epsilon)),
        Geometry::GeometryCollection(c) => Geometry::GeometryCollection(
            GeometryCollection::new_from(c.iter().map(|g| simplify(g, epsilon)).collect()),
        ),
        other => other.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::convert::parse_wkt;
    use geo::{Coord, LineString, Polygon};

    /// A wobbly closed ring of `n` vertices around Bath, about 500 m across.
    fn noisy_ring(n: usize) -> Polygon<f64> {
        let coords: Vec<Coord<f64>> = (0..n)
            .map(|i| {
                let t = std::f64::consts::TAU * i as f64 / n as f64;
                let r = 0.004 + 0.0003 * (7.0 * t).sin() + 0.00005 * (53.0 * t).sin();
                Coord {
                    x: -2.36 + r * t.cos() * 1.6,
                    y: 51.38 + r * t.sin(),
                }
            })
            .collect();
        Polygon::new(LineString::from(coords), vec![])
    }

    #[test]
    fn small_geometry_is_unchanged() {
        let g = parse_wkt("POLYGON((0 0, 1 0, 1 1, 0 1, 0 0))").unwrap();
        assert_eq!(simplify_to_budget(&g, 10_000).unwrap(), g);
    }

    #[test]
    fn large_polygon_is_simplified_to_budget() {
        let g = Geometry::Polygon(noisy_ring(5_000));
        let before = geojson_size(&g);
        assert!(before > 50_000);
        let out = simplify_to_budget(&g, 2_000).unwrap();
        let after = geojson_size(&out);
        assert!(after <= 2_000, "{after} bytes");
        // Detail is kept where the budget allows: not collapsed to a triangle.
        assert!(after > 1_000, "over-simplified to {after} bytes");
    }

    #[test]
    fn simplified_vertices_come_from_the_original() {
        let ring = noisy_ring(2_000);
        let out = simplify_to_budget(&Geometry::Polygon(ring.clone()), 1_500).unwrap();
        let Geometry::Polygon(p) = out else {
            panic!("polygon in, polygon out")
        };
        for c in p.exterior() {
            assert!(ring.exterior().0.contains(c));
        }
    }

    #[test]
    fn points_cannot_be_simplified() {
        let g = parse_wkt("POINT(-2.3592 51.3811)").unwrap();
        assert_eq!(
            simplify_to_budget(&g, 5),
            Err(GeoError::OverBudget { budget_bytes: 5 })
        );
    }

    #[test]
    fn impossible_budget_is_an_error() {
        let g = Geometry::Polygon(noisy_ring(500));
        assert_eq!(
            to_geojson_within_budget(&g, 20),
            Err(GeoError::OverBudget { budget_bytes: 20 })
        );
    }

    #[test]
    fn geojson_output_fits_budget() {
        let g = Geometry::Polygon(noisy_ring(3_000));
        let v = to_geojson_within_budget(&g, 3_000).unwrap();
        assert!(v.to_string().len() <= 3_000);
        assert_eq!(v["type"], "Polygon");
    }
}
