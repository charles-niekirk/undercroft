//! Coverage rows into the broadband Catch Card: pure, and unit-tested.
//!
//! # Severity
//!
//! One card, `broadband.coverage`, rated by the best service Ofcom predicts
//! for the property:
//!
//! | Best predicted download | Rating |
//! | --- | --- |
//! | under 30 Mbit/s (`Basic`) | `RED`: no `Superfast` |
//! | 30 to 299 Mbit/s (`Superfast`) | `AMBER`: no `Ultrafast` |
//! | 300 Mbit/s or more (`Ultrafast`) | `CLEAR`, with the caveats |
//! | no prediction at all | `INFO`: it is not a finding that there is none |
//!
//! What "the property" is depends on the report's precision:
//!
//! - **Building precision:** the UPRN's own row (the worst, if Ofcom lists
//!   it twice). If Ofcom has no row for the UPRN, the card says so and
//!   summarises the postcode instead, labelled as such, and is never better
//!   than `INFO` nor worse than `AMBER`: nothing was said about the property.
//! - **Postcode precision:** a summary of every UPRN Ofcom lists, best and
//!   worst, rated by the **worst** (one address with no `Superfast` service
//!   makes the postcode `RED`), so it is never reassuring about an address
//!   that may be the one the reader is asking about.
//!
//! Whatever the precision, a postcode with an address that has no prediction,
//! or a row that could not be read, is never `CLEAR`: it is at best `INFO`.
//! No rows at all is a rated `INFO` card ("Ofcom has no coverage predictions
//! for this postcode; this is not the same as no broadband"), never "has
//! broadband". It is rated, not `UNAVAILABLE`, so that Ofcom's attribution and
//! disclaimer accompany it. A postcode summary says it covers only the
//! premises Ofcom lists, and one whose rows were cut short (Ofcom counted more
//! than it sent) is at best `INFO`, with a caveat. Ofcom's descriptors (`Basic`, `Superfast`, `Ultrafast`) are
//! used as written, as its terms require.

use serde_json::{Map, Value, json};
use undercroft_core::{CardId, CatchCard, Category, MatchType, Rating, Uprn};
use undercroft_engine::Retrieval;

use super::model::{Coverage, GIGABIT_MBIT, Row, Speeds, Tier};
use super::source_ref;

/// The broadband card.
pub const BROADBAND_CARD: CardId = CardId::from_static("broadband.coverage");

/// The card's heading, and the stand-in's.
pub const BROADBAND_TITLE: &str = "Broadband";

/// Said on every rated card: Ofcom's own caution, in short.
pub const PREDICTION_CAVEAT: &str = "These are speeds Ofcom's data predicts, from the UK's \
    leading internet providers, not guarantees. Ofcom did not receive data for every \
    premises: if no prediction is shown for an address, that does not mean broadband is \
    unavailable. Check availability on the providers' own websites.";

/// Said on a `CLEAR` postcode summary: Ofcom's rows are the premises it lists.
pub const LISTED_ONLY_CAVEAT: &str = "This covers only the premises Ofcom lists in the postcode; \
    a property Ofcom does not list may differ.";

/// Said when Ofcom counted more rows than it sent.
pub const TRUNCATED_CAVEAT: &str = "Ofcom counted more premises in this postcode than it \
    returned, so not all premises were returned and this summary may leave out the worst.";

/// What the report is about, as far as broadband goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Subject {
    /// The property's UPRN, set at building precision only.
    pub uprn: Option<Uprn>,
    /// Whether the request named a UPRN (which may not have been usable).
    pub uprn_requested: bool,
}

/// The cards for the rows Ofcom listed.
pub fn cards(coverage: &Coverage, subject: Subject, retrieval: &Retrieval) -> Vec<CatchCard> {
    vec![card(coverage, subject, retrieval)]
}

fn card(coverage: &Coverage, subject: Subject, retrieval: &Retrieval) -> CatchCard {
    if coverage.rows.is_empty() {
        return no_rows_card(subject, retrieval);
    }
    if let Some(uprn) = subject.uprn {
        let mut own = coverage.rows.iter().filter(|r| r.uprn == uprn.get());
        if let Some(first) = own.next() {
            // Listed twice: the worse is the one to believe.
            let worst = own.fold(*first, |a, b| if b.tier() < a.tier() { *b } else { a });
            return property_card(coverage, &worst, retrieval);
        }
    }
    postcode_card(coverage, subject, retrieval)
}

