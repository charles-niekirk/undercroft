//! Undercroft domain types: reports, Catch Cards, provenance and identifiers.
//!
//! This crate is the public JSON contract. Every type serialises with `snake_case`
//! fields and `SCREAMING_SNAKE_CASE` enum values, and derives (or implements)
//! [`utoipa::ToSchema`] so the OpenAPI document and generated clients follow it.
//! It does no I/O.

mod postcode;
mod uprn;

pub use postcode::{InvalidPostcode, Postcode};
pub use uprn::{InvalidUprn, Uprn};
