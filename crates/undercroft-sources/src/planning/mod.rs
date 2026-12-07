//! planning.data.gov.uk: planning designations at and near the property
//! (England only).

mod classify;
mod model;

pub use classify::{
    BROWNFIELD_NEARBY_METRES, CONTAINMENT_TOLERANCE_METRES, HERITAGE_AT_RISK_METRES,
    LISTED_NEARBY_METRES, LISTED_ON_SITE_METRES, MAIN, POSTCODE_CAVEAT, classify,
};
pub use model::{Designation, Findings};
