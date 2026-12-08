//! The cards drawn from the property's latest certificate: which certificate
//! it is (3.3), and the energy and fabric catches (3.4).
//!
//! | Card | Rating |
//! | --- | --- |
//! | `epc.certificate` | `INFO`; `AMBER` once the certificate is over 10 years old |
//! | `epc.rental-minimum` | the band against the EPC C minimum planned for private rentals from 1 October 2030 |
//! | `epc.solid-walls` | uninsulated solid walls: `RED` at band E/F/G, `AMBER` at D |
//! | `epc.fabric` | `INFO`: roof insulation, glazing, main heating fuel, floor area |
//!
//! Four cards rather than one per fact: the band findings and the solid-wall
//! finding each have a rule of their own and a rating that can differ, so they
//! are cards; roof, glazing, heating and floor area have no rule, so they share
//! one summary card with the detail in `details`.
//!
//! # Not knowing is not good news
//!
//! None of these cards is ever `CLEAR`. They are built from one certificate
//! that may be old, may be for a neighbouring dwelling, and describes its
//! fabric in free text that is sometimes unreadable. So:
//!
//! - what cannot be read is said so (`could not tell`), never read as "no
//!   problem" (see [`fabric`](super::fabric));
//! - a certificate whose full record could not be read, or is for another
//!   UPRN, still gets all four cards, with the energy and fabric ones saying
//!   they could not be checked;
//! - the doubts about *which property* the certificate is for (an
//!   address-matched UPRN, several addresses under one UPRN, unreadable
//!   records) and about its age go on every card, not only the first.
//!
//! The cards never carry the certificate's address: see
//! [`Address`](super::Address).
//!
//! # Room for the reformed EPC
//!
//! EPC reform adds four headline metrics (energy cost, fabric performance,
//! heating system, smart readiness) next to the old band, and GOV.UK says the
//! planned minimum will be set on them. Today's band is therefore kept under
//! `legacy_rating` in `details`, and the standard under `standard.basis`
//! (`energy_efficiency_band`). The new metrics belong beside `legacy_rating`
//! as keys of their own, with a new `basis`; nothing here reads a number out
//! of the band's place.

use std::collections::HashSet;
use std::fmt::Write;

use serde_json::{Map, Value, json};
use time::{Date, Month};
use undercroft_core::{CardId, CatchCard, Category, MatchType, Rating, UnavailableReason, Uprn};
use undercroft_engine::Retrieval;

use super::fabric::{self, Fuel, Glazing, Insulation, Roof, SolidWalls, Wall};
use super::{Certificate, CertificateSummary, Detail, EnergyBand, SearchResults, UprnConfidence};

/// The card for which certificate this is, which its stand-in shares.
pub const CERTIFICATE_CARD: CardId = CardId::from_static("epc.certificate");

/// The band against the planned private-rental minimum.
pub const RENTAL_MINIMUM_CARD: CardId = CardId::from_static("epc.rental-minimum");

/// Uninsulated solid walls.
pub const SOLID_WALLS_CARD: CardId = CardId::from_static("epc.solid-walls");

/// Roof, glazing, heating fuel and floor area.
pub const FABRIC_CARD: CardId = CardId::from_static("epc.fabric");

/// The certificate card's title.
pub const CARD_TITLE: &str = "Energy Performance Certificate";

const RENTAL_TITLE: &str = "Private rental energy minimum";
const SOLID_WALLS_TITLE: &str = "Solid wall insulation";
const FABRIC_TITLE: &str = "Roof, glazing, heating and floor area";

/// How long a certificate is valid.
const VALID_YEARS: i32 = 10;

/// The lowest band the planned minimum is set at.
const MINIMUM_BAND: EnergyBand = EnergyBand::C;

/// The lowest band that is legal to let today (`MEES`, in force since 2018,
/// with exemptions). GOV.UK's landlord guidance, updated 5 May 2026, still
/// says E and a £3,500 cap.
const CURRENT_MINIMUM_BAND: EnergyBand = EnergyBand::E;

/// The planned minimum's date, for every tenancy.
const MINIMUM_FROM: Date = time::macros::date!(2030 - 10 - 01);

/// A certificate showing C or better on the current rating, registered before
/// this, is treated as meeting the planned minimum until it expires.
const TRANSITION_UNTIL: Date = time::macros::date!(2029 - 10 - 01);

/// What the planned minimum is and where it comes from. On the card as
/// `standard`, and the card's wording follows it.
const POLICY: &str = "The UK Government has said that privately rented homes in England and Wales \
    must reach EPC C from 1 October 2030, for all tenancies, with landlords' spending capped at \
    £10,000 per property (GOV.UK, \"Improving the energy performance of privately rented homes: \
    government response\", 21 January 2026). It is not yet law: it is subject to parliamentary \
    approval, and the test is expected to use the reformed EPC metrics rather than today's band.";

/// Where [`POLICY`] is published.
const POLICY_URL: &str = "https://www.gov.uk/government/consultations/improving-the-energy-performance-of-privately-rented-homes-2025-update/outcome/improving-the-energy-performance-of-privately-rented-homes-government-response-html";

/// The cards for the latest certificate in `results`. `detail` is its full
/// record, as fetched. `requested` is the UPRN the report is for, which the
/// full record must agree with. `today` is when the report is made, for the
/// certificate's age.
///
/// `results` must not be empty: no certificate is "no property match", never
/// a `CLEAR` card.
pub fn cards(
    results: &SearchResults,
    detail: &Detail,
    requested: Option<Uprn>,
    retrieval: &Retrieval,
    today: Date,
) -> Vec<CatchCard> {
    let Some(latest) = results.certificates.first() else {
        return Vec::new();
    };
    let evidence = Evidence::new(results, latest, detail, requested, today);
    vec![
        certificate_card(&evidence, results, retrieval),
        rental_minimum(&evidence, retrieval),
        solid_walls(&evidence, retrieval),
        fabric_card(&evidence, retrieval),
    ]
}

