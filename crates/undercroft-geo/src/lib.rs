//! Undercroft geometry helpers: WKT and GeoJSON, containment, distances and buffers.
//!
//! Pure functions with no I/O. Coordinates are WGS84 `(longitude, latitude)` in
//! degrees; distances are geodesic metres on the WGS84 ellipsoid.
//!
//! | Module | Purpose |
//! | --- | --- |
//! | [`convert`] | WKT ↔ geometry ↔ GeoJSON (6 decimal places) |
//! | [`simplify`] | simplify to a GeoJSON size budget |
//! | [`measure`] | containment, geodesic distance, nearest point |
//! | [`buffer`] | circular buffer polygon as WKT |
//! | [`bbox`] | point bounding box for OGC API Features |
//! | [`grid`] | stable 250 m grid keys for caching |
//!
//! GeoJSON is returned as `serde_json::Value`, the type
//! `undercroft_core::CatchCard::with_geometry` takes. BNG ↔ WGS84 conversion is
//! deliberately absent (see `docs/ARCHITECTURE.md`).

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
