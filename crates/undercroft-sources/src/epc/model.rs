//! The EPC API's payloads, and the types handed to the rest of the service.
//!
//! # Two layers, on purpose
//!
//! The `Raw…` types are what the API sends. They are what the cache stores
//! (with the address in it, for no longer than [`TTL`](super::TTL)), and they
//! never leave this module.
//!
//! The public types are built from them on every read. The licence and UK
//! GDPR make the address fields special (see [`Address`]), so they are held
//! only by [`Address`], which has no `Serialize`, no `Display` and a `Debug`
//! that hides them. A later PR cannot put one in a card, a response or a log
//! line without writing out, in its own code, which part of it it means to
//! show.

use std::cmp::Reverse;
use std::collections::BTreeMap;
use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Deserializer, Serialize, Serializer};
use time::Date;
use undercroft_core::Uprn;

time::serde::format_description!(iso_date, Date, "[year]-[month]-[day]");

// -- Identifiers ------------------------------------------------------------

/// A certificate's number, e.g. `2529-9973-2310-7703-1683`: five groups of
/// four digits. It replaced `LMK_KEY` in March 2026, and the old keys cannot be
/// mapped to it.
///
/// Checked on the way in, so that a caller's text can never reach the query
/// string or a cache key unvetted.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct CertificateNumber(String);

/// The input is not a certificate number.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error(
    "not a certificate number (expected five groups of four digits, like 0000-0000-0000-0000-0000)"
)]
pub struct InvalidCertificateNumber;

impl CertificateNumber {
    /// The number as the API writes it.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl FromStr for CertificateNumber {
    type Err = InvalidCertificateNumber;

    fn from_str(input: &str) -> Result<Self, Self::Err> {
        let input = input.trim();
        let groups: Vec<&str> = input.split('-').collect();
        let shape_ok = groups.len() == 5
            && groups
                .iter()
                .all(|g| g.len() == 4 && g.bytes().all(|b| b.is_ascii_digit()));
        if shape_ok {
            Ok(Self(input.to_owned()))
        } else {
            Err(InvalidCertificateNumber)
        }
    }
}

impl fmt::Display for CertificateNumber {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl Serialize for CertificateNumber {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.0)
    }
}

impl<'de> Deserialize<'de> for CertificateNumber {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        String::deserialize(deserializer)?
            .parse()
            .map_err(serde::de::Error::custom)
    }
}

// -- Bands, UPRN provenance -------------------------------------------------

/// An energy efficiency band, `A` (best) to `G`. The old rating, which stays
/// next to the new metrics when EPC reform arrives (second half of 2027), so
/// any new metric belongs in a field of its own, not in here.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum EnergyBand {
    A,
    B,
    C,
    D,
    E,
    F,
    G,
}

impl EnergyBand {
    /// The band for `letter`, in either case.
    pub fn parse(letter: &str) -> Option<Self> {
        Some(match letter.trim().to_ascii_uppercase().as_str() {
            "A" => Self::A,
            "B" => Self::B,
            "C" => Self::C,
            "D" => Self::D,
            "E" => Self::E,
            "F" => Self::F,
            "G" => Self::G,
            _ => return None,
        })
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::A => "A",
            Self::B => "B",
            Self::C => "C",
            Self::D => "D",
            Self::E => "E",
            Self::F => "F",
            Self::G => "G",
        }
    }
}

impl fmt::Display for EnergyBand {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Where a certificate's UPRN came from (`uprn_source`), which only the full
/// certificate says, not the search summary.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum UprnSource {
    /// `Energy Assessor`: the assessor entered it.
    EnergyAssessor,
    /// `Address Matched`: the register matched the address to a UPRN. It can
    /// change, and can be wrong for a neighbouring flat.
    AddressMatched,
    /// Blank: the certificate records no source (usually because it has no
    /// UPRN).
    NotRecorded,
    /// Any other text, kept as sent. Not trusted.
    Other(String),
}

