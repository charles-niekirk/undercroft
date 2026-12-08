//! Undercroft domain types: reports, Catch Cards, provenance and identifiers.
//!
//! This crate is the public JSON contract. Every type serialises with `snake_case`
//! fields and `SCREAMING_SNAKE_CASE` enum values, and derives (or implements)
//! [`utoipa::ToSchema`] so the OpenAPI document and generated clients follow it.
//! It does no I/O.

mod card;
mod card_id;
mod postcode;
mod provenance;
mod report;
mod source;
mod uprn;

pub use card::{
    CatchCard, Category, Finding, InvalidCard, OPEN_DATA_CAVEAT, Rating, Severity,
    UnavailableReason,
};
pub use card_id::{CardId, InvalidCardId};
pub use postcode::{InvalidPostcode, Postcode};
pub use provenance::{Freshness, MatchType, OGL_V3, Provenance, SourceRef};
pub use report::{
    Attribution, Bng, Coordinates, Country, Jurisdiction, Precision, PrecisionFallback,
    PrecisionNote, PropertyReport, ReportQuery, Summary, Wgs84,
};
pub use source::{CircuitState, SourceId, SourceInfo};
pub use uprn::{InvalidUprn, Uprn};
