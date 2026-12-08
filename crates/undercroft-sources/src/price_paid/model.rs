//! Price Paid Data as the SPARQL endpoint sends it, and the sales read from
//! it.
//!
//! The endpoint answers `application/sparql-results+json`: a `head` naming
//! the variables and `results.bindings`, one object per row, each variable a
//! `{ "type", "value", "datatype"? }` term. A variable an `OPTIONAL` did not
//! bind is absent from its row.

use std::collections::HashSet;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use time::Date;

time::serde::format_description!(iso_date, Date, "[year]-[month]-[day]");

/// The vocabularies the terms' URIs are in.
const PPI: &str = "http://landregistry.data.gov.uk/def/ppi/";
const COMMON: &str = "http://landregistry.data.gov.uk/def/common/";

/// What the endpoint sends.
#[derive(Debug, Deserialize)]
pub(super) struct SparqlResults {
    results: SparqlBindings,
}

#[derive(Debug, Deserialize)]
struct SparqlBindings {
    bindings: Vec<Map<String, Value>>,
}

/// The sales recorded for a postcode, newest first: what the cache keeps.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Sales {
    pub sales: Vec<Sale>,
    /// Whether the postcode has more sales than were read
    /// ([`MAX_SALES`](super::client::MAX_SALES)): the oldest are missing.
    pub truncated: bool,
    /// Rows that could not be read (no price, an unreadable date, ...),
    /// skipped so that one odd record does not hide the others.
    pub skipped: u32,
}

/// One sale, as Price Paid Data records it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Sale {
    /// HM Land Registry's transaction unique identifier.
    pub transaction_id: String,
    /// In pounds.
    pub price: u64,
    #[serde(with = "iso_date")]
    pub date: Date,
    pub property_type: PropertyType,
    pub tenure: Tenure,
    pub new_build: bool,
    pub category: SaleCategory,
    pub address: SaleAddress,
}

/// A sale's address, as Price Paid Data records it. Royal Mail PAF data,
/// processed against OS `AddressBase`: see the module docs on the licence.
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct SaleAddress {
    /// Primary addressable object name: the house number or name, e.g. `12`,
    /// `ROSE COTTAGE` or `BRIDGE HOUSE, 2`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub paon: Option<String>,
    /// Secondary addressable object name: the flat, e.g. `FLAT 2`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub saon: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub street: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub locality: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub town: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub district: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub county: Option<String>,
}

impl SaleAddress {
    /// The address on one line: flat, house, street, e.g.
    /// `FLAT 2, 12 HIGH STREET`.
    pub fn one_line(&self) -> String {
        let building = [&self.paon, &self.street]
            .into_iter()
            .flatten()
            .map(String::as_str)
            .collect::<Vec<_>>()
            .join(" ");
        [self.saon.clone().unwrap_or_default(), building]
            .into_iter()
            .filter(|part| !part.is_empty())
            .collect::<Vec<_>>()
            .join(", ")
    }
}

/// The kind of property, as Price Paid Data classes it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum PropertyType {
    Detached,
    SemiDetached,
    Terraced,
    FlatMaisonette,
    /// `other-property-type`: category B only.
    Other,
    /// Absent, or a value this service does not know.
    Unknown,
}

impl PropertyType {
    fn from_uri(uri: Option<&str>) -> Self {
        match uri.and_then(|uri| uri.strip_prefix(COMMON)) {
            Some("detached") => Self::Detached,
            Some("semi-detached") => Self::SemiDetached,
            Some("terraced") => Self::Terraced,
            Some("flat-maisonette") => Self::FlatMaisonette,
            Some("otherPropertyType" | "other-property-type") => Self::Other,
            _ => Self::Unknown,
        }
    }

    /// e.g. "flat or maisonette"; empty for [`Unknown`](Self::Unknown).
    pub fn describe(self) -> &'static str {
        match self {
            Self::Detached => "detached house",
            Self::SemiDetached => "semi-detached house",
            Self::Terraced => "terraced house",
            Self::FlatMaisonette => "flat or maisonette",
            Self::Other => "other property type",
            Self::Unknown => "",
        }
    }
}

/// Freehold or leasehold (the "duration" field).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum Tenure {
    Freehold,
    Leasehold,
    Unknown,
}

impl Tenure {
    fn from_uri(uri: Option<&str>) -> Self {
        match uri.and_then(|uri| uri.strip_prefix(COMMON)) {
            Some("freehold") => Self::Freehold,
            Some("leasehold") => Self::Leasehold,
            _ => Self::Unknown,
        }
    }
}

/// Category A (a standard sale at full market value) or B (additional: a
/// repossession, a buy-to-let identified by its mortgage, a sale to a
/// company, ...). Category B is recorded from October 2013.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum SaleCategory {
    A,
    B,
    Unknown,
}

impl SaleCategory {
    fn from_uri(uri: Option<&str>) -> Self {
        match uri.and_then(|uri| uri.strip_prefix(PPI)) {
            Some("standardPricePaidTransaction") => Self::A,
            Some("additionalPricePaidTransaction") => Self::B,
            _ => Self::Unknown,
        }
    }
}

/// Which field a row lacks or has unreadable. No row's text goes in it: rows hold
/// addresses.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum BadRow {
    TransactionId,
    Price,
    Date,
}