impl UprnSource {
    fn parse(text: Option<&str>) -> Self {
        match text.map(str::trim) {
            None | Some("") => Self::NotRecorded,
            Some("Energy Assessor") => Self::EnergyAssessor,
            Some("Address Matched") => Self::AddressMatched,
            Some(other) => Self::Other(other.to_owned()),
        }
    }
}

/// How far to trust a certificate's UPRN as the identity of a property.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UprnConfidence {
    /// The assessor entered it.
    Assessor,
    /// Address-matched, or from a source we do not recognise: a lower
    /// confidence, never to be treated as definitive.
    Lower,
}

// -- The address ------------------------------------------------------------

/// A certificate's address and postcode.
///
/// # Licence and personal data
///
/// Everything else in a certificate is OGL. The address and postcode fields
/// are under an OS and Royal Mail notice that allows **energy-efficiency
/// related purposes only**, and the register's data is personal data under UK
/// GDPR, which makes this service a data controller. So:
///
/// - It is held only for the cache TTL ([`TTL`](super::TTL), at most the
///   cache's own 30-day ceiling for EPC). Never write one to a table, a file
///   or a fixture that outlives that.
/// - The address picker is the one place it is shown, so that someone can
///   choose their own property. Energy and fabric cards (3.4) must not
///   carry it.
/// - It has no `Serialize` or `Display`, and its `Debug` hides it, so nothing
///   logs or serialises it by accident. Read it through [`lines`](Self::lines),
///   [`post_town`](Self::post_town) and [`postcode`](Self::postcode), and only
///   where it is shown on purpose.
#[derive(Clone, PartialEq, Eq)]
pub struct Address {
    lines: Vec<String>,
    post_town: Option<String>,
    postcode: Option<String>,
}

impl Address {
    /// The non-empty address lines, in order (a flat, then a building, then a
    /// street, ...).
    pub fn lines(&self) -> &[String] {
        &self.lines
    }

    pub fn post_town(&self) -> Option<&str> {
        self.post_town.as_deref()
    }

    pub fn postcode(&self) -> Option<&str> {
        self.postcode.as_deref()
    }

    /// The address, lower-cased with runs of spaces collapsed, to tell
    /// whether two certificates are for the same address. Not for display.
    pub(super) fn identity(&self) -> String {
        let mut text = self.lines.join(" ");
        text.push(' ');
        text.push_str(self.postcode.as_deref().unwrap_or_default());
        text.split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .to_lowercase()
    }
}

impl fmt::Debug for Address {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Address(<hidden: licensed for energy-efficiency purposes only>)")
    }
}

fn non_empty(text: Option<String>) -> Option<String> {
    text.map(|t| t.trim().to_owned()).filter(|t| !t.is_empty())
}

fn address(
    lines: [Option<String>; 4],
    post_town: Option<String>,
    postcode: Option<String>,
) -> Address {
    Address {
        lines: lines.into_iter().filter_map(non_empty).collect(),
        post_town: non_empty(post_town),
        postcode: non_empty(postcode),
    }
}

// -- Search summaries -------------------------------------------------------

/// What `GET /api/domestic/search` sends and the cache stores. No coordinates.
#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct RawSummary {
    certificate_number: CertificateNumber,
    #[serde(default)]
    address_line1: Option<String>,
    #[serde(default)]
    address_line2: Option<String>,
    #[serde(default)]
    address_line3: Option<String>,
    #[serde(default)]
    address_line4: Option<String>,
    #[serde(default)]
    post_town: Option<String>,
    #[serde(default)]
    postcode: Option<String>,
    #[serde(default)]
    current_energy_efficiency_band: Option<String>,
    #[serde(with = "iso_date")]
    registration_date: Date,
    /// A number, or null when the assessor entered none and the register
    /// could not match one.
    #[serde(default)]
    uprn: Option<u64>,
    #[serde(default)]
    schema_type: Option<String>,
}

// The raw types hold the address, so they implement `Debug` by hand, without it.
impl fmt::Debug for RawSummary {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RawSummary")
            .field("certificate_number", &self.certificate_number)
            .finish_non_exhaustive()
    }
}

