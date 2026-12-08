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
//! 2. When the sale has a street, its words appear in the rest of the
//!    property's address whole, in order and together: `HIGH STREET` is not
//!    found in "High Wycombe", and "Park Road" is not `PARK ROAD EAST`.
//! 3. Every other word of the property's address is a word of the sale's
//!    locality, town, district or county: the property's address has
//!    nothing (another number, a flat, a building name, another street)
//!    that the sale lacks.
//!
//! `THE` is left out on both sides, and common street abbreviations are
//! spelt out, so "St" matches `STREET`. Words that only say "this is a flat"
//! (`FLAT`, `APARTMENT`) are left out of the SAON and PAON, so "Flat 2"
//! matches SAON `2`. They still mark a flat: a property address that has
//! one matches only a sale of a flat (one with a SAON, or a flat word in its
//! PAON), and a sale whose SAON is nothing else ("THE FLAT") matches only a
//! property address that has one. So "The Flat, 2 Mill Street" is never the
//! house at 2 Mill Street.
//!
//! The property matches when the sales that pass are all at one address (one
//! SAON, PAON and street). When sales at two different addresses pass, it is
//! [ambiguous](PropertyMatch::Ambiguous), and none of them is used.

use std::collections::BTreeSet;

use super::model::{Sale, SaleAddress};

/// Dropped from both addresses before comparing them.
const THE: &str = "THE";

/// Words that only say "this is a flat": dropped from a SAON or PAON, and
/// left over in the property's address only when the sale has a SAON.
const FLAT_WORDS: &[&str] = &["FLAT", "APARTMENT"];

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

/// [`words`] without `THE`.
fn compared(text: &str) -> Vec<String> {
    let mut words = words(text);
    words.retain(|w| w != THE);
    words
}

fn is_flat_word(word: &str) -> bool {
    FLAT_WORDS.contains(&word)
}

/// The part of a sale's address that names the dwelling.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct Designators {
    /// Whether the sale is of a flat: it has a SAON, even one that is only
    /// `FLAT`, or its PAON has a flat word.
    flat: bool,
    /// The SAON's words, then the PAON's, without the flat words.
    words: Vec<String>,
    /// Whether the SAON has nothing but flat words ("THE FLAT").
    bare_saon: bool,
}

fn designators(address: &SaleAddress) -> Designators {
    let saon = address.saon.as_deref().map_or_default(compared);
    let paon = address.paon.as_deref().map_or_default(compared);
    let flat = !saon.is_empty() || paon.iter().any(|w| is_flat_word(w));
    let mut words: Vec<String> = saon.iter().filter(|w| !is_flat_word(w)).cloned().collect();
    let bare_saon = !saon.is_empty() && words.is_empty();
    words.extend(paon.into_iter().filter(|w| !is_flat_word(w)));
    Designators {
        flat,
        words,
        bare_saon,
    }
}

/// The words that place it, other than the street: locality, town,
/// district, county.
fn place_words(address: &SaleAddress) -> BTreeSet<String> {
    [
        &address.locality,
        &address.town,
        &address.district,
        &address.county,
    ]
    .into_iter()
    .flatten()
    .flat_map(|part| compared(part))
    .collect()
}

/// One address as Price Paid Data writes it, for telling addresses apart:
/// its designators (with whether it is of a flat) and its street.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct Identity {
    designators: Designators,
    street: Vec<String>,
}

fn identity(address: &SaleAddress) -> Identity {
    Identity {
        designators: designators(address),
        street: address.street.as_deref().map_or_default(compared),
    }
}

