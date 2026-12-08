//! Where a card's finding came from and how it matched the property.
//!
//! These are the Rust-side types. On the wire a card has one flat `provenance`
//! object; see [`crate::CatchCard`].

use serde::{Deserialize, Serialize};
use time::{Date, OffsetDateTime};
use utoipa::ToSchema;

use crate::SourceId;

/// The SPDX identifier of the Open Government Licence v3.0, the default licence
/// for UK open data.
pub const OGL_V3: &str = "OGL-UK-3.0";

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
    /// The record's address (its house number or name, and its flat) matches
    /// the property's address. Weaker than a UPRN match: two sources can
    /// write one address differently, so a source should match only when the
    /// match is unambiguous, and say what it matched against.
    AddressMatch,
}

/// The upstream a card comes from, and the terms its data is used under.
///
/// Every card names one, including `UNAVAILABLE` cards, so a reader can always
/// check and cite it.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct SourceRef {
    pub id: SourceId,
    /// The dataset's name, e.g. `conservation-area` or `Flood Zones 2 and 3`.
    pub dataset: String,
    /// A URL where the record, or failing that the dataset, can be checked.
    pub url: String,
    /// A short licence name, the SPDX identifier where one exists (e.g. [`OGL_V3`]).
    pub licence: String,
}

impl SourceRef {
    pub fn new(
        id: SourceId,
        dataset: impl Into<String>,
        url: impl Into<String>,
        licence: impl Into<String>,
    ) -> Self {
        Self {
            id,
            dataset: dataset.into(),
            url: url.into(),
            licence: licence.into(),
        }
    }
}

/// Whether a finding was fetched for this report or served from cache.
///
/// On the wire this is the `cached` and `stale` pair; a stale result is always a
/// cached one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum Freshness {
    /// Fetched from the upstream for this report.
    #[default]
    Live,
    /// Served from cache within its TTL.
    Cached,
    /// Served from cache past its TTL, because the upstream fetch failed.
    Stale,
}

impl Freshness {
    /// The wire `cached` flag.
    pub const fn cached(self) -> bool {
        !matches!(self, Self::Live)
    }

    /// The wire `stale` flag.
    pub const fn stale(self) -> bool {
        matches!(self, Self::Stale)
    }

    /// Rebuilds the value from the wire flags. `None` for stale but not cached.
    pub const fn from_flags(cached: bool, stale: bool) -> Option<Self> {
        match (cached, stale) {
            (false, false) => Some(Self::Live),
            (true, false) => Some(Self::Cached),
            (true, true) => Some(Self::Stale),
            (false, true) => None,
        }
    }
}

/// How a rated card's finding was obtained and matched.
#[derive(Debug, Clone, PartialEq)]
pub struct Provenance {
    pub source: SourceRef,
    pub match_type: MatchType,
    /// Geodesic distance from the property's point to the feature, where relevant.
    pub distance_metres: Option<f64>,
    /// When the data was fetched from the upstream (not when it was served).
    pub retrieved_at: OffsetDateTime,
    /// The data's own date: the crime month, the dataset release. A month or a year
    /// is given as its first day.
    pub data_as_of: Option<Date>,
    pub freshness: Freshness,
}

impl Provenance {
    /// Provenance for data fetched live, with no distance or data date.
    pub fn new(source: SourceRef, match_type: MatchType, retrieved_at: OffsetDateTime) -> Self {
        Self {
            source,
            match_type,
            distance_metres: None,
            retrieved_at,
            data_as_of: None,
            freshness: Freshness::Live,
        }
    }

    #[must_use]
    pub fn with_distance_metres(mut self, metres: f64) -> Self {
        self.distance_metres = Some(metres);
        self
    }

    #[must_use]
    pub fn with_data_as_of(mut self, date: Date) -> Self {
        self.data_as_of = Some(date);
        self
    }

    #[must_use]
    pub fn with_freshness(mut self, freshness: Freshness) -> Self {
        self.freshness = freshness;
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn freshness_round_trips_through_flags() {
        for freshness in [Freshness::Live, Freshness::Cached, Freshness::Stale] {
            let flags = (freshness.cached(), freshness.stale());
            assert_eq!(Freshness::from_flags(flags.0, flags.1), Some(freshness));
        }
        assert_eq!(Freshness::from_flags(false, true), None);
    }
}