impl SparqlResults {
    /// The rows, read into sales in the order the endpoint sent them (newest
    /// first). A row that cannot be read is skipped and counted. A
    /// transaction seen twice (an address with two values for one field
    /// makes two rows) is kept once, as first sent.
    pub(super) fn into_sales(self) -> (Vec<Sale>, u32, usize) {
        let rows = self.results.bindings.len();
        let mut seen = HashSet::new();
        let mut sales = Vec::with_capacity(rows);
        let mut skipped = 0;
        for (index, row) in self.results.bindings.iter().enumerate() {
            match sale(row) {
                Ok(sale) => {
                    if seen.insert(sale.transaction_id.clone()) {
                        sales.push(sale);
                    }
                }
                Err(why) => {
                    skipped += 1;
                    tracing::warn!(
                        index,
                        ?why,
                        "skipped a Price Paid row that could not be read"
                    );
                }
            }
        }
        (sales, skipped, rows)
    }
}

/// A term's `value`, trimmed; `None` if absent or blank.
fn text(row: &Map<String, Value>, name: &str) -> Option<String> {
    row.get(name)?
        .get("value")?
        .as_str()
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .map(str::to_owned)
}

fn sale(row: &Map<String, Value>) -> Result<Sale, BadRow> {
    let transaction_id = text(row, "id").ok_or(BadRow::TransactionId)?;
    let price = text(row, "price")
        .and_then(|p| p.parse::<u64>().ok())
        .ok_or(BadRow::Price)?;
    let date = text(row, "date")
        .and_then(|d| Date::parse(&d, &time::format_description::well_known::Iso8601::DATE).ok())
        .ok_or(BadRow::Date)?;
    Ok(Sale {
        transaction_id,
        price,
        date,
        property_type: PropertyType::from_uri(text(row, "type").as_deref()),
        tenure: Tenure::from_uri(text(row, "estate").as_deref()),
        new_build: text(row, "new").is_some_and(|n| n == "true" || n == "1"),
        category: SaleCategory::from_uri(text(row, "category").as_deref()),
        address: SaleAddress {
            paon: text(row, "paon"),
            saon: text(row, "saon"),
            street: text(row, "street"),
            locality: text(row, "locality"),
            town: text(row, "town"),
            district: text(row, "district"),
            county: text(row, "county"),
        },
    })
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use time::macros::date;

    use super::*;

    fn term(value: &str) -> Value {
        json!({ "type": "literal", "value": value })
    }

    fn uri(value: &str) -> Value {
        json!({ "type": "uri", "value": value })
    }

    fn row(id: &str, price: &str, date: &str) -> Value {
        json!({
            "id": term(id),
            "price": { "type": "literal", "datatype": "http://www.w3.org/2001/XMLSchema#integer", "value": price },
            "date": { "type": "literal", "datatype": "http://www.w3.org/2001/XMLSchema#date", "value": date },
            "type": uri("http://landregistry.data.gov.uk/def/common/flat-maisonette"),
            "estate": uri("http://landregistry.data.gov.uk/def/common/leasehold"),
            "new": { "type": "literal", "datatype": "http://www.w3.org/2001/XMLSchema#boolean", "value": "false" },
            "category": uri("http://landregistry.data.gov.uk/def/ppi/additionalPricePaidTransaction"),
            "paon": term("12"),
            "saon": term("FLAT 2"),
            "street": term("HIGH STREET"),
        })
    }

    fn results(rows: &[Value]) -> SparqlResults {
        serde_json::from_value(json!({
            "head": { "vars": [] },
            "results": { "bindings": rows },
        }))
        .unwrap()
    }

    #[test]
    fn a_row_is_read() {
        let (sales, skipped, rows) = results(&[row("T1", "150000", "2024-04-26")]).into_sales();
        assert_eq!((skipped, rows), (0, 1));
        let sale = &sales[0];
        assert_eq!(sale.price, 150_000);
        assert_eq!(sale.date, date!(2024 - 04 - 26));
        assert_eq!(sale.property_type, PropertyType::FlatMaisonette);
        assert_eq!(sale.tenure, Tenure::Leasehold);
        assert!(!sale.new_build);
        assert_eq!(sale.category, SaleCategory::B);
        assert_eq!(sale.address.one_line(), "FLAT 2, 12 HIGH STREET");
    }

    #[test]
    fn unreadable_rows_are_skipped_and_counted_and_duplicates_kept_once() {
        let mut no_price = row("T2", "x", "2024-01-01");
        no_price["price"]["value"] = json!("");
        let (sales, skipped, rows) = results(&[
            row("T1", "150000", "2024-04-26"),
            row("T1", "150000", "2024-04-26"),
            no_price,
            row("T3", "1", "26/04/2024"),
        ])
        .into_sales();
        assert_eq!(rows, 4);
        assert_eq!(skipped, 2);
        assert_eq!(sales.len(), 1);
    }

    #[test]
    fn unknown_terms_are_unknown_not_errors() {
        let mut odd = row("T1", "1", "2020-01-01");
        odd["type"] = uri("http://example.com/castle");
        odd.as_object_mut().unwrap().remove("estate");
        odd["category"] = term("C");
        let (sales, ..) = results(&[odd]).into_sales();
        assert_eq!(sales[0].property_type, PropertyType::Unknown);
        assert_eq!(sales[0].tenure, Tenure::Unknown);
        assert_eq!(sales[0].category, SaleCategory::Unknown);
    }

    #[test]
    fn the_cached_form_round_trips() {
        let (sales, ..) = results(&[row("T1", "150000", "2024-04-26")]).into_sales();
        let sales = Sales {
            sales,
            truncated: false,
            skipped: 0,
        };
        let back: Sales = serde_json::from_value(serde_json::to_value(&sales).unwrap()).unwrap();
        assert_eq!(back, sales);
    }
}
