//! A 250 m grid for quantising points into cache keys.
//!
//! Some upstream answers only change at a coarse scale (a postcode's flood-zone
//! neighbourhood, crime within a radius), so nearby properties can share one
//! cache entry. [`grid_key`] maps a WGS84 point to the cell that contains it.
//!
//! # Key format (`v1`, frozen)
//!
//! Keys are cache keys, so **the format and the arithmetic below must never
//! change**. A change needs a new version prefix (`g250v2`), never an edit of
//! `v1`.
//!
//! ```text
//! g250v1:<row>:<col>        e.g. g250v1:22836:-654   (central Bath)
//! ```
//!
//! * Work in integer micro-degrees: `lat_µ = floor(lat * 1e6)`,
//!   `lon_µ = floor(lon * 1e6)`. This is exact IEEE-754 arithmetic.
//! * Rows are a fixed 2250 µ° (0.00225°, about 250 m) tall:
//!   `row = floor_div(lat_µ, 2250)`.
//! * A row's width depends on its latitude so cells stay about 250 m wide.
//!   Take the row's centre latitude `(row * 2250 + 1125) / 1e6`, its whole-degree
//!   band `b = floor(|centre|)`, and set
//!   `step_µ = round(250 / (111319.49 * cos((b + 0.5)°)) * 1e6)`.
//!   Every row in a degree band shares one width, from 3458 µ° at 49.9° N to
//!   about 4561 µ° at 60° N. Rounding happens at least 0.019 µ° from a tie for
//!   every band (checked by a test), so the result cannot depend on the
//!   platform's `cos`.
//! * `col = floor_div(lon_µ, step_µ)`.
//!
//! Rows and columns are signed decimal integers. Only latitudes within ±85° are
//! accepted. Cells are not exactly 250 m (about 250.4 m tall at 51° N, and the
//! width varies slightly inside a band); they are a stable bucketing, not a
//! survey grid. Cells in
//! different degree bands do not line up with each other in longitude.

use std::fmt;
use std::str::FromStr;

use geo::Point;

use crate::error::GeoError;

const PREFIX: &str = "g250v1";
const LAT_STEP_MICRO: i64 = 2250;
const MICRO: f64 = 1e6;
/// Metres per degree of longitude at the equator on WGS84 (`a * π / 180`).
const EQUATOR_METRES_PER_DEG: f64 = 111_319.49;
const CELL_METRES: f64 = 250.0;
const MAX_ABS_LAT: f64 = 85.0;

/// One cell of the 250 m grid. Its [`Display`](fmt::Display) form is the cache
/// key described in the module docs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct GridKey {
    row: i64,
    col: i64,
}

impl GridKey {
    /// The latitude row (south to north).
    #[must_use]
    pub fn row(&self) -> i64 {
        self.row
    }

    /// The longitude column (west to east).
    #[must_use]
    pub fn col(&self) -> i64 {
        self.col
    }

    /// The centre of the cell, in WGS84.
    #[must_use]
    pub fn centre(&self) -> Point<f64> {
        let step = lon_step_micro(self.row);
        #[allow(clippy::cast_precision_loss)]
        let lat = (self.row * LAT_STEP_MICRO + LAT_STEP_MICRO / 2) as f64 / MICRO;
        #[allow(clippy::cast_precision_loss)]
        let lon = (self.col * step + step / 2) as f64 / MICRO;
        Point::new(lon, lat)
    }
}

impl fmt::Display for GridKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{PREFIX}:{}:{}", self.row, self.col)
    }
}

impl FromStr for GridKey {
    type Err = GeoError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let bad = || GeoError::Parameter(format!("not a {PREFIX} grid key: {s:?}"));
        let mut parts = s.split(':');
        if parts.next() != Some(PREFIX) {
            return Err(bad());
        }
        let row = parts.next().and_then(|p| p.parse().ok()).ok_or_else(bad)?;
        let col = parts.next().and_then(|p| p.parse().ok()).ok_or_else(bad)?;
        if parts.next().is_some() {
            return Err(bad());
        }
        Ok(Self { row, col })
    }
}

/// The grid cell containing `point` (longitude, latitude).
pub fn grid_key(point: Point<f64>) -> Result<GridKey, GeoError> {
    let (lon, lat) = (point.x(), point.y());
    if !(lon.is_finite()
        && lat.is_finite()
        && (-180.0..=180.0).contains(&lon)
        && (-MAX_ABS_LAT..=MAX_ABS_LAT).contains(&lat))
    {
        return Err(GeoError::Coordinate(format!("lon {lon}, lat {lat}")));
    }
    // Both values are within ±1.8e8, so the casts are exact.
    #[allow(clippy::cast_possible_truncation)]
    let (lon_micro, lat_micro) = ((lon * MICRO).floor() as i64, (lat * MICRO).floor() as i64);
    let row = lat_micro.div_euclid(LAT_STEP_MICRO);
    let col = lon_micro.div_euclid(lon_step_micro(row));
    Ok(GridKey { row, col })
}

