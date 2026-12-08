//! Matching the chosen property's address to Price Paid Data's.
//!
//! Price Paid Data has no UPRN (see `docs/SOURCES.md`), so a sale is tied to
//! the property by its address: the PAON (house number or name) and SAON
//! (flat), against the address on the EPC registered for the property's
//! UPRN. The two are written differently ("Flat 2, 12 High St" against SAON
//! `FLAT 2`, PAON `12`, street `HIGH STREET`), so both are cut into
//! normalised words first.
//!
//! The rule is strict, because a wrong match puts another flat's sales on
//! this property, while a missed one only shows the postcode's sales instead:
//!
//! 1. Every word of the sale's SAON and PAON, in that order, appears in the
//!    property's address, whole: `2` never matches `2A` or `12`.
//! 2. Every other word of the property's address is a word of the sale's
//!    street, locality, town, district or county: the property's address has
//!    nothing (another number, a flat, a building name) that the sale lacks.
//!
//! Words that only say "this is a flat" (`FLAT`, `APARTMENT`) and `THE` are
//! left out on both sides, and common street abbreviations are spelt out, so
//! "Flat 2" matches SAON `2` and "St" matches `STREET`.
//!
//! The property matches when the sales that pass are all at one address (one
//! SAON, PAON and street). When sales at two different addresses pass, it is
//! [ambiguous](PropertyMatch::Ambiguous), and none of them is used.

use std::collections::BTreeSet;

use super::model::{Sale, SaleAddress};

/// Words dropped from both addresses before comparing them.
const NOISE: &[&str] = &["FLAT", "APARTMENT", "THE"];

/// Abbreviations spelt out, on both sides alike.
const ABBREVIATIONS: &[(&str, &str)] = &[
    ("APT", "APARTMENT"),
    ("AV", "AVENUE"),
    ("AVE", "AVENUE"),
    ("CL", "CLOSE"),
    ("CRES", "CRESCENT"),
    ("CT", "COURT"),
    ("DR", "DRIVE"),
    ("GDNS", "GARDENS"),
    ("GRN", "GREEN"),
    ("GRO", "GROVE"),
    ("HSE", "HOUSE"),
    ("LN", "LANE"),
    ("PK", "PARK"),
    ("PL", "PLACE"),
    ("RD", "ROAD"),
    ("SQ", "SQUARE"),
    ("ST", "STREET"),
    ("TCE", "TERRACE"),
    ("TERR", "TERRACE"),
];

/// The normalised words of `text`: upper case; full stops and apostrophes
/// dropped (`ST.` is `ST`, `JOHN'S` is `JOHNS`); split at spaces and other
/// punctuation but not hyphens (`4-6`); a number followed by a lone letter
/// joined to it (`2 A` is `2A`); abbreviations spelt out.
pub(super) fn words(text: &str) -> Vec<String> {
    let cleaned: String = text
        .chars()
        .filter(|c| !matches!(c, '.' | '\'' | '’'))
        .map(|c| {
            if c.is_alphanumeric() || c == '-' {
                c.to_ascii_uppercase()
            } else {
                ' '
            }
        })
        .collect();
    let mut words: Vec<String> = Vec::new();
    for word in cleaned.split_whitespace() {
        let word = word.trim_matches('-');
        if word.is_empty() {
            continue;
        }
        let lone_letter = word.len() == 1 && word.chars().all(|c| c.is_ascii_alphabetic());
        if lone_letter
            && let Some(last) = words.last_mut()
            && last.chars().all(|c| c.is_ascii_digit())
        {
            last.push_str(word);
            continue;
        }
        let spelt = ABBREVIATIONS
            .iter()
            .find(|(short, _)| *short == word)
            .map_or(word, |(_, long)| long);
        words.push(spelt.to_owned());
    }
    words
}

fn without_noise(words: Vec<String>) -> Vec<String> {
    words
        .into_iter()
        .filter(|w| !NOISE.contains(&w.as_str()))
        .collect()
}

