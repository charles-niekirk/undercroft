//! `GET /v1/postcodes/{postcode}/addresses`: the address picker.
//!
//! A report is most precise for one building, named by its UPRN. This lists
//! the buildings a postcode has, so a client can choose one:
//!
//! - **The EPC register's addresses** (England and Wales): the latest
//!   certificate per address, with its UPRN, address lines, band, and how
//!   far to trust the UPRN. Only properties with a certificate are listed.
//! - **ONSUD's UPRNs** for the postcode, with OS Open UPRN points but no
//!   address (no free dataset has one), to pick on a map.
//!
//! Each entry says the precision a report for it would have, which is
//! `BUILDING_UPRN` exactly when the report would move to its point (the same
//! check as [`uprn`](crate::uprn): ONSUD places the UPRN in the postcode
//! and OS Open UPRN has its point).
//!
//! # Licence and personal data
//!
//! EPC address fields are licensed only for purposes related to the energy
//! performance of buildings, and are personal data under UK GDPR. So:
//!
//! - an entry carries only what choosing needs: no post town (the postcode is
//!   known), no certificate number or date, nothing about the occupant;
//! - the register's data is read through the cache, which keeps it at most
//!   30 days ([`epc::TTL`]); the response is not cached here, and is sent
//!   `Cache-Control: no-store`;
//! - addresses are never logged;
//! - whenever an EPC address is in the response, so are the register's
//!   attributions and a full copy of its Ordnance Survey and Royal Mail
//!   notice ([`epc::ADDRESS_NOTICE_FULL`]), which the notice requires of
//!   anyone sharing the data.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::time::Duration;

use axum::{
    Json,
    extract::{Path, State, rejection::PathRejection},
    http::{HeaderValue, header},
    response::{IntoResponse as _, Response},
};
use futures_util::{StreamExt as _, future, stream};
use serde::Serialize;
use sqlx::PgPool;
use undercroft_core::{
    Attribution, Coordinates, Country, Postcode, Precision, ReportQuery, SourceId,
    UnavailableReason, Uprn,
};
use undercroft_engine::{Engine, Fetcher, SourceError};
use undercroft_ingest::{LookupError, PostcodeUprn, postcode_uprns};
use undercroft_sources::epc::{self, CertificateNumber, CertificateSummary, Epc, SearchResults};
use undercroft_upstream::{ErrorChain, Instant};
use utoipa::ToSchema;

use crate::{ApiError, AppState, Problem, reports::reports, uprn};

/// The most certificates one listing reads to say where their UPRNs came
/// from. Past this many, the rest stay `UNKNOWN` (counted as `over_limit`)
/// until a later listing. Uncached reads also draw on the register's
/// [picker budget](epc::PICKER_BUDGET), so a cold postcode fills in over a
/// few listings; each read is then cached for 30 days.
pub(crate) const MAX_CERTIFICATES: usize = 30;

/// How many certificates one listing reads at once.
const CERTIFICATE_CONCURRENCY: usize = 4;

/// How long the database lookups may take.
const LOOKUP_TIMEOUT: Duration = Duration::from_secs(2);

/// The buildings in a postcode, to choose one for a report.
#[derive(Debug, Clone, PartialEq, Serialize, ToSchema)]
pub struct AddressList {
    pub postcode: Postcode,
    pub country: Country,
    /// The postcode's centre (postcodes.io), to centre a map on.
    pub centre: Coordinates,
    /// The register's addresses first (in address order, the UPRN-less
    /// included), then ONSUD's UPRNs without an address (in UPRN order).
    pub addresses: Vec<PickerAddress>,
    /// Whether each source answered. A source that did not leaves its
    /// entries out; the rest are still listed.
    pub sources: Vec<SourceStatus>,
    /// Required attributions for what is listed, de-duplicated.
    pub attributions: Vec<Attribution>,
    /// The EPC register's copyright and database right notice, in full. Set
    /// whenever an EPC address is listed: the notice requires a copy of it to
    /// go with the address data. Show it, or link to it, with the addresses.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub address_notice: Option<AddressNotice>,
}

