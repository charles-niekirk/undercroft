//! Catch Cards: one finding each, with its severity and provenance.

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

/// What a card is about. Clients group cards by category.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize, ToSchema,
)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum Category {
    /// Listed buildings, conservation areas, Article 4, TPOs and similar.
    RenovationRestrictions,
    /// Planning applications and brownfield land nearby.
    NearbyDevelopment,
    /// Live warnings and long-term flood risk.
    FloodRisk,
    /// Energy performance and fabric.
    RunningCosts,
    /// Broadband coverage.
    Connectivity,
    /// Crime and deprivation.
    Neighbourhood,
    /// Coal mining and radon.
    Ground,
    /// Landfill, noise and coastal erosion.
    Environment,
    /// Sales history and tenure.
    PriceHistory,
}

/// How much a card matters to a buyer.
///
/// The derived order is the order cards appear in a report: `RED` first,
/// `UNAVAILABLE` last.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize, ToSchema,
)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum Severity {
    /// A serious catch: check it before going further.
    Red,
    /// Worth asking about.
    Amber,
    /// Context, not a risk.
    Info,
    /// The source answered and nothing adverse matched. Always carries the
    /// open-data caveat, because absence of data is not absence of risk.
    Clear,
    /// The source could not answer; `unavailable_reason` says why.
    Unavailable,
}

/// Why a source produced no finding.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize, ToSchema,
)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum UnavailableReason {
    /// The upstream failed, returned an error, or sent something we could not read.
    UpstreamError,
    /// The upstream did not answer within the deadline.
    Timeout,
    /// The upstream, or our own limit for it, refused the request.
    RateLimited,
    /// The source does not cover this country.
    OutOfJurisdiction,
    /// The source needs a key or setting this deployment does not have.
    NotConfigured,
    /// The source has no record for this property.
    NoPropertyMatch,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn severity_orders_red_first() {
        let mut all = [
            Severity::Unavailable,
            Severity::Clear,
            Severity::Info,
            Severity::Amber,
            Severity::Red,
        ];
        all.sort();
        assert_eq!(
            serde_json::to_string(&all).unwrap(),
            r#"["RED","AMBER","INFO","CLEAR","UNAVAILABLE"]"#
        );
    }

    #[test]
    fn enums_use_screaming_snake_case() {
        assert_eq!(
            serde_json::to_string(&Category::RenovationRestrictions).unwrap(),
            r#""RENOVATION_RESTRICTIONS""#
        );
        assert_eq!(
            serde_json::to_string(&UnavailableReason::OutOfJurisdiction).unwrap(),
            r#""OUT_OF_JURISDICTION""#
        );
    }
}