/// The words that name the dwelling: SAON, then PAON.
fn designators(address: &SaleAddress) -> Vec<String> {
    let mut words = Vec::new();
    for part in [&address.saon, &address.paon].into_iter().flatten() {
        words.extend(self::words(part));
    }
    without_noise(words)
}

/// The words that place it: street, locality, town, district, county.
fn place_words(address: &SaleAddress) -> BTreeSet<String> {
    [
        &address.street,
        &address.locality,
        &address.town,
        &address.district,
        &address.county,
    ]
    .into_iter()
    .flatten()
    .flat_map(|part| words(part))
    .collect()
}

/// One address as Price Paid Data writes it, for telling addresses apart:
/// its designators and its street.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct Identity {
    designators: Vec<String>,
    street: Vec<String>,
}

fn identity(address: &SaleAddress) -> Identity {
    Identity {
        designators: designators(address),
        street: address.street.as_deref().map_or_default(words),
    }
}

/// The chosen property's address, as normalised words. Built from the EPC
/// register's address lines, which are licensed for energy-efficiency
/// purposes only: it is used here to match, and never shown, logged or kept.
#[derive(Clone, PartialEq, Eq)]
pub struct PropertyAddress {
    words: Vec<String>,
}

impl std::fmt::Debug for PropertyAddress {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("PropertyAddress(<hidden>)")
    }
}

impl PropertyAddress {
    /// From an address's lines (flat, building, street, ...), without the
    /// postcode.
    pub fn from_lines<S: AsRef<str>>(lines: &[S]) -> Self {
        let mut words = Vec::new();
        for line in lines {
            words.extend(self::words(line.as_ref()));
        }
        Self {
            words: without_noise(words),
        }
    }

    /// Whether `sale`'s address is this one, by the rule in the module docs.
    pub(super) fn matches(&self, sale: &SaleAddress) -> bool {
        let designators = designators(sale);
        if designators.is_empty() {
            return false;
        }
        // 1. The designators, in order, as whole words.
        let mut used = vec![false; self.words.len()];
        let mut from = 0;
        for word in &designators {
            let Some(at) = self.words[from..].iter().position(|w| w == word) else {
                return false;
            };
            used[from + at] = true;
            from += at + 1;
        }
        // 2. Nothing left over but the street and the places.
        let place = place_words(sale);
        self.words
            .iter()
            .zip(used)
            .all(|(word, used)| used || place.contains(word))
    }
}

/// How the property's address matched the postcode's sales.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PropertyMatch<'a> {
    /// Every sale at the one address that matched, newest first.
    Matched(Vec<&'a Sale>),
    /// No sale's address matched.
    NoMatch,
    /// Sales at this many different addresses matched.
    Ambiguous(usize),
}

/// The sales at `property`'s address, by the rule in the module docs.
pub fn match_property<'a>(sales: &'a [Sale], property: &PropertyAddress) -> PropertyMatch<'a> {
    let matched: Vec<&Sale> = sales
        .iter()
        .filter(|sale| property.matches(&sale.address))
        .collect();
    let addresses: BTreeSet<Identity> = matched.iter().map(|s| identity(&s.address)).collect();
    match addresses.len() {
        0 => PropertyMatch::NoMatch,
        1 => PropertyMatch::Matched(matched),
        n => PropertyMatch::Ambiguous(n),
    }
}

#[cfg(test)]
mod tests {
    use time::macros::date;

    use super::super::model::{PropertyType, SaleCategory, Tenure};
    use super::*;

    fn address(saon: Option<&str>, paon: &str, street: &str) -> SaleAddress {
        SaleAddress {
            saon: saon.map(str::to_owned),
            paon: Some(paon.to_owned()),
            street: Some(street.to_owned()),
            town: Some("EXAMPLETON".to_owned()),
            ..SaleAddress::default()
        }
    }