/// One certificate in a search result: a summary, with no fabric or heating
/// detail (fetch [`Certificate`] for that).
///
/// It has no `Serialize`: see [`Address`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CertificateSummary {
    pub certificate_number: CertificateNumber,
    pub address: Address,
    /// `None` if the register sent a band that is not `A` to `G`.
    pub band: Option<EnergyBand>,
    pub registration_date: Date,
    /// `None` when the certificate has no UPRN. A UPRN here may be
    /// address-matched, which only the full certificate says (see
    /// [`UprnSource`]).
    pub uprn: Option<Uprn>,
    /// e.g. `RdSAP-Schema-21.0.1`.
    pub schema_type: Option<String>,
}

impl From<RawSummary> for CertificateSummary {
    fn from(raw: RawSummary) -> Self {
        Self {
            certificate_number: raw.certificate_number,
            address: address(
                [
                    raw.address_line1,
                    raw.address_line2,
                    raw.address_line3,
                    raw.address_line4,
                ],
                raw.post_town,
                raw.postcode,
            ),
            band: raw
                .current_energy_efficiency_band
                .as_deref()
                .and_then(EnergyBand::parse),
            registration_date: raw.registration_date,
            // 0 and anything over 12 digits are not UPRNs.
            uprn: raw.uprn.and_then(|uprn| Uprn::new(uprn).ok()),
            schema_type: raw.schema_type,
        }
    }
}

/// Keeps the latest certificate for each property.
///
/// A property is its UPRN. A certificate with none is told from the others by
/// its address, so a property with several old certificates and no UPRN shows
/// once. "Latest" is the latest `registration_date`; on a tie, the higher
/// certificate number, so the choice never depends on the order the API
/// answered in.
///
/// The result is ordered by UPRN, then the UPRN-less by address.
///
/// This trusts the UPRN as the identity of a property, and it is not always
/// one: address-matched UPRNs can put two different flats under one number
/// (see `docs/SOURCES.md`).
#[must_use]
pub fn latest_per_uprn(summaries: Vec<CertificateSummary>) -> Vec<CertificateSummary> {
    #[derive(PartialEq, Eq, PartialOrd, Ord)]
    enum Property {
        Uprn(Uprn),
        Address(String),
    }
    let mut latest: BTreeMap<Property, CertificateSummary> = BTreeMap::new();
    for summary in summaries {
        let property = match summary.uprn {
            Some(uprn) => Property::Uprn(uprn),
            None => Property::Address(summary.address.identity()),
        };
        let newer = |kept: &CertificateSummary| {
            (summary.registration_date, &summary.certificate_number)
                > (kept.registration_date, &kept.certificate_number)
        };
        match latest.get(&property) {
            Some(kept) if !newer(kept) => {}
            _ => {
                latest.insert(property, summary);
            }
        }
    }
    latest.into_values().collect()
}

/// Keeps the latest certificate for each address: like [`latest_per_uprn`],
/// but two addresses under one UPRN stay apart.
///
/// This is the list to pick a property from. Address-matched UPRNs can put
/// two flats under one number, and collapsing by UPRN would hide one of
/// them, so here a property is its UPRN *and* its address. "Latest" and the
/// tie-break are as in [`latest_per_uprn`].
///
/// A certificate without a UPRN is the same property as one with a UPRN at
/// the same address (the register gave one certificate a UPRN and not the
/// other), so the address shows once, with whichever is newer: the newest
/// certificate without a UPRN replaces the address's certificates with one
/// only when it is newer than all of them.
///
/// Ordered by UPRN (the UPRN-less last), then by address.
#[must_use]
pub fn latest_per_address(summaries: Vec<CertificateSummary>) -> Vec<CertificateSummary> {
    let newer = |a: &CertificateSummary, b: &CertificateSummary| {
        (a.registration_date, &a.certificate_number) > (b.registration_date, &b.certificate_number)
    };
    // `None` sorts first; the UPRN-less are put last below.
    let mut latest: BTreeMap<(bool, Option<Uprn>, String), CertificateSummary> = BTreeMap::new();
    for summary in summaries {
        let key = (
            summary.uprn.is_none(),
            summary.uprn,
            summary.address.identity(),
        );
        match latest.get(&key) {
            Some(kept) if !newer(&summary, kept) => {}
            _ => {
                latest.insert(key, summary);
            }
        }
    }

    // The newest certificate with a UPRN at each address.
    let mut with_uprn: BTreeMap<String, &CertificateSummary> = BTreeMap::new();
    for ((_, uprn, identity), summary) in &latest {
        if uprn.is_some()
            && with_uprn
                .get(identity)
                .is_none_or(|kept| newer(summary, kept))
        {
            with_uprn.insert(identity.clone(), summary);
        }
    }
    let superseded: Vec<(bool, Option<Uprn>, String)> = latest
        .iter()
        .filter_map(|((_, uprn, identity), summary)| {
            let other = with_uprn.get(identity)?;
            match uprn {
                // Without a UPRN, and older: the address is listed with one.
                None if !newer(summary, other) => Some(vec![(true, None, identity.clone())]),
                // Without a UPRN, and newest: it replaces those with one.
                None => Some(
                    latest
                        .keys()
                        .filter(|(_, u, i)| u.is_some() && i == identity)
                        .cloned()
                        .collect(),
                ),
                Some(_) => None,
            }
        })
        .flatten()
        .collect();
    for key in superseded {
        latest.remove(&key);
    }
    latest.into_values().collect()
}

