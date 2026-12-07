//! Point-centred bounding boxes for OGC API Features queries.
//!
//! The Environment Agency's OGC API Features endpoints take
//! `bbox=minLon,minLat,maxLon,maxLat` (CRS84, longitude first). A property is a
//! point, so we ask for a small box around it and test the returned features
//! ourselves.

use geo::{Destination, Geodesic, Point};

use crate::error::GeoError;
use crate::measure::check_point;

/// The largest half-side accepted, in metres.
pub const MAX_HALF_SIDE_METRES: f64 = 50_000.0;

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

/// A box that extends `half_side_metres` geodesically north, south, east and
/// west of `centre`, so its sides are `2 * half_side_metres` long through the
/// centre. It contains the circle of that radius around the centre to within a
/// millimetre. Minimum values are rounded down and maximum values up to 6
/// decimal places, so the printed box never shrinks.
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
    let at = |bearing| Geodesic.destination(centre, bearing, half_side_metres);
    let floor6 = |v: f64| (v * 1e6).floor() / 1e6;
    let ceil6 = |v: f64| (v * 1e6).ceil() / 1e6;
    Ok(Bbox {
        min_lon: floor6(at(270.0).x()).max(-180.0),
        min_lat: floor6(at(180.0).y()).max(-90.0),
        max_lon: ceil6(at(90.0).x()).min(180.0),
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

    proptest! {
        #[test]
        fn box_always_contains_the_circle(
            lon in -8.0f64..2.0,
            lat in 49.5f64..60.5,
            half in 1.0f64..5_000.0,
            bearing in 0.0f64..360.0,
        ) {
            let c = Point::new(lon, lat);
            let b = point_bbox(c, half).unwrap();
            let p = Geodesic.destination(c, bearing, half * 0.999);
            prop_assert!(p.x() >= b.min_lon && p.x() <= b.max_lon);
            prop_assert!(p.y() >= b.min_lat && p.y() <= b.max_lat);
        }
    }
}
