//! Undercroft geometry helpers: WKT and GeoJSON, containment, distances and buffers.
//!
//! Pure functions with no I/O. Coordinates are WGS84 `(longitude, latitude)` in
//! degrees; distances are geodesic metres on the WGS84 ellipsoid.

// Test coordinates are easier to check against maps without digit separators.
#![cfg_attr(test, allow(clippy::unreadable_literal))]

pub mod convert;
pub mod error;

pub use error::GeoError;
