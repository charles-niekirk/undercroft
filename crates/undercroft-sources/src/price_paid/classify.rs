//! Price Paid Data into cards: the property's own sales when its address
//! matches (see [`matching`](super::matching)), the postcode's otherwise.
//!
//! | Card | When | Severity |
//! | --- | --- | --- |
//! | `price-paid.sales` | always | `INFO`; `CLEAR` only when the postcode has no recorded sale at all |
//! | `price-paid.quick-resale` | the property resold within 12 months for more than 20% more | `AMBER`; `INFO` when every such pair has a category B sale |
//! | `price-paid.leasehold` | the property's latest matched sale was recorded as leasehold | `AMBER` |
//! | `price-paid.new-build` | the property was sold as a new build | `INFO` |
//! | `price-paid.non-standard-sale` | the property has a category B sale | `INFO` |
//!
//! Only the property's own sales raise the last four: a leasehold flat or a
//! quick resale elsewhere in the postcode says nothing about this property.
//! A property whose address matched no sale is not "never sold": the two
//! records may write the address differently, so it gets the postcode's
//! sales, never a `CLEAR`.

use serde_json::{Map, Value, json};
use time::{Date, Month};
use undercroft_core::{
    CardId, CatchCard, Category, MatchType, Provenance, Rating, UnavailableReason,
};
use undercroft_engine::Retrieval;

use super::matching::{PropertyMatch, match_property, matched_on};
use super::model::{Sale, SaleCategory, Sales, Tenure};
use super::{Property, Unknown, source_ref};

pub const SALES_CARD: CardId = CardId::from_static("price-paid.sales");
pub const QUICK_RESALE_CARD: CardId = CardId::from_static("price-paid.quick-resale");
pub const LEASEHOLD_CARD: CardId = CardId::from_static("price-paid.leasehold");
pub const NEW_BUILD_CARD: CardId = CardId::from_static("price-paid.new-build");
pub const NON_STANDARD_CARD: CardId = CardId::from_static("price-paid.non-standard-sale");

/// The sales card's title, which its stand-in shares.
pub const SALES_TITLE: &str = "Sales history";

/// The most sales a postcode-level card lists (newest first). Its counts
/// cover all of them.
pub const MAX_LISTED: usize = 20;

/// On every card that shows addresses.
pub const ADDRESS_CAVEAT: &str = "Addresses are HM Land Registry's, processed against Ordnance \
    Survey AddressBase, which incorporates Royal Mail's PAF database. Royal Mail and Ordnance \
    Survey permit their use for personal and non-commercial purposes and for displaying \
    residential property price information; any other use needs Royal Mail's permission.";

/// On every sales card: what Price Paid Data leaves out.
pub const COVERAGE_CAVEAT: &str = "Price Paid Data records residential sales for value lodged \
    with HM Land Registry since 1995. It leaves out, among others, Right to Buy sales at a \
    discount, transfers that were not sales, and recent sales not yet registered (it is \
    published monthly, some weeks to months behind).";

/// On the property's cards: how the sales were tied to it.
pub const MATCH_CAVEAT: &str = "Price Paid Data has no UPRN, so these sales were matched on \
    the flat, house number or name and street in the address of the Energy Performance \
    Certificate registered for this property's UPRN. If that certificate is for another \
    dwelling, so are these sales. The match is strict, so sales recorded under another form \
    of the address (with or without a building name, say) may be missing, including the \
    latest.";

/// On the leasehold card.
pub const LEASE_CAVEAT: &str = "The tenure is as recorded at that sale: a later sale, a lease \
    extension or a purchase of the freehold may have changed it. Check the tenure, the lease's \
    remaining length, ground rent and service charges with the seller's solicitor: they are not \
    in open data.";

/// On the non-standard sale card: what category B is.
pub const CATEGORY_B_CAVEAT: &str = "Category B covers repossessions and other transfers under \
    a power of sale, buy-to-let purchases identified by their mortgage, sales to companies and \
    other non-private buyers, and property classed as \"other\". Price Paid Data does not say \
    which. It is recorded from October 2013.";

/// On a quick resale that includes a category B sale.
pub const QUICK_RESALE_CATEGORY_B_CAVEAT: &str = "One of these sales is category B (for example \
    a repossession or a portfolio transfer, which can record the whole portfolio's price \
    against each property), so its price may not be a market price, and the rise may not be \
    real.";

