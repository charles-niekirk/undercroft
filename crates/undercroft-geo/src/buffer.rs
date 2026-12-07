//! Circular buffers for proximity queries.
//!
//! planning.data answers "what is near here?" with
//! `geometry=<WKT>&geometry_relation=intersects`, so we send it a polygon
//! approximating a circle of a given radius around the property.
//!
//! # Accuracy
//!
//! [`circle_buffer`] places `n` vertices exactly `radius` metres from the
//! centre (geodesic, on the WGS84 ellipsoid), so the polygon is *inscribed* in
//! the true circle. Straight edges cut inside the circle: mid-way between two
//! vertices the polygon boundary is only `radius * cos(π/n)` from the centre.
//! The worst-case shortfall is therefore
//!
//! ```text
//! radius * (1 - cos(π / n))      // see max_radius_error_fraction()
//! ```
//!
//! | vertices | shortfall | at 30 m | at 250 m |
//! | --- | --- | --- | --- |
//! | 16 | 1.92 % | 0.58 m | 4.8 m |
//! | 32 ([`DEFAULT_VERTICES`]) | 0.48 % | 0.14 m | 1.2 m |
//! | 64 | 0.12 % | 0.04 m | 0.3 m |
//!
//! WKT output is rounded to 6 decimal places (see [`crate::convert`]), which
//! moves each vertex by up to about 0.07 m, in either direction. So the WKT
//! polygon is inscribed only to within that, and can be a few centimetres
//! *outside* the circle in places as well as inside.
//!
//! To be sure of *not missing* anything inside the circle, query with
//! [`covering_radius_metres`] (which allows for both the polygon's shortfall and
//! the WKT rounding) and then apply the exact threshold to the geodesic distance
//! from [`crate::measure`].

use geo::{Destination, Geodesic, LineString, Point, Polygon};

use crate::convert::to_wkt;
use crate::error::GeoError;
use crate::measure::check_point;

/// Vertex count used when a caller has no reason to choose another.
pub const DEFAULT_VERTICES: usize = 32;
/// The fewest vertices accepted.
pub const MIN_VERTICES: usize = 8;
/// The most vertices accepted.
pub const MAX_VERTICES: usize = 1_024;
/// The largest radius accepted, in metres. Larger buffers are never wanted for
/// property-level questions, so a bigger value is taken to be a bug.
pub const MAX_RADIUS_METRES: f64 = 50_000.0;

/// A polygon approximating the circle of `radius_metres` around `centre`, with
/// `vertices` corners. See the module docs for the radius error this adds.
///
/// The exterior ring is counter-clockwise (RFC 7946) and closed.
pub fn circle_buffer(
    centre: Point<f64>,
    radius_metres: f64,
    vertices: usize,
) -> Result<Polygon<f64>, GeoError> {
    check_point(centre)?;
    if !(radius_metres.is_finite() && radius_metres > 0.0 && radius_metres <= MAX_RADIUS_METRES) {
        return Err(GeoError::Parameter(format!(
            "radius must be in (0, {MAX_RADIUS_METRES}] metres, got {radius_metres}"
        )));
    }
    if !(MIN_VERTICES..=MAX_VERTICES).contains(&vertices) {
        return Err(GeoError::Parameter(format!(
            "vertices must be in {MIN_VERTICES}..={MAX_VERTICES}, got {vertices}"
        )));
    }

    #[allow(clippy::cast_precision_loss)] // vertices <= 1024
    let step = 360.0 / vertices as f64;
    let mut ring: Vec<Point<f64>> = (0..vertices)
        .map(|i| {
            // Bearings run clockwise, so go backwards for a counter-clockwise ring.
            #[allow(clippy::cast_precision_loss)]
            let bearing = (-(step * i as f64)).rem_euclid(360.0);
            Geodesic.destination(centre, bearing, radius_metres)
        })
        .collect();
    ring.push(ring[0]);
    Ok(Polygon::new(LineString::from(ring), vec![]))
}