// -- Evidence ---------------------------------------------------------------

/// Why the full certificate cannot be used.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Gap {
    /// The register no longer has it, though the search listed it.
    NotFound,
    /// It is for a different UPRN than the report's.
    OtherUprn,
    /// The register would not give it: the request failed.
    Failed(UnavailableReason),
}

impl Gap {
    fn sentence(self) -> String {
        match self {
            Self::NotFound => {
                "The full certificate could not be read from the register, so its energy and \
                 fabric details are not available."
                    .to_owned()
            }
            Self::OtherUprn => {
                "The full certificate is for a different UPRN than this property's, so its \
                 energy and fabric details are not used."
                    .to_owned()
            }
            Self::Failed(reason) => {
                let why = match reason {
                    UnavailableReason::Timeout => "timed out",
                    UnavailableReason::RateLimited => "was refused by a rate limit",
                    _ => "failed",
                };
                format!(
                    "The request for the full certificate {why}, so its energy and fabric \
                     details are not available. Try again later."
                )
            }
        }
    }
}

/// What the cards are drawn from, with the doubts that go on all of them.
struct Evidence<'a> {
    latest: &'a CertificateSummary,
    /// `Err` when the full certificate cannot be used.
    certificate: Result<&'a Certificate, Gap>,
    band: Option<EnergyBand>,
    expires: Date,
    expired: bool,
    /// How many different addresses the register lists under the UPRN.
    addresses: usize,
    skipped: u32,
    /// The UPRN on the certificate is not the assessor's.
    uprn_doubt: bool,
}

impl<'a> Evidence<'a> {
    fn new(
        results: &SearchResults,
        latest: &'a CertificateSummary,
        detail: &'a Detail,
        requested: Option<Uprn>,
        today: Date,
    ) -> Self {
        let certificate = match detail {
            Detail::NotFound => Err(Gap::NotFound),
            Detail::Failed(reason) => Err(Gap::Failed(*reason)),
            Detail::Read(certificate) => match (certificate.uprn, requested) {
                (Some(on_certificate), Some(wanted)) if on_certificate != wanted => {
                    Err(Gap::OtherUprn)
                }
                _ => Ok(&**certificate),
            },
        };
        let band = match certificate {
            Ok(certificate) => certificate.band,
            Err(_) => latest.band,
        };
        let expires = expiry(latest.registration_date);
        Self {
            latest,
            certificate,
            band,
            expires,
            expired: today > expires,
            addresses: distinct_addresses(&results.certificates),
            skipped: results.skipped,
            uprn_doubt: match certificate {
                Ok(certificate) => certificate.uprn_confidence() != Some(UprnConfidence::Assessor),
                Err(_) => false,
            },
        }
    }

    /// The doubts about which property this is and how old the certificate
    /// is. They are on every card from the certificate.
    fn caveats(&self) -> Vec<String> {
        let mut caveats = Vec::new();
        if self.addresses > 1 {
            caveats.push(format!(
                "Certificates for {} different addresses are registered under this UPRN, so the \
                 latest of them may be for another dwelling.",
                self.addresses
            ));
        }
        if self.skipped > 0 {
            caveats.push(format!(
                "{} of the register's certificates for this UPRN could not be read, so a newer \
                 certificate may exist.",
                self.skipped
            ));
        }
        if self.uprn_doubt {
            caveats.push(
                "The register matched this certificate to the UPRN from its address (the assessor \
                 did not enter it), which can be wrong for a neighbouring flat or house."
                    .to_owned(),
            );
        }
        if self.expired {
            caveats.push(format!(
                "This certificate was registered on {}, more than {VALID_YEARS} years ago, so it \
                 has expired and may not reflect the property's current state.",
                long_date(self.latest.registration_date)
            ));
        }
        caveats
    }

    fn provenance(&self, retrieval: &Retrieval) -> undercroft_core::Provenance {
        retrieval
            .provenance(super::source_ref(), MatchType::UprnMatch)
            .with_data_as_of(self.latest.registration_date)
    }

    fn card(
        &self,
        id: CardId,
        rating: Rating,
        title: &str,
        summary: String,
        retrieval: &Retrieval,
    ) -> CatchCard {
        let mut card = CatchCard::rated(
            id,
            Category::RunningCosts,
            rating,
            self.provenance(retrieval),
            title,
            summary,
        );
        for caveat in self.caveats() {
            card = card.with_caveat(caveat);
        }
        if let Err(gap) = self.certificate {
            card = card.with_caveat(gap.sentence());
        }
        card
    }

    fn identity(&self) -> Map<String, Value> {
        let mut details = Map::new();
        details.insert(
            "certificate_number".into(),
            json!(self.latest.certificate_number.as_str()),
        );
        details.insert(
            "registration_date".into(),
            json!(self.latest.registration_date.to_string()),
        );
        details.insert("valid_until".into(), json!(self.expires.to_string()));
        details.insert("expired".into(), json!(self.expired));
        details
    }
}

/// The last day a certificate registered on `registered` is valid.
fn expiry(registered: Date) -> Date {
    let year = registered.year() + VALID_YEARS;
    // 29 February has no ten-year-later twin unless the year is a leap year.
    registered
        .replace_year(year)
        .or_else(|_| {
            registered
                .replace_day(28)
                .and_then(|d| d.replace_year(year))
        })
        .unwrap_or(registered)
}

fn at_least_amber(rating: Rating) -> Rating {
    match rating {
        Rating::Info | Rating::Clear => Rating::Amber,
        other => other,
    }
}

// -- epc.certificate --------------------------------------------------------