/// The cards for `sales`, matched to `property` where its address allows.
pub fn cards(sales: &Sales, property: &Property, retrieval: &Retrieval) -> Vec<CatchCard> {
    let address = match property {
        Property::NotChosen => return vec![postcode_card(sales, Scope::NotChosen, retrieval)],
        Property::Unknown(why) => {
            return vec![postcode_card(sales, Scope::Unknown(*why), retrieval)];
        }
        Property::Address(address) => address,
    };
    match match_property(&sales.sales, address) {
        PropertyMatch::Matched(own) => property_cards(sales, &own, retrieval),
        PropertyMatch::NoMatch => vec![postcode_card(sales, Scope::NoMatch, retrieval)],
        PropertyMatch::Ambiguous(n) => vec![postcode_card(sales, Scope::Ambiguous(n), retrieval)],
    }
}

/// Why a card shows the postcode's sales, not the property's.
#[derive(Debug, Clone, Copy)]
enum Scope {
    NotChosen,
    Unknown(Unknown),
    NoMatch,
    Ambiguous(usize),
}

impl Scope {
    fn status(self) -> &'static str {
        match self {
            Self::NotChosen => "NOT_CHOSEN",
            Self::Unknown(_) => "ADDRESS_UNKNOWN",
            Self::NoMatch => "NO_MATCH",
            Self::Ambiguous(_) => "AMBIGUOUS",
        }
    }

    /// Why, to follow "These are the postcode's sales, not only this
    /// property's: ".
    fn why(self) -> String {
        match self {
            Self::NotChosen => "no particular property was chosen. Choose the address to see \
                its own sales."
                .to_owned(),
            Self::Unknown(Unknown::EpcNotConfigured) => "this service is not set up to read the \
                property's address from the EPC register, which sales are matched against."
                .to_owned(),
            Self::Unknown(Unknown::EpcUnavailable(reason)) => format!(
                "the property's address could not be read from the EPC register just now ({}).",
                reason_text(reason)
            ),
            Self::Unknown(Unknown::NoCertificate) => "the EPC register has no certificate for \
                this property's UPRN, so its address, which sales are matched against, is not \
                known."
                .to_owned(),
            Self::Unknown(Unknown::SeveralAddresses(n)) => format!(
                "the EPC register lists certificates for {n} different addresses under this \
                 property's UPRN, so which is this property's is not known."
            ),
            Self::Unknown(Unknown::OtherPostcode) => "the property's address in the EPC \
                register is in another postcode."
                .to_owned(),
            Self::NoMatch => "no recorded sale's address matched this property's. It may not \
                have sold since 1995, or the two records may write the address differently."
                .to_owned(),
            Self::Ambiguous(n) => format!(
                "sales at {n} different recorded addresses could be this property's, so none \
                 of them is shown as its own."
            ),
        }
    }
}

fn reason_text(reason: UnavailableReason) -> &'static str {
    match reason {
        UnavailableReason::Timeout => "it did not answer in time",
        UnavailableReason::RateLimited => "it was rate limited",
        _ => "it failed",
    }
}

// --- the postcode's sales ------------------------------------------------------

fn postcode_card(sales: &Sales, scope: Scope, retrieval: &Retrieval) -> CatchCard {
    let provenance = provenance(sales, retrieval, MatchType::PostcodeMatch);
    let all = &sales.sales;
    let mut card = match (all.first(), all.last()) {
        (Some(latest), Some(earliest)) => CatchCard::rated(
            SALES_CARD,
            Category::PriceHistory,
            Rating::Info,
            provenance,
            SALES_TITLE,
            format!(
                "Price Paid Data records {} in this postcode since {}. The latest was {} on {}.",
                count(all.len(), sales.truncated, "sale", "sales"),
                earliest.date.year(),
                pounds(latest.price),
                long_date(latest.date),
            ),
        )
        .with_caveat(format!(
            "These are the postcode's sales, not only this property's: {}",
            scope.why()
        ))
        .with_caveat(ADDRESS_CAVEAT),
        // No sale at all: the one CLEAR, with the open-data caveat.
        _ => CatchCard::rated(
            SALES_CARD,
            Category::PriceHistory,
            Rating::Clear,
            provenance,
            SALES_TITLE,
            "Price Paid Data records no sales in this postcode since 1995.",
        ),
    };
    card = with_completeness(card.with_caveat(COVERAGE_CAVEAT), sales);

    let listed: Vec<&Sale> = all.iter().take(MAX_LISTED).collect();
    let mut details = summary_details(sales, "POSTCODE");
    details.insert("sales".into(), sales_json(&listed));
    details.insert("sales_listed".into(), json!(listed.len()));
    details.insert(
        "leasehold_sales".into(),
        json!(all.iter().filter(|s| s.tenure == Tenure::Leasehold).count()),
    );
    details.insert(
        "new_build_sales".into(),
        json!(all.iter().filter(|s| s.new_build).count()),
    );
    details.insert(
        "category_b_sales".into(),
        json!(all.iter().filter(|s| s.category == SaleCategory::B).count()),
    );
    let mut status = Map::new();
    status.insert("status".into(), json!(scope.status()));
    match scope {
        Scope::Ambiguous(n) => {
            status.insert("candidate_addresses".into(), json!(n));
        }
        Scope::Unknown(Unknown::SeveralAddresses(n)) => {
            status.insert("epc_addresses".into(), json!(n));
        }
        Scope::Unknown(Unknown::EpcUnavailable(reason)) => {
            status.insert("epc_unavailable_reason".into(), json!(reason));
        }
        _ => {}
    }
    details.insert("property_match".into(), Value::Object(status));
    card.with_details(details)
}