    fn sale(id: &str, address: SaleAddress) -> Sale {
        Sale {
            transaction_id: id.to_owned(),
            price: 100_000,
            date: date!(2020 - 01 - 01),
            property_type: PropertyType::FlatMaisonette,
            tenure: Tenure::Leasehold,
            new_build: false,
            category: SaleCategory::A,
            address,
        }
    }

    fn epc(lines: &[&str]) -> PropertyAddress {
        PropertyAddress::from_lines(lines)
    }

    fn matches(lines: &[&str], saon: Option<&str>, paon: &str, street: &str) -> bool {
        epc(lines).matches(&address(saon, paon, street))
    }

    #[test]
    fn words_are_normalised() {
        assert_eq!(
            words("Flat 2, 12 High St."),
            ["FLAT", "2", "12", "HIGH", "STREET"]
        );
        assert_eq!(words("St John's Rd"), ["STREET", "JOHNS", "ROAD"]);
        assert_eq!(words("2 a"), ["2A"]);
        assert_eq!(words("Flat A"), ["FLAT", "A"]);
        assert_eq!(words("4-6 Mill Lane"), ["4-6", "MILL", "LANE"]);
        assert_eq!(words("1/2 Bridge Hse"), ["1", "2", "BRIDGE", "HOUSE"]);
    }

    #[test]
    fn a_house_matches_its_number_and_street() {
        assert!(matches(&["12 High Street"], None, "12", "HIGH STREET"));
        assert!(matches(&["12, High St"], None, "12", "HIGH STREET"));
        assert!(matches(
            &["12 High Street", "Exampleton"],
            None,
            "12",
            "HIGH STREET"
        ));
    }

    #[test]
    fn flat_2_matches_a_saon_of_2_and_of_flat_2() {
        let lines = ["Flat 2", "12 High Street"];
        assert!(matches(&lines, Some("FLAT 2"), "12", "HIGH STREET"));
        assert!(matches(&lines, Some("2"), "12", "HIGH STREET"));
        assert!(matches(
            &["Apartment 2, 12 High Street"],
            Some("FLAT 2"),
            "12",
            "HIGH STREET"
        ));
    }

    #[test]
    fn a_flat_never_matches_the_house_number_alone_or_the_reverse() {
        // House number 2 is not flat 2 of number 12.
        assert!(!matches(
            &["Flat 2", "12 High Street"],
            None,
            "2",
            "HIGH STREET"
        ));
        // A whole-house sale is not one flat's.
        assert!(!matches(
            &["Flat 1", "12 High Street"],
            None,
            "12",
            "HIGH STREET"
        ));
        // A flat's sale is not the house's.
        assert!(!matches(
            &["12 High Street"],
            Some("FLAT 1"),
            "12",
            "HIGH STREET"
        ));
        // Flat 12 of number 2 is not flat 2 of number 12.
        assert!(!matches(
            &["Flat 2", "12 High Street"],
            Some("FLAT 12"),
            "2",
            "HIGH STREET"
        ));
    }

    #[test]
    fn a_letter_suffix_is_a_different_property() {
        assert!(!matches(&["2A High Street"], None, "2", "HIGH STREET"));
        assert!(!matches(&["2 High Street"], None, "2A", "HIGH STREET"));
        assert!(matches(&["2a High Street"], None, "2A", "HIGH STREET"));
        assert!(matches(&["2 A High Street"], None, "2A", "HIGH STREET"));
    }