/// The order the search results are most useful in: newest first.
fn newest_first(summaries: &mut [CertificateSummary]) {
    // Newest date first and, on the same day, the higher number first: the
    // certificate `latest_per_uprn` and `latest_per_address` would pick.
    summaries.sort_by_key(|s| {
        (
            Reverse(s.registration_date),
            Reverse(s.certificate_number.clone()),
        )
    });
}

/// The paging block of a search. Both fields matter: the total says how many
/// records there are, so that a listing that ends early is noticed.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Pagination {
    pub total_records: u64,
    #[serde(default)]
    pub next_page: Option<u32>,
}

/// `{ "data": [...], "pagination": {...} }`. The records are decoded one by
/// one, so that one the client cannot read is skipped, not the whole search.
#[derive(Debug, Deserialize)]
pub(super) struct SearchPage {
    pub data: Vec<serde_json::Value>,
    pub pagination: Pagination,
}

/// A whole search, as the cache stores it.
#[derive(Clone, Serialize, Deserialize)]
pub(super) struct RawSearch {
    pub found: Vec<RawSummary>,
    /// Records the client could not read and left out.
    pub skipped: u32,
}

/// The certificates a search found, newest first.
///
/// It has no `Serialize`: see [`Address`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchResults {
    pub certificates: Vec<CertificateSummary>,
    /// Records the register listed that the client could not read and so left
    /// out (each is logged). When this is not zero, `certificates` is **not**
    /// everything the register has: a caller that would show "no certificate"
    /// or the latest one must say so.
    pub skipped: u32,
}

impl From<RawSearch> for SearchResults {
    fn from(raw: RawSearch) -> Self {
        let mut certificates: Vec<CertificateSummary> =
            raw.found.into_iter().map(Into::into).collect();
        newest_first(&mut certificates);
        Self {
            certificates,
            skipped: raw.skipped,
        }
    }
}

// -- Full certificates ------------------------------------------------------

