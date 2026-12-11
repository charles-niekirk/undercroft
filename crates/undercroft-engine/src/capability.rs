//! Which sources cover which countries, and what the report says about it.

use std::collections::BTreeMap;

use undercroft_core::{Country, Jurisdiction, SourceId};

/// The common coverage sets for [`Source::jurisdictions`](crate::Source::jurisdictions).
pub mod coverage {
    use undercroft_core::Country;

    /// England only: planning.data, the Environment Agency, Defra noise.
    pub const ENGLAND: &[Country] = &[Country::England];
    /// Wales only: Natural Resources Wales.
    pub const WALES: &[Country] = &[Country::Wales];
    /// Scotland only: SEPA.
    pub const SCOTLAND: &[Country] = &[Country::Scotland];
    /// England and Wales: EPC, HM Land Registry.
    pub const ENGLAND_AND_WALES: &[Country] = &[Country::England, Country::Wales];
    /// England, Wales and Northern Ireland: data.police.uk.
    pub const ENGLAND_WALES_AND_NI: &[Country] =
        &[Country::England, Country::Wales, Country::NorthernIreland];
    /// Great Britain: OS Open UPRN, ONSUD, the radon atlas.
    pub const GREAT_BRITAIN: &[Country] = &[Country::England, Country::Wales, Country::Scotland];
    /// The whole United Kingdom: postcodes.io, Ofcom.
    pub const UNITED_KINGDOM: &[Country] = &[
        Country::England,
        Country::Wales,
        Country::Scotland,
        Country::NorthernIreland,
    ];
}

/// Whether a source covers a country.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Capability {
    /// The source runs for properties in the country.
    Supported,
    /// The source does not cover the country; its card is `UNAVAILABLE` /
    /// `OUT_OF_JURISDICTION`.
    OutOfJurisdiction,
}

/// Country × source → [`Capability`], for the registered sources.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CapabilityMap {
    coverage: BTreeMap<SourceId, &'static [Country]>,
}

impl CapabilityMap {
    /// Records that `source` covers `countries`, replacing any earlier entry.
    pub fn insert(&mut self, source: SourceId, countries: &'static [Country]) {
        self.coverage.insert(source, countries);
    }

    /// Whether `source` covers `country`; `None` for a source not in the map.
    pub fn capability(&self, country: Country, source: SourceId) -> Option<Capability> {
        self.coverage.get(&source).map(|countries| {
            if countries.contains(&country) {
                Capability::Supported
            } else {
                Capability::OutOfJurisdiction
            }
        })
    }

    /// The countries `source` covers; `None` for a source not in the map.
    pub fn countries(&self, source: SourceId) -> Option<&'static [Country]> {
        self.coverage.get(&source).copied()
    }

    /// The sources in the map that do not cover `country`, in [`SourceId`]
    /// order.
    pub fn unsupported(&self, country: Country) -> Vec<SourceId> {
        self.coverage
            .iter()
            .filter(|(_, countries)| !countries.contains(&country))
            .map(|(&source, _)| source)
            .collect()
    }

    /// The report's `jurisdiction` for a property in `country`.
    pub fn jurisdiction(&self, country: Country) -> Jurisdiction {
        Jurisdiction {
            country,
            unsupported_sources: self.unsupported(country),
            banner_message: banner_message(country).map(str::to_owned),
        }
    }
}

/// The coverage note clients show above the cards. `None` for England, which
/// every source covers.
///
/// The wording names no specific source, so it stays true as sources are
/// added; each source that does not apply has its own `OUT_OF_JURISDICTION`
/// card.
pub fn banner_message(country: Country) -> Option<&'static str> {
    match country {
        Country::England => None,
        Country::Wales => Some(
            "Coverage in Wales is partial. Several national datasets used here cover \
             England only, so their checks are marked out of jurisdiction. Flood risk \
             comes from Natural Resources Wales's flood risk map, which has no status for \
             planning. Check planning constraints with the local council, and planning \
             flood zones with Natural Resources Wales.",
        ),
        Country::Scotland => Some(
            "Coverage in Scotland is limited. Many national datasets used here cover \
             England, or England and Wales, only, so their checks are marked out of \
             jurisdiction. Flood risk comes from SEPA's flood maps. Check planning \
             constraints with the local council, and the energy certificate on the \
             Scottish EPC register.",
        ),
        Country::NorthernIreland => Some(
            "Coverage in Northern Ireland is limited. Most national datasets used here \
             cover Great Britain only, so their checks are marked out of jurisdiction. \
             Check planning constraints with the local council and flood risk with \
             DfI Rivers.",
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn map() -> CapabilityMap {
        let mut map = CapabilityMap::default();
        map.insert(SourceId::PlanningData, coverage::ENGLAND);
        map.insert(SourceId::PoliceUk, coverage::ENGLAND_WALES_AND_NI);
        map.insert(SourceId::Epc, coverage::ENGLAND_AND_WALES);
        map.insert(SourceId::OfcomBroadband, coverage::UNITED_KINGDOM);
        map
    }

    #[test]
    fn maps_country_and_source_to_a_capability() {
        let map = map();
        assert_eq!(
            map.capability(Country::England, SourceId::PlanningData),
            Some(Capability::Supported)
        );
        assert_eq!(
            map.capability(Country::Wales, SourceId::PlanningData),
            Some(Capability::OutOfJurisdiction)
        );
        assert_eq!(
            map.capability(Country::Scotland, SourceId::PoliceUk),
            Some(Capability::OutOfJurisdiction)
        );
        assert_eq!(
            map.capability(Country::NorthernIreland, SourceId::PoliceUk),
            Some(Capability::Supported)
        );
        assert_eq!(map.capability(Country::England, SourceId::Radon), None);
    }

    #[test]
    fn lists_unsupported_sources_per_country() {
        let map = map();
        assert_eq!(map.unsupported(Country::England), []);
        assert_eq!(map.unsupported(Country::Wales), [SourceId::PlanningData]);
        assert_eq!(
            map.unsupported(Country::Scotland),
            [SourceId::PlanningData, SourceId::PoliceUk, SourceId::Epc]
        );
        assert_eq!(
            map.unsupported(Country::NorthernIreland),
            [SourceId::PlanningData, SourceId::Epc]
        );
    }

    #[test]
    fn banners_explain_coverage_outside_england() {
        let map = map();
        let england = map.jurisdiction(Country::England);
        assert_eq!(england.banner_message, None);
        assert_eq!(england.unsupported_sources, []);

        for (country, name) in [
            (Country::Wales, "Wales"),
            (Country::Scotland, "Scotland"),
            (Country::NorthernIreland, "Northern Ireland"),
        ] {
            let jurisdiction = map.jurisdiction(country);
            assert_eq!(jurisdiction.country, country);
            let banner = jurisdiction.banner_message.unwrap();
            assert!(banner.contains(name), "{banner}");
            assert!(banner.contains("out of jurisdiction"), "{banner}");
        }
    }
}