    #[test]
    fn flats_that_differ_only_in_the_saon_do_not_match_each_other() {
        let lines = ["Flat 1", "22 High Street"];
        assert!(matches(&lines, Some("FLAT 1"), "22", "HIGH STREET"));
        assert!(!matches(&lines, Some("FLAT 11"), "22", "HIGH STREET"));
        assert!(!matches(&lines, Some("FLAT 12"), "2", "HIGH STREET"));
        assert!(!matches(&lines, Some("FLAT B"), "22", "HIGH STREET"));
        let floors = ["First Floor Flat", "22 High Street"];
        assert!(matches(
            &floors,
            Some("FIRST FLOOR FLAT"),
            "22",
            "HIGH STREET"
        ));
        assert!(!matches(
            &floors,
            Some("GROUND FLOOR FLAT"),
            "22",
            "HIGH STREET"
        ));
    }

    #[test]
    fn house_names_match_whole() {
        assert!(matches(
            &["Rose Cottage", "Church Lane"],
            None,
            "ROSE COTTAGE",
            "CHURCH LANE"
        ));
        assert!(matches(
            &["The Old Rectory, Church Lane"],
            None,
            "OLD RECTORY",
            "CHURCH LANE"
        ));
        assert!(!matches(
            &["Rose Cottage", "Church Lane"],
            None,
            "ROSE VILLA",
            "CHURCH LANE"
        ));
        assert!(!matches(
            &["Rose Cottage", "Church Lane"],
            None,
            "ROSE COTTAGE",
            "CHURCH ROAD"
        ));
        // A flat in a named building is not a house numbered like it.
        assert!(!matches(
            &["Flat 2, Bridge House"],
            None,
            "2",
            "BRIDGE STREET"
        ));
        assert!(matches(
            &["Flat 2, Bridge House"],
            Some("FLAT 2"),
            "BRIDGE HOUSE",
            "BRIDGE STREET"
        ));
        // Building name and number in the PAON.
        assert!(matches(
            &["First Floor Flat", "Bridge House", "2 Terrace Walk"],
            Some("FIRST FLOOR FLAT"),
            "BRIDGE HOUSE, 2",
            "TERRACE WALK"
        ));
        // ... but not when the property's address leaves the name out.
        assert!(!matches(
            &["First Floor Flat", "2 Terrace Walk"],
            Some("FIRST FLOOR FLAT"),
            "BRIDGE HOUSE, 2",
            "TERRACE WALK"
        ));
    }

    #[test]
    fn a_record_with_no_house_number_or_name_never_matches() {
        let no_paon = SaleAddress {
            street: Some("HIGH STREET".into()),
            ..SaleAddress::default()
        };
        assert!(!epc(&["High Street"]).matches(&no_paon));
    }

    #[test]
    fn the_sales_at_one_address_match_together() {
        let sales = [
            sale("T1", address(Some("FLAT 2"), "12", "HIGH STREET")),
            sale("T2", address(Some("FLAT 1"), "12", "HIGH STREET")),
            sale("T3", address(Some("2"), "12", "HIGH STREET")),
            sale("T4", address(None, "12", "HIGH STREET")),
        ];
        let PropertyMatch::Matched(found) =
            match_property(&sales, &epc(&["Flat 2", "12 High Street"]))
        else {
            panic!("flat 2 matches");
        };
        let ids: Vec<&str> = found.iter().map(|s| s.transaction_id.as_str()).collect();
        assert_eq!(ids, ["T1", "T3"]);
        assert_eq!(
            match_property(&sales, &epc(&["Flat 3", "12 High Street"])),
            PropertyMatch::NoMatch
        );
    }

    #[test]
    fn two_addresses_that_both_match_are_ambiguous() {
        // The property's address has no street, and the postcode has a
        // number 12 on two streets.
        let sales = [
            sale("T1", address(None, "12", "HIGH STREET")),
            sale("T2", address(None, "12", "LOW STREET")),
        ];
        assert_eq!(
            match_property(&sales, &epc(&["12"])),
            PropertyMatch::Ambiguous(2)
        );
    }

    #[test]
    fn the_property_address_is_never_shown() {
        let property = epc(&["Flat 2", "12 High Street"]);
        assert!(!format!("{property:?}").contains("HIGH"));
    }
}
