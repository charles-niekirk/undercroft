//! Where a card's finding came from and how it matched the property.

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

/// How a finding was matched to the property.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize, ToSchema,
)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum MatchType {
    /// The property's point lies inside the feature's polygon.
    ContainedInPolygon,
    /// The feature lies within `distance_metres` of the property's point.
    ProximityMetres,
    /// The record is keyed by the property's postcode.
    PostcodeMatch,
    /// The record is keyed by the property's UPRN.
    UprnMatch,
    /// A statistic for the small area (LSOA) the property lies in.
    AreaStatistic,
}
