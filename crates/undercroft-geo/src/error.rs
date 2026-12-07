//! Errors for the geometry helpers.

use thiserror::Error;

/// Everything that can go wrong in this crate.
#[derive(Debug, Error, PartialEq, Eq)]
pub enum GeoError {
    /// The input text was not valid WKT.
    #[error("invalid WKT: {0}")]
    Wkt(String),
    /// The input was not a valid GeoJSON geometry.
    #[error("invalid GeoJSON geometry: {0}")]
    GeoJson(String),
    /// A coordinate was NaN or infinite, or outside the WGS84 range.
    #[error("coordinate out of range: {0}")]
    Coordinate(String),
    /// A numeric parameter (radius, vertex count, budget…) was not usable.
    #[error("invalid parameter: {0}")]
    Parameter(String),
    /// Even the coarsest simplification does not fit the size budget.
    #[error("geometry cannot be simplified to fit {budget_bytes} bytes of GeoJSON")]
    OverBudget {
        /// The budget that could not be met.
        budget_bytes: usize,
    },
}
