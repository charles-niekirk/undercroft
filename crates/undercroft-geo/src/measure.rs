//! Containment and geodesic distance from a point to a geometry.
//!
//! # Geodesic, not Haversine
//!
//! Distances use [`geo::Geodesic`]: Karney's algorithm on the WGS84 ellipsoid,
//! accurate to nanometres. Haversine assumes a sphere and is out by up to about
//! 0.5 % (15 cm at 30 m, 50 m at 10 km), which matters when a classification
//! threshold such as "listed building within 30 m" is the question. Planar
//! degrees are far worse: at 51° N a degree of longitude is only 0.63 of a
//! degree of latitude.
//!
//! # Edges
//!
//! WKT and GeoJSON polygon edges are straight lines in longitude/latitude, the
//! same convention PostGIS `geometry` and planning.data use, so containment is a
//! planar test in those coordinates. Over the few hundred metres a card cares
//! about, that equals the geodesic answer to well within a metre.
//!
//! # Nearest point
//!
//! The nearest point on an edge is found in a local metric plane at the query
//! latitude (degrees scaled by the ellipsoid's metres per degree), and the
//! reported distance is then the true geodesic distance to that point. The
//! distance is therefore always a real geodesic distance to a real point on the
//! geometry; it can exceed the true minimum only by the (negligible) distortion
//! of that local plane, far below a millimetre at card scales.

use geo::{Coord, Distance, Geodesic, Geometry, Intersects, Point};

use crate::error::GeoError;

/// WGS84 semi-major axis in metres.
const WGS84_A: f64 = 6_378_137.0;
/// WGS84 first eccentricity squared.
const WGS84_E2: f64 = 0.006_694_379_990_141_316_5;

/// The closest point of a geometry to a query point.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Nearest {
    /// The nearest point on the geometry. Equals the query point when it is
    /// inside or on the geometry.
    pub point: Point<f64>,
    /// Geodesic distance from the query point to [`Self::point`], in metres.
    pub distance_metres: f64,
}

/// Geodesic distance between two WGS84 points, in metres.
#[must_use]
pub fn geodesic_distance_metres(a: Point<f64>, b: Point<f64>) -> f64 {
    Geodesic.distance(a, b)
}

/// Whether `point` lies inside `geometry` or on its boundary.
///
/// Holes are respected: a point in a hole is outside. For points and lines this
/// is exact coincidence/intersection.
#[must_use]
pub fn contains_point(geometry: &Geometry<f64>, point: Point<f64>) -> bool {
    point.x().is_finite() && point.y().is_finite() && geometry.intersects(&point)
}

/// Geodesic distance in metres from `point` to `geometry`: `0` if the point is
/// inside or on it, otherwise the distance to the nearest edge or vertex.
pub fn distance_metres(point: Point<f64>, geometry: &Geometry<f64>) -> Result<f64, GeoError> {
    nearest_point(point, geometry).map(|n| n.distance_metres)
}

/// The point of `geometry` closest to `point`, and how far away it is.
///
/// Inside a polygon the nearest point is the query point itself and the
/// distance is `0`. Errors if the query point is not a valid WGS84 coordinate
/// or the geometry is empty.
pub fn nearest_point(point: Point<f64>, geometry: &Geometry<f64>) -> Result<Nearest, GeoError> {
    check_point(point)?;
    if contains_point(geometry, point) {
        return Ok(Nearest {
            point,
            distance_metres: 0.0,
        });
    }

    let plane = LocalPlane::at(point);
    let mut best: Option<(f64, Coord<f64>)> = None;
    visit(geometry, &mut |a, b| {
        let candidate = plane.closest_on_segment(point.0, a, b);
        let d2 = plane.distance_squared(point.0, candidate);
        if best.is_none_or(|(best_d2, _)| d2 < best_d2) {
            best = Some((d2, candidate));
        }
    });
    let (_, coord) = best.ok_or_else(|| GeoError::Parameter("geometry is empty".into()))?;

    let nearest = Point(coord);
    let distance_metres = Geodesic.distance(point, nearest);
    if !distance_metres.is_finite() {
        return Err(GeoError::Coordinate(
            "geometry has non-finite coordinates".into(),
        ));
    }
    Ok(Nearest {
        point: nearest,
        distance_metres,
    })
}

pub(crate) fn check_point(point: Point<f64>) -> Result<(), GeoError> {
    let (lon, lat) = (point.x(), point.y());
    if lon.is_finite()
        && lat.is_finite()
        && (-180.0..=180.0).contains(&lon)
        && (-90.0..=90.0).contains(&lat)
    {
        Ok(())
    } else {
        Err(GeoError::Coordinate(format!("lon {lon}, lat {lat}")))
    }
}