/// One building to choose.
#[derive(Debug, Clone, PartialEq, Serialize, ToSchema)]
pub struct PickerAddress {
    /// The UPRN to ask for a report with. Absent for an EPC address the
    /// register has no UPRN for.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub uprn: Option<Uprn>,
    /// The register's address lines, flat first. Absent for a UPRN from
    /// ONSUD with no certificate. Licensed for energy-performance purposes
    /// only: see `address_notice`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub address: Option<Vec<String>>,
    /// The latest certificate's energy band, `A` to `G`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub energy_band: Option<String>,
    /// How far to trust the register's UPRN for this address. Absent when
    /// the entry is not from the register or has no UPRN.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub uprn_confidence: Option<UprnConfidence>,
    /// The building's point from OS Open UPRN, when a report for it would be
    /// at building precision.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub coordinates: Option<Coordinates>,
    /// The precision `GET /v1/report` gives for this entry's UPRN.
    pub precision: Precision,
}

/// How far to trust an EPC address's UPRN.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum UprnConfidence {
    /// The energy assessor entered it.
    Assessor,
    /// The register matched it from the address, or more than one address
    /// in the register shares it. It can be wrong, e.g. for a neighbouring
    /// flat.
    Lower,
    /// Not known: the certificate does not say, or was not read this time
    /// (the register's entry in `sources` counts those, by cause).
    Unknown,
}

/// Whether a source behind the listing answered.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct SourceStatus {
    pub source: SourceId,
    /// Why the source did not answer; absent when it did.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub unavailable_reason: Option<UnavailableReason>,
    /// Records the register listed that could not be read and are missing
    /// here.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub skipped: Option<u32>,
    /// For the register: how many `UNKNOWN` confidences were not checked
    /// this time, and why. A later listing may know them. Absent when every
    /// `UNKNOWN` is one the register itself leaves open.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub uprn_confidence_unchecked: Option<Unchecked>,
}

/// Why some `UNKNOWN` UPRN confidences were not checked.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, ToSchema)]
pub struct Unchecked {
    /// The certificate read failed.
    pub failed: u32,
    /// The register's rate limit, or the picker's share of it, had no room.
    pub rate_limited: u32,
    /// The read did not finish, or start, before the deadline.
    pub out_of_time: u32,
    /// Past the most certificates one listing reads.
    pub over_limit: u32,
}

impl Unchecked {
    fn any(self) -> Option<Self> {
        (self != Self::default()).then_some(self)
    }
}

/// A licence notice that must go with the data.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct AddressNotice {
    pub title: String,
    pub text: String,
    pub url: String,
}

impl AddressNotice {
    fn epc() -> Self {
        Self {
            title: epc::ADDRESS_NOTICE_TITLE.to_owned(),
            text: epc::ADDRESS_NOTICE_FULL.to_owned(),
            url: epc::ADDRESS_NOTICE_URL.to_owned(),
        }
    }
}

/// A register address, with its UPRN's confidence.
#[derive(Debug, Clone)]
pub(crate) struct EpcAddress {
    pub(crate) summary: CertificateSummary,
    pub(crate) confidence: Option<UprnConfidence>,
}

/// What the register gave for the postcode.
#[derive(Debug, Clone)]
pub(crate) struct EpcListing {
    pub(crate) addresses: Vec<EpcAddress>,
    pub(crate) skipped: u32,
    pub(crate) unchecked: Unchecked,
}

/// What ONSUD and OS Open UPRN gave for the postcode, with their
/// attributions.
#[derive(Debug, Clone)]
pub(crate) struct UprnListing {
    pub(crate) uprns: Vec<PostcodeUprn>,
    pub(crate) attributions: Vec<Attribution>,
}