fn certificate_card(
    evidence: &Evidence<'_>,
    results: &SearchResults,
    retrieval: &Retrieval,
) -> CatchCard {
    let latest = evidence.latest;
    let band = evidence.band.map_or_else(
        || "with no energy band the register recognises".to_owned(),
        |band| format!("band {band}"),
    );
    let mut summary = format!(
        "The latest Energy Performance Certificate registered for this property's UPRN is {band}, \
         registered on {}.",
        long_date(latest.registration_date)
    );
    let rating = if evidence.expired {
        summary.push_str(
            " Certificates are valid for 10 years: this one has expired and may not reflect the \
             property's current state.",
        );
        Rating::Amber
    } else {
        Rating::Info
    };

    // The generic doubt about address matching goes first, as it did in 3.3.
    let mut card = CatchCard::rated(
        CERTIFICATE_CARD,
        Category::RunningCosts,
        rating,
        evidence.provenance(retrieval),
        CARD_TITLE,
        summary,
    )
    .with_caveat(
        "The register matches many certificates to a UPRN from their address, and such a match \
         can be wrong (for example for a neighbouring flat). Check that the certificate's \
         address is this property's.",
    );
    for caveat in evidence.caveats() {
        card = card.with_caveat(caveat);
    }
    if let Err(gap) = evidence.certificate {
        card = card.with_caveat(gap.sentence());
    }

    let mut details = evidence.identity();
    details.insert(
        "band".into(),
        evidence
            .band
            .map_or(Value::Null, |band| json!(band.as_str())),
    );
    details.insert(
        "certificates_for_uprn".into(),
        json!(results.certificates.len()),
    );
    details.insert("addresses_for_uprn".into(), json!(evidence.addresses));
    if results.skipped > 0 {
        details.insert("skipped".into(), json!(results.skipped));
    }
    card.with_details(details)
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

// -- epc.rental-minimum -----------------------------------------------------

/// The rating and wording for a band against the planned minimum.
fn rental_finding(band: Option<EnergyBand>) -> (Rating, String) {
    match band {
        None => (
            Rating::Info,
            "Could not tell: the certificate has no energy band the register recognises, so it \
             cannot be compared with the EPC C minimum planned for private rentals from \
             1 October 2030 (subject to parliamentary approval)."
                .to_owned(),
        ),
        Some(band) if band <= MINIMUM_BAND => (
            Rating::Info,
            format!(
                "The certificate is band {band} on today's rating, which is at or above the EPC C \
                 that the UK Government plans to require of every private tenancy from \
                 1 October 2030 (subject to parliamentary approval). That test is expected to use \
                 the reformed EPC metrics, so this is not a guarantee."
            ),
        ),
        Some(band) if band > CURRENT_MINIMUM_BAND => (
            Rating::Red,
            format!(
                "The certificate is band {band} on today's rating, below the EPC E that private \
                 landlords in England and Wales must currently meet (exemptions exist), and \
                 below the EPC C the UK Government plans to require of every private tenancy from \
                 1 October 2030 (subject to parliamentary approval)."
            ),
        ),
        Some(band) => (
            Rating::Amber,
            format!(
                "The certificate is band {band} on today's rating, below the EPC C that the UK \
                 Government plans to require of every private tenancy from 1 October 2030 \
                 (subject to parliamentary approval). A rented home at this band would need \
                 improving first; the plan caps landlords' spending at £10,000 per property."
            ),
        ),
    }
}

fn rental_minimum(evidence: &Evidence<'_>, retrieval: &Retrieval) -> CatchCard {
    let certificate = evidence.certificate.ok();
    let potential = certificate.and_then(|c| c.potential_band);
    let registered = evidence.latest.registration_date;

    // Counts as meeting the planned minimum until it expires: GOV.UK, a C or
    // better on the current rating registered before 1 October 2029.
    let counts_until = evidence
        .band
        .filter(|band| *band <= MINIMUM_BAND)
        .filter(|_| registered < TRANSITION_UNTIL && !evidence.expired)
        .map(|_| evidence.expires);

    let (rating, mut summary) = rental_finding(evidence.band);
    if let (Some(band), Some(potential)) = (evidence.band, potential)
        && potential < band
    {
        let reach = if potential <= MINIMUM_BAND {
            "which would reach C"
        } else {
            "which would still be below C"
        };
        let _ = write!(
            summary,
            " The certificate's potential band, if its recommended improvements were made, is \
             {potential}, {reach}."
        );
    }
    if let Some(until) = counts_until {
        let _ = write!(
            summary,
            " GOV.UK says a certificate showing C or better on today's rating, registered before \
             1 October 2029, counts as meeting the minimum until it expires (here, {}).",
            long_date(until)
        );
    }
    // An expired certificate does not count, whatever band it shows.
    let rating = if evidence.expired {
        at_least_amber(rating)
    } else {
        rating
    };

    let mut details = evidence.identity();
    details.insert(
        "standard".into(),
        json!({
            "basis": "energy_efficiency_band",
            "minimum_band": MINIMUM_BAND.as_str(),
            "applies_from": MINIMUM_FROM.to_string(),
            "applies_to": "all private rented tenancies",
            "status": "subject_to_parliamentary_approval",
            "cost_cap_gbp": 10_000,
            "current_minimum_band": CURRENT_MINIMUM_BAND.as_str(),
            "source": POLICY_URL,
            "text": POLICY,
        }),
    );
    details.insert("legacy_rating".into(), legacy_rating(evidence, certificate));
    details.insert(
        "meets_minimum_on_current_band".into(),
        evidence
            .band
            .map_or(Value::Null, |band| json!(band <= MINIMUM_BAND)),
    );
    if let Some(until) = counts_until {
        details.insert("counts_until".into(), json!(until.to_string()));
    }

    evidence
        .card(
            RENTAL_MINIMUM_CARD,
            rating,
            RENTAL_TITLE,
            summary,
            retrieval,
        )
        .with_details(details)
}

/// Today's rating: the band and SAP points, current and potential. The
/// reformed metrics go beside this, not in it.
fn legacy_rating(evidence: &Evidence<'_>, certificate: Option<&Certificate>) -> Value {
    json!({
        "band": evidence.band.map(EnergyBand::as_str),
        "points": certificate.and_then(|c| c.rating),
        "potential_band": certificate.and_then(|c| c.potential_band).map(EnergyBand::as_str),
        "potential_points": certificate.and_then(|c| c.potential_rating),
    })
}

// -- epc.solid-walls --------------------------------------------------------

/// The band, when it is E, F or G: where a wall finding that is not a clean
/// pass is `AMBER`, not `INFO`. (`None` when it is better, or not known: an
/// unknown band is no reason to raise a finding that could not be read.)
fn poor_band(band: Option<EnergyBand>) -> Option<EnergyBand> {
    band.filter(|band| *band >= EnergyBand::E)
}

/// The rating and wording for the walls' verdict at the certificate's band.
fn walls_finding(
    verdict: SolidWalls,
    walls: &[Wall],
    band: Option<EnergyBand>,
) -> (Rating, String) {
    match verdict {
        SolidWalls::Uninsulated => {
            let assumed = walls
                .iter()
                .filter(|w| w.construction == fabric::Construction::Solid)
                .all(|w| w.assumed);
            let how = if assumed {
                " (the assessor assumed this from the property's age rather than seeing it)"
            } else {
                ""
            };
            match band {
                Some(band) if band >= EnergyBand::E => (
                    Rating::Red,
                    format!(
                        "The certificate records solid walls with no insulation{how}, and the \
                         property is band {band}. Solid walls are expensive to insulate, and \
                         band {band} is below the EPC C planned for private rentals from \
                         1 October 2030."
                    ),
                ),
                Some(EnergyBand::D) => (
                    Rating::Amber,
                    format!(
                        "The certificate records solid walls with no insulation{how}, and the \
                         property is band D. Insulating them may be needed to reach the EPC C \
                         planned for private rentals from 1 October 2030."
                    ),
                ),
                Some(band) => (
                    Rating::Info,
                    format!(
                        "The certificate records solid walls with no insulation{how}, though the \
                         property is band {band} overall."
                    ),
                ),
                None => (
                    Rating::Amber,
                    format!(
                        "The certificate records solid walls with no insulation{how}. It has no \
                         energy band the register recognises, so the effect on its rating could \
                         not be judged."
                    ),
                ),
            }
        }
        SolidWalls::CannotTell => match poor_band(band) {
            Some(band) => (
                Rating::Amber,
                format!(
                    "Could not tell whether the walls are solid or insulated: the certificate's \
                     wall descriptions are missing or not in a form this service can read. The \
                     property is band {band}, so uninsulated solid walls cannot be ruled out."
                ),
            ),
            None => (
                Rating::Info,
                "Could not tell whether the walls are solid or insulated: the certificate's wall \
                 descriptions are missing or not in a form this service can read. That is not a \
                 finding that they are fine."
                    .to_owned(),
            ),
        },
        SolidWalls::PartlyInsulated => match poor_band(band) {
            Some(band) => (
                Rating::Amber,
                format!(
                    "The certificate records solid walls that are only partly insulated, and the \
                     property is band {band}: more insulation may be needed to reach the EPC C \
                     planned for private rentals from 1 October 2030."
                ),
            ),
            None => (
                Rating::Info,
                "The certificate records solid walls that are only partly insulated.".to_owned(),
            ),
        },
        SolidWalls::Insulated => (
            Rating::Info,
            "The certificate records solid walls with insulation.".to_owned(),
        ),
        SolidWalls::NoneSolid => (
            Rating::Info,
            "The certificate describes no solid walls.".to_owned(),
        ),
    }
}

fn solid_walls(evidence: &Evidence<'_>, retrieval: &Retrieval) -> CatchCard {
    let Ok(certificate) = evidence.certificate else {
        // As for walls that cannot be read: at band E, F or G the finding
        // cannot be ruled out.
        let (rating, summary) = match poor_band(evidence.band) {
            Some(band) => (
                Rating::Amber,
                format!(
                    "Could not tell whether the walls are solid or insulated: the certificate's \
                     details are not available. The property is band {band}, so uninsulated \
                     solid walls cannot be ruled out."
                ),
            ),
            None => (
                Rating::Info,
                "Could not tell whether the walls are solid or insulated: the certificate's \
                 details are not available."
                    .to_owned(),
            ),
        };
        return evidence.card(
            SOLID_WALLS_CARD,
            rating,
            SOLID_WALLS_TITLE,
            summary,
            retrieval,
        );
    };
    let walls: Vec<Wall> = certificate
        .walls
        .iter()
        .map(|w| fabric::wall(&w.description))
        .collect();
    let verdict = fabric::solid_walls(&walls);

    let (rating, summary) = walls_finding(verdict, &walls, evidence.band);

    let mut details = evidence.identity();
    details.insert("verdict".into(), json!(verdict.as_str()));
    details.insert(
        "band".into(),
        evidence
            .band
            .map_or(Value::Null, |band| json!(band.as_str())),
    );
    details.insert(
        "walls".into(),
        Value::Array(
            walls
                .iter()
                .map(|w| {
                    json!({
                        "description": shown(&w.description),
                        "construction": w.construction.as_str(),
                        "insulation": w.insulation.as_str(),
                        "assumed": w.assumed,
                    })
                })
                .collect(),
        ),
    );
    evidence
        .card(
            SOLID_WALLS_CARD,
            rating,
            SOLID_WALLS_TITLE,
            summary,
            retrieval,
        )
        .with_details(details)
}

// -- epc.fabric -------------------------------------------------------------

fn fabric_card(evidence: &Evidence<'_>, retrieval: &Retrieval) -> CatchCard {
    let Ok(certificate) = evidence.certificate else {
        return evidence.card(
            FABRIC_CARD,
            Rating::Info,
            FABRIC_TITLE,
            "Could not tell the roof insulation, glazing, heating fuel or floor area: the \
             certificate's details are not available."
                .to_owned(),
            retrieval,
        );
    };

    let roofs: Vec<Roof> = certificate
        .roofs
        .iter()
        .map(|r| fabric::roof(&r.description))
        .collect();
    let glazing = certificate
        .window
        .as_ref()
        .map(|w| (w.description.as_str(), fabric::glazing(&w.description)));
    let heating: Vec<fabric::Heating> = certificate
        .main_heating
        .iter()
        .map(|h| fabric::heating(&h.description))
        .collect();
    let area = fabric::floor_area(certificate.total_floor_area);

    let summary = format!(
        "From the certificate: roof insulation {}; glazing {}; main heating fuel {}; floor area {}.",
        roof_phrase(&roofs),
        glazing.map_or("not recorded", |(_, g)| glazing_phrase(g)),
        heating_phrase(&heating),
        area.map_or_else(
            || "not recorded".to_owned(),
            |a| format!("{} m²", round1(a))
        ),
    );

    let mut details = evidence.identity();
    details.insert(
        "roofs".into(),
        Value::Array(
            roofs
                .iter()
                .map(|r| {
                    json!({
                        "description": shown(&r.description),
                        "insulation": r.insulation.as_str(),
                        "thickness_mm": r.thickness_mm,
                        "other_dwelling_above": r.other_dwelling_above,
                        "assumed": r.assumed,
                    })
                })
                .collect(),
        ),
    );
    details.insert(
        "glazing".into(),
        glazing.map_or(
            Value::Null,
            |(text, g)| json!({ "description": shown(text), "glazing": g.as_str() }),
        ),
    );
    details.insert(
        "main_heating".into(),
        Value::Array(
            heating
                .iter()
                .map(|h| {
                    json!({
                        "description": shown(&h.description),
                        "fuel": h.fuel.as_str(),
                        "assumed": h.assumed,
                    })
                })
                .collect(),
        ),
    );
    details.insert("total_floor_area_m2".into(), json!(area));
    details.insert(
        "dwelling_type".into(),
        json!(certificate.dwelling_type.as_deref().map(shown)),
    );
    evidence
        .card(FABRIC_CARD, Rating::Info, FABRIC_TITLE, summary, retrieval)
        .with_details(details)
}

fn roof_phrase(roofs: &[Roof]) -> String {
    if roofs.is_empty() {
        return "not recorded".to_owned();
    }
    roofs
        .iter()
        .map(|r| {
            if r.other_dwelling_above {
                return "none needed (another dwelling above)".to_owned();
            }
            match (r.insulation, r.thickness_mm) {
                (Insulation::Present, Some(mm)) => format!("present ({mm} mm)"),
                (Insulation::Present, None) => "present".to_owned(),
                (Insulation::Limited, _) => "limited".to_owned(),
                (Insulation::None, _) => "none".to_owned(),
                (Insulation::Unknown, _) => "could not be read".to_owned(),
            }
        })
        .collect::<Vec<_>>()
        .join(", ")
}

fn glazing_phrase(glazing: Glazing) -> &'static str {
    match glazing {
        Glazing::Single => "single",
        Glazing::Partial => "partly double or better",
        Glazing::Multiple => "double or better",
        Glazing::Unknown => "could not be read",
    }
}