/// The rating for a tier of best service.
fn rating_of(tier: Tier) -> Rating {
    match tier {
        Tier::Basic => Rating::Red,
        Tier::Superfast => Rating::Amber,
        Tier::Ultrafast => Rating::Clear,
        Tier::NoPrediction => Rating::Info,
    }
}

fn mbit(speed: Option<u32>) -> String {
    speed.map_or_else(|| "no prediction".to_owned(), |s| format!("{s} Mbit/s"))
}

fn speeds_json(speeds: Speeds) -> Value {
    json!({ "down_mbit": speeds.down, "up_mbit": speeds.up })
}

fn finish(card: CatchCard, details: Map<String, Value>) -> CatchCard {
    card.with_caveat(PREDICTION_CAVEAT).with_details(details)
}

fn object(value: Value) -> Map<String, Value> {
    match value {
        Value::Object(map) => map,
        _ => Map::new(),
    }
}

/// Ofcom has no rows for the postcode (its 404 "Post code not found", which
/// it also sends for real postcodes). A rated `INFO` card rather than
/// `UNAVAILABLE`: it presents Ofcom's answer, so Ofcom's acknowledgement and
/// disclaimer must accompany it, and the engine adds a source's attributions
/// only when one of its cards is rated. It is never a finding of broadband.
fn no_rows_card(subject: Subject, retrieval: &Retrieval) -> CatchCard {
    let provenance = retrieval.provenance(source_ref(), MatchType::PostcodeMatch);
    let details = object(json!({
        "scope": "postcode",
        "property_match": property_match(subject, false),
        "addresses": 0,
        "unreadable_rows": 0,
    }));
    finish(
        CatchCard::rated(
            BROADBAND_CARD,
            Category::Connectivity,
            Rating::Info,
            provenance,
            "Broadband (postcode summary)",
            "Ofcom has no coverage predictions for this postcode (this is not the same as no \
             broadband). Check availability on internet providers' websites.",
        ),
        details,
    )
}

/// How the report's property relates to the rows, for `details`.
fn property_match(subject: Subject, listed: bool) -> &'static str {
    if listed {
        "uprn"
    } else if subject.uprn.is_some() {
        "uprn_not_in_ofcom_rows"
    } else if subject.uprn_requested {
        "uprn_not_used"
    } else {
        "not_chosen"
    }
}

fn property_card(coverage: &Coverage, row: &Row, retrieval: &Retrieval) -> CatchCard {
    let tier = row.tier();
    let mut rating = rating_of(tier);
    // The property's own row was read, but a row that could not be read might
    // be a second, worse one for the same UPRN (Ofcom has listed no UPRN twice,
    // but nothing stops it): so it is never CLEAR. It cannot be told apart,
    // since an unreadable row may not even have a readable UPRN.
    if coverage.skipped > 0 {
        rating = rating.min(Rating::Info);
    }
    let down = row.best_down();
    let summary = match tier {
        Tier::NoPrediction => "Ofcom has no predicted broadband speeds for this property. That \
            does not mean broadband is unavailable: check availability on internet providers' \
            websites."
            .to_owned(),
        Tier::Basic => format!(
            "Ofcom predicts no Superfast broadband for this property: the best predicted \
             download speed is {}.",
            mbit(down)
        ),
        Tier::Superfast => format!(
            "Ofcom predicts Superfast but not Ultrafast broadband for this property: the best \
             predicted download speed is {}.",
            mbit(down)
        ),
        Tier::Ultrafast => format!(
            "Ofcom predicts Ultrafast broadband for this property: the best predicted download \
             speed is {}{}.",
            mbit(down),
            if down.is_some_and(|d| d >= GIGABIT_MBIT) {
                " (gigabit-capable)"
            } else {
                ""
            }
        ),
    };
    let summary = with_skipped(summary, coverage.skipped);
    let provenance = retrieval.provenance(source_ref(), MatchType::UprnMatch);
    let details = object(json!({
        "scope": "property",
        "property_match": "uprn",
        "uprn": row.uprn.to_string(),
        "tier": tier.descriptor(),
        "best_down_mbit": down,
        "best_up_mbit": row.best_up(),
        "gigabit_capable": down.is_some_and(|d| d >= GIGABIT_MBIT),
        "basic": speeds_json(row.basic),
        "superfast": speeds_json(row.superfast),
        "ultrafast": speeds_json(row.ultrafast),
        "unreadable_rows": coverage.skipped,
    }));
    finish(
        CatchCard::rated(
            BROADBAND_CARD,
            Category::Connectivity,
            rating,
            provenance,
            BROADBAND_TITLE,
            summary,
        ),
        details,
    )
}