/// [`circle_buffer`] as WKT (`POLYGON((lon lat, …))`, 6 decimal places), ready
/// to be URL-encoded into a planning.data `geometry=` parameter.
pub fn circle_buffer_wkt(
    centre: Point<f64>,
    radius_metres: f64,
    vertices: usize,
) -> Result<String, GeoError> {
    circle_buffer(centre, radius_metres, vertices).map(|p| to_wkt(&p.into()))
}

/// The worst-case relative shortfall of an inscribed `vertices`-gon against its
/// circle: `1 - cos(π / vertices)`. Multiply by the radius for metres.
#[must_use]
pub fn max_radius_error_fraction(vertices: usize) -> f64 {
    #[allow(clippy::cast_precision_loss)]
    let n = vertices as f64;
    1.0 - (std::f64::consts::PI / n).cos()
}

/// Extra radius added by [`covering_radius_metres`] for the 6-decimal rounding
/// of WKT output. Rounding moves a vertex by at most 0.5e-6° in each axis, which
/// is under 0.07 m at UK latitudes; this is a little more than that.
pub const WKT_ROUNDING_MARGIN_METRES: f64 = 0.1;

/// The radius to buffer with so that the polygon, **as written by
/// [`circle_buffer_wkt`]**, contains the whole circle of `radius_metres`:
/// `radius / cos(π / vertices) + `[`WKT_ROUNDING_MARGIN_METRES`].
#[must_use]
pub fn covering_radius_metres(radius_metres: f64, vertices: usize) -> f64 {
    #[allow(clippy::cast_precision_loss)]
    let n = vertices as f64;
    radius_metres / (std::f64::consts::PI / n).cos() + WKT_ROUNDING_MARGIN_METRES
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::convert::parse_wkt;
    use crate::measure::{contains_point, geodesic_distance_metres};
    use geo::{Geometry, Winding};
    use proptest::prelude::*;

    fn bath() -> Point<f64> {
        Point::new(-2.3592, 51.3811)
    }

    #[test]
    fn every_vertex_is_on_the_circle() {
        let poly = circle_buffer(bath(), 30.0, DEFAULT_VERTICES).unwrap();
        assert_eq!(poly.exterior().0.len(), DEFAULT_VERTICES + 1);
        for c in poly.exterior() {
            let d = geodesic_distance_metres(bath(), Point(*c));
            assert!((d - 30.0).abs() < 1e-6, "{d}");
        }
    }

    #[test]
    fn ring_is_closed_and_counter_clockwise() {
        let poly = circle_buffer(bath(), 30.0, 16).unwrap();
        assert!(poly.exterior().is_closed());
        assert!(poly.exterior().is_ccw());
    }

    #[test]
    fn shortfall_matches_the_documented_table() {
        let pct = |n| max_radius_error_fraction(n) * 100.0;
        assert!((pct(16) - 1.92).abs() < 0.01);
        assert!((pct(32) - 0.48).abs() < 0.01);
        assert!((pct(64) - 0.12).abs() < 0.01);
        assert!((max_radius_error_fraction(32) * 30.0 - 0.14).abs() < 0.01);
    }

    #[test]
    fn edge_midpoint_is_where_the_shortfall_is_largest() {
        let n = 16;
        let poly = circle_buffer(bath(), 250.0, n).unwrap();
        let ring = &poly.exterior().0;
        let mid = Point::new(ring[0].x.midpoint(ring[1].x), ring[0].y.midpoint(ring[1].y));
        let d = geodesic_distance_metres(bath(), mid);
        let expected = 250.0 * (1.0 - max_radius_error_fraction(n));
        assert!((d - expected).abs() < 0.01, "{d} vs {expected}");
    }

    #[test]
    fn covering_radius_contains_the_whole_circle() {
        let n = 32;
        let radius = covering_radius_metres(30.0, n);
        assert!(radius > 30.0 && radius < 30.3);
        let poly = circle_buffer(bath(), radius, n).unwrap();
        // The tightest point of the buffer is still at least 30 m out.
        let ring = &poly.exterior().0;
        let mid = Point::new(ring[0].x.midpoint(ring[1].x), ring[0].y.midpoint(ring[1].y));
        assert!(geodesic_distance_metres(bath(), mid) >= 30.0);
    }

    #[test]
    fn wkt_round_trips() {
        let wkt = circle_buffer_wkt(bath(), 30.0, 8).unwrap();
        assert!(wkt.starts_with("POLYGON((-2.3592"), "{wkt}");
        let Geometry::Polygon(p) = parse_wkt(&wkt).unwrap() else {
            panic!("polygon")
        };
        assert_eq!(p.exterior().0.len(), 9);
        assert!(contains_point(&Geometry::Polygon(p), bath()));
    }

    #[test]
    fn rejects_bad_parameters() {
        for r in [0.0, -1.0, f64::NAN, f64::INFINITY, MAX_RADIUS_METRES + 1.0] {
            assert!(
                matches!(circle_buffer(bath(), r, 32), Err(GeoError::Parameter(_))),
                "{r}"
            );
        }
        for n in [0, 3, MIN_VERTICES - 1, MAX_VERTICES + 1] {
            assert!(
                matches!(circle_buffer(bath(), 30.0, n), Err(GeoError::Parameter(_))),
                "{n}"
            );
        }
        assert!(matches!(
            circle_buffer(Point::new(0.0, 91.0), 30.0, 32),
            Err(GeoError::Coordinate(_))
        ));
    }

    #[test]
    fn covering_buffer_written_as_wkt_misses_nothing_inside_the_radius() {
        // The regression: 6-decimal rounding pulled the edges inward, so a
        // point 1 mm inside the radius could fall outside the WKT polygon.
        for lat in [50.0, 51.3811, 53.5, 55.9, 58.0] {
            let centre = Point::new(-2.3592, lat);
            for n in [8, 16, DEFAULT_VERTICES, 64] {
                let wkt = circle_buffer_wkt(centre, covering_radius_metres(30.0, n), n).unwrap();
                let poly = parse_wkt(&wkt).unwrap();
                for step in 0..720 {
                    let bearing = f64::from(step) * 0.5;
                    for d in [29.95, 29.99, 29.999] {
                        let p = Geodesic.destination(centre, bearing, d);
                        assert!(
                            contains_point(&poly, p),
                            "lat {lat} n {n} bearing {bearing} d {d}"
                        );
                    }
                }
            }
        }
    }

    proptest! {
        /// A point just inside any radius is inside the covering buffer, after a
        /// round trip through WKT.
        #[test]
        fn covering_buffer_wkt_round_trip_contains_the_circle(
            lon in -8.0f64..2.0,
            lat in 49.5f64..60.5,
            radius in 5.0f64..500.0,
            vertices in MIN_VERTICES..=64usize,
            bearing in 0.0f64..360.0,
        ) {
            let centre = Point::new(lon, lat);
            let wkt = circle_buffer_wkt(centre, covering_radius_metres(radius, vertices), vertices).unwrap();
            let poly = parse_wkt(&wkt).unwrap();
            let p = Geodesic.destination(centre, bearing, radius - 0.001);
            prop_assert!(contains_point(&poly, p));
        }

        /// Inside the inscribed radius is contained; beyond the radius is not.
        #[test]
        fn containment_agrees_with_geodesic_distance(
            radius in 10.0f64..2_000.0,
            vertices in MIN_VERTICES..=128usize,
            bearing in 0.0f64..360.0,
            frac in 0.0f64..1.0,
        ) {
            let poly = Geometry::Polygon(circle_buffer(bath(), radius, vertices).unwrap());
            let inner = radius * (1.0 - max_radius_error_fraction(vertices)) - 0.5;
            let near = Geodesic.destination(bath(), bearing, inner.max(0.0) * frac);
            prop_assert!(contains_point(&poly, near));
            let far = Geodesic.destination(bath(), bearing, radius + 0.5 + frac);
            prop_assert!(!contains_point(&poly, far));
        }
    }
}
