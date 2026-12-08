//! Upstream source identifiers.

use std::fmt;

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use crate::{Attribution, Country};

macro_rules! source_ids {
    ($($(#[$doc:meta])* $variant:ident => $wire:literal, $name:literal,)+) => {
        /// An upstream source, one per row of `docs/SOURCES.md` that produces cards
        /// or attributions. A source may read several datasets; the card's
        /// `provenance.source_dataset` names the one it used.
        #[derive(
            Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize,
            ToSchema,
        )]
        #[serde(rename_all = "SCREAMING_SNAKE_CASE")]
        pub enum SourceId {
            $($(#[$doc])* $variant,)+
        }

        impl SourceId {
            /// Every source, in declaration order.
            pub const ALL: &'static [Self] = &[$(Self::$variant,)+];

            /// The identifier as it appears in JSON, e.g. `POSTCODES_IO`.
            pub const fn as_str(self) -> &'static str {
                match self {
                    $(Self::$variant => $wire,)+
                }
            }

            /// The source's name for people, e.g. `data.police.uk`.
            pub const fn name(self) -> &'static str {
                match self {
                    $(Self::$variant => $name,)+
                }
            }
        }
    };
}

source_ids! {
    /// postcodes.io: geocoding, country and LSOA.
    PostcodesIo => "POSTCODES_IO", "postcodes.io",
    /// planning.data.gov.uk: planning constraints.
    PlanningData => "PLANNING_DATA", "Planning Data (planning.data.gov.uk)",
    /// Environment Agency real-time flood monitoring: live warnings and alerts.
    EaFloodWarnings => "EA_FLOOD_WARNINGS", "Environment Agency flood warnings",
    /// Environment Agency Flood Map for Planning and NaFRA2: long-term flood risk.
    EaFloodRisk => "EA_FLOOD_RISK", "Environment Agency long-term flood risk",
    /// data.police.uk: street-level crime, API and bulk archives.
    PoliceUk => "POLICE_UK", "data.police.uk",
    /// OS Open UPRN: UPRN coordinates.
    OsOpenUprn => "OS_OPEN_UPRN", "OS Open UPRN",
    /// ONS UPRN Directory: UPRN to postcode and LSOA.
    Onsud => "ONSUD", "ONS UPRN Directory",
    /// Energy Performance Certificates (England and Wales).
    Epc => "EPC", "Energy Performance Certificates",
    /// Ofcom Connected Nations broadband coverage.
    OfcomBroadband => "OFCOM_BROADBAND", "Ofcom broadband coverage",
    /// HM Land Registry Price Paid Data.
    HmlrPricePaid => "HMLR_PRICE_PAID", "HM Land Registry Price Paid",
    /// PlanIt: nearby planning applications.
    Planit => "PLANIT", "PlanIt",
    /// London Planning Datahub: nearby planning applications in London.
    LondonPlanningDatahub => "LONDON_PLANNING_DATAHUB", "London Planning Datahub",
    /// Coal Authority: mining development high-risk areas.
    CoalAuthority => "COAL_AUTHORITY", "Coal Authority",
    /// BGS/UKHSA indicative radon atlas.
    Radon => "RADON", "Radon (BGS/UKHSA)",
    /// Indices of deprivation: IMD 2025 (England) and WIMD 2025 (Wales).
    Deprivation => "DEPRIVATION", "Indices of deprivation",
    /// Environment Agency landfill, reservoir flood extents and coastal erosion.
    EaEnvironment => "EA_ENVIRONMENT", "Environment Agency landfill, reservoirs and coastal erosion",
    /// Defra strategic noise mapping.
    DefraNoise => "DEFRA_NOISE", "Defra noise mapping",
    /// Natural Resources Wales flood maps.
    NrwFlood => "NRW_FLOOD", "Natural Resources Wales flood maps",
    /// SEPA flood maps (Scotland).
    SepaFlood => "SEPA_FLOOD", "SEPA flood maps",
}

impl fmt::Display for SourceId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Where a source's circuit breaker is. A source with several upstream
/// clients (one per dataset) shows the worst of them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum CircuitState {
    /// Requests flow.
    Closed,
    /// The upstream failed repeatedly; one probe request is allowed to see
    /// whether it has recovered.
    HalfOpen,
    /// The upstream failed repeatedly; requests fail at once (cards are
    /// `UNAVAILABLE`, or served from stale cache) until it is probed again.
    Open,
}

impl CircuitState {
    /// The worse of two states: open, then half-open, then closed.
    #[must_use]
    pub fn worst(self, other: Self) -> Self {
        let rank = |state| match state {
            Self::Closed => 0,
            Self::HalfOpen => 1,
            Self::Open => 2,
        };
        if rank(other) > rank(self) {
            other
        } else {
            self
        }
    }
}

/// One upstream source the service uses, as `GET /v1/sources` lists it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct SourceInfo {
    pub id: SourceId,
    /// The source's name, e.g. `data.police.uk`.
    pub name: String,
    /// The nations the source covers. Elsewhere its cards are `UNAVAILABLE` /
    /// `OUT_OF_JURISDICTION`.
    pub coverage: Vec<Country>,
    /// How long its data is cached, in seconds, after any ceiling its terms
    /// impose. Where its requests are cached for different times, the
    /// shortest (live flood warnings: 15 minutes, though their areas are kept
    /// for a week).
    pub ttl_seconds: u64,
    /// A short licence name, the SPDX identifier where one exists.
    pub licence: String,
    /// Where the source's data can be checked.
    pub url: String,
    /// The attributions its licence requires whenever its data is shown.
    pub attributions: Vec<Attribution>,
    /// Where its circuit breaker is now. Absent for a source that calls no
    /// upstream, such as one reading a bulk dataset.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub circuit: Option<CircuitState>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn as_str_matches_the_wire_value() {
        for &id in SourceId::ALL {
            assert_eq!(serde_json::to_value(id).unwrap(), id.as_str(), "{id:?}");
            let parsed: SourceId = serde_json::from_value(id.as_str().into()).unwrap();
            assert_eq!(parsed, id);
            assert_ne!(id.name(), "", "{id:?}");
        }
    }

    #[test]
    fn the_worst_circuit_state_wins() {
        use CircuitState::{Closed, HalfOpen, Open};
        assert_eq!(Closed.worst(Closed), Closed);
        assert_eq!(Closed.worst(HalfOpen), HalfOpen);
        assert_eq!(Open.worst(HalfOpen), Open);
        assert_eq!(HalfOpen.worst(Open), Open);
    }
}