fn with_skipped(summary: String, skipped: u32) -> String {
    if skipped == 0 {
        summary
    } else {
        format!(
            "{summary} {skipped} of Ofcom's rows for the postcode could not be read, so this \
             may not be the whole picture."
        )
    }
}

/// The sentence on how far the postcode's addresses' best services range.
fn finding_text(rows: &[Row], best: Option<u32>, worst: Option<u32>) -> String {
    let count = |tier: Tier| rows.iter().filter(|r| r.tier() == tier).count();
    let (Some(best), Some(worst)) = (best, worst) else {
        return "Ofcom predicts no speeds for any of them.".to_owned();
    };
    let of_them = |n: usize| {
        if n == 1 {
            "1 of them has".to_owned()
        } else {
            format!("{n} of them have")
        }
    };
    let tail = match Tier::of(Some(worst)) {
        Tier::Basic => format!(
            "{} no Superfast broadband predicted.",
            of_them(count(Tier::Basic))
        ),
        Tier::Superfast => {
            let n = count(Tier::Basic) + count(Tier::Superfast);
            format!("{} no Ultrafast broadband predicted.", of_them(n))
        }
        _ => "Every address with a prediction has Ultrafast broadband predicted.".to_owned(),
    };
    format!(
        "Predicted download speeds run from {worst} Mbit/s at the slowest address to \
         {best} Mbit/s at the fastest; {tail}"
    )
}