/// The listing for `postcode`, from what each source gave.
pub(crate) fn list(
    postcode: Postcode,
    country: Country,
    centre: Coordinates,
    mut attributions: Vec<Attribution>,
    epc: &Result<EpcListing, UnavailableReason>,
    uprns: &Result<UprnListing, UnavailableReason>,
) -> AddressList {
    let mut sources = vec![SourceStatus {
        source: SourceId::Epc,
        unavailable_reason: epc.as_ref().err().copied(),
        skipped: epc.as_ref().ok().map(|l| l.skipped).filter(|n| *n > 0),
        uprn_confidence_unchecked: epc.as_ref().ok().and_then(|l| l.unchecked.any()),
    }];
    for source in [SourceId::Onsud, SourceId::OsOpenUprn] {
        sources.push(SourceStatus {
            source,
            unavailable_reason: uprns.as_ref().err().copied(),
            skipped: None,
            uprn_confidence_unchecked: None,
        });
    }

    let points: BTreeMap<Uprn, &PostcodeUprn> = uprns.as_ref().map_or_else(
        |_| BTreeMap::new(),
        |l| l.uprns.iter().map(|p| (p.uprn, p)).collect(),
    );
    let building = |uprn: Option<Uprn>| {
        uprn.and_then(|uprn| points.get(&uprn))
            .and_then(|point| point.coordinates)
    };
    let entry = |uprn, address, energy_band, uprn_confidence| {
        let coordinates = building(uprn);
        PickerAddress {
            uprn,
            address,
            energy_band,
            uprn_confidence,
            precision: if coordinates.is_some() {
                Precision::BuildingUprn
            } else {
                Precision::PostcodeCentroidOnly
            },
            coordinates,
        }
    };

    let mut registered: Vec<&EpcAddress> = epc
        .as_ref()
        .map_or_else(|_| Vec::new(), |l| l.addresses.iter().collect());
    registered.sort_by(|a, b| {
        natural(a.summary.address.lines())
            .cmp(&natural(b.summary.address.lines()))
            .then(a.summary.uprn.cmp(&b.summary.uprn))
    });
    let mut addresses: Vec<PickerAddress> = registered
        .iter()
        .map(|a| {
            entry(
                a.summary.uprn,
                Some(a.summary.address.lines().to_vec()),
                a.summary.band.map(|band| band.as_str().to_owned()),
                a.confidence,
            )
        })
        .collect();
    let listed: HashSet<Uprn> = registered.iter().filter_map(|a| a.summary.uprn).collect();
    addresses.extend(
        points
            .keys()
            .filter(|uprn| !listed.contains(uprn))
            .map(|uprn| entry(Some(*uprn), None, None, None)),
    );

    let address_notice = (!registered.is_empty()).then(AddressNotice::epc);
    if !registered.is_empty() {
        attributions.extend(epc::attributions());
    }
    if let Ok(uprns) = uprns
        && !uprns.uprns.is_empty()
    {
        attributions.extend(uprns.attributions.iter().cloned());
    }
    let mut seen = HashSet::new();
    attributions.retain(|a| seen.insert(a.clone()));

    AddressList {
        postcode,
        country,
        centre,
        addresses,
        sources,
        attributions,
        address_notice,
    }
}

/// A piece of an address, for ordering "Flat 2" before "Flat 10".
#[derive(Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Piece {
    Number(u64),
    Text(String),
}

fn natural(lines: &[String]) -> Vec<Piece> {
    let text = lines.join(" ").to_lowercase();
    let mut pieces = Vec::new();
    let mut rest = text.as_str();
    while let Some(first) = rest.chars().next() {
        let digit = first.is_ascii_digit();
        let end = rest
            .find(|c: char| c.is_ascii_digit() != digit)
            .unwrap_or(rest.len());
        let (piece, tail) = rest.split_at(end);
        pieces.push(match piece.parse() {
            Ok(number) if digit => Piece::Number(number),
            _ => Piece::Text(piece.to_owned()),
        });
        rest = tail;
    }
    pieces
}

