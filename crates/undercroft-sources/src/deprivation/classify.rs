//! From an LSOA's index row to the `deprivation.index` card: always `INFO`.
//! Deprivation describes the neighbourhood's people, not a risk to the
//! property, so it is context, never a rating.

use std::fmt::Write;

use serde_json::{Value, json};
use undercroft_core::{CatchCard, Category, MatchType, Rating};
use undercroft_engine::Retrieval;

use super::model::{Deprivation, Index};
use super::{CARD_TITLE, DEPRIVATION_CARD, source_ref};

/// Ranks are never compared across nations.
pub const NATIONS_CAVEAT: &str = "Each nation ranks only its own neighbourhoods, and England's \
     and Wales's indices are built differently, so a rank or decile in one cannot be compared \
     with the other's, or with Scotland's or Northern Ireland's.";

/// What an area index is, and is not.
pub const AREA_CAVEAT: &str = "This describes the neighbourhood the postcode is in (an LSOA, \
     about 1,500 people) as a whole, not the property or the people in it: not everyone in a \
     deprived area is deprived, and not every deprived person lives in one.";

pub fn classify(found: &Deprivation, retrieval: &Retrieval) -> Vec<CatchCard> {
    let index = found.index;
    let of = thousands(index.lsoas());
    let mut summary = format!(
        "The property's neighbourhood, {} ({}), is in decile {} of {}'s {of} neighbourhoods on \
         the {}, where decile 1 is the most deprived tenth: rank {} of {of}.",
        found.lsoa_name,
        found.lsoa21,
        found.decile,
        index.nation(),
        index.name(),
        thousands(u32::try_from(found.rank).unwrap_or(0)),
    );
    if let Some(domain) = found.domains.first() {
        let _ = write!(
            summary,
            " Its most deprived domain is {} (rank {}).",
            domain.name.to_lowercase(),
            thousands(u32::try_from(domain.rank).unwrap_or(0)),
        );
    }
    let domains: Vec<Value> = found
        .domains
        .iter()
        .map(|d| json!({ "domain": d.key, "name": d.name, "rank": d.rank }))
        .collect();
    let Value::Object(details) = json!({
        "index": match index {
            Index::England => "IMD2025",
            Index::Wales => "WIMD2025",
        },
        "nation": index.nation(),
        "lsoa21": found.lsoa21,
        "lsoa_name": found.lsoa_name,
        "district": found.district,
        "rank": found.rank,
        "decile": found.decile,
        "lsoas_ranked": index.lsoas(),
        "domains": domains,
    }) else {
        unreachable!("json! of an object is an object")
    };
    let card = CatchCard::rated(
        DEPRIVATION_CARD,
        Category::Neighbourhood,
        Rating::Info,
        retrieval.provenance(source_ref(Some(index)), MatchType::AreaStatistic),
        CARD_TITLE,
        summary,
    )
    .with_details(details)
    .with_caveat(AREA_CAVEAT)
    .with_caveat(NATIONS_CAVEAT);
    vec![card]
}

/// `33755` as `33,755`.
fn thousands(n: u32) -> String {
    let digits = n.to_string();
    let mut out = String::new();
    for (i, digit) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(digit);
    }
    out
}

#[cfg(test)]
mod tests {
    use time::macros::{date, datetime};
    use undercroft_core::{Freshness, Severity};

    use super::super::model::Domain;
    use super::*;

    fn retrieval() -> Retrieval {
        Retrieval {
            retrieved_at: datetime!(2026-12-11 18:02 UTC),
            freshness: Freshness::Cached,
            data_as_of: Some(date!(2025 - 11 - 01)),
        }
    }

    fn bath() -> Deprivation {
        Deprivation {
            index: Index::England,
            lsoa21: "E01014370".into(),
            lsoa_name: "Bath and North East Somerset 007A".into(),
            district: "Bath and North East Somerset".into(),
            rank: 22_270,
            decile: 7,
            domains: vec![
                Domain {
                    key: "housing",
                    name: "Barriers to Housing and Services",
                    rank: 4_012,
                },
                Domain {
                    key: "income",
                    name: "Income",
                    rank: 25_000,
                },
            ],
        }
    }

    #[test]
    fn an_english_lsoa_is_an_info_card_ranked_in_england_only() {
        let cards = classify(&bath(), &retrieval());
        assert_eq!(cards.len(), 1);
        let card = &cards[0];
        assert_eq!(card.id().as_str(), "deprivation.index");
        assert_eq!(card.severity(), Severity::Info);
        assert_eq!(
            card.summary(),
            "The property's neighbourhood, Bath and North East Somerset 007A (E01014370), is in \
             decile 7 of England's 33,755 neighbourhoods on the English Index of Multiple \
             Deprivation 2025, where decile 1 is the most deprived tenth: rank 22,270 of 33,755. \
             Its most deprived domain is barriers to housing and services (rank 4,012)."
        );
        let details = card.details().unwrap();
        assert_eq!(details["index"], "IMD2025");
        assert_eq!(details["lsoas_ranked"], 33_755);
        assert_eq!(details["domains"][0]["domain"], "housing");
        assert!(card.caveats().contains(&NATIONS_CAVEAT.to_owned()));
        assert!(card.caveats().contains(&AREA_CAVEAT.to_owned()));
        let provenance = card.provenance().unwrap();
        assert_eq!(provenance.match_type, MatchType::AreaStatistic);
        assert_eq!(provenance.data_as_of, Some(date!(2025 - 11 - 01)));
        assert!(provenance.source.url.contains("english-indices"));
    }

    #[test]
    fn a_welsh_lsoa_is_ranked_among_welsh_ones() {
        let mut cardiff = bath();
        cardiff.index = Index::Wales;
        cardiff.lsoa21 = "W01002019".into();
        cardiff.lsoa_name = "Cardiff 032F".into();
        cardiff.rank = 1_200;
        cardiff.decile = 7;
        let card = classify(&cardiff, &retrieval()).remove(0);
        assert!(card.summary().contains(
            "decile 7 of Wales's 1,917 neighbourhoods on the Welsh Index of Multiple \
             Deprivation 2025"
        ));
        assert!(card.summary().contains("rank 1,200 of 1,917"));
        assert_eq!(card.details().unwrap()["index"], "WIMD2025");
        assert!(card.provenance().unwrap().source.url.contains("gov.wales"));
    }

    #[test]
    fn thousands_are_separated() {
        assert_eq!(thousands(7), "7");
        assert_eq!(thousands(999), "999");
        assert_eq!(thousands(1_917), "1,917");
        assert_eq!(thousands(33_755), "33,755");
        assert_eq!(thousands(1_234_567), "1,234,567");
    }
}
