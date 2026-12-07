//! WKT and GeoJSON conversion.
//!
//! Coordinates are WGS84 `(longitude, latitude)` in degrees, in both formats.
//! GeoJSON output is rounded to [`COORDINATE_DECIMALS`] decimal places (about
//! 0.1 m), which keeps cards small without visible loss on a map.
//!
//! GeoJSON is returned as a [`serde_json::Value`] because that is exactly what
//! `undercroft_core::CatchCard::with_geometry` takes, so source modules need no
//! glue code.

use geo::{Geometry, MapCoords};
use serde_json::Value;
use wkt::{ToWkt, TryFromWkt};

use crate::error::GeoError;

/// Decimal places kept in GeoJSON and WKT output.
pub const COORDINATE_DECIMALS: i32 = 6;

/// Parses WKT (any `POINT`, `LINESTRING`, `POLYGON`, `MULTI*` or
/// `GEOMETRYCOLLECTION`) into a geometry. Coordinates are not validated here;
/// use the functions that take geometries for range checks.
pub fn parse_wkt(text: &str) -> Result<Geometry<f64>, GeoError> {
    Geometry::try_from_wkt_str(text.trim()).map_err(|e| GeoError::Wkt(e.to_string()))
}

/// Writes a geometry as WKT with coordinates rounded to
/// [`COORDINATE_DECIMALS`] places.
#[must_use]
pub fn to_wkt(geometry: &Geometry<f64>) -> String {
    round_coordinates(geometry).wkt_string()
}

/// Converts a geometry to a GeoJSON geometry object (RFC 7946), with
/// coordinates rounded to [`COORDINATE_DECIMALS`] places. No simplification is
/// applied; see [`crate::simplify`] for a size-budgeted version.
#[must_use]
pub fn to_geojson(geometry: &Geometry<f64>) -> Value {
    let rounded = round_coordinates(geometry);
    let value = geojson::GeometryValue::from(&rounded);
    serde_json::to_value(geojson::Geometry::new(value))
        .expect("a GeoJSON geometry always serialises to JSON")
}

/// Reads a GeoJSON geometry object (not a Feature) into a geometry.
pub fn from_geojson(value: &Value) -> Result<Geometry<f64>, GeoError> {
    let geometry: geojson::Geometry =
        serde_json::from_value(value.clone()).map_err(|e| GeoError::GeoJson(e.to_string()))?;
    Geometry::<f64>::try_from(geometry).map_err(|e| GeoError::GeoJson(e.to_string()))
}

/// Rounds every coordinate to [`COORDINATE_DECIMALS`] places.
pub(crate) fn round_coordinates(geometry: &Geometry<f64>) -> Geometry<f64> {
    let scale = 10f64.powi(COORDINATE_DECIMALS);
    // `+ 0.0` turns a rounded `-0.0` into `0.0` so output is stable.
    geometry.map_coords(|c| geo::Coord {
        x: (c.x * scale).round() / scale + 0.0,
        y: (c.y * scale).round() / scale + 0.0,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn parses_point_wkt() {
        let g = parse_wkt("POINT(-2.3592 51.3811)").unwrap();
        assert_eq!(g, Geometry::Point(geo::Point::new(-2.3592, 51.3811)));
    }

    #[test]
    fn rejects_garbage_wkt() {
        assert!(matches!(parse_wkt("POINT(oops)"), Err(GeoError::Wkt(_))));
        assert!(matches!(parse_wkt(""), Err(GeoError::Wkt(_))));
    }

    #[test]
    fn geojson_is_rounded_to_six_places() {
        let g = parse_wkt("POINT(-2.35923456789 51.38114999999)").unwrap();
        assert_eq!(
            to_geojson(&g),
            json!({"type": "Point", "coordinates": [-2.359235, 51.38115]})
        );
    }

    #[test]
    fn negative_zero_is_normalised() {
        let g = parse_wkt("POINT(-0.0000001 0)").unwrap();
        assert_eq!(to_geojson(&g)["coordinates"], json!([0.0, 0.0]));
    }

    #[test]
    fn polygon_round_trips_through_geojson() {
        let g =
            parse_wkt("POLYGON((0 0, 1 0, 1 1, 0 1, 0 0),(0.2 0.2, 0.4 0.2, 0.4 0.4, 0.2 0.2))")
                .unwrap();
        let back = from_geojson(&to_geojson(&g)).unwrap();
        assert_eq!(back, g);
    }

    #[test]
    fn rejects_non_geometry_json() {
        assert!(matches!(
            from_geojson(&json!({"type": "Nope"})),
            Err(GeoError::GeoJson(_))
        ));
    }

    #[test]
    fn wkt_output_is_rounded() {
        let g = parse_wkt("POINT(-2.35923456789 51.38114999999)").unwrap();
        assert_eq!(to_wkt(&g), "POINT(-2.359235 51.38115)");
    }
}