/// What `GET /api/certificate` sends and the cache stores: only the fields we
/// read, not the whole document (a certificate is about 6 kB and mostly SAP
/// calculation inputs). Later PRs add what they need, and nothing about
/// the occupants or the assessor is kept.
#[derive(Clone, Serialize, Deserialize)]
pub(super) struct RawCertificate {
    #[serde(default)]
    uprn: Option<u64>,
    #[serde(default)]
    uprn_source: Option<String>,
    #[serde(default)]
    address_line_1: Option<String>,
    #[serde(default)]
    address_line_2: Option<String>,
    #[serde(default)]
    address_line_3: Option<String>,
    #[serde(default)]
    address_line_4: Option<String>,
    #[serde(default)]
    post_town: Option<String>,
    #[serde(default)]
    postcode: Option<String>,
    #[serde(default)]
    current_energy_efficiency_band: Option<String>,
    #[serde(default)]
    potential_energy_efficiency_band: Option<String>,
    #[serde(default)]
    energy_rating_current: Option<u16>,
    #[serde(default)]
    energy_rating_potential: Option<u16>,
    /// Square metres. Whole numbers or fractions, and absent on some old ones.
    #[serde(default)]
    total_floor_area: Option<f64>,
    /// Every certificate has one, so a document without it is not a
    /// certificate (an error body, say) and fails to decode.
    #[serde(with = "iso_date")]
    registration_date: Date,
    #[serde(default)]
    assessment_type: Option<String>,
    #[serde(default)]
    schema_type: Option<String>,
    #[serde(default)]
    country_code: Option<String>,
    #[serde(default, deserialize_with = "opt_text")]
    dwelling_type: Option<String>,
    #[serde(default)]
    walls: Vec<Element>,
    #[serde(default)]
    roofs: Vec<Element>,
    #[serde(default)]
    floors: Vec<Element>,
    /// Missing or null on some old certificates.
    #[serde(default)]
    window: Option<Element>,
    #[serde(default)]
    main_heating: Vec<Element>,
    #[serde(default)]
    hot_water: Option<Element>,
}

impl fmt::Debug for RawCertificate {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RawCertificate").finish_non_exhaustive()
    }
}

/// `{ "data": { ... } }`.
#[derive(Debug, Deserialize)]
pub(super) struct CertificatePage {
    pub data: RawCertificate,
}

/// The assessor's description of one part of the building, with the register's
/// two ratings for it: 1 (very poor) to 5 (very good), and 0 when not
/// applicable.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Element {
    #[serde(deserialize_with = "text")]
    pub description: String,
    #[serde(default)]
    pub energy_efficiency_rating: Option<u8>,
    #[serde(default)]
    pub environmental_efficiency_rating: Option<u8>,
}

/// Descriptive text, which the API sends as a plain string on most certificates
/// and as `{ "value": "...", "language": "1" }` on others.
#[derive(Deserialize)]
#[serde(untagged)]
enum Text {
    Plain(String),
    Localised { value: String },
}

impl From<Text> for String {
    fn from(text: Text) -> Self {
        match text {
            Text::Plain(text) | Text::Localised { value: text } => text,
        }
    }
}

fn text<'de, D: Deserializer<'de>>(deserializer: D) -> Result<String, D::Error> {
    Text::deserialize(deserializer).map(String::from)
}

fn opt_text<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<String>, D::Error> {
    Option::<Text>::deserialize(deserializer).map(|text| text.map(String::from))
}

/// A full certificate: the fabric, heating and ratings behind a summary.
///
/// It has no `Serialize`: see [`Address`]. Everything but the address is OGL.
#[derive(Debug, Clone, PartialEq)]
pub struct Certificate {
    pub certificate_number: CertificateNumber,
    pub address: Address,
    pub uprn: Option<Uprn>,
    pub uprn_source: UprnSource,
    pub band: Option<EnergyBand>,
    pub potential_band: Option<EnergyBand>,
    /// The SAP points behind the band, `1..=100` (and over 100 for a
    /// net-exporting home).
    pub rating: Option<u16>,
    pub potential_rating: Option<u16>,
    /// Square metres.
    pub total_floor_area: Option<f64>,
    pub registration_date: Date,
    /// `RdSAP` or `SAP`.
    pub assessment_type: Option<String>,
    pub schema_type: Option<String>,
    /// `ENG`, or `EAW` for England and Wales together.
    pub country_code: Option<String>,
    /// e.g. `Mid-floor flat`.
    pub dwelling_type: Option<String>,
    pub walls: Vec<Element>,
    pub roofs: Vec<Element>,
    pub floors: Vec<Element>,
    pub window: Option<Element>,
    pub main_heating: Vec<Element>,
    pub hot_water: Option<Element>,
}