/// The register's addresses for `postcode`, each with its UPRN's confidence.
pub(crate) async fn epc_listing(
    engine: &Engine,
    epc: Option<&Epc>,
    country: Country,
    postcode: &Postcode,
    deadline: Instant,
) -> Result<EpcListing, UnavailableReason> {
    if !matches!(country, Country::England | Country::Wales) {
        // Scotland's register is separate and never scraped; NI's is not
        // supported.
        return Err(UnavailableReason::OutOfJurisdiction);
    }
    let epc = epc.ok_or(UnavailableReason::NotConfigured)?;
    let fx = engine.fetcher(SourceId::Epc, epc::TTL, deadline);
    let SearchResults {
        certificates,
        skipped,
    } = epc
        .search_postcode(&fx, postcode)
        .await
        .map_err(|err| reason(&err))?;
    let latest = epc::latest_per_address(certificates);

    // Where each UPRN came from is only on the full certificate. A UPRN
    // shared by more than one address is `LOWER` whatever it says.
    let mut shared: HashMap<Uprn, usize> = HashMap::new();
    for summary in &latest {
        if let Some(uprn) = summary.uprn {
            *shared.entry(uprn).or_default() += 1;
        }
    }
    let wanted: Vec<CertificateNumber> = latest
        .iter()
        .filter(|s| s.uprn.is_some_and(|uprn| shared[&uprn] == 1))
        .map(|s| s.certificate_number.clone())
        .take(MAX_CERTIFICATES)
        .collect();
    let attempted: HashSet<CertificateNumber> = wanted.iter().cloned().collect();
    let read = read_certificates(epc, &fx, wanted).await;

    let mut unchecked = Unchecked::default();
    let addresses = latest
        .into_iter()
        .map(|summary| {
            let confidence = summary.uprn.map(|uprn| {
                if shared[&uprn] > 1 {
                    return UprnConfidence::Lower;
                }
                let number = &summary.certificate_number;
                let tally = match read.get(number) {
                    Some(Ok(Some(epc::UprnConfidence::Assessor))) => {
                        return UprnConfidence::Assessor;
                    }
                    Some(Ok(Some(epc::UprnConfidence::Lower))) => return UprnConfidence::Lower,
                    // The register does not say.
                    Some(Ok(None)) => return UprnConfidence::Unknown,
                    Some(Err(UnavailableReason::RateLimited)) => &mut unchecked.rate_limited,
                    Some(Err(UnavailableReason::Timeout)) => &mut unchecked.out_of_time,
                    Some(Err(_)) => &mut unchecked.failed,
                    None if attempted.contains(number) => &mut unchecked.out_of_time,
                    None => &mut unchecked.over_limit,
                };
                *tally += 1;
                UprnConfidence::Unknown
            });
            EpcAddress {
                summary,
                confidence,
            }
        })
        .collect();
    Ok(EpcListing {
        addresses,
        skipped,
        unchecked,
    })
}

/// What each certificate in `wanted` says of its UPRN, as far as the reads
/// got by the fetcher's deadline: none starts after it, and those still
/// running then are left out (their flights finish and cache the
/// certificate for a later listing). A read that finished is kept even when
/// others did not.
async fn read_certificates(
    epc: &Epc,
    fx: &Fetcher,
    wanted: Vec<CertificateNumber>,
) -> HashMap<CertificateNumber, Result<Option<epc::UprnConfidence>, UnavailableReason>> {
    let fetch_by = fx.deadline();
    let mut reads = stream::iter(wanted)
        .take_while(|_| future::ready(Instant::now() < fetch_by))
        .map(|number| async move {
            let found = epc.picker_certificate(fx, &number).await;
            let confidence = found
                .map(|c| c.and_then(|c| c.uprn_confidence()))
                .map_err(|err| err.unavailable_reason());
            (number, confidence)
        })
        .buffer_unordered(CERTIFICATE_CONCURRENCY);
    let mut read = HashMap::new();
    while let Ok(Some((number, confidence))) = tokio::time::timeout_at(fetch_by, reads.next()).await
    {
        read.insert(number, confidence);
    }
    read
}

/// Why the register did not answer. (A postcode with no certificates is an
/// empty listing, not an error.)
fn reason(err: &SourceError) -> UnavailableReason {
    if !matches!(err, SourceError::NotConfigured) {
        tracing::warn!(error = %ErrorChain(err), "the EPC register did not list the postcode");
    }
    err.unavailable_reason()
}

/// ONSUD's UPRNs for `postcode`, with their OS Open UPRN points.
pub(crate) async fn uprn_listing(
    pool: Option<&PgPool>,
    country: Country,
    postcode: &Postcode,
) -> Result<UprnListing, UnavailableReason> {
    if country == Country::NorthernIreland {
        return Err(UnavailableReason::OutOfJurisdiction);
    }
    let pool = pool.ok_or(UnavailableReason::NotConfigured)?;
    let looked_up = tokio::time::timeout(LOOKUP_TIMEOUT, async {
        let uprns = postcode_uprns(pool, postcode).await?;
        let attributions = if uprns.is_empty() {
            Vec::new()
        } else {
            uprn::attributions(pool).await?
        };
        Ok::<_, LookupError>(UprnListing {
            uprns,
            attributions,
        })
    })
    .await;
    match looked_up {
        Ok(Ok(listing)) => Ok(listing),
        Ok(Err(LookupError::NotLoaded { table })) => {
            tracing::warn!(%table, "the UPRN datasets are not loaded");
            Err(UnavailableReason::NotConfigured)
        }
        Ok(Err(err)) => {
            tracing::warn!(error = %ErrorChain(&err), "the UPRN lookup failed");
            Err(UnavailableReason::UpstreamError)
        }
        Err(_) => {
            tracing::warn!("the UPRN lookup did not answer in time");
            Err(UnavailableReason::Timeout)
        }
    }
}

