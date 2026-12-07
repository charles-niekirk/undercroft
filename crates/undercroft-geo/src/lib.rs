//! Undercroft geometry helpers: WKT and GeoJSON, containment, distances and buffers.
//!
//! Pure functions with no I/O. Coordinates are WGS84 `(longitude, latitude)` in
//! degrees; distances are geodesic metres on the WGS84 ellipsoid.

// Test coordinates are easier to check against maps without digit separators.
#![cfg_attr(test, allow(clippy::unreadable_literal, clippy::cast_precision_loss))]

pub mod bbox;
pub mod buffer;
pub mod convert;
pub mod error;
pub mod grid;
pub mod measure;
pub mod simplify;

pub use error::GeoError;