fn postcode_card(coverage: &Coverage, subject: Subject, retrieval: &Retrieval) -> CatchCard {
    let rows = &coverage.rows;
    let predicted: Vec<(&Row, u32)> = rows
        .iter()
        .filter_map(|r| r.best_down().map(|d| (r, d)))
        .collect();
    let unpredicted = rows.len() - predicted.len();
    let best = predicted.iter().map(|(_, d)| *d).max();
    let worst = predicted.iter().map(|(_, d)| *d).min();
    let worst_tier = Tier::of(worst);
    let best_tier = Tier::of(best);
    let count = |tier: Tier| rows.iter().filter(|r| r.tier() == tier).count();
    let gigabit = predicted.iter().filter(|(_, d)| *d >= GIGABIT_MBIT).count();

    let mut rating = rating_of(worst_tier);
    // An address with no prediction, or a row that could not be read, might be
    // the property: no reassurance.
    // The same if Ofcom counted more rows than it sent: the missing ones
    // may be the property, or a worse address.
    if unpredicted > 0 || coverage.skipped > 0 || coverage.counted.is_some() {
        rating = rating.min(Rating::Info);
    }
    let property_match = property_match(subject, false);
    if subject.uprn.is_some() {
        // A building was chosen and Ofcom has no row for it: nothing was said
        // about the property, so neither alarm (RED) nor reassure (CLEAR).
        rating = rating.max(Rating::Amber).min(Rating::Info);
    }

    let n = rows.len();
    let addresses = if n == 1 {
        "1 address".to_owned()
    } else {
        format!("{n} addresses")
    };
    let lead = match property_match {
        "uprn_not_in_ofcom_rows" => format!(
            "Ofcom has no prediction for this property itself, so this is a summary of its \
             postcode ({addresses} in Ofcom's data), not of this property."
        ),
        "uprn_not_used" => format!(
            "The property you chose could not be used for this report, so this is a summary of \
             its postcode ({addresses} in Ofcom's data), not of one property."
        ),
        _ => format!(
            "This is a summary of the postcode ({addresses} in Ofcom's data), not of one \
             property."
        ),
    };
    let finding = finding_text(rows, best, worst);
    let gap = match unpredicted {
        0 => String::new(),
        1 => " 1 has no prediction at all, which does not mean it has no broadband.".to_owned(),
        n => format!(" {n} have no prediction at all, which does not mean they have no broadband."),
    };
    // Said whatever the rating: the card covers only the premises Ofcom lists.
    let scope = if property_match == "uprn_not_in_ofcom_rows" {
        ""
    } else {
        " It covers only the premises Ofcom lists in the postcode: a property Ofcom does not \
         list may differ."
    };
    let truncated = coverage.counted.map_or_else(String::new, |counted| {
        format!(
            " Ofcom counted {counted} rows for the postcode but sent {}, so not all premises \
             were returned.",
            rows.len() + coverage.skipped as usize
        )
    });
    let summary = with_skipped(
        format!("{lead} {finding}{gap}{scope}{truncated}"),
        coverage.skipped,
    );

    let provenance = retrieval.provenance(source_ref(), MatchType::PostcodeMatch);
    let mut details = object(json!({
        "scope": "postcode",
        "property_match": property_match,
        "addresses": n,
        "best_down_mbit": best,
        "worst_down_mbit": worst,
        "best_tier": best_tier.descriptor(),
        "worst_tier": worst_tier.descriptor(),
        "addresses_by_tier": {
            "Basic": count(Tier::Basic),
            "Superfast": count(Tier::Superfast),
            "Ultrafast": count(Tier::Ultrafast),
            "no_prediction": unpredicted,
        },
        "gigabit_capable_addresses": gigabit,
        "unreadable_rows": coverage.skipped,
        "ofcom_counted_rows": coverage.counted,
    }));
    if coverage.counted.is_none() {
        details.remove("ofcom_counted_rows");
    }
    let mut card = CatchCard::rated(
        BROADBAND_CARD,
        Category::Connectivity,
        rating,
        provenance,
        "Broadband (postcode summary)",
        summary,
    );
    if rating == Rating::Clear {
        // On top of the open-data caveat a CLEAR card carries.
        card = card.with_caveat(LISTED_ONLY_CAVEAT);
    }
    if coverage.counted.is_some() {
        card = card.with_caveat(TRUNCATED_CAVEAT);
    }
    finish(card, details)
}

#[cfg(test)]
mod tests {
    use undercroft_core::Severity;

    use super::*;

    fn row(uprn: u64, down: Option<u32>) -> Row {
        let speeds = |d: Option<u32>| Speeds {
            down: d,
            up: d.map(|d| d / 10 + 1),
        };
        let (basic, superfast, ultrafast) = match down {
            None => (None, None, None),
            Some(d) if d >= 300 => (Some(19), None, Some(d)),
            Some(d) if d >= 30 => (Some(19), Some(d), None),
            Some(d) => (Some(d), None, None),
        };
        Row {
            uprn,
            basic: speeds(basic),
            superfast: speeds(superfast),
            ultrafast: speeds(ultrafast),
            overall: speeds(down),
        }
    }

    fn coverage(downs: &[Option<u32>]) -> Coverage {
        Coverage {
            counted: None,
            rows: downs
                .iter()
                .enumerate()
                .map(|(i, d)| row(100 + i as u64, *d))
                .collect(),
            skipped: 0,
        }
    }

    fn postcode() -> Subject {
        Subject {
            uprn: None,
            uprn_requested: false,
        }
    }

    fn property(n: u64) -> Subject {
        Subject {
            uprn: Some(Uprn::new(n).unwrap()),
            uprn_requested: true,
        }
    }

    fn the_card(coverage: &Coverage, subject: Subject) -> CatchCard {
        let mut cards = cards(coverage, subject, &Retrieval::live_now());
        assert_eq!(cards.len(), 1);
        cards.remove(0)
    }