/// Calls `f(a, b)` for every segment of the geometry. A point (or a
/// zero-length segment) is reported as a segment with `a == b`.
fn visit(geometry: &Geometry<f64>, f: &mut impl FnMut(Coord<f64>, Coord<f64>)) {
    let line = |coords: &[Coord<f64>], f: &mut dyn FnMut(Coord<f64>, Coord<f64>)| match coords {
        [] => {}
        [only] => f(*only, *only),
        _ => coords.windows(2).for_each(|w| f(w[0], w[1])),
    };
    match geometry {
        Geometry::Point(p) => f(p.0, p.0),
        Geometry::Line(l) => f(l.start, l.end),
        Geometry::LineString(ls) => line(&ls.0, f),
        Geometry::Polygon(p) => {
            line(&p.exterior().0, f);
            p.interiors().iter().for_each(|r| line(&r.0, f));
        }
        Geometry::MultiPoint(mp) => mp.iter().for_each(|p| f(p.0, p.0)),
        Geometry::MultiLineString(mls) => mls.iter().for_each(|ls| line(&ls.0, f)),
        Geometry::MultiPolygon(mp) => {
            for p in mp {
                line(&p.exterior().0, f);
                p.interiors().iter().for_each(|r| line(&r.0, f));
            }
        }
        Geometry::GeometryCollection(gc) => gc.iter().for_each(|g| visit(g, f)),
        Geometry::Rect(r) => visit(&Geometry::Polygon(r.to_polygon()), f),
        Geometry::Triangle(t) => visit(&Geometry::Polygon(t.to_polygon()), f),
    }
}

/// A local metric plane: degrees scaled to metres at one latitude.
struct LocalPlane {
    metres_per_deg_lon: f64,
    metres_per_deg_lat: f64,
}

impl LocalPlane {
    fn at(origin: Point<f64>) -> Self {
        let phi = origin.y().to_radians();
        let w2 = 1.0 - WGS84_E2 * phi.sin().powi(2);
        Self {
            metres_per_deg_lon: WGS84_A * phi.cos() / w2.sqrt() * (std::f64::consts::PI / 180.0),
            metres_per_deg_lat: WGS84_A * (1.0 - WGS84_E2) / w2.powf(1.5)
                * (std::f64::consts::PI / 180.0),
        }
    }

    fn distance_squared(&self, a: Coord<f64>, b: Coord<f64>) -> f64 {
        let dx = (b.x - a.x) * self.metres_per_deg_lon;
        let dy = (b.y - a.y) * self.metres_per_deg_lat;
        dx * dx + dy * dy
    }