impl Certificate {
    pub(super) fn new(number: CertificateNumber, raw: RawCertificate) -> Self {
        let band = |b: &Option<String>| b.as_deref().and_then(EnergyBand::parse);
        Self {
            band: band(&raw.current_energy_efficiency_band),
            potential_band: band(&raw.potential_energy_efficiency_band),
            certificate_number: number,
            address: address(
                [
                    raw.address_line_1,
                    raw.address_line_2,
                    raw.address_line_3,
                    raw.address_line_4,
                ],
                raw.post_town,
                raw.postcode,
            ),
            uprn: raw.uprn.and_then(|uprn| Uprn::new(uprn).ok()),
            uprn_source: UprnSource::parse(raw.uprn_source.as_deref()),
            rating: raw.energy_rating_current,
            potential_rating: raw.energy_rating_potential,
            total_floor_area: raw.total_floor_area,
            registration_date: raw.registration_date,
            assessment_type: raw.assessment_type,
            schema_type: raw.schema_type,
            country_code: raw.country_code,
            dwelling_type: raw.dwelling_type,
            walls: raw.walls,
            roofs: raw.roofs,
            floors: raw.floors,
            window: raw.window,
            main_heating: raw.main_heating,
            hot_water: raw.hot_water,
        }
    }

    /// How far to trust [`uprn`](Self::uprn) as the identity of the property:
    /// `None` without a UPRN, [`Assessor`](UprnConfidence::Assessor) when the
    /// assessor entered it, and [`Lower`](UprnConfidence::Lower) for an
    /// address-matched one or any source we do not recognise.
    pub fn uprn_confidence(&self) -> Option<UprnConfidence> {
        self.uprn?;
        Some(match self.uprn_source {
            UprnSource::EnergyAssessor => UprnConfidence::Assessor,
            _ => UprnConfidence::Lower,
        })
    }
}

/// What the report source fetches for a property: the register's certificates
/// for its UPRN, and the full record of the latest.
///
/// It has no `Serialize`: see [`Address`].
#[derive(Debug, Clone, PartialEq)]
pub struct Property {
    /// Not empty.
    pub results: SearchResults,
    /// The full record of `results.certificates[0]`.
    pub detail: Detail,
}

/// The full record of the latest certificate.
#[derive(Debug, Clone, PartialEq)]
pub enum Detail {
    Read(Box<Certificate>),
    /// The register listed the certificate in the search but no longer has
    /// it (a certificate can be withdrawn between the two requests).
    NotFound,
    /// The request for it failed (or was refused by the rate limit, or timed
    /// out). The search still stands: the cards built from it say so.
    Failed(undercroft_core::UnavailableReason),
}

/// The body of an error: `{ "data": { "error": "..." } }`.
#[derive(Debug, Deserialize)]
pub(super) struct ErrorPage {
    pub data: ErrorBody,
}

#[derive(Debug, Deserialize)]
pub(super) struct ErrorBody {
    pub error: String,
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn summary(number: &str, uprn: Option<u64>, date: &str, line: &str) -> CertificateSummary {
        let raw: RawSummary = serde_json::from_value(json!({
            "certificateNumber": number,
            "addressLine1": line,
            "postcode": "ZZ1 1ZZ",
            "registrationDate": date,
            "uprn": uprn,
        }))
        .unwrap();
        raw.into()
    }

    #[test]
    fn a_search_lists_the_certificate_latest_per_uprn_would_keep_first() {
        let low = summary(
            "1111-1111-1111-1111-0001",
            Some(5),
            "2026-01-01",
            "1 A Street",
        );
        let high = summary(
            "1111-1111-1111-1111-0002",
            Some(5),
            "2026-01-01",
            "1 A Street",
        );
        let old = summary(
            "1111-1111-1111-1111-0009",
            Some(5),
            "2020-01-01",
            "1 A Street",
        );
        for order in [
            vec![&low, &high, &old],
            vec![&old, &high, &low],
            vec![&high, &old, &low],
        ] {
            let raw: RawSearch = serde_json::from_value(json!({
                "found": order.iter().map(|s| json!({
                    "certificateNumber": s.certificate_number.as_str(),
                    "registrationDate": s.registration_date.to_string(),
                    "uprn": 5,
                })).collect::<Vec<_>>(),
                "skipped": 0,
            }))
            .unwrap();
            let results = SearchResults::from(raw);
            let numbers: Vec<_> = results
                .certificates
                .iter()
                .map(|c| c.certificate_number.as_str())
                .collect();
            assert_eq!(
                numbers,
                [
                    "1111-1111-1111-1111-0002",
                    "1111-1111-1111-1111-0001",
                    "1111-1111-1111-1111-0009"
                ]
            );
            // The report takes the first; the picker's reduction agrees.
            assert_eq!(
                latest_per_uprn(results.certificates.clone()),
                vec![results.certificates[0].clone()]
            );
        }
    }