    fn detail<'a>(card: &'a CatchCard, key: &str) -> &'a Value {
        &card.details().unwrap()[key]
    }

    #[test]
    fn a_property_is_rated_by_its_own_row() {
        let rows = coverage(&[Some(19), Some(80), Some(1800)]);
        for (uprn, severity, tier) in [
            (100, Severity::Red, "Basic"),
            (101, Severity::Amber, "Superfast"),
            (102, Severity::Clear, "Ultrafast"),
        ] {
            let card = the_card(&rows, property(uprn));
            assert_eq!(card.severity(), severity);
            assert_eq!(detail(&card, "tier"), tier);
            assert_eq!(detail(&card, "scope"), "property");
            let provenance = card.provenance().unwrap();
            assert_eq!(provenance.match_type, MatchType::UprnMatch);
            assert_eq!(card.title(), "Broadband");
        }
    }

    #[test]
    fn a_clear_card_says_what_it_does_not_promise() {
        let card = the_card(&coverage(&[Some(1800)]), property(100));
        assert_eq!(card.severity(), Severity::Clear);
        assert_eq!(card.caveats()[0], undercroft_core::OPEN_DATA_CAVEAT);
        assert!(card.caveats().contains(&PREDICTION_CAVEAT.to_owned()));
        assert!(card.summary().contains("gigabit-capable"));
    }

    #[test]
    fn a_property_without_a_prediction_is_info_not_covered() {
        let card = the_card(&coverage(&[None]), property(100));
        assert_eq!(card.severity(), Severity::Info);
        assert!(
            card.summary()
                .contains("does not mean broadband is unavailable")
        );
    }

    #[test]
    fn a_uprn_ofcom_does_not_list_is_a_labelled_postcode_summary_never_clear() {
        // Every address has Ultrafast, but the property is not among them.
        let card = the_card(&coverage(&[Some(1800), Some(900)]), property(999));
        assert_eq!(card.severity(), Severity::Info);
        assert_eq!(
            card.provenance().unwrap().match_type,
            MatchType::PostcodeMatch
        );
        assert_eq!(detail(&card, "property_match"), "uprn_not_in_ofcom_rows");
        assert!(
            card.summary()
                .contains("no prediction for this property itself")
        );
        assert_eq!(card.title(), "Broadband (postcode summary)");
        // And a poor postcode is not worse than AMBER for a property it says nothing about.
        let card = the_card(&coverage(&[Some(10), Some(900)]), property(999));
        assert_eq!(card.severity(), Severity::Amber);
    }

    #[test]
    fn a_postcode_is_rated_by_its_worst_address() {
        let card = the_card(&coverage(&[Some(1800), Some(1800), Some(19)]), postcode());
        assert_eq!(card.severity(), Severity::Red);
        assert_eq!(detail(&card, "best_down_mbit"), 1800);
        assert_eq!(detail(&card, "worst_down_mbit"), 19);
        assert_eq!(detail(&card, "addresses"), 3);
        assert_eq!(detail(&card, "addresses_by_tier")["Basic"], 1);
        assert_eq!(detail(&card, "addresses_by_tier")["Ultrafast"], 2);
        assert!(card.summary().contains("summary of the postcode"));
        assert!(card.summary().contains("19 Mbit/s at the slowest"));
        assert!(card.summary().contains("1800 Mbit/s at the fastest"));
        assert_eq!(
            card.provenance().unwrap().match_type,
            MatchType::PostcodeMatch
        );

        let card = the_card(&coverage(&[Some(1800), Some(80)]), postcode());
        assert_eq!(card.severity(), Severity::Amber);
        let card = the_card(&coverage(&[Some(1800), Some(300)]), postcode());
        assert_eq!(card.severity(), Severity::Clear);
    }

    #[test]
    fn an_address_without_a_prediction_stops_a_postcode_being_clear() {
        let card = the_card(&coverage(&[Some(1800), None]), postcode());
        assert_eq!(card.severity(), Severity::Info);
        assert!(card.summary().contains("1 has no prediction at all"));
        assert_eq!(detail(&card, "addresses_by_tier")["no_prediction"], 1);
        // But a bad worst address still wins.
        let card = the_card(&coverage(&[Some(19), None]), postcode());
        assert_eq!(card.severity(), Severity::Red);
        // And no address with a prediction is just INFO.
        let card = the_card(&coverage(&[None, None]), postcode());
        assert_eq!(card.severity(), Severity::Info);
        assert_eq!(detail(&card, "best_down_mbit"), &Value::Null);
    }

    #[test]
    fn unreadable_rows_are_never_clear() {
        let mut rows = coverage(&[Some(1800)]);
        rows.skipped = 2;
        for subject in [postcode(), property(100)] {
            let card = the_card(&rows, subject);
            assert_eq!(card.severity(), Severity::Info);
            assert!(card.summary().contains("2 of Ofcom's rows"));
            assert_eq!(detail(&card, "unreadable_rows"), 2);
        }
    }

    #[test]
    fn no_rows_is_an_info_card_that_is_not_broadband() {
        for subject in [postcode(), property(100)] {
            let card = the_card(&Coverage::default(), subject);
            assert_eq!(card.severity(), Severity::Info);
            assert_eq!(
                card.provenance().unwrap().match_type,
                MatchType::PostcodeMatch
            );
            assert!(card.summary().contains(
                "Ofcom has no coverage predictions for this postcode (this is not the same as no broadband)"
            ));
            assert_eq!(detail(&card, "addresses"), 0);
        }
    }

    #[test]
    fn a_clear_postcode_says_it_covers_only_the_premises_ofcom_lists() {
        let card = the_card(&coverage(&[Some(1800), Some(900)]), postcode());
        assert_eq!(card.severity(), Severity::Clear);
        assert_eq!(card.caveats()[0], undercroft_core::OPEN_DATA_CAVEAT);
        assert!(card.caveats().contains(&LISTED_ONLY_CAVEAT.to_owned()));
        assert!(
            card.summary()
                .contains("covers only the premises Ofcom lists")
        );
        // A chosen property Ofcom does not list is not told that twice.
        let card = the_card(&coverage(&[Some(1800)]), property(999));
        assert!(!card.summary().contains("covers only the premises"));
    }

    #[test]
    fn rows_cut_short_are_never_clear_and_say_so() {
        let mut rows = coverage(&[Some(1800), Some(900)]);
        rows.counted = Some(40);
        for subject in [postcode(), property(999)] {
            let card = the_card(&rows, subject);
            assert_eq!(card.severity(), Severity::Info, "{card:?}");
            assert!(card.summary().contains("counted 40 rows"));
            assert!(card.summary().contains("not all premises were returned"));
            assert!(card.caveats().contains(&TRUNCATED_CAVEAT.to_owned()));
            assert_eq!(detail(&card, "ofcom_counted_rows"), 40);
        }
        // A bad worst address still wins.
        rows.rows.push(row(7, Some(10)));
        rows.counted = Some(40);
        assert_eq!(the_card(&rows, postcode()).severity(), Severity::Red);
    }

    #[test]
    fn a_property_listed_twice_takes_the_worse_row() {
        let rows = Coverage {
            rows: vec![row(100, Some(1800)), row(100, Some(19))],
            skipped: 0,
            counted: None,
        };
        assert_eq!(the_card(&rows, property(100)).severity(), Severity::Red);
    }

    #[test]
    fn a_chosen_property_that_could_not_be_used_says_so() {
        let subject = Subject {
            uprn: None,
            uprn_requested: true,
        };
        let card = the_card(&coverage(&[Some(80)]), subject);
        assert_eq!(detail(&card, "property_match"), "uprn_not_used");
        assert!(card.summary().contains("could not be used for this report"));
    }

    #[test]
    fn details_hold_no_address_and_cards_use_ofcoms_descriptors() {
        let card = the_card(&coverage(&[Some(80)]), postcode());
        let text = serde_json::to_string(&card).unwrap();
        assert!(!text.to_lowercase().contains("address_short"));
        let tiers = detail(&card, "addresses_by_tier").as_object().unwrap();
        for key in ["Basic", "Superfast", "Ultrafast"] {
            assert!(tiers.contains_key(key), "{key}");
        }
    }
}
