//! Simplifying geometries to a GeoJSON size budget.
//!
//! planning.data boundaries can run to hundreds of kilobytes; a card only needs
//! an outline a client can draw. [`simplify_to_budget`] keeps as much detail as
//! fits.
//!
//! The algorithm is Visvalingam–Whyatt (`geo`'s `SimplifyVwPreserve`): it
//! repeatedly drops the vertex that contributes the least triangle area. The
//! area threshold (in square degrees) starts tiny and doubles until the
//! serialised, 6-decimal GeoJSON fits the budget, so the result is within a
//! factor of two of the most detailed outline that fits.
//!
//! # Validity
//!
//! `geo`'s "preserve" variant only stops line segments crossing each other. It
//! does **not** keep a hole inside its shell, so a hole in a feature that
//! simplification removes (a bump on the outline, say) can end up outside the
//! polygon. Every candidate is therefore checked with `geo`'s `Validation`:
//!
//! 1. if the candidate is invalid because holes escaped their shell, those holes
//!    are **dropped** (the hole is lost, so the drawn outline covers slightly
//!    more than the real feature);
//! 2. if it is still invalid, the next, coarser threshold is tried.
//!
//! The outline is for drawing only; containment and distance decisions must use
//! the full geometry, never the simplified one. If the input is itself invalid
//! no validity check is applied.

use geo::{
    Contains, Geometry, GeometryCollection, MultiPolygon, Polygon, SimplifyVwPreserve, Validation,
};
use serde_json::Value;

use crate::convert::{round_coordinates, to_geojson};
use crate::error::GeoError;

/// First area threshold tried, in square degrees (about 0.08 m² at UK
/// latitudes: one square degree is roughly 7.7 × 10⁹ m² there).
const START_EPSILON: f64 = 1e-11;
/// Largest threshold tried (about 7.7 km² at UK latitudes). Beyond this a
/// polygon is already a handful of vertices.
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
    let must_be_valid = round_coordinates(geometry).is_valid();
    let mut epsilon = START_EPSILON;
    while epsilon <= MAX_EPSILON {
        let mut candidate = simplify(geometry, epsilon);
        if must_be_valid && !round_coordinates(&candidate).is_valid() {
            candidate = drop_escaped_holes(&candidate);
            if !round_coordinates(&candidate).is_valid() {
                epsilon *= 2.0;
                continue;
            }
        }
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

/// Removes every hole that is not inside its polygon's shell.
fn drop_escaped_holes(geometry: &Geometry<f64>) -> Geometry<f64> {
    fn fix(polygon: &Polygon<f64>) -> Polygon<f64> {
        let shell = Polygon::new(polygon.exterior().clone(), vec![]);
        let holes = polygon
            .interiors()
            .iter()
            .filter(|ring| shell.contains(&Polygon::new((*ring).clone(), vec![])))
            .cloned()
            .collect();
        Polygon::new(polygon.exterior().clone(), holes)
    }
    match geometry {
        Geometry::Polygon(p) => Geometry::Polygon(fix(p)),
        Geometry::MultiPolygon(mp) => {
            Geometry::MultiPolygon(MultiPolygon::new(mp.iter().map(fix).collect()))
        }
        Geometry::GeometryCollection(c) => Geometry::GeometryCollection(
            GeometryCollection::new_from(c.iter().map(drop_escaped_holes).collect()),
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

    /// A 0.01° square with a small rectangular bump on top and a tiny hole in
    /// the bump. Plain `simplify_vw_preserve` removes the bump and leaves the
    /// hole floating outside the shell.
    fn square_with_holed_bump() -> Geometry<f64> {
        let at = |(x, y): (f64, f64)| format!("{} {}", -2.36 + x * 0.001, 51.38 + y * 0.001);
        let ring = |v: &[(f64, f64)]| v.iter().map(|&c| at(c)).collect::<Vec<_>>().join(",");
        let shell = [
            (0., 0.),
            (10., 0.),
            (10., 10.),
            (6., 10.),
            (6., 10.6),
            (4., 10.6),
            (4., 10.),
            (0., 10.),
            (0., 0.),
        ];
        let hole = [
            (4.8, 10.2),
            (5.2, 10.2),
            (5.2, 10.4),
            (4.8, 10.4),
            (4.8, 10.2),
        ];
        parse_wkt(&format!("POLYGON(({}),({}))", ring(&shell), ring(&hole))).unwrap()
    }

    #[test]
    fn plain_vw_preserve_can_orphan_a_hole() {
        // Documents why the validity check exists: if `geo` ever fixes this,
        // the check becomes redundant but harmless.
        let g = square_with_holed_bump();
        assert!(g.is_valid());
        assert!(!simplify(&g, 6.5e-7).is_valid());
    }

    #[test]
    fn simplified_polygon_with_a_holed_bump_stays_valid() {
        let g = square_with_holed_bump();
        let out = simplify_to_budget(&g, 200).unwrap();
        assert!(round_coordinates(&out).is_valid());
        assert!(geojson_size(&out) <= 200);
        // The only way to fit is to lose the escaped hole.
        let Geometry::Polygon(p) = out else {
            panic!("polygon in, polygon out")
        };
        assert_eq!(p.interiors().len(), 0);
    }

    #[test]
    fn holes_that_stay_inside_are_kept() {
        let g = parse_wkt(
            "POLYGON((0 0, 0.01 0, 0.01 0.01, 0 0.01, 0 0),(0.004 0.004, 0.006 0.004, 0.006 0.006, 0.004 0.006, 0.004 0.004))",
        )
        .unwrap();
        let out = simplify_to_budget(&g, 10_000).unwrap();
        assert_eq!(out, g);
        let tight = simplify_to_budget(&g, 160).unwrap();
        assert!(round_coordinates(&tight).is_valid());
    }
}