/// Width of a row's cells in micro-degrees; see the module docs.
fn lon_step_micro(row: i64) -> i64 {
    #[allow(clippy::cast_precision_loss)]
    let centre_lat = (row * LAT_STEP_MICRO + LAT_STEP_MICRO / 2) as f64 / MICRO;
    let mid_band = centre_lat.abs().floor() + 0.5;
    let degrees = CELL_METRES / (EQUATOR_METRES_PER_DEG * mid_band.to_radians().cos());
    #[allow(clippy::cast_possible_truncation)]
    let step = (degrees * MICRO).round() as i64;
    step
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::measure::geodesic_distance_metres;
    use proptest::prelude::*;

    fn key(lon: f64, lat: f64) -> String {
        grid_key(Point::new(lon, lat)).unwrap().to_string()
    }

    /// Frozen: if one of these changes, cache keys have changed. Expected values
    /// were worked out independently of the Rust code (see the module docs).
    #[test]
    fn keys_are_frozen() {
        assert_eq!(key(-2.3592, 51.3811), "g250v1:22836:-654"); // Bath
        assert_eq!(key(-0.1276, 51.5072), "g250v1:22892:-36"); // London
        assert_eq!(key(-3.1883, 55.9533), "g250v1:24868:-805"); // Edinburgh
        assert_eq!(key(-1.2577, 60.1530), "g250v1:26734:-276"); // Shetland
        assert_eq!(key(0.0, 51.4779), "g250v1:22879:0"); // Greenwich meridian
        assert_eq!(key(-5.7, 49.9), "g250v1:22177:-1649"); // Scilly
        assert_eq!(key(-7.3, 54.6), "g250v1:24266:-1888"); // Fermanagh
    }

    #[test]
    fn widths_are_frozen_at_known_latitudes() {
        assert_eq!(lon_step_micro(22836), 3608); // 51°
        assert_eq!(lon_step_micro(24868), 3965); // 55°
        assert_eq!(lon_step_micro(26734), 4561); // 60°
        assert_eq!(lon_step_micro(22177), 3458); // 49°
    }

    #[test]
    fn rounding_is_never_near_a_tie() {
        for band in 0..=85 {
            let degrees =
                CELL_METRES / (EQUATOR_METRES_PER_DEG * (f64::from(band) + 0.5).to_radians().cos());
            let frac = (degrees * MICRO).fract();
            assert!((frac - 0.5).abs() > 0.01, "band {band}: {frac}");
        }
    }

    #[test]
    fn nearby_points_share_a_key_and_distant_ones_do_not() {
        let a = Point::new(-2.3592, 51.3811);
        assert_eq!(
            grid_key(a).unwrap(),
            grid_key(Point::new(-2.3591, 51.3812)).unwrap()
        );
        assert_ne!(
            grid_key(a).unwrap(),
            grid_key(Point::new(-2.3592, 51.3911)).unwrap()
        );
        assert_ne!(
            grid_key(a).unwrap(),
            grid_key(Point::new(-2.3292, 51.3811)).unwrap()
        );
    }

    #[test]
    fn southern_and_western_hemispheres_use_floor() {
        // -0.0000005 floors to -1 µ°, which is column -1, not 0.
        assert_eq!(grid_key(Point::new(-0.000_000_5, 51.4)).unwrap().col(), -1);
        assert_eq!(grid_key(Point::new(0.0, -0.000_000_5)).unwrap().row(), -1);
    }

    #[test]
    fn rejects_bad_points() {
        for (lon, lat) in [
            (f64::NAN, 51.0),
            (0.0, f64::INFINITY),
            (181.0, 0.0),
            (0.0, 86.0),
        ] {
            assert!(matches!(
                grid_key(Point::new(lon, lat)),
                Err(GeoError::Coordinate(_))
            ));
        }
    }

    #[test]
    fn parses_what_it_prints() {
        let k = grid_key(Point::new(-2.3592, 51.3811)).unwrap();
        assert_eq!(k.to_string().parse::<GridKey>().unwrap(), k);
        for bad in [
            "",
            "g250v2:1:2",
            "g250v1:1",
            "g250v1:a:2",
            "g250v1:1:2:3",
            "x:1:2",
        ] {
            assert!(bad.parse::<GridKey>().is_err(), "{bad}");
        }
    }

    proptest! {
        #[test]
        fn cell_centre_is_in_the_same_cell_and_close(
            lon in -9.0f64..2.0,
            lat in 49.0f64..61.0,
        ) {
            let p = Point::new(lon, lat);
            let k = grid_key(p).unwrap();
            let c = k.centre();
            prop_assert_eq!(grid_key(c).unwrap(), k);
            // Half-diagonal of a ~250 m cell is ~177 m; allow for width rounding.
            let d = geodesic_distance_metres(p, c);
            prop_assert!(d < 185.0, "{}", d);
        }

        #[test]
        fn keys_round_trip_and_are_deterministic(
            lon in -9.0f64..2.0,
            lat in 49.0f64..61.0,
        ) {
            let p = Point::new(lon, lat);
            let k = grid_key(p).unwrap();
            prop_assert_eq!(grid_key(p).unwrap(), k);
            prop_assert_eq!(k.to_string().parse::<GridKey>().unwrap(), k);
        }
    }
}