    #[test]
    fn the_newest_wins_and_a_tie_goes_to_the_higher_number_whatever_the_order() {
        let a = summary(
            "1111-1111-1111-1111-0001",
            Some(5),
            "2026-01-01",
            "1 A Street",
        );
        let b = summary(
            "1111-1111-1111-1111-0002",
            Some(5),
            "2026-01-01",
            "1 A Street",
        );
        let old = summary(
            "1111-1111-1111-1111-0009",
            Some(5),
            "2020-01-01",
            "1 A Street",
        );
        for order in [
            vec![a.clone(), b.clone(), old.clone()],
            vec![old.clone(), b.clone(), a.clone()],
            vec![b.clone(), old, a],
        ] {
            assert_eq!(latest_per_uprn(order), vec![b.clone()]);
        }
    }

    #[test]
    fn a_property_without_a_uprn_is_told_by_its_address() {
        let one = summary("1111-1111-1111-1111-0001", None, "2026-01-01", "Flat  1");
        let again = summary("1111-1111-1111-1111-0002", None, "2025-01-01", "flat 1");
        let other = summary("1111-1111-1111-1111-0003", None, "2024-01-01", "Flat 2");
        let latest = latest_per_uprn(vec![again, other.clone(), one.clone()]);
        assert_eq!(latest, [one, other]);
    }

    #[test]
    fn per_address_keeps_two_flats_under_one_uprn_apart() {
        let flat1 = summary("1111-1111-1111-1111-0001", Some(5), "2026-01-01", "Flat 1");
        let flat1_old = summary("1111-1111-1111-1111-0002", Some(5), "2020-01-01", "flat  1");
        let flat3 = summary("1111-1111-1111-1111-0003", Some(5), "2025-01-01", "Flat 3");
        let no_uprn = summary("1111-1111-1111-1111-0004", None, "2024-01-01", "Flat 5");
        let other = summary("1111-1111-1111-1111-0005", Some(9), "2024-01-01", "Flat 7");

        let latest = latest_per_address(vec![
            no_uprn.clone(),
            flat3.clone(),
            flat1_old,
            other.clone(),
            flat1.clone(),
        ]);

        assert_eq!(latest, [flat1, flat3, other, no_uprn]);
        // Collapsing by UPRN would have hidden Flat 3.
        assert_eq!(latest_per_uprn(latest.clone()).len(), latest.len() - 1);
    }

    #[test]
    fn per_address_lists_an_address_once_with_or_without_a_uprn() {
        // An old certificate without a UPRN, a newer one with: the newer.
        let old = summary("1111-1111-1111-1111-0001", None, "2014-01-01", "Flat 2");
        let new = summary("1111-1111-1111-1111-0002", Some(5), "2024-01-01", "flat 2");
        assert_eq!(
            latest_per_address(vec![old.clone(), new.clone()]),
            std::slice::from_ref(&new)
        );

        // The newest has no UPRN: it replaces the older ones with a UPRN.
        let newest = summary("1111-1111-1111-1111-0003", None, "2025-01-01", "Flat 2");
        let other_uprn = summary("1111-1111-1111-1111-0004", Some(6), "2020-01-01", "Flat 2");
        let flat3 = summary("1111-1111-1111-1111-0005", None, "2010-01-01", "Flat 3");
        assert_eq!(
            latest_per_address(vec![new, old, other_uprn, newest.clone(), flat3.clone()]),
            [newest, flat3]
        );
    }
}
