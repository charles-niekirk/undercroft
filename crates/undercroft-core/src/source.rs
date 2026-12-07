//! Upstream source identifiers.

use std::fmt;

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

macro_rules! source_ids {
    ($($(#[$doc:meta])* $variant:ident => $wire:literal,)+) => {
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
        }
    };
}

source_ids! {
    /// postcodes.io: geocoding, country and LSOA.
    PostcodesIo => "POSTCODES_IO",
    /// planning.data.gov.uk: planning constraints.
    PlanningData => "PLANNING_DATA",
    /// Environment Agency real-time flood monitoring: live warnings and alerts.
    EaFloodWarnings => "EA_FLOOD_WARNINGS",
    /// Environment Agency Flood Map for Planning and NaFRA2: long-term flood risk.
    EaFloodRisk => "EA_FLOOD_RISK",
    /// data.police.uk: street-level crime, API and bulk archives.
    PoliceUk => "POLICE_UK",
    /// OS Open UPRN: UPRN coordinates.
    OsOpenUprn => "OS_OPEN_UPRN",
    /// ONS UPRN Directory: UPRN to postcode and LSOA.
    Onsud => "ONSUD",
    /// Energy Performance Certificates (England and Wales).
    Epc => "EPC",
    /// Ofcom Connected Nations broadband coverage.
    OfcomBroadband => "OFCOM_BROADBAND",
    /// HM Land Registry Price Paid Data.
    HmlrPricePaid => "HMLR_PRICE_PAID",
    /// PlanIt: nearby planning applications.
    Planit => "PLANIT",
    /// London Planning Datahub: nearby planning applications in London.
    LondonPlanningDatahub => "LONDON_PLANNING_DATAHUB",
    /// Coal Authority: mining development high-risk areas.
    CoalAuthority => "COAL_AUTHORITY",
    /// BGS/UKHSA indicative radon atlas.
    Radon => "RADON",
    /// Indices of deprivation: IMD 2025 (England) and WIMD 2025 (Wales).
    Deprivation => "DEPRIVATION",
    /// Environment Agency landfill, reservoir flood extents and coastal erosion.
    EaEnvironment => "EA_ENVIRONMENT",
    /// Defra strategic noise mapping.
    DefraNoise => "DEFRA_NOISE",
    /// Natural Resources Wales flood maps.
    NrwFlood => "NRW_FLOOD",
    /// SEPA flood maps (Scotland).
    SepaFlood => "SEPA_FLOOD",
}

impl fmt::Display for SourceId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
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
        }
    }
}
