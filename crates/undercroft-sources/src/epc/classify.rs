//! The EPC card for a report at building precision: the latest certificate
//! registered for the property's UPRN.
//!
//! This only says which certificate there is. The catches drawn from it
//! (band against the rented-sector minimum, fabric, age) are roadmap 3.4's.
//! The card never carries the certificate's address: see [`Address`](super::Address).

use std::collections::HashSet;

use serde_json::{Map, Value, json};
use time::{Date, Month};
use undercroft_core::{CardId, CatchCard, Category, MatchType, Rating};
use undercroft_engine::Retrieval;

use super::{CertificateSummary, SearchResults};

/// The card's id, which its stand-in shares.
pub const CERTIFICATE_CARD: CardId = CardId::from_static("epc.certificate");

/// The card's title.
pub const CARD_TITLE: &str = "Energy Performance Certificate";

/// The card for the certificates the register lists under the property's
/// UPRN, newest first. `results` must not be empty: no certificate is "no
/// property match", never a `CLEAR` card.
pub fn certificate(results: &SearchResults, retrieval: &Retrieval) -> Option<CatchCard> {
    let latest = results.certificates.first()?;
    let provenance = retrieval
        .provenance(super::source_ref(), MatchType::UprnMatch)
        .with_data_as_of(latest.registration_date);

    let band = latest.band.map_or_else(
        || "with no energy band the register recognises".to_owned(),
        |band| format!("band {band}"),
    );
    let summary = format!(
        "The latest Energy Performance Certificate registered for this property's UPRN is {band}, \
         registered on {}.",
        long_date(latest.registration_date)
    );
    let mut card = CatchCard::rated(
        CERTIFICATE_CARD,
        Category::RunningCosts,
        Rating::Info,
        provenance,
        CARD_TITLE,
        summary,
    )
    .with_caveat(
        "The register matches many certificates to a UPRN from their address, and such a match \
         can be wrong (for example for a neighbouring flat). Check that the certificate's \
         address is this property's.",
    );

    let addresses = distinct_addresses(&results.certificates);
    if addresses > 1 {
        card = card.with_caveat(format!(
            "Certificates for {addresses} different addresses are registered under this UPRN, \
             so the latest of them may be for another dwelling."
        ));
    }
    if results.skipped > 0 {
        card = card.with_caveat(format!(
            "{} of the register's certificates for this UPRN could not be read, so a newer \
             certificate may exist.",
            results.skipped
        ));
    }
    Some(card.with_details(details(latest, results, addresses)))
}

fn details(
    latest: &CertificateSummary,
    results: &SearchResults,
    addresses: usize,
) -> Map<String, Value> {
    let mut details = Map::new();
    details.insert(
        "certificate_number".into(),
        json!(latest.certificate_number.as_str()),
    );
    details.insert(
        "band".into(),
        latest.band.map_or(Value::Null, |band| json!(band.as_str())),
    );
    details.insert(
        "registration_date".into(),
        json!(latest.registration_date.to_string()),
    );
    details.insert(
        "certificates_for_uprn".into(),
        json!(results.certificates.len()),
    );
    details.insert("addresses_for_uprn".into(), json!(addresses));
    if results.skipped > 0 {
        details.insert("skipped".into(), json!(results.skipped));
    }
    details
}

/// How many different addresses the certificates are for. More than one
/// under a single UPRN is the address-matching collision `SOURCES.md`
/// describes.
fn distinct_addresses(certificates: &[CertificateSummary]) -> usize {
    certificates
        .iter()
        .map(|c| c.address.identity())
        .collect::<HashSet<_>>()
        .len()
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
    use serde_json::json;
    use time::macros::date;

    use super::super::model::RawSearch;
    use super::*;

    fn results(found: &Value, skipped: u32) -> SearchResults {
        serde_json::from_value::<RawSearch>(json!({ "found": found, "skipped": skipped }))
            .unwrap()
            .into()
    }

    #[test]
    fn dates_are_written_out() {
        assert_eq!(long_date(date!(2019 - 05 - 05)), "5 May 2019");
        assert_eq!(long_date(date!(2026 - 12 - 31)), "31 December 2026");
    }

    #[test]
    fn no_certificate_is_no_card() {
        assert!(certificate(&results(&json!([]), 0), &Retrieval::live_now()).is_none());
    }

    #[test]
    fn a_band_the_register_does_not_recognise_is_said() {
        let found = json!([{
            "certificateNumber": "1111-1111-1111-1111-0001",
            "currentEnergyEfficiencyBand": "Z",
            "registrationDate": "2024-01-02",
            "uprn": 10_000_000_001_u64,
        }]);
        let card = certificate(&results(&found, 0), &Retrieval::live_now()).unwrap();
        assert!(
            card.summary().contains("no energy band"),
            "{}",
            card.summary()
        );
        assert_eq!(card.details().unwrap()["band"], Value::Null);
    }
}