// --- the property's sales ------------------------------------------------------

fn property_cards(sales: &Sales, own: &[&Sale], retrieval: &Retrieval) -> Vec<CatchCard> {
    let provenance = || provenance(sales, retrieval, MatchType::AddressMatch);
    // `own` is newest first, and never empty.
    let (Some(latest), Some(earliest)) = (own.first(), own.last()) else {
        return Vec::new();
    };
    let kind = latest.property_type.describe();
    let tenure = match latest.tenure {
        Tenure::Freehold => "freehold ",
        Tenure::Leasehold => "leasehold ",
        Tenure::Unknown => "",
    };
    let described = if kind.is_empty() {
        String::new()
    } else {
        format!(" ({tenure}{kind})")
    };
    let mut history = CatchCard::rated(
        SALES_CARD,
        Category::PriceHistory,
        Rating::Info,
        provenance(),
        SALES_TITLE,
        format!(
            "Price Paid Data has {} matched to this property's address since {}. The latest \
             matched sale was {} on {}{}.",
            count(own.len(), false, "sale", "sales"),
            earliest.date.year(),
            pounds(latest.price),
            long_date(latest.date),
            described,
        ),
    )
    .with_caveat(MATCH_CAVEAT)
    .with_caveat(ADDRESS_CAVEAT)
    .with_caveat(COVERAGE_CAVEAT);
    history = with_completeness(history, sales);
    let mut details = summary_details(sales, "PROPERTY");
    details.insert("sales".into(), sales_json(own));
    let mut status = Map::new();
    status.insert("status".into(), json!("MATCHED"));
    status.insert("matched_against".into(), json!("EPC_CERTIFICATE_ADDRESS"));
    // The matched sales share one address, so one sale says what was compared.
    status.insert("matched_on".into(), json!(matched_on(&latest.address)));
    details.insert("property_match".into(), Value::Object(status));
    let mut cards = vec![history.with_details(details)];

    // Oldest first, for the resale pairs.
    let chronological: Vec<&Sale> = own.iter().rev().copied().collect();
    if let Some(card) = quick_resale(&chronological, provenance()) {
        cards.push(card);
    }
    cards.extend(leasehold(latest, provenance()));
    cards.extend(new_build(&chronological, provenance()));
    cards.extend(non_standard(own, provenance()));
    cards
}

fn leasehold(latest: &Sale, provenance: Provenance) -> Option<CatchCard> {
    (latest.tenure == Tenure::Leasehold).then(|| {
        CatchCard::rated(
            LEASEHOLD_CARD,
            Category::PriceHistory,
            Rating::Amber,
            provenance,
            "Leasehold",
            format!(
                "The latest sale matched to this property's address, on {}, was recorded as \
                 leasehold.",
                long_date(latest.date)
            ),
        )
        .with_caveat(LEASE_CAVEAT)
        .with_caveat(MATCH_CAVEAT)
        .with_caveat(ADDRESS_CAVEAT)
        .with_details(one("sale", sale_json(latest)))
    })
}

/// `sales` oldest first: the first sale as a new build.
fn new_build(sales: &[&Sale], provenance: Provenance) -> Option<CatchCard> {
    let first = sales.iter().find(|s| s.new_build)?;
    Some(
        CatchCard::rated(
            NEW_BUILD_CARD,
            Category::PriceHistory,
            Rating::Info,
            provenance,
            "Sold as a new build",
            format!(
                "This property was sold as a new build on {} for {}.",
                long_date(first.date),
                pounds(first.price)
            ),
        )
        .with_caveat(MATCH_CAVEAT)
        .with_caveat(ADDRESS_CAVEAT)
        .with_details(one("sale", sale_json(first))),
    )
}