/// The query a listing geocodes: the postcode alone.
pub(crate) fn query(postcode: Postcode) -> ReportQuery {
    ReportQuery {
        postcode,
        uprn: None,
    }
}

/// The buildings in a postcode, to choose one for a report.
///
/// Lists the EPC register's addresses for the postcode (England and Wales:
/// the latest certificate per address, with its UPRN, energy band and how far
/// to trust the UPRN), then the postcode's other UPRNs from the ONS UPRN
/// Directory, with OS Open UPRN points but no address, to pick on a map. Pass
/// an entry's `uprn` to `GET /v1/report`; its `precision` says whether that
/// report will be for the building.
///
/// The addresses are licensed for purposes related to the energy performance
/// of buildings only, and the response carries the register's notice
/// (`address_notice`), which must go with them wherever they are shown. It is
/// sent `Cache-Control: no-store`.
///
/// A source that fails is reported in `sources` and the rest are still
/// listed. Only a postcode that cannot be geocoded fails the request.
#[utoipa::path(
    get,
    path = "/postcodes/{postcode}/addresses",
    tag = "reports",
    params(("postcode" = String, Path, description = "The postcode, in any case or spacing", example = "BA1 1LN")),
    responses(
        (status = 200, description = "The buildings", body = AddressList),
        (
            status = 404,
            description = "The postcode is unknown, terminated, or has no location yet \
                (`postcode-not-found`)",
            body = Problem,
            content_type = "application/problem+json",
        ),
        (
            status = 422,
            description = "The postcode is invalid (`invalid-postcode`), or in the Channel \
                Islands or the Isle of Man (`unsupported-territory`)",
            body = Problem,
            content_type = "application/problem+json",
        ),
        (
            status = 503,
            description = "The postcode lookup service is down (`geocoder-unavailable`), or \
                reports are not configured (`not-ready`)",
            body = Problem,
            content_type = "application/problem+json",
        ),
        (
            status = 504,
            description = "The postcode lookup did not finish in time (`timeout`)",
            body = Problem,
            content_type = "application/problem+json",
        ),
    ),
)]
pub(crate) async fn addresses(
    State(state): State<AppState>,
    postcode: Result<Path<String>, PathRejection>,
) -> Result<Response, ApiError> {
    let Path(raw) = postcode.map_err(|rejection| {
        ApiError::InvalidPostcode(format!(
            "the postcode could not be read: {}",
            rejection.body_text()
        ))
    })?;
    let postcode: Postcode = raw.parse().map_err(|_| {
        ApiError::InvalidPostcode(format!(
            "`{}` is not a valid UK postcode",
            crate::reports::echo(&raw)
        ))
    })?;
    let listing = reports(&state)?.addresses(postcode).await?;
    let mut response = Json(listing).into_response();
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    Ok(response)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lines(text: &str) -> Vec<String> {
        text.split(", ").map(str::to_owned).collect()
    }

    #[test]
    fn addresses_sort_with_their_numbers_as_numbers() {
        let mut addresses = vec![
            lines("Flat 10, 1 Example Street"),
            lines("flat 2, 1 Example Street"),
            lines("Flat 1, 12 Example Street"),
            lines("Flat 1, 2 Example Street"),
            lines("Example House"),
        ];
        addresses.sort_by_key(|a| natural(a));
        assert_eq!(
            addresses,
            [
                lines("Example House"),
                lines("Flat 1, 2 Example Street"),
                lines("Flat 1, 12 Example Street"),
                lines("flat 2, 1 Example Street"),
                lines("Flat 10, 1 Example Street"),
            ]
        );
    }
}