    /// Closest point to `p` on the segment `a`–`b`, as a longitude/latitude.
    fn closest_on_segment(&self, p: Coord<f64>, a: Coord<f64>, b: Coord<f64>) -> Coord<f64> {
        let (abx, aby) = (
            (b.x - a.x) * self.metres_per_deg_lon,
            (b.y - a.y) * self.metres_per_deg_lat,
        );
        let (apx, apy) = (
            (p.x - a.x) * self.metres_per_deg_lon,
            (p.y - a.y) * self.metres_per_deg_lat,
        );
        let len2 = abx * abx + aby * aby;
        if len2 == 0.0 {
            return a;
        }
        let t = ((apx * abx + apy * aby) / len2).clamp(0.0, 1.0);
        Coord {
            x: a.x + (b.x - a.x) * t,
            y: a.y + (b.y - a.y) * t,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::convert::parse_wkt;
    use proptest::prelude::*;

    const BATH_CONSERVATION_AREA: &str =
        include_str!("../../../fixtures/geo/bath-conservation-area.wkt");
    const BATH_ABBEY: &str = include_str!("../../../fixtures/geo/bath-abbey-listed-building.wkt");
    const MULTIPOLYGON_WITH_HOLE: &str =
        include_str!("../../../fixtures/geo/multipolygon-with-hole.wkt");

    // Reference values below come from closed-form ellipsoid formulas written
    // independently of the geodesic solver under test.

    /// Metres per degree of latitude at `lat_deg` (meridian radius of curvature).
    fn metres_per_deg_lat(lat_deg: f64) -> f64 {
        let s2 = lat_deg.to_radians().sin().powi(2);
        WGS84_A * (1.0 - WGS84_E2) / (1.0 - WGS84_E2 * s2).powf(1.5) * std::f64::consts::PI / 180.0
    }

    /// Metres per degree of longitude at `lat_deg` (parallel arc).
    fn metres_per_deg_lon(lat_deg: f64) -> f64 {
        let phi = lat_deg.to_radians();
        WGS84_A * phi.cos() / (1.0 - WGS84_E2 * phi.sin().powi(2)).sqrt() * std::f64::consts::PI
            / 180.0
    }

    fn geom(wkt: &str) -> Geometry<f64> {
        parse_wkt(wkt).unwrap()
    }

    /// A 0.01° square with its south-west corner at (-2.36, 51.38).
    fn square() -> Geometry<f64> {
        geom("POLYGON((-2.36 51.38, -2.35 51.38, -2.35 51.39, -2.36 51.39, -2.36 51.38))")
    }

    #[test]
    fn pole_to_equator_matches_published_wgs84_quarter_meridian() {
        // WGS84 meridian quadrant: 10 001 965.729 m.
        let d = geodesic_distance_metres(Point::new(0.0, 0.0), Point::new(0.0, 90.0));
        assert!((d - 10_001_965.729).abs() < 0.01, "{d}");
    }

    #[test]
    fn one_millidegree_steps_match_closed_form() {
        let origin = Point::new(-2.36, 51.38);
        let north = Point::new(-2.36, 51.381);
        let east = Point::new(-2.359, 51.38);
        let expect_n = metres_per_deg_lat(51.3805) * 0.001;
        let expect_e = metres_per_deg_lon(51.38) * 0.001;
        assert!((geodesic_distance_metres(origin, north) - expect_n).abs() < 0.01);
        assert!((geodesic_distance_metres(origin, east) - expect_e).abs() < 0.01);
        // Sanity: about 111 m north, 69 m east.
        assert!((expect_n - 111.2).abs() < 0.5 && (expect_e - 69.4).abs() < 0.5);
    }

    #[test]
    fn distance_to_edge_is_perpendicular_geodesic() {
        let g = square();
        // 30 m south of the southern edge, mid-way along it.
        let south = Point::new(-2.355, 51.38 - 30.0 / metres_per_deg_lat(51.38));
        let d = distance_metres(south, &g).unwrap();
        assert!((d - 30.0).abs() < 0.5, "{d}");
        // 30 m east of the eastern edge.
        let east = Point::new(-2.35 + 30.0 / metres_per_deg_lon(51.385), 51.385);
        let d = distance_metres(east, &g).unwrap();
        assert!((d - 30.0).abs() < 0.5, "{d}");
    }

    #[test]
    fn nearest_point_is_on_the_edge() {
        let g = square();
        let q = Point::new(-2.355, 51.38 - 30.0 / metres_per_deg_lat(51.38));
        let n = nearest_point(q, &g).unwrap();
        assert!((n.point.x() - -2.355).abs() < 1e-9);
        assert!((n.point.y() - 51.38).abs() < 1e-9);
    }

    #[test]
    fn distance_beyond_a_corner_is_to_the_vertex() {
        let g = square();
        let dy = 30.0 / metres_per_deg_lat(51.38);
        let dx = 40.0 / metres_per_deg_lon(51.38);
        let q = Point::new(-2.35 + dx, 51.38 - dy);
        let n = nearest_point(q, &g).unwrap();
        assert_eq!(n.point, Point::new(-2.35, 51.38));
        // 3-4-5 triangle: 50 m (planar Pythagoras is good to mm at this size).
        assert!(
            (n.distance_metres - 50.0).abs() < 0.05,
            "{}",
            n.distance_metres
        );
    }

    #[test]
    fn inside_and_boundary_are_zero_distance() {
        let g = square();
        let inside = Point::new(-2.355, 51.385);
        let on_edge = Point::new(-2.355, 51.38);
        let corner = Point::new(-2.36, 51.39);
        for p in [inside, on_edge, corner] {
            assert!(contains_point(&g, p));
            let n = nearest_point(p, &g).unwrap();
            assert_eq!(n.distance_metres, 0.0);
            assert_eq!(n.point, p);
        }
        assert!(!contains_point(&g, Point::new(-2.355, 51.3799)));
    }

    #[test]
    fn point_in_a_hole_is_outside_and_measured_to_the_hole_edge() {
        let g = geom(MULTIPOLYGON_WITH_HOLE);
        let in_hole = Point::new(-2.39, 51.35);
        assert!(!contains_point(&g, in_hole));
        // Hole is 0.005° from the centre on each side in lon, 0.005° in lat;
        // the longitude edges are nearer (≈346 m versus ≈556 m).
        let expected = 0.005 * metres_per_deg_lon(51.35);
        let d = distance_metres(in_hole, &g).unwrap();
        assert!((d - expected).abs() < 0.5, "{d} vs {expected}");
        // In the solid ring, and in the second part.
        assert!(contains_point(&g, Point::new(-2.399, 51.341)));
        assert!(contains_point(&g, Point::new(-2.368, 51.342)));
    }

    #[test]
    fn listed_building_is_inside_the_bath_conservation_area() {
        let area = geom(BATH_CONSERVATION_AREA);
        let abbey = geom(BATH_ABBEY);
        let Geometry::Point(abbey) = abbey else {
            panic!("point fixture")
        };
        assert!(contains_point(&area, abbey));
        assert_eq!(distance_metres(abbey, &area).unwrap(), 0.0);
    }

    #[test]
    fn bristol_is_outside_bath_and_far_away() {
        let area = geom(BATH_CONSERVATION_AREA);
        let bristol = Point::new(-2.5879, 51.4545);
        assert!(!contains_point(&area, bristol));
        let n = nearest_point(bristol, &area).unwrap();
        // About 13–16 km; the exact value is not the point, being a real
        // geodesic distance to a real boundary point is.
        assert!(
            (10_000.0..20_000.0).contains(&n.distance_metres),
            "{}",
            n.distance_metres
        );
        assert!((n.distance_metres - geodesic_distance_metres(bristol, n.point)).abs() < 1e-9);
    }

    #[test]
    fn distance_to_point_and_line_geometries() {
        let q = Point::new(-2.36, 51.38);
        let p = geom("POINT(-2.359 51.38)");
        let expect = metres_per_deg_lon(51.38) * 0.001;
        assert!((distance_metres(q, &p).unwrap() - expect).abs() < 0.01);
        let line = geom("LINESTRING(-2.36 51.381, -2.35 51.381)");
        let expect = metres_per_deg_lat(51.3805) * 0.001;
        assert!((distance_metres(q, &line).unwrap() - expect).abs() < 0.01);
    }

    #[test]
    fn bad_input_is_an_error() {
        let g = square();
        assert!(matches!(
            distance_metres(Point::new(f64::NAN, 51.0), &g),
            Err(GeoError::Coordinate(_))
        ));
        assert!(matches!(
            distance_metres(Point::new(0.0, 95.0), &g),
            Err(GeoError::Coordinate(_))
        ));
        let empty = geom("POLYGON EMPTY");
        assert!(matches!(
            distance_metres(Point::new(0.0, 0.0), &empty),
            Err(GeoError::Parameter(_))
        ));
        assert!(!contains_point(&g, Point::new(f64::NAN, f64::NAN)));
    }

    /// Found by the proptest below in CI: just under the top-right corner, the
    /// corner is about 0.13 mm nearer than the clamped edge point.
    #[test]
    fn near_a_corner_the_distance_is_within_a_millimetre_of_the_corners() {
        let p = Point::new(-2.3, 51.389_995_713_698_12);
        let d = distance_metres(p, &square()).unwrap();
        let corner = geodesic_distance_metres(p, Point::new(-2.35, 51.39));
        assert!((d - corner).abs() < 1e-3, "{d} vs corner {corner}");
    }

    proptest! {
        /// Containment and distance agree with each other and with a
        /// hand-written rectangle test.
        #[test]
        fn rectangle_containment_and_distance(
            lon in -2.40f64..-2.30,
            lat in 51.34f64..51.43,
        ) {
            let g = square();
            let p = Point::new(lon, lat);
            let inside = (-2.36..=-2.35).contains(&lon) && (51.38..=51.39).contains(&lat);
            prop_assert_eq!(contains_point(&g, p), inside);

            let d = distance_metres(p, &g).unwrap();
            prop_assert!(d >= 0.0);
            prop_assert_eq!(d == 0.0, inside);

            // Never further than the nearest corner, up to the same
            // plane/geodesic difference as below: the clamped point is not
            // quite the nearest on the ellipsoid, so near a corner the corner
            // itself can be a fraction of a millimetre closer.
            let corners = [(-2.36, 51.38), (-2.35, 51.38), (-2.35, 51.39), (-2.36, 51.39)];
            let nearest_corner = corners
                .iter()
                .map(|&(x, y)| geodesic_distance_metres(p, Point::new(x, y)))
                .fold(f64::INFINITY, f64::min);
            prop_assert!(d <= nearest_corner + 0.5, "{} vs corner {}", d, nearest_corner);
            // The clamped point is the true nearest for an axis-aligned
            // rectangle, up to the plane/geodesic difference.
            let cx = lon.clamp(-2.36, -2.35);
            let cy = lat.clamp(51.38, 51.39);
            let reference = geodesic_distance_metres(p, Point::new(cx, cy));
            prop_assert!((d - reference).abs() < 0.5, "{} vs {}", d, reference);
        }

        /// The reported nearest point is as far away as the reported distance.
        #[test]
        fn nearest_point_distance_is_consistent(
            lon in -2.45f64..-2.25,
            lat in 51.30f64..51.45,
        ) {
            let g = geom(BATH_CONSERVATION_AREA);
            let p = Point::new(lon, lat);
            let n = nearest_point(p, &g).unwrap();
            prop_assert!((n.distance_metres - geodesic_distance_metres(p, n.point)).abs() < 1e-6);
        }
    }
}