/// `own` newest first.
fn non_standard(own: &[&Sale], provenance: Provenance) -> Option<CatchCard> {
    let category_b: Vec<&Sale> = own
        .iter()
        .filter(|s| s.category == SaleCategory::B)
        .copied()
        .collect();
    let newest = category_b.first()?;
    Some(
        CatchCard::rated(
            NON_STANDARD_CARD,
            Category::PriceHistory,
            Rating::Info,
            provenance,
            "Non-standard sale",
            format!(
                "{} of this property's recorded sales {} category B (not a standard sale at \
                 market value); the latest on {} for {}.",
                category_b.len(),
                if category_b.len() == 1 { "is" } else { "are" },
                long_date(newest.date),
                pounds(newest.price)
            ),
        )
        .with_caveat(CATEGORY_B_CAVEAT)
        .with_caveat(MATCH_CAVEAT)
        .with_caveat(ADDRESS_CAVEAT)
        .with_details(one("sales", sales_json(&category_b))),
    )
}

/// A resale within 12 months of the sale before it, for more than 20% more.
/// `sales` is oldest first. The card names the latest such pair and lists
/// them all.
///
/// It is `AMBER` only for a pair of standard (category A) sales. A category
/// B price may not be a market price (a portfolio transfer can record the
/// whole portfolio's price against each property), so a pair with a
/// category B sale is `INFO`, with that caveat.
fn quick_resale(sales: &[&Sale], provenance: Provenance) -> Option<CatchCard> {
    let pairs: Vec<(&Sale, &Sale)> = sales
        .windows(2)
        .map(|pair| (pair[0], pair[1]))
        .filter(|(before, after)| is_quick_resale(before, after))
        .collect();
    let standard = |(before, after): &&(&Sale, &Sale)| {
        before.category != SaleCategory::B && after.category != SaleCategory::B
    };
    let (rating, &(before, after)) = match pairs.iter().rfind(standard) {
        Some(pair) => (Rating::Amber, pair),
        None => (Rating::Info, pairs.last()?),
    };
    let mut card = CatchCard::rated(
        QUICK_RESALE_CARD,
        Category::PriceHistory,
        rating,
        provenance,
        "Resold within a year for more",
        format!(
            "This property sold for {} on {}, {} after it sold for {} on {}: {}% more.",
            pounds(after.price),
            long_date(after.date),
            months_between(before.date, after.date),
            pounds(before.price),
            long_date(before.date),
            uplift_percent(before.price, after.price),
        ),
    )
    .with_caveat(
        "A quick resale for much more can follow renovation, but can also be a fast \"flip\". \
         Ask what work was done and whether it was signed off.",
    );
    if rating == Rating::Info {
        card = card.with_caveat(QUICK_RESALE_CATEGORY_B_CAVEAT);
    }
    let listed: Vec<Value> = pairs
        .iter()
        .map(|(before, after)| {
            json!({
                "before": sale_json(before),
                "after": sale_json(after),
                "uplift_percent": uplift_percent(before.price, after.price),
            })
        })
        .collect();
    Some(
        card.with_caveat(MATCH_CAVEAT)
            .with_caveat(ADDRESS_CAVEAT)
            .with_details(one("resales", Value::Array(listed))),
    )
}

/// Whether `after` came within 12 months of `before` (on or before the same
/// date a year later) at more than 20% above its price.
pub(super) fn is_quick_resale(before: &Sale, after: &Sale) -> bool {
    let within_a_year = after.date >= before.date && after.date <= a_year_after(before.date);
    // after > before × 1.2, in integers.
    let uplift = u128::from(after.price) * 5 > u128::from(before.price) * 6;
    within_a_year && uplift && before.price > 0
}

/// The same date a year later; 28 February for 29 February.
fn a_year_after(date: Date) -> Date {
    date.replace_year(date.year() + 1)
        .or_else(|_| {
            date.replace_day(28)
                .and_then(|d| d.replace_year(date.year() + 1))
        })
        .unwrap_or(date)
}

fn uplift_percent(before: u64, after: u64) -> u64 {
    if before == 0 {
        return 0;
    }
    after.saturating_sub(before).saturating_mul(100) / before
}

