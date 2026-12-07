//! Point-centred bounding boxes for OGC API Features queries.
//!
//! The Environment Agency's OGC API Features endpoints take
//! `bbox=minLon,minLat,maxLon,maxLat` (CRS84, longitude first). A property is a
//! point, so we ask for a small box around it and test the returned features
//! ourselves.

use geo::{Destination, Geodesic, Point};

use crate::error::GeoError;
use crate::measure::check_point;

/// The largest half-side accepted, in metres. Beyond this the longitude
/// extent search below (±1° around east and west) no longer brackets the
/// extreme at high latitudes, and boxes this big are never wanted.
pub const MAX_HALF_SIDE_METRES: f64 = 5_000.0;

/// A WGS84 bounding box in degrees.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Bbox {
    pub min_lon: f64,
    pub min_lat: f64,
    pub max_lon: f64,
    pub max_lat: f64,
}

impl Bbox {
    /// The `bbox=` query value: `minLon,minLat,maxLon,maxLat` to 6 decimal
    /// places, with no spaces.
    #[must_use]
    pub fn to_query_value(&self) -> String {
        format!(
            "{:.6},{:.6},{:.6},{:.6}",
            self.min_lon, self.min_lat, self.max_lon, self.max_lat
        )
    }
}

/// A box that contains the circle of `half_side_metres` around `centre`.
///
/// The north and south edges are `half_side_metres` due north and south of the
/// centre, which are the circle's exact latitude extremes. The east and west
/// edges are the circle's exact longitude extremes. Those lie slightly *poleward*
/// of due east and west because meridians converge: using the due-east point
/// would make the box a few centimetres too narrow at 5 km and 58° N (and about
/// 3.9 m at 50 km, which is why the size is capped). Minimum values are rounded
/// down and maximum values up to 6 decimal places, so the printed box never
/// shrinks.
pub fn point_bbox(centre: Point<f64>, half_side_metres: f64) -> Result<Bbox, GeoError> {
    check_point(centre)?;
    if !(half_side_metres.is_finite()
        && half_side_metres > 0.0
        && half_side_metres <= MAX_HALF_SIDE_METRES)
    {
        return Err(GeoError::Parameter(format!(
            "half side must be in (0, {MAX_HALF_SIDE_METRES}] metres, got {half_side_metres}"
        )));
    }
    let at = |bearing: f64| Geodesic.destination(centre, bearing, half_side_metres);
    // Scan ±1° (0.05° steps) around due east/west for the longitude extremes.
    // The extreme is within about 0.1° of due east at UK latitudes and 5 km, and
    // the circle is flat enough there that the step error is below a millimetre.
    let scan =
        |centre_bearing: f64| (-20..=20).map(move |k| at(centre_bearing + f64::from(k) * 0.05));
    let east = scan(90.0).map(Point::x).fold(f64::NEG_INFINITY, f64::max);
    let west = scan(270.0).map(Point::x).fold(f64::INFINITY, f64::min);
    let floor6 = |v: f64| (v * 1e6).floor() / 1e6;
    let ceil6 = |v: f64| (v * 1e6).ceil() / 1e6;
    Ok(Bbox {
        min_lon: floor6(west).max(-180.0),
        min_lat: floor6(at(180.0).y()).max(-90.0),
        max_lon: ceil6(east).min(180.0),
        max_lat: ceil6(at(0.0).y()).min(90.0),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::measure::geodesic_distance_metres;
    use proptest::prelude::*;

    #[test]
    fn query_value_is_lon_lat_order() {
        let b = point_bbox(Point::new(-2.3592, 51.3811), 100.0).unwrap();
        let v = b.to_query_value();
        let parts: Vec<f64> = v.split(',').map(|s| s.parse().unwrap()).collect();
        assert_eq!(parts.len(), 4);
        assert!(parts[0] < -2.3592 && parts[2] > -2.3592);
        assert!(parts[1] < 51.3811 && parts[3] > 51.3811);
        assert!(!v.contains(' '));
    }

    #[test]
    fn box_sides_are_the_requested_length() {
        let c = Point::new(-2.3592, 51.3811);
        let b = point_bbox(c, 100.0).unwrap();
        let width =
            geodesic_distance_metres(Point::new(b.min_lon, c.y()), Point::new(b.max_lon, c.y()));
        let height =
            geodesic_distance_metres(Point::new(c.x(), b.min_lat), Point::new(c.x(), b.max_lat));
        // 6-decimal outward rounding adds at most ~0.2 m in total.
        assert!((width - 200.0).abs() < 0.3, "{width}");
        assert!((height - 200.0).abs() < 0.3, "{height}");
    }

    #[test]
    fn rejects_bad_parameters() {
        let c = Point::new(0.0, 51.0);
        for h in [0.0, -5.0, f64::NAN, MAX_HALF_SIDE_METRES + 1.0] {
            assert!(matches!(point_bbox(c, h), Err(GeoError::Parameter(_))));
        }
        assert!(matches!(
            point_bbox(Point::new(200.0, 0.0), 10.0),
            Err(GeoError::Coordinate(_))
        ));
    }

    #[test]
    fn worst_case_box_contains_every_point_of_the_circle() {
        // 5 km at 60.5° N is where the due-east point is furthest from the
        // longitude extreme; every circle point must be inside, with at most
        // 0.1 mm of slack for float noise.
        let slack = 1e-9;
        for lat in [49.9, 55.0, 60.5] {
            let c = Point::new(-3.0, lat);
            let b = point_bbox(c, MAX_HALF_SIDE_METRES).unwrap();
            for step in 0..3600 {
                let p = Geodesic.destination(c, f64::from(step) * 0.1, MAX_HALF_SIDE_METRES);
                assert!(
                    p.x() <= b.max_lon + slack && p.x() >= b.min_lon - slack,
                    "lat {lat} step {step}"
                );
                assert!(
                    p.y() <= b.max_lat + slack && p.y() >= b.min_lat - slack,
                    "lat {lat} step {step}"
                );
            }
        }
    }

    proptest! {
        #[test]
        fn box_always_contains_the_circle(
            lon in -8.0f64..2.0,
            lat in 49.5f64..60.5,
            half in 1.0f64..=MAX_HALF_SIDE_METRES,
            bearing in 0.0f64..360.0,
        ) {
            let c = Point::new(lon, lat);
            let b = point_bbox(c, half).unwrap();
            let p = Geodesic.destination(c, bearing, half);
            prop_assert!(p.x() >= b.min_lon && p.x() <= b.max_lon);
            prop_assert!(p.y() >= b.min_lat && p.y() <= b.max_lat);
        }
    }
}