fn heating_phrase(heating: &[fabric::Heating]) -> String {
    if heating.is_empty() {
        return "not recorded".to_owned();
    }
    heating
        .iter()
        .map(|h| match h.fuel {
            Fuel::MainsGas => "mains gas",
            Fuel::Electricity => "electricity",
            Fuel::Oil => "oil",
            Fuel::Lpg => "LPG",
            Fuel::Solid => "solid fuel",
            Fuel::Community => "a community scheme",
            Fuel::Unknown => "could not be read",
        })
        .collect::<Vec<_>>()
        .join(", ")
}

fn round1(value: f64) -> f64 {
    (value * 10.0).round() / 10.0
}

/// The register's free text, kept short: it is shown to give the reader the
/// words the reading came from, and is not trusted.
fn shown(text: &str) -> String {
    const MAX: usize = 120;
    text.chars().take(MAX).collect()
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

    use super::super::model::{RawCertificate, RawSearch};
    use super::super::{Certificate, CertificateNumber};
    use super::*;

    const TODAY: Date = date!(2026 - 12 - 08);
    const UPRN: u64 = 10_000_000_001;

    fn results(registered: &str, band: &str) -> SearchResults {
        serde_json::from_value::<RawSearch>(json!({
            "found": [{
                "certificateNumber": "1111-1111-1111-1111-0001",
                "currentEnergyEfficiencyBand": band,
                "registrationDate": registered,
                "uprn": UPRN,
                "addressLine1": "1 Example Street",
                "postcode": "ZZ1 1ZZ",
            }],
            "skipped": 0,
        }))
        .unwrap()
        .into()
    }

    /// A full certificate, with fields overridden by `extra`.
    fn certificate(extra: &Value) -> Detail {
        let mut raw = json!({
            "uprn": UPRN,
            "uprn_source": "Energy Assessor",
            "current_energy_efficiency_band": "D",
            "potential_energy_efficiency_band": "C",
            "energy_rating_current": 58,
            "energy_rating_potential": 72,
            "total_floor_area": 88.4,
            "registration_date": "2020-03-04",
            "walls": [{ "description": "Solid brick, as built, no insulation (assumed)" }],
            "roofs": [{ "description": "Pitched, 100 mm loft insulation" }],
            "window": { "description": "Fully double glazed" },
            "main_heating": [{ "description": "Boiler and radiators, mains gas" }],
        });
        for (key, value) in extra.as_object().unwrap() {
            raw[key] = value.clone();
        }
        let raw: RawCertificate = serde_json::from_value(raw).unwrap();
        Detail::Read(Box::new(Certificate::new(
            "1111-1111-1111-1111-0001"
                .parse::<CertificateNumber>()
                .unwrap(),
            raw,
        )))
    }

    fn build(registered: &str, band: &str, detail: &Detail) -> Vec<CatchCard> {
        cards(
            &results(registered, band),
            detail,
            Some(Uprn::new(UPRN).unwrap()),
            &Retrieval::live_now(),
            TODAY,
        )
    }

    fn by_id<'a>(cards: &'a [CatchCard], id: &CardId) -> &'a CatchCard {
        cards.iter().find(|c| c.id() == id).unwrap()
    }

    fn severity(card: &CatchCard) -> Value {
        serde_json::to_value(card).unwrap()["severity"].clone()
    }

    #[test]
    fn dates_are_written_out() {
        assert_eq!(long_date(date!(2019 - 05 - 05)), "5 May 2019");
        assert_eq!(long_date(date!(2026 - 12 - 31)), "31 December 2026");
    }

    #[test]
    fn expiry_is_ten_years_on() {
        assert_eq!(expiry(date!(2016 - 12 - 08)), date!(2026 - 12 - 08));
        assert_eq!(expiry(date!(2016 - 02 - 29)), date!(2026 - 02 - 28));
        assert_eq!(expiry(date!(2020 - 02 - 29)), date!(2030 - 02 - 28));
    }

    #[test]
    fn no_certificate_is_no_card() {
        let empty: SearchResults = serde_json::from_value::<RawSearch>(json!({
            "found": [], "skipped": 0
        }))
        .unwrap()
        .into();
        let cards = cards(
            &empty,
            &Detail::NotFound,
            None,
            &Retrieval::live_now(),
            TODAY,
        );
        assert_eq!(cards.len(), 0);
    }

    #[test]
    fn a_band_the_register_does_not_recognise_is_said() {
        let detail = certificate(&json!({ "current_energy_efficiency_band": "Z" }));
        let cards = build("2024-01-02", "Z", &detail);
        let certificate = by_id(&cards, &CERTIFICATE_CARD);
        assert!(
            certificate.summary().contains("no energy band"),
            "{}",
            certificate.summary()
        );
        assert_eq!(certificate.details().unwrap()["band"], Value::Null);
        // The rental card says it could not tell, and is not a green.
        let rental = by_id(&cards, &RENTAL_MINIMUM_CARD);
        assert!(rental.summary().starts_with("Could not tell"));
        assert_eq!(severity(rental), "INFO");
        assert_eq!(
            rental.details().unwrap()["meets_minimum_on_current_band"],
            Value::Null
        );
    }

    #[test]
    fn there_are_four_cards_and_none_is_clear() {
        for band in ["A", "C", "D", "G"] {
            let detail = certificate(&json!({ "current_energy_efficiency_band": band }));
            let cards = build("2024-01-02", band, &detail);
            let ids: Vec<_> = cards.iter().map(|c| c.id().as_str()).collect();
            assert_eq!(
                ids,
                [
                    "epc.certificate",
                    "epc.rental-minimum",
                    "epc.solid-walls",
                    "epc.fabric"
                ]
            );
            for card in &cards {
                assert_ne!(severity(card), "CLEAR", "{}", card.id());
            }
        }
    }

    #[test]
    fn the_rental_card_rates_the_band_against_c() {
        let rating = |band: &str| {
            let detail = certificate(&json!({ "current_energy_efficiency_band": band }));
            let cards = build("2024-01-02", band, &detail);
            severity(by_id(&cards, &RENTAL_MINIMUM_CARD))
        };
        for band in ["A", "B", "C"] {
            assert_eq!(rating(band), "INFO", "{band}");
        }
        for band in ["D", "E"] {
            assert_eq!(rating(band), "AMBER", "{band}");
        }
        for band in ["F", "G"] {
            assert_eq!(rating(band), "RED", "{band}");
        }
    }

    #[test]
    fn the_rental_card_cites_the_policy_and_says_it_is_not_yet_law() {
        let detail = certificate(&json!({}));
        let cards = build("2024-01-02", "D", &detail);
        let card = by_id(&cards, &RENTAL_MINIMUM_CARD);
        assert!(card.summary().contains("1 October 2030"));
        assert!(card.summary().contains("subject to parliamentary approval"));
        let details = card.details().unwrap();
        assert_eq!(details["standard"]["applies_from"], "2030-10-01");
        assert_eq!(
            details["standard"]["status"],
            "subject_to_parliamentary_approval"
        );
        assert_eq!(details["standard"]["basis"], "energy_efficiency_band");
        assert!(
            details["standard"]["text"]
                .as_str()
                .unwrap()
                .contains("21 January 2026")
        );
        assert_eq!(details["legacy_rating"]["band"], "D");
        assert_eq!(details["legacy_rating"]["potential_band"], "C");
        assert!(
            card.summary().contains("potential band"),
            "{}",
            card.summary()
        );
        assert!(card.summary().contains("would reach C"));
    }

    #[test]
    fn a_c_counts_until_it_expires_when_registered_before_october_2029() {
        let detail = certificate(&json!({ "current_energy_efficiency_band": "C" }));
        let cards = build("2024-01-02", "C", &detail);
        let card = by_id(&cards, &RENTAL_MINIMUM_CARD);
        assert_eq!(card.details().unwrap()["counts_until"], "2034-01-02");
        assert!(card.summary().contains("2 January 2034"));
    }

    #[test]
    fn an_expired_certificate_is_amber_and_does_not_count_whatever_its_band() {
        let detail = certificate(&json!({ "current_energy_efficiency_band": "B" }));
        let cards = build("2014-05-06", "B", &detail);
        assert_eq!(severity(by_id(&cards, &CERTIFICATE_CARD)), "AMBER");
        assert!(
            by_id(&cards, &CERTIFICATE_CARD)
                .summary()
                .contains("expired and may not reflect")
        );
        let rental = by_id(&cards, &RENTAL_MINIMUM_CARD);
        assert_eq!(severity(rental), "AMBER");
        assert!(rental.details().unwrap().get("counts_until").is_none());
        // The doubt is on every card.
        for card in &cards {
            assert!(
                card.caveats()
                    .iter()
                    .any(|c| c.contains("more than 10 years ago")),
                "{}",
                card.id()
            );
        }
        // And a red stays red.
        let detail = certificate(&json!({ "current_energy_efficiency_band": "G" }));
        let cards = build("2014-05-06", "G", &detail);
        assert_eq!(severity(by_id(&cards, &RENTAL_MINIMUM_CARD)), "RED");
    }

    #[test]
    fn a_certificate_is_not_expired_until_the_day_after_its_tenth_anniversary() {
        let detail = certificate(&json!({}));
        let on_the_day = cards(
            &results("2016-12-08", "D"),
            &detail,
            Some(Uprn::new(UPRN).unwrap()),
            &Retrieval::live_now(),
            date!(2026 - 12 - 08),
        );
        assert_eq!(severity(by_id(&on_the_day, &CERTIFICATE_CARD)), "INFO");
        let next_day = cards(
            &results("2016-12-08", "D"),
            &detail,
            Some(Uprn::new(UPRN).unwrap()),
            &Retrieval::live_now(),
            date!(2026 - 12 - 09),
        );
        assert_eq!(severity(by_id(&next_day, &CERTIFICATE_CARD)), "AMBER");
    }

    #[test]
    fn uninsulated_solid_walls_are_red_at_e_f_g_and_amber_at_d() {
        let rating = |band: &str| {
            let detail = certificate(&json!({ "current_energy_efficiency_band": band }));
            let cards = build("2024-01-02", band, &detail);
            severity(by_id(&cards, &SOLID_WALLS_CARD))
        };
        for band in ["E", "F", "G"] {
            assert_eq!(rating(band), "RED", "{band}");
        }
        assert_eq!(rating("D"), "AMBER");
        // At C or better it is a fact, not a catch.
        for band in ["A", "B", "C"] {
            assert_eq!(rating(band), "INFO", "{band}");
        }
    }

    #[test]
    fn uninsulated_solid_walls_with_no_recognised_band_are_amber_not_info() {
        let detail = certificate(&json!({ "current_energy_efficiency_band": null }));
        let cards = build("2024-01-02", "Z", &detail);
        assert_eq!(severity(by_id(&cards, &SOLID_WALLS_CARD)), "AMBER");
    }

    #[test]
    fn walls_that_cannot_be_read_are_could_not_tell_never_a_pass() {
        for walls in [
            json!([]),
            json!([{ "description": "Briciau solet, fel yr adeiladwyd, dim inswleiddio (rhagdybiaeth)" }]),
            json!([{ "description": "Average thermal transmittance 0.18 W/m²K" }]),
            json!([{ "description": "Solid brick, as built" }]),
        ] {
            let detail =
                certificate(&json!({ "walls": walls, "current_energy_efficiency_band": "F" }));
            let cards = build("2024-01-02", "F", &detail);
            let card = by_id(&cards, &SOLID_WALLS_CARD);
            // Band F: uninsulated solid walls cannot be ruled out.
            assert_eq!(severity(card), "AMBER", "{walls}");
            assert!(
                card.summary().starts_with("Could not tell"),
                "{walls}: {}",
                card.summary()
            );
            assert_eq!(card.details().unwrap()["verdict"], "cannot_tell");

            // At D or better there is no such reason to raise it.
            let detail =
                certificate(&json!({ "walls": walls, "current_energy_efficiency_band": "D" }));
            let cards = build("2024-01-02", "D", &detail);
            assert_eq!(
                severity(by_id(&cards, &SOLID_WALLS_CARD)),
                "INFO",
                "{walls}"
            );
        }
    }

    #[test]
    fn solid_walls_that_are_not_clearly_insulated_are_amber_at_e_f_and_g() {
        let rating = |band: &str, walls: &str| {
            let detail = certificate(&json!({
                "walls": [{ "description": walls }],
                "current_energy_efficiency_band": band,
            }));
            let cards = build("2024-01-02", band, &detail);
            severity(by_id(&cards, &SOLID_WALLS_CARD))
        };
        // The review's three cases.
        assert_eq!(rating("G", "Solid brick, as built"), "AMBER");
        assert_eq!(
            rating(
                "F",
                "Briciau solet, fel yr adeiladwyd, dim inswleiddio (rhagdybiaeth)"
            ),
            "AMBER"
        );
        assert_eq!(
            rating("G", "Sandstone, as built, partial insulation (assumed)"),
            "AMBER"
        );
        assert_eq!(
            rating("E", "Sandstone, as built, partial insulation (assumed)"),
            "AMBER"
        );
        // At D or better, and when fully insulated, it is a fact only.
        assert_eq!(
            rating("D", "Sandstone, as built, partial insulation (assumed)"),
            "INFO"
        );
        assert_eq!(rating("G", "Solid brick, with internal insulation"), "INFO");
        assert_eq!(rating("G", "Cavity wall, filled cavity"), "INFO");
    }

    #[test]
    fn walls_that_are_insulated_or_not_solid_say_so_and_nothing_more() {
        let detail = certificate(&json!({
            "walls": [{ "description": "Cavity wall, filled cavity" }],
            "current_energy_efficiency_band": "F",
        }));
        let cards = build("2024-01-02", "F", &detail);
        let card = by_id(&cards, &SOLID_WALLS_CARD);
        assert_eq!(severity(card), "INFO");
        assert_eq!(card.summary(), "The certificate describes no solid walls.");
    }

    #[test]
    fn one_uninsulated_solid_wall_among_others_is_still_the_finding() {
        let detail = certificate(&json!({
            "walls": [
                { "description": "Cavity wall, filled cavity" },
                { "description": "Sandstone, as built, no insulation (assumed)" },
            ],
            "current_energy_efficiency_band": "E",
        }));
        let cards = build("2024-01-02", "E", &detail);
        let card = by_id(&cards, &SOLID_WALLS_CARD);
        assert_eq!(severity(card), "RED");
        assert_eq!(
            card.details().unwrap()["walls"].as_array().unwrap().len(),
            2
        );
    }

    #[test]
    fn the_fabric_card_reads_roof_glazing_fuel_and_area() {
        let detail = certificate(&json!({}));
        let cards = build("2024-01-02", "D", &detail);
        let card = by_id(&cards, &FABRIC_CARD);
        assert_eq!(severity(card), "INFO");
        assert_eq!(
            card.summary(),
            "From the certificate: roof insulation present (100 mm); glazing double or better; \
             main heating fuel mains gas; floor area 88.4 m²."
        );
        let details = card.details().unwrap();
        assert_eq!(details["main_heating"][0]["fuel"], "mains_gas");
        assert_eq!(details["glazing"]["glazing"], "multiple");
        assert_eq!(details["roofs"][0]["thickness_mm"], 100);
        assert_eq!(details["total_floor_area_m2"], 88.4);
    }

    #[test]
    fn missing_or_unreadable_fabric_is_not_recorded_or_could_not_be_read() {
        let detail = certificate(&json!({
            "roofs": [{ "description": "Average thermal transmittance 0.12 W/m²K" }],
            "window": null,
            "main_heating": [],
            "total_floor_area": 0,
        }));
        let cards = build("2024-01-02", "D", &detail);
        assert_eq!(
            by_id(&cards, &FABRIC_CARD).summary(),
            "From the certificate: roof insulation could not be read; glazing not recorded; main \
             heating fuel not recorded; floor area not recorded."
        );
    }

    #[test]
    fn without_the_full_certificate_the_energy_and_fabric_cards_say_they_could_not_check() {
        let cards = build("2024-01-02", "F", &Detail::NotFound);
        assert_eq!(cards.len(), 4);
        // The band from the summary still gives a rental finding.
        assert_eq!(severity(by_id(&cards, &RENTAL_MINIMUM_CARD)), "RED");
        for (id, expected) in [(&SOLID_WALLS_CARD, "AMBER"), (&FABRIC_CARD, "INFO")] {
            let card = by_id(&cards, id);
            // Band F: the walls cannot be ruled out.
            assert_eq!(severity(card), expected);
            assert!(
                card.summary().starts_with("Could not tell"),
                "{}",
                card.summary()
            );
        }
        for card in &cards {
            assert!(
                card.caveats()
                    .iter()
                    .any(|c| c.contains("could not be read from the register")),
                "{}",
                card.id()
            );
        }
    }

    #[test]
    fn a_failed_request_for_the_full_certificate_says_so_on_every_card() {
        for (reason, said) in [
            (UnavailableReason::UpstreamError, "failed"),
            (UnavailableReason::Timeout, "timed out"),
            (UnavailableReason::RateLimited, "rate limit"),
        ] {
            let cards = build("2024-01-02", "F", &Detail::Failed(reason));
            assert_eq!(cards.len(), 4);
            for card in &cards {
                assert_ne!(severity(card), "CLEAR");
                assert_eq!(card.unavailable_reason(), None);
                assert!(
                    card.caveats()
                        .iter()
                        .any(|c| c.contains(said) && c.contains("Try again later")),
                    "{}: {:?}",
                    card.id(),
                    card.caveats()
                );
            }
            // The band card survives from the search.
            assert_eq!(
                by_id(&cards, &CERTIFICATE_CARD).details().unwrap()["band"],
                "F"
            );
            assert_eq!(severity(by_id(&cards, &RENTAL_MINIMUM_CARD)), "RED");
        }
    }

    #[test]
    fn a_full_certificate_for_another_uprn_is_not_used() {
        let detail = certificate(
            &json!({ "uprn": 10_000_000_002_u64, "current_energy_efficiency_band": "G" }),
        );
        let cards = build("2024-01-02", "D", &detail);
        // Neither its band nor its fabric.
        assert_eq!(severity(by_id(&cards, &RENTAL_MINIMUM_CARD)), "AMBER");
        assert!(
            by_id(&cards, &SOLID_WALLS_CARD)
                .summary()
                .starts_with("Could not tell")
        );
        assert!(
            by_id(&cards, &FABRIC_CARD)
                .caveats()
                .iter()
                .any(|c| c.contains("different UPRN"))
        );
    }

    #[test]
    fn an_address_matched_uprn_puts_its_doubt_on_every_card() {
        let detail = certificate(&json!({ "uprn_source": "Address Matched" }));
        let cards = build("2024-01-02", "D", &detail);
        for card in &cards {
            assert!(
                card.caveats()
                    .iter()
                    .any(|c| c.contains("matched this certificate")),
                "{}",
                card.id()
            );
        }
    }

    #[test]
    fn no_card_carries_the_address() {
        let detail = certificate(&json!({
            "address_line_1": "1 Example Street",
            "postcode": "ZZ1 1ZZ",
            "post_town": "EXAMPLETON",
        }));
        let cards = build("2024-01-02", "D", &detail);
        let text = serde_json::to_string(&cards).unwrap();
        for address in ["Example", "ZZ1", "EXAMPLETON"] {
            assert!(!text.contains(address), "{address} in {text}");
        }
    }
}