/// The parts of a matched sale's address that were compared with the
/// property's, as `SAON`, `PAON` and `STREET`.
pub(super) fn matched_on(address: &SaleAddress) -> Vec<&'static str> {
    let saon = address
        .saon
        .as_deref()
        .is_some_and(|p| !compared(p).is_empty());
    let paon = address
        .paon
        .as_deref()
        .is_some_and(|p| !compared(p).is_empty());
    let street = address
        .street
        .as_deref()
        .is_some_and(|p| !compared(p).is_empty());
    [(saon, "SAON"), (paon, "PAON"), (street, "STREET")]
        .into_iter()
        .filter_map(|(compared, part)| compared.then_some(part))
        .collect()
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
            words.extend(compared(line.as_ref()));
        }
        Self { words }
    }

    /// Whether `sale`'s address is this one, by the rule in the module docs.
    pub(super) fn matches(&self, sale: &SaleAddress) -> bool {
        let designators = designators(sale);
        if designators.words.is_empty() {
            return false;
        }
        let mut used = vec![false; self.words.len()];
        // 1. The designators, in order, as whole words.
        let mut from = 0;
        for word in &designators.words {
            let Some(at) = self.words[from..].iter().position(|w| w == word) else {
                return false;
            };
            used[from + at] = true;
            from += at + 1;
        }
        // 2. The street, whole and together, in what is left.
        let street = sale.street.as_deref().map_or_default(compared);
        if !street.is_empty() {
            let left: Vec<usize> = (0..self.words.len()).filter(|&i| !used[i]).collect();
            let Some(run) = left.windows(street.len()).find(|run| {
                run.iter()
                    .zip(&street)
                    .all(|(&i, word)| &self.words[i] == word)
            }) else {
                return false;
            };
            for &i in run {
                used[i] = true;
            }
        }
        // 3. Nothing left over but the places, and flat words when the
        // sale is of a flat.
        let place = place_words(sale);
        let mut flat_word = false;
        for (word, used) in self.words.iter().zip(used) {
            if used || place.contains(word) {
                continue;
            }
            if is_flat_word(word) && designators.flat {
                flat_word = true;
                continue;
            }
            return false;
        }
        // A SAON that is only "FLAT" says no more than a flat word does, so
        // the property's address must say it too.
        !designators.bare_saon || flat_word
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
            &["Flat 2, Bridge House", "Bridge Street"],
            Some("FLAT 2"),
            "BRIDGE HOUSE",
            "BRIDGE STREET"
        ));
        // Building name and number in the PAON.
        assert!(matches(
            &["First Floor Flat", "Bridge House", "2 Example Walk"],
            Some("FIRST FLOOR FLAT"),
            "BRIDGE HOUSE, 2",
            "EXAMPLE WALK"
        ));
        // ... but not when the property's address leaves the name out.
        assert!(!matches(
            &["First Floor Flat", "2 Example Walk"],
            Some("FIRST FLOOR FLAT"),
            "BRIDGE HOUSE, 2",
            "EXAMPLE WALK"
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
        // One record has the street; another left it in the locality.
        let mut no_street = address(None, "12", "MILL LANE");
        no_street.locality = no_street.street.take();
        let sales = [
            sale("T1", address(None, "12", "MILL LANE")),
            sale("T2", no_street),
        ];
        assert_eq!(
            match_property(&sales, &epc(&["12 Mill Lane", "Exampleton"])),
            PropertyMatch::Ambiguous(2)
        );
    }

    #[test]
    fn a_saon_of_only_flat_is_never_the_house() {
        let the_flat = address(Some("THE FLAT"), "2", "MILL STREET");
        let house = address(None, "2", "MILL STREET");
        // The flat is not the house, either way round.
        assert!(!epc(&["The Flat", "2 Mill Street"]).matches(&house));
        assert!(!epc(&["2 Mill Street"]).matches(&the_flat));
        assert!(epc(&["The Flat", "2 Mill Street"]).matches(&the_flat));
        assert!(epc(&["Flat", "2 Mill Street"]).matches(&the_flat));
        assert!(epc(&["2 Mill Street"]).matches(&house));
        // ... and they are two addresses, not one.
        assert_ne!(identity(&the_flat), identity(&house));
        assert_eq!(
            identity(&the_flat),
            identity(&address(Some("FLAT"), "2", "MILL STREET"))
        );
        let sales = [sale("T1", house), sale("T2", the_flat)];
        let PropertyMatch::Matched(found) = match_property(&sales, &epc(&["2 Mill Street"])) else {
            panic!("the house matches");
        };
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].transaction_id, "T1");
    }

    #[test]
    fn a_flat_word_in_the_paon_marks_a_flat() {
        let sale = SaleAddress {
            paon: Some("FLAT 2, 12".into()),
            street: Some("HIGH STREET".into()),
            ..SaleAddress::default()
        };
        assert!(epc(&["Flat 2", "12 High Street"]).matches(&sale));
        assert_eq!(
            identity(&sale),
            identity(&address(Some("2"), "12", "HIGH STREET"))
        );
    }

    #[test]
    fn the_street_must_match_whole() {
        let wycombe = |street: &str| SaleAddress {
            paon: Some("12".into()),
            street: Some(street.into()),
            town: Some("HIGH WYCOMBE".into()),
            ..SaleAddress::default()
        };
        let lines = ["12 High Street", "High Wycombe"];
        assert!(epc(&lines).matches(&wycombe("HIGH STREET")));
        // HIGH and STREET are both in the address, but not together.
        assert!(!epc(&lines).matches(&wycombe("LOW STREET")));
        // A longer street is another street.
        assert!(!matches(&["12 Park Road"], None, "12", "PARK ROAD EAST"));
        assert!(!matches(&["12 Park Road East"], None, "12", "PARK ROAD"));
        // The street in another order is another street.
        assert!(!matches(&["12 Road Park"], None, "12", "PARK ROAD"));
        // A property address with no street matches no sale that has one.
        assert!(!matches(&["12"], None, "12", "HIGH STREET"));
        // A street with a flat word in its name is still a street.
        assert!(matches(&["12 Flat Lane"], None, "12", "FLAT LANE"));
        assert!(matches(&["12 The Green"], None, "12", "GREEN"));
    }

    #[test]
    fn matched_on_names_what_was_compared() {
        assert_eq!(
            matched_on(&address(Some("FLAT 2"), "12", "HIGH STREET")),
            ["SAON", "PAON", "STREET"]
        );
        let mut no_street = address(None, "12", "MILL LANE");
        no_street.street = None;
        assert_eq!(matched_on(&no_street), ["PAON"]);
    }

    #[test]
    fn the_property_address_is_never_shown() {
        let property = epc(&["Flat 2", "12 High Street"]);
        assert!(!format!("{property:?}").contains("HIGH"));
    }
}