/// "3 months", "less than a month", "1 month".
fn months_between(from: Date, to: Date) -> String {
    let mut months = (to.year() - from.year()) * 12 + i32::from(u8::from(to.month()))
        - i32::from(u8::from(from.month()));
    if to.day() < from.day() {
        months -= 1;
    }
    match months {
        ..=0 => "less than a month".to_owned(),
        1 => "1 month".to_owned(),
        n => format!("{n} months"),
    }
}

// --- shared --------------------------------------------------------------------

/// The cards' provenance, dated (`data_as_of`) by the postcode's latest
/// recorded sale: the data read runs at least that far. Price Paid Data's
/// publication month is not in the SPARQL answer.
fn provenance(sales: &Sales, retrieval: &Retrieval, match_type: MatchType) -> Provenance {
    let provenance = retrieval.provenance(source_ref(), match_type);
    match sales.sales.first() {
        Some(latest) if provenance.data_as_of.is_none() => provenance.with_data_as_of(latest.date),
        _ => provenance,
    }
}

fn with_completeness(mut card: CatchCard, sales: &Sales) -> CatchCard {
    if sales.truncated {
        card = card.with_caveat(format!(
            "This postcode has more than {} recorded sales; only the newest {} were read, so \
             older sales are missing here.",
            super::client::MAX_SALES,
            super::client::MAX_SALES
        ));
    }
    if sales.skipped > 0 {
        card = card.with_caveat(format!(
            "{} of the postcode's sale records could not be read and are left out.",
            sales.skipped
        ));
    }
    card
}

fn summary_details(sales: &Sales, scope: &str) -> Map<String, Value> {
    let mut details = Map::new();
    details.insert("scope".into(), json!(scope));
    details.insert("postcode_sales_read".into(), json!(sales.sales.len()));
    details.insert("truncated".into(), json!(sales.truncated));
    if sales.skipped > 0 {
        details.insert("skipped".into(), json!(sales.skipped));
    }
    details
}

fn one(key: &str, value: Value) -> Map<String, Value> {
    let mut map = Map::new();
    map.insert(key.into(), value);
    map
}

fn sales_json(sales: &[&Sale]) -> Value {
    Value::Array(sales.iter().map(|s| sale_json(s)).collect())
}

fn sale_json(sale: &Sale) -> Value {
    json!({
        "transaction_id": sale.transaction_id,
        "date": sale.date.to_string(),
        "price": sale.price,
        "property_type": sale.property_type,
        "tenure": sale.tenure,
        "new_build": sale.new_build,
        "category": sale.category,
        "address": sale.address.one_line(),
    })
}

/// "1 sale", "12 sales", "more than 1,000 sales".
fn count(n: usize, more: bool, one: &str, many: &str) -> String {
    match (n, more) {
        (_, true) => format!("more than {} {many}", thousands(n as u64)),
        (1, false) => format!("1 {one}"),
        (n, false) => format!("{} {many}", thousands(n as u64)),
    }
}

/// e.g. "£1,250,000".
pub(super) fn pounds(price: u64) -> String {
    format!("£{}", thousands(price))
}

