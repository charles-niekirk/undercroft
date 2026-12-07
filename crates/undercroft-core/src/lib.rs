//! Undercroft domain types: reports, Catch Cards, provenance and identifiers.
//!
//! This crate is the public JSON contract. Every type serialises with `snake_case`
//! fields and `SCREAMING_SNAKE_CASE` enum values, and derives (or implements)
//! [`utoipa::ToSchema`] so the OpenAPI document and generated clients follow it.
//! It does no I/O.

mod card;
mod postcode;
mod provenance;
mod source;
mod uprn;

pub use card::{Category, Severity, UnavailableReason};
pub use postcode::{InvalidPostcode, Postcode};
pub use provenance::MatchType;
pub use source::SourceId;
pub use uprn::{InvalidUprn, Uprn};