fn thousands(n: u64) -> String {
    let digits = n.to_string();
    let mut out = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

/// e.g. "5 May 2019".
fn long_date(date: Date) -> String {
    let month = match date.month() {
        Month::January => "January",
        Month::February => "February",
        Month::March => "March",
        Month::April => "April",
        Month::May => "May",
        Month::June => "June",
        Month::July => "July",
        Month::August => "August",
        Month::September => "September",
        Month::October => "October",
        Month::November => "November",
        Month::December => "December",
    };
    format!("{} {month} {}", date.day(), date.year())
}

#[cfg(test)]
mod tests {
    use time::macros::date;
    use undercroft_core::{OPEN_DATA_CAVEAT, Severity};

    use super::super::PropertyAddress;
    use super::super::model::{PropertyType, SaleAddress};
    use super::*;

    fn address(saon: Option<&str>, paon: &str) -> SaleAddress {
        SaleAddress {
            saon: saon.map(str::to_owned),
            paon: Some(paon.to_owned()),
            street: Some("HIGH STREET".to_owned()),
            town: Some("EXAMPLETON".to_owned()),
            ..SaleAddress::default()
        }
    }

    fn sale(id: &str, date: Date, price: u64, address: SaleAddress) -> Sale {
        Sale {
            transaction_id: id.to_owned(),
            price,
            date,
            property_type: PropertyType::FlatMaisonette,
            tenure: Tenure::Freehold,
            new_build: false,
            category: SaleCategory::A,
            address,
        }
    }

    /// Newest first, as the endpoint sends them.
    fn sales(mut list: Vec<Sale>) -> Sales {
        list.sort_by_key(|s| std::cmp::Reverse(s.date));
        Sales {
            sales: list,
            truncated: false,
            skipped: 0,
        }
    }

    fn flat(n: &str) -> Property {
        Property::Address(PropertyAddress::from_lines(&[
            format!("Flat {n}"),
            "12 High Street".to_owned(),
        ]))
    }

    fn ids(cards: &[CatchCard]) -> Vec<&str> {
        cards.iter().map(|c| c.id().as_str()).collect()
    }

    fn card<'a>(cards: &'a [CatchCard], id: &CardId) -> &'a CatchCard {
        cards.iter().find(|c| c.id() == id).expect("the card")
    }

    fn match_type(card: &CatchCard) -> MatchType {
        card.provenance().expect("rated").match_type
    }

    fn block() -> Vec<Sale> {
        vec![
            // Flat 1: new build, then leasehold resale.
            Sale {
                new_build: true,
                tenure: Tenure::Leasehold,
                ..sale(
                    "F1A",
                    date!(2015 - 03 - 01),
                    200_000,
                    address(Some("FLAT 1"), "12"),
                )
            },
            Sale {
                tenure: Tenure::Leasehold,
                ..sale(
                    "F1B",
                    date!(2020 - 06 - 01),
                    230_000,
                    address(Some("FLAT 1"), "12"),
                )
            },
            // Flat 11: a quick resale at a big uplift.
            sale(
                "F11A",
                date!(2022 - 01 - 10),
                150_000,
                address(Some("FLAT 11"), "12"),
            ),
            sale(
                "F11B",
                date!(2022 - 09 - 10),
                210_000,
                address(Some("FLAT 11"), "12"),
            ),
        ]
    }

    #[test]
    fn without_a_chosen_property_the_postcodes_sales_are_info() {
        let cards = cards(
            &sales(block()),
            &Property::NotChosen,
            &Retrieval::live_now(),
        );
        assert_eq!(ids(&cards), ["price-paid.sales"]);
        let card = &cards[0];
        assert_eq!(card.severity(), Severity::Info);
        assert_eq!(match_type(card), MatchType::PostcodeMatch);
        assert!(
            card.summary()
                .contains("4 sales in this postcode since 2015"),
            "{}",
            card.summary()
        );
        assert!(card.summary().contains("£210,000 on 10 September 2022"));
        assert!(card.caveats()[0].contains("Choose the address"));
        assert!(card.caveats().contains(&ADDRESS_CAVEAT.to_owned()));
        let details = card.details().unwrap();
        assert_eq!(details["property_match"]["status"], "NOT_CHOSEN");
        assert_eq!(details["leasehold_sales"], 2);
        assert_eq!(details["sales"].as_array().unwrap().len(), 4);
        assert_eq!(details["sales"][0]["address"], "FLAT 11, 12 HIGH STREET");
    }

    #[test]
    fn a_postcode_with_no_sales_is_the_one_clear() {
        let cards = cards(&sales(vec![]), &Property::NotChosen, &Retrieval::live_now());
        assert_eq!(cards[0].severity(), Severity::Clear);
        assert!(cards[0].caveats().contains(&OPEN_DATA_CAVEAT.to_owned()));
        assert!(cards[0].caveats().contains(&COVERAGE_CAVEAT.to_owned()));
    }

    #[test]
    fn the_matched_flat_gets_its_own_sales_and_catches_and_nothing_of_its_neighbours() {
        let cards = cards(&sales(block()), &flat("1"), &Retrieval::live_now());
        assert_eq!(
            ids(&cards),
            [
                "price-paid.sales",
                "price-paid.leasehold",
                "price-paid.new-build"
            ]
        );
        for card in &cards {
            assert_eq!(match_type(card), MatchType::AddressMatch, "{}", card.id());
            assert!(card.caveats().contains(&MATCH_CAVEAT.to_owned()));
            // Each lists a sale with its address.
            assert!(
                card.caveats().contains(&ADDRESS_CAVEAT.to_owned()),
                "{}",
                card.id()
            );
        }
        let history = card(&cards, &SALES_CARD);
        assert!(
            history
                .summary()
                .contains("2 sales matched to this property's address since 2015"),
            "{}",
            history.summary()
        );
        assert!(history.summary().contains("(leasehold flat or maisonette)"));
        let listed: Vec<&str> = history.details().unwrap()["sales"]
            .as_array()
            .unwrap()
            .iter()
            .map(|s| s["transaction_id"].as_str().unwrap())
            .collect();
        assert_eq!(listed, ["F1B", "F1A"]);
        assert_eq!(card(&cards, &LEASEHOLD_CARD).severity(), Severity::Amber);
        assert!(
            card(&cards, &LEASEHOLD_CARD)
                .caveats()
                .contains(&LEASE_CAVEAT.to_owned())
        );
        assert_eq!(card(&cards, &NEW_BUILD_CARD).severity(), Severity::Info);
        // Every card is dated by the postcode's latest sale (flat 11's).
        for card in &cards {
            assert_eq!(
                card.provenance().unwrap().data_as_of,
                Some(date!(2022 - 09 - 10)),
                "{}",
                card.id()
            );
        }
    }

    #[test]
    fn a_quick_resale_with_a_category_b_sale_is_info() {
        let mut list = block();
        for sale in &mut list {
            if sale.transaction_id == "F11A" {
                sale.category = SaleCategory::B;
            }
        }
        let flipped = cards(&sales(list), &flat("11"), &Retrieval::live_now());
        let resale = card(&flipped, &QUICK_RESALE_CARD);
        assert_eq!(resale.severity(), Severity::Info);
        assert!(
            resale
                .caveats()
                .contains(&QUICK_RESALE_CATEGORY_B_CAVEAT.to_owned())
        );

        // A standard pair as well is still AMBER, and named.
        let mut list = block();
        list.extend([
            Sale {
                category: SaleCategory::B,
                ..sale(
                    "F11C",
                    date!(2023 - 01 - 10),
                    100_000,
                    address(Some("FLAT 11"), "12"),
                )
            },
            sale(
                "F11D",
                date!(2023 - 06 - 10),
                200_000,
                address(Some("FLAT 11"), "12"),
            ),
        ]);
        let cards = cards(&sales(list), &flat("11"), &Retrieval::live_now());
        let resale = card(&cards, &QUICK_RESALE_CARD);
        assert_eq!(resale.severity(), Severity::Amber);
        assert!(
            resale.summary().contains("10 September 2022"),
            "{}",
            resale.summary()
        );
        assert_eq!(
            resale.details().unwrap()["resales"]
                .as_array()
                .unwrap()
                .len(),
            2
        );
    }

    #[test]
    fn an_empty_postcode_is_undated() {
        let cards = cards(
            &sales(Vec::new()),
            &Property::NotChosen,
            &Retrieval::live_now(),
        );
        assert_eq!(cards[0].provenance().unwrap().data_as_of, None);
    }

    #[test]
    fn the_neighbours_quick_resale_is_its_own() {
        let cards = cards(&sales(block()), &flat("11"), &Retrieval::live_now());
        assert_eq!(ids(&cards), ["price-paid.sales", "price-paid.quick-resale"]);
        let resale = card(&cards, &QUICK_RESALE_CARD);
        assert_eq!(resale.severity(), Severity::Amber);
        assert_eq!(
            resale.summary(),
            "This property sold for £210,000 on 10 September 2022, 8 months after it sold for \
             £150,000 on 10 January 2022: 40% more."
        );
    }

    #[test]
    fn no_match_or_an_ambiguous_one_falls_back_to_the_postcode_never_clear() {
        let cards_for =
            |property: &Property| cards(&sales(block()), property, &Retrieval::live_now());
        let none = cards_for(&flat("3"));
        assert_eq!(ids(&none), ["price-paid.sales"]);
        assert_eq!(none[0].severity(), Severity::Info);
        assert_eq!(match_type(&none[0]), MatchType::PostcodeMatch);
        assert_eq!(
            none[0].details().unwrap()["property_match"]["status"],
            "NO_MATCH"
        );

        // A record that left the street in the locality could be flat 1
        // too, but is written as another address.
        let mut two_ways = block();
        two_ways.push(sale(
            "L1",
            date!(2021 - 01 - 01),
            90_000,
            SaleAddress {
                street: None,
                locality: Some("HIGH STREET".into()),
                ..address(Some("FLAT 1"), "12")
            },
        ));
        let cards = cards(&sales(two_ways), &flat("1"), &Retrieval::live_now());
        assert_eq!(ids(&cards), ["price-paid.sales"]);
        let status = &cards[0].details().unwrap()["property_match"];
        assert_eq!(status["status"], "AMBIGUOUS");
        assert_eq!(status["candidate_addresses"], 2);
        assert!(cards[0].caveats()[0].contains("2 different recorded addresses"));
    }

    #[test]
    fn an_unknown_address_says_why() {
        for (why, words) in [
            (Unknown::EpcNotConfigured, "not set up"),
            (
                Unknown::EpcUnavailable(UnavailableReason::Timeout),
                "did not answer in time",
            ),
            (Unknown::NoCertificate, "no certificate"),
            (Unknown::SeveralAddresses(2), "2 different addresses"),
            (Unknown::OtherPostcode, "another postcode"),
        ] {
            let cards = cards(
                &sales(block()),
                &Property::Unknown(why),
                &Retrieval::live_now(),
            );
            assert_eq!(ids(&cards), ["price-paid.sales"]);
            assert_eq!(match_type(&cards[0]), MatchType::PostcodeMatch);
            assert!(
                cards[0].caveats()[0].contains(words),
                "{why:?}: {:?}",
                cards[0].caveats()
            );
        }
    }

    #[test]
    fn a_cut_off_postcode_says_so_on_every_card() {
        let mut cut = sales(block());
        cut.truncated = true;
        cut.skipped = 1;
        for property in [Property::NotChosen, flat("1")] {
            let cards = cards(&cut, &property, &Retrieval::live_now());
            let history = card(&cards, &SALES_CARD);
            assert!(
                history
                    .caveats()
                    .iter()
                    .any(|c| c.contains("older sales are missing")),
                "{:?}",
                history.caveats()
            );
            assert!(
                history
                    .caveats()
                    .iter()
                    .any(|c| c.contains("could not be read"))
            );
            assert_eq!(history.details().unwrap()["truncated"], true);
        }
        let postcode = cards(&cut, &Property::NotChosen, &Retrieval::live_now());
        assert!(postcode[0].summary().contains("more than 4 sales"));
    }

    #[test]
    fn category_b_sales_are_info_with_what_category_b_means() {
        let list = vec![Sale {
            category: SaleCategory::B,
            ..sale(
                "B1",
                date!(2019 - 02 - 01),
                80_000,
                address(Some("FLAT 1"), "12"),
            )
        }];
        let cards = cards(&sales(list), &flat("1"), &Retrieval::live_now());
        let card = card(&cards, &NON_STANDARD_CARD);
        assert_eq!(card.severity(), Severity::Info);
        assert!(
            card.summary()
                .starts_with("1 of this property's recorded sales is category B")
        );
        assert!(card.caveats().contains(&CATEGORY_B_CAVEAT.to_owned()));
    }

    #[test]
    fn a_quick_resale_is_within_twelve_months_and_more_than_twenty_percent() {
        let at = |date: Date, price: u64| sale("T", date, price, address(None, "1"));
        let before = at(date!(2023 - 05 - 10), 100_000);
        // A year to the day, 21% more.
        assert!(is_quick_resale(
            &before,
            &at(date!(2024 - 05 - 10), 121_000)
        ));
        // A day late.
        assert!(!is_quick_resale(
            &before,
            &at(date!(2024 - 05 - 11), 200_000)
        ));
        // Exactly 20% is not more than 20%.
        assert!(!is_quick_resale(
            &before,
            &at(date!(2023 - 06 - 10), 120_000)
        ));
        assert!(is_quick_resale(
            &before,
            &at(date!(2023 - 06 - 10), 120_001)
        ));
        // The same day counts; a fall never does.
        assert!(is_quick_resale(
            &before,
            &at(date!(2023 - 05 - 10), 150_000)
        ));
        assert!(!is_quick_resale(
            &before,
            &at(date!(2023 - 06 - 10), 90_000)
        ));
        // 29 February runs to 28 February.
        let leap = at(date!(2024 - 02 - 29), 100_000);
        assert!(is_quick_resale(&leap, &at(date!(2025 - 02 - 28), 130_000)));
        assert!(!is_quick_resale(&leap, &at(date!(2025 - 03 - 01), 130_000)));
    }

    #[test]
    fn numbers_and_months_are_written_out() {
        assert_eq!(pounds(0), "£0");
        assert_eq!(pounds(999), "£999");
        assert_eq!(pounds(1_250_000), "£1,250,000");
        assert_eq!(
            months_between(date!(2022 - 01 - 10), date!(2022 - 02 - 09)),
            "less than a month"
        );
        assert_eq!(
            months_between(date!(2022 - 01 - 10), date!(2022 - 02 - 10)),
            "1 month"
        );
        assert_eq!(
            months_between(date!(2022 - 01 - 31), date!(2023 - 01 - 30)),
            "11 months"
        );
    }
}
