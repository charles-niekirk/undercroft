//! Historic landfill, reservoir flood extents and coastal erosion into Catch
//! Cards. Pure functions.
//!
//! Each dataset gets its own card. A dataset whose query failed becomes its
//! own `UNAVAILABLE` card, so one slow layer does not hide the others. Within
//! the erosion card, a failed collection must never leave a card that reads
//! lower than what it might have been: see [`erosion_card`].

use std::collections::{BTreeMap, BTreeSet};

use serde_json::{Map, Value, json};
use undercroft_core::{
    CardId, CatchCard, Category, Freshness, MatchType, OGL_V3, Precision, Rating, SourceId,
    SourceRef, UnavailableReason,
};
use undercroft_engine::{ReportContext, Retrieval, SourceError};

use super::client::LANDFILL_RADIUS_METRES;
use super::model::{Epoch, ErosionZone, Extent, LandfillSite, Reservoir, Scenario};

pub const LANDFILL: CardId = CardId::from_static("environment.landfill");
pub const RESERVOIR: CardId = CardId::from_static("environment.reservoir-flood");
pub const EROSION: CardId = CardId::from_static("environment.coastal-erosion");

/// The licence of the historic landfill dataset: the Environment Agency
/// Conditional Licence, not the Open Government Licence.
pub const LANDFILL_LICENCE: &str = "Environment Agency Conditional Licence";

/// The most landfill sites listed in a card's details.
const MAX_SITES_LISTED: usize = 10;

/// What the landfill check does and does not cover, on every landfill card.
pub const LANDFILL_SCOPE: &str = "This checks only the Environment Agency's historic landfill \
    records: sites where no environmental permit is now in force. It does not cover landfill \
    sites that are currently permitted, other made ground, or contamination, and the Agency \
    says the dataset may be incomplete because much of it comes from a national survey in the \
    early 1990s.";

/// What the reservoir check does and does not cover.
pub const RESERVOIR_SCOPE: &str = "Flood extents are mapped only for large raised reservoirs \
    that were operating in October 2016. Smaller reservoirs, and newer ones, are not mapped, \
    so a property outside every extent is not necessarily safe from reservoir flooding.";

/// What the erosion check does and does not cover.
pub const EROSION_SCOPE: &str = "The Environment Agency's coastal erosion map shows land at \
    risk of erosion by 2055 and by 2105, at present-day sea level, both with shoreline \
    management plans delivered and with no further intervention. Zones for the higher \
    sea-level-rise allowances are larger and are not checked here, nor are ground instability \
    zones. The data is for guidance only and cannot give details for an individual property.";

/// What the three reads found. A dataset whose query failed is shown as its
/// own `UNAVAILABLE` card. Each answer comes with its own [`Retrieval`].
#[derive(Debug, Clone)]
pub struct Findings {
    pub landfill: Result<(Vec<LandfillSite>, Retrieval), SourceError>,
    pub reservoirs: ReservoirReads,
    pub erosion: Erosion,
}

/// The four erosion collections read: each scenario at each epoch.
#[derive(Debug, Clone)]
pub struct Erosion {
    pub plan_2055: Read,
    pub plan_2105: Read,
    pub no_intervention_2055: Read,
    pub no_intervention_2105: Read,
}

pub type Read = Result<(Vec<ErosionZone>, Retrieval), SourceError>;

impl Erosion {
    /// Whether no collection could be read.
    pub fn all_failed(&self) -> bool {
        self.all().iter().all(|(_, _, read)| read.is_err())
    }

    fn all(&self) -> [(Scenario, Epoch, &Read); 4] {
        [
            (Scenario::Plan, Epoch::By2055, &self.plan_2055),
            (Scenario::Plan, Epoch::By2105, &self.plan_2105),
            (
                Scenario::NoIntervention,
                Epoch::By2055,
                &self.no_intervention_2055,
            ),
            (
                Scenario::NoIntervention,
                Epoch::By2105,
                &self.no_intervention_2105,
            ),
        ]
    }
}

pub fn landfill_source() -> SourceRef {
    SourceRef::new(
        SourceId::EaEnvironment,
        "Historic Landfill Sites",
        "https://environment.data.gov.uk/dataset/7a955570-d465-11e4-a37c-f0def148f590",
        LANDFILL_LICENCE,
    )
}

pub fn reservoir_source() -> SourceRef {
    SourceRef::new(
        SourceId::EaEnvironment,
        "Reservoir Flood Extents - Wet Day (National)",
        "https://environment.data.gov.uk/dataset/d81646cf-37e5-4e71-bbcf-b7d5b9ca3a1c",
        OGL_V3,
    )
}

pub fn erosion_source() -> SourceRef {
    SourceRef::new(
        SourceId::EaEnvironment,
        "National Coastal Erosion Risk Mapping (NCERM) - National (2024)",
        "https://environment.data.gov.uk/dataset/9fede91f-5acd-4fd2-9bd8-98153fa3c2ff",
        OGL_V3,
    )
}

/// Three cards, one per dataset, in a fixed order.
pub fn cards(ctx: &ReportContext, findings: &Findings) -> Vec<CatchCard> {
    vec![
        landfill_card(ctx, &findings.landfill),
        reservoir_card(ctx, &findings.reservoirs),
        erosion_card(ctx, &findings.erosion),
    ]
}

/// Where the check was made, in words that stay true at the report's
/// precision.
fn place(ctx: &ReportContext) -> &'static str {
    match ctx.precision {
        Precision::BuildingUprn => "This property",
        Precision::PostcodeCentroidOnly => "This postcode's centre",
    }
}

fn round_tenth(metres: f64) -> f64 {
    (metres * 10.0).round() / 10.0
}

fn metres(distance: f64) -> String {
    format!("{} m", distance.round())
}

pub fn landfill_card(
    ctx: &ReportContext,
    read: &Result<(Vec<LandfillSite>, Retrieval), SourceError>,
) -> CatchCard {
    let source = landfill_source();
    let (sites, retrieval) = match read {
        Ok(found) => found,
        Err(err) => {
            return unavailable(LANDFILL, "Historic landfill", source, err)
                .with_caveat(LANDFILL_SCOPE);
        }
    };
    let place = place(ctx);
    // Nearest first, whatever order they were stored in.
    let mut by_distance: Vec<&LandfillSite> = sites.iter().collect();
    by_distance.sort_by(|a, b| a.distance_metres.total_cmp(&b.distance_metres));
    let Some(&nearest) = by_distance.first() else {
        return CatchCard::rated(
            LANDFILL,
            Category::Environment,
            Rating::Clear,
            retrieval.provenance(source, MatchType::ProximityMetres),
            "No historic landfill records nearby",
            format!(
                "{place} has no historic landfill site recorded within {} m. Only the \
                 Environment Agency's historic landfill records are checked: not landfill sites \
                 that are currently permitted, other made ground, or contamination.",
                LANDFILL_RADIUS_METRES.round()
            ),
        )
        .with_caveat(LANDFILL_SCOPE)
        .with_details(details([
            ("radius_metres", json!(LANDFILL_RADIUS_METRES)),
            ("count", json!(0)),
        ]));
    };
    let name = nearest
        .name
        .as_deref()
        .map_or_else(|| "an unnamed site".to_owned(), str::to_owned);
    let (title, nearest_words) = if nearest.distance_metres <= 0.0 {
        (
            "On a historic landfill site",
            format!("is on the mapped boundary of {name}"),
        )
    } else {
        (
            "Historic landfill site nearby",
            format!("is {} from {name}", metres(nearest.distance_metres)),
        )
    };
    let more = match sites.len() - 1 {
        0 => String::new(),
        1 => ", and one other historic landfill site is within the same distance".to_owned(),
        n => format!(", and {n} other historic landfill sites are within the same distance"),
    };
    let summary = format!(
        "{place} {nearest_words}, a historic landfill site (waste was deposited and no \
         environmental permit is now in force){more}. Landfill can bring ground gas, settlement \
         or contamination risks that a survey would need to check."
    );
    let listed: Vec<Value> = by_distance
        .iter()
        .take(MAX_SITES_LISTED)
        .map(|site| {
            json!({
                "reference": site.reference,
                "name": site.name,
                "address": site.address,
                "distance_metres": round_tenth(site.distance_metres),
                "first_input": site.first_input,
                "last_input": site.last_input,
                "waste": site.waste,
                "approximate_extent": site.approximate_extent,
            })
        })
        .collect();
    CatchCard::rated(
        LANDFILL,
        Category::Environment,
        Rating::Amber,
        retrieval
            .provenance(source, MatchType::ProximityMetres)
            .with_distance_metres(round_tenth(nearest.distance_metres)),
        title,
        summary,
    )
    .with_caveat(LANDFILL_SCOPE)
    .with_details(details([
        ("radius_metres", json!(LANDFILL_RADIUS_METRES)),
        ("count", json!(sites.len())),
        ("sites", Value::Array(listed)),
    ]))
}

/// Both reservoir failure scenarios' reads for one point.
#[derive(Debug, Clone)]
pub struct ReservoirReads {
    pub wet_day: ReservoirRead,
    pub dry_day: ReservoirRead,
}

pub type ReservoirRead = Result<(Vec<Reservoir>, Retrieval), SourceError>;

impl ReservoirReads {
    pub fn all_failed(&self) -> bool {
        self.wet_day.is_err() && self.dry_day.is_err()
    }
}

/// The reservoir card, from the wet-day and dry-day extents. Neither is known
/// to contain the other everywhere, so a point is clear only when both were
/// read and neither holds it. When one read failed, what the other found
/// stands (AMBER, saying so); with nothing found, the card is `UNAVAILABLE`.
pub fn reservoir_card(ctx: &ReportContext, reads: &ReservoirReads) -> CatchCard {
    let source = reservoir_source();
    // Name -> (council, designation, extents holding the point).
    let mut found: BTreeMap<&str, (&Reservoir, BTreeSet<Extent>)> = BTreeMap::new();
    let mut failed: Vec<(Extent, &SourceError)> = Vec::new();
    let mut retrieval: Option<Retrieval> = None;
    for (extent, read) in [
        (Extent::WetDay, &reads.wet_day),
        (Extent::DryDay, &reads.dry_day),
    ] {
        match read {
            Ok((reservoirs, got)) => {
                retrieval = Some(retrieval.map_or(*got, |r| merge(r, *got)));
                for reservoir in reservoirs {
                    found
                        .entry(reservoir.name.as_str())
                        .or_insert_with(|| (reservoir, BTreeSet::new()))
                        .1
                        .insert(extent);
                }
            }
            Err(err) => failed.push((extent, err)),
        }
    }
    let (Some(retrieval), Some((_, err))) = (retrieval, failed.first().copied()) else {
        // Both read, or neither.
        return match retrieval {
            Some(retrieval) => reservoir_found(ctx, source, retrieval, &found, &failed),
            None => unavailable(RESERVOIR, "Reservoir flooding", source, failed[0].1)
                .with_caveat(RESERVOIR_SCOPE),
        };
    };
    if found.is_empty() {
        // One scenario unread and the other found nothing: it might have.
        return unavailable(RESERVOIR, "Reservoir flooding", source, err)
            .with_caveat(RESERVOIR_SCOPE);
    }
    reservoir_found(ctx, source, retrieval, &found, &failed)
}

fn reservoir_found(
    ctx: &ReportContext,
    source: SourceRef,
    retrieval: Retrieval,
    found: &BTreeMap<&str, (&Reservoir, BTreeSet<Extent>)>,
    failed: &[(Extent, &SourceError)],
) -> CatchCard {
    let place = place(ctx);
    if found.is_empty() {
        return CatchCard::rated(
            RESERVOIR,
            Category::Environment,
            Rating::Clear,
            retrieval.provenance(source, MatchType::ContainedInPolygon),
            "Not in a mapped reservoir flood extent",
            format!(
                "{place} is outside the flood extents the Environment Agency maps for the \
                 failure of large raised reservoirs, on a wet day and on a dry day. Smaller and \
                 newer reservoirs are not mapped."
            ),
        )
        .with_caveat(RESERVOIR_SCOPE)
        .with_details(details([("count", json!(0))]));
    }
    let names: Vec<&str> = found.keys().copied().collect();
    let summary = format!(
        "{place} is inside the area the Environment Agency maps as flooded if {} failed. The \
         maps show credible worst cases, on a \"wet day\" (when local rivers have already \
         overflowed) and on a \"dry day\", and give no indication of how likely a failure is.",
        list(&names)
    );
    let mut card = CatchCard::rated(
        RESERVOIR,
        Category::Environment,
        Rating::Amber,
        retrieval.provenance(source, MatchType::ContainedInPolygon),
        "In a reservoir flood extent",
        summary,
    )
    .with_caveat(RESERVOIR_SCOPE);
    if !failed.is_empty() {
        let unread: Vec<&str> = failed.iter().map(|(extent, _)| extent.label()).collect();
        card = card.with_caveat(format!(
            "The {} flood extent could not be checked, so other reservoirs may also reach \
             this point.",
            unread.join(" and the ")
        ));
    }
    card.with_details(details([
        ("count", json!(found.len())),
        (
            "reservoirs",
            json!(
                found
                    .values()
                    .map(|(reservoir, extents)| json!({
                        "name": reservoir.name,
                        "lead_local_flood_authority": reservoir.council,
                        "designation": reservoir.designation,
                        "extents": extents.iter().map(|e| e.label()).collect::<Vec<_>>(),
                    }))
                    .collect::<Vec<_>>()
            ),
        ),
        ("extents_unread", json!(failed.len())),
    ]))
}

/// "A", "A and B", "A, B and C", with more than three as "A, B and 4 others".
fn list(names: &[&str]) -> String {
    match names {
        [] => String::new(),
        [one] => (*one).to_owned(),
        [a, b] => format!("{a} or {b}"),
        [a, b, rest @ ..] if rest.len() == 1 => format!("{a}, {b} or {}", rest[0]),
        [a, b, rest @ ..] => format!("{a}, {b} or {} other reservoirs", rest.len()),
    }
}

/// The coastal erosion card.
///
/// - RED: inside the 2055 zone with shoreline management plans delivered.
/// - AMBER: inside the 2105 zone with plans delivered, or inside either
///   epoch's no-further-intervention zone while the plan-delivered 2055 zone
///   does not hold the point (the risk if defences are not maintained).
/// - CLEAR: inside none, with every collection read.
///
/// A collection that failed to read might have held the point, so a card is
/// only as low as the worst it could have been: if what was found is lower
/// than what the unread collections could have made it, the card is
/// `UNAVAILABLE` rather than a rating that hides the gap. (The plan-delivered
/// 2055 collection decides RED, and any other can decide AMBER.)
pub fn erosion_card(ctx: &ReportContext, erosion: &Erosion) -> CatchCard {
    let source = erosion_source();
    let mut hits: Vec<(Scenario, Epoch, &ErosionZone)> = Vec::new();
    let mut failed: Vec<(Scenario, Epoch, &SourceError)> = Vec::new();
    let mut retrieval: Option<Retrieval> = None;
    for (scenario, epoch, read) in erosion.all() {
        match read {
            Ok((zones, got)) => {
                retrieval = Some(retrieval.map_or(*got, |r| merge(r, *got)));
                hits.extend(zones.iter().map(|zone| (scenario, epoch, zone)));
            }
            Err(err) => failed.push((scenario, epoch, err)),
        }
    }
    let holds = |scenario, epoch| hits.iter().any(|(s, e, _)| *s == scenario && *e == epoch);
    let found = if holds(Scenario::Plan, Epoch::By2055) {
        Rating::Red
    } else if hits.is_empty() {
        Rating::Clear
    } else {
        Rating::Amber
    };
    let possible = if failed
        .iter()
        .any(|(s, e, _)| *s == Scenario::Plan && *e == Epoch::By2055)
    {
        Rating::Red
    } else if !failed.is_empty() {
        // `Rating` orders worst first, so `min` is the worse.
        found.min(Rating::Amber)
    } else {
        found
    };
    let (Some(retrieval), true) = (retrieval, possible == found) else {
        // Unread collections could have raised the rating, or none was read.
        let err = failed
            .first()
            .map(|(_, _, err)| *err)
            .expect("a card with no reads has a failure");
        let mut card =
            unavailable(EROSION, "Coastal erosion", source, err).with_caveat(EROSION_SCOPE);
        if !hits.is_empty() {
            card = card.with_caveat(format!(
                "Some of the checks did find the property in a coastal erosion zone ({}) but the \
                 others could not be made, so the risk may be higher than that.",
                zones_in_words(&hits)
            ));
        }
        return card;
    };

    let (rating, title, summary) = erosion_wording(place(ctx), &hits);
    debug_assert_eq!(rating, found);
    let mut details_map = Map::new();
    details_map.insert(
        "zones".into(),
        Value::Array(
            hits.iter()
                .map(|(scenario, epoch, zone)| {
                    json!({
                        "scenario": match scenario {
                            Scenario::Plan => "shoreline_management_plan_delivered",
                            Scenario::NoIntervention => "no_further_intervention",
                        },
                        "by": epoch.year(),
                        "erosion_metres": zone.erosion_metres,
                        "frontage": zone.frontage,
                        "defence": zone.defence,
                        "policy": zone.policy,
                    })
                })
                .collect(),
        ),
    );
    details_map.insert("collections_unread".into(), json!(failed.len()));
    CatchCard::rated(
        EROSION,
        Category::Environment,
        rating,
        retrieval.provenance(source, MatchType::ContainedInPolygon),
        title,
        summary,
    )
    .with_caveat(EROSION_SCOPE)
    .with_details(details_map)
}

/// The rating, title and summary for the zones that hold the point.
fn erosion_wording(
    place: &str,
    hits: &[(Scenario, Epoch, &ErosionZone)],
) -> (Rating, &'static str, String) {
    let holds = |scenario, epoch| hits.iter().any(|(s, e, _)| *s == scenario && *e == epoch);
    if holds(Scenario::Plan, Epoch::By2055) {
        (
            Rating::Red,
            "In a coastal erosion zone by 2055",
            format!(
                "{place} is inside the area the Environment Agency maps as at risk of coastal \
                 erosion by 2055 (the medium term), with shoreline management plans delivered."
            ),
        )
    } else if holds(Scenario::Plan, Epoch::By2105) {
        (
            Rating::Amber,
            "In a coastal erosion zone by 2105",
            format!(
                "{place} is inside the area the Environment Agency maps as at risk of coastal \
                 erosion by 2105 (the long term), with shoreline management plans delivered."
            ),
        )
    } else if let Some(earliest) = hits.iter().map(|(_, epoch, _)| *epoch).min() {
        (
            Rating::Amber,
            "In a coastal erosion zone if defences are not maintained",
            format!(
                "{place} is outside the coastal erosion zones with shoreline management plans \
                 delivered, but inside the area the Environment Agency maps as at risk of \
                 erosion by {} if there is no further intervention (defences are not \
                 maintained).",
                earliest.year()
            ),
        )
    } else {
        (
            Rating::Clear,
            "Not in a mapped coastal erosion zone",
            format!(
                "{place} is outside every coastal erosion zone the Environment Agency maps for \
                 2055 and 2105 at present-day sea level. Higher sea-level-rise allowances, which \
                 map larger zones, are not checked."
            ),
        )
    }
}

fn zones_in_words(hits: &[(Scenario, Epoch, &ErosionZone)]) -> String {
    let words: BTreeSet<String> = hits
        .iter()
        .map(|(scenario, epoch, _)| match scenario {
            Scenario::Plan => format!("by {} with plans delivered", epoch.year()),
            Scenario::NoIntervention => format!("by {} with no further intervention", epoch.year()),
        })
        .collect();
    words.into_iter().collect::<Vec<_>>().join("; ")
}

/// The more conservative account of two retrievals.
fn merge(a: Retrieval, b: Retrieval) -> Retrieval {
    let rank = |f| match f {
        Freshness::Live => 0,
        Freshness::Cached => 1,
        Freshness::Stale => 2,
    };
    Retrieval {
        retrieved_at: a.retrieved_at.min(b.retrieved_at),
        freshness: if rank(a.freshness) >= rank(b.freshness) {
            a.freshness
        } else {
            b.freshness
        },
        data_as_of: match (a.data_as_of, b.data_as_of) {
            (Some(x), Some(y)) => Some(x.min(y)),
            (x, y) => x.or(y),
        },
    }
}

fn details<const N: usize>(entries: [(&str, Value); N]) -> Map<String, Value> {
    entries
        .into_iter()
        .map(|(key, value)| (key.to_owned(), value))
        .collect()
}

/// The `UNAVAILABLE` card for one dataset whose query failed while the
/// others answered. (When all fail, the engine shows its stand-in instead.)
fn unavailable(
    id: CardId,
    title: impl Into<String>,
    source: SourceRef,
    err: &SourceError,
) -> CatchCard {
    let reason = err.unavailable_reason();
    let summary = match reason {
        UnavailableReason::Timeout => {
            "The Environment Agency did not answer in time, so this check could not be made. \
             Try again later."
        }
        UnavailableReason::RateLimited => {
            "The Environment Agency is busy and turned the request away, so this check could \
             not be made. Try again later."
        }
        _ => {
            "The Environment Agency's service failed or sent data that could not be read, so \
             this check could not be made. Try again later."
        }
    };
    CatchCard::unavailable(id, Category::Environment, reason, source, title, summary)
}

#[cfg(test)]
mod tests {
    use time::macros::datetime;
    use undercroft_core::{
        Coordinates, Country, OPEN_DATA_CAVEAT, ReportQuery, Severity, UnavailableReason, Wgs84,
    };
    use undercroft_upstream::UpstreamError;

    use super::*;

    fn ctx(precision: Precision) -> ReportContext {
        ReportContext::new(
            ReportQuery {
                postcode: "NR12 0RX".parse().unwrap(),
                uprn: None,
            },
            precision,
            Coordinates {
                wgs84: Wgs84 {
                    latitude: 52.82175,
                    longitude: 1.53845,
                },
                bng: None,
            },
            Country::England,
        )
    }

    fn retrieval(freshness: Freshness) -> Retrieval {
        Retrieval {
            retrieved_at: datetime!(2026-12-11 12:00 UTC),
            freshness,
            data_as_of: None,
        }
    }

    fn failure() -> SourceError {
        SourceError::from(UpstreamError::decode("garbled"))
    }

    fn site(name: &str, distance: f64) -> LandfillSite {
        LandfillSite {
            reference: Some("EAHLD00001".into()),
            name: Some(name.into()),
            address: None,
            distance_metres: distance,
            first_input: None,
            last_input: None,
            waste: vec!["household".into()],
            approximate_extent: false,
        }
    }

    fn landfill(sites: Vec<LandfillSite>) -> CatchCard {
        landfill_card(
            &ctx(Precision::PostcodeCentroidOnly),
            &Ok((sites, retrieval(Freshness::Live))),
        )
    }

    #[test]
    fn a_landfill_site_in_range_is_amber_with_its_distance_and_match_type() {
        let card = landfill(vec![site("Far Field", 180.04), site("Near Pit", 62.46)]);

        assert_eq!(card.severity(), Severity::Amber);
        assert_eq!(card.title(), "Historic landfill site nearby");
        assert!(
            card.summary().contains("62 m from Near Pit"),
            "{}",
            card.summary()
        );
        assert!(card.summary().contains("one other"), "{}", card.summary());
        let provenance = card.provenance().unwrap();
        assert_eq!(provenance.match_type, MatchType::ProximityMetres);
        assert_eq!(provenance.distance_metres, Some(62.5));
        assert_eq!(card.source().licence, LANDFILL_LICENCE);
        let details = card.details().unwrap();
        assert_eq!(details["count"], 2);
        assert_eq!(details["radius_metres"], 250.0);
        // Listed nearest first, whatever order they were stored in.
        assert_eq!(details["sites"][0]["name"], "Near Pit");
    }

    #[test]
    fn standing_on_a_landfill_site_says_so() {
        let card = landfill(vec![site("The Tip", 0.0)]);

        assert_eq!(card.severity(), Severity::Amber);
        assert_eq!(card.title(), "On a historic landfill site");
        assert_eq!(card.provenance().unwrap().distance_metres, Some(0.0));
    }

    #[test]
    fn no_landfill_is_clear_and_says_only_historic_records_were_checked() {
        let card = landfill(vec![]);

        assert_eq!(card.severity(), Severity::Clear);
        assert!(card.caveats().contains(&OPEN_DATA_CAVEAT.to_owned()));
        assert!(card.caveats().contains(&LANDFILL_SCOPE.to_owned()));
        assert!(
            card.summary()
                .contains("Only the Environment Agency's historic landfill")
        );
        assert_eq!(card.provenance().unwrap().distance_metres, None);
        assert_eq!(
            card.provenance().unwrap().match_type,
            MatchType::ProximityMetres
        );
    }

    #[test]
    fn landfill_lists_at_most_ten_sites_but_counts_them_all() {
        let sites = (0..14)
            .map(|i| site(&format!("Site {i}"), f64::from(i)))
            .collect();

        let card = landfill(sites);

        assert_eq!(card.details().unwrap()["count"], 14);
        assert_eq!(
            card.details().unwrap()["sites"].as_array().unwrap().len(),
            10
        );
    }

    #[test]
    fn a_failed_landfill_read_is_unavailable_with_the_scope_caveat() {
        let card = landfill_card(&ctx(Precision::PostcodeCentroidOnly), &Err(failure()));

        assert_eq!(card.severity(), Severity::Unavailable);
        assert_eq!(
            card.unavailable_reason(),
            Some(UnavailableReason::UpstreamError)
        );
        assert_eq!(card.caveats(), [LANDFILL_SCOPE]);
    }

    fn reservoir(name: &str) -> Reservoir {
        Reservoir {
            name: name.into(),
            council: Some("Tameside".into()),
            designation: Some("High-risk".into()),
        }
    }

    #[allow(clippy::unnecessary_wraps)]
    fn read_of(found: Vec<Reservoir>) -> ReservoirRead {
        Ok((found, retrieval(Freshness::Cached)))
    }

    /// Both scenarios read, wet day holding `wet` and dry day `dry`.
    fn both(wet: Vec<Reservoir>, dry: Vec<Reservoir>) -> CatchCard {
        reservoir_card(
            &ctx(Precision::BuildingUprn),
            &ReservoirReads {
                wet_day: read_of(wet),
                dry_day: read_of(dry),
            },
        )
    }

    fn reservoirs(found: Vec<Reservoir>) -> CatchCard {
        both(found, vec![])
    }

    #[test]
    fn a_reservoir_extent_is_amber_and_names_the_reservoirs() {
        let card = reservoirs(vec![reservoir("Audenshaw No.1"), reservoir("Wayoh")]);

        assert_eq!(card.severity(), Severity::Amber);
        assert!(
            card.summary().contains("Audenshaw No.1 or Wayoh"),
            "{}",
            card.summary()
        );
        assert!(card.summary().starts_with("This property is inside"));
        assert_eq!(
            card.provenance().unwrap().match_type,
            MatchType::ContainedInPolygon
        );
        assert_eq!(card.provenance().unwrap().freshness, Freshness::Cached);
        assert_eq!(card.details().unwrap()["count"], 2);
        let listed = &card.details().unwrap()["reservoirs"][1];
        assert_eq!(listed["lead_local_flood_authority"], "Tameside");
        // The undertaker can be an individual, so it is never returned.
        assert!(listed.get("undertaker").is_none(), "{listed}");
    }

    #[test]
    fn a_dry_day_only_extent_is_amber_not_clear() {
        let card = both(vec![], vec![reservoir("Audenshaw No.3")]);

        assert_eq!(card.severity(), Severity::Amber);
        assert_eq!(
            card.details().unwrap()["reservoirs"][0]["extents"],
            json!(["dry day"])
        );
    }

    #[test]
    fn the_union_is_by_name_and_says_which_extents_hold_the_point() {
        let card = both(
            vec![reservoir("Audenshaw No.1"), reservoir("Wayoh")],
            vec![reservoir("Audenshaw No.1")],
        );

        assert_eq!(card.details().unwrap()["count"], 2);
        let listed = card.details().unwrap()["reservoirs"].as_array().unwrap();
        assert_eq!(listed[0]["name"], "Audenshaw No.1");
        assert_eq!(listed[0]["extents"], json!(["wet day", "dry day"]));
        assert_eq!(listed[1]["extents"], json!(["wet day"]));
    }

    #[test]
    fn a_failed_wet_day_read_with_nothing_in_dry_day_is_unavailable_not_clear() {
        let card = reservoir_card(
            &ctx(Precision::BuildingUprn),
            &ReservoirReads {
                wet_day: Err(failure()),
                dry_day: read_of(vec![]),
            },
        );

        assert_eq!(card.severity(), Severity::Unavailable);
        assert_eq!(
            card.unavailable_reason(),
            Some(UnavailableReason::UpstreamError)
        );
    }

    #[test]
    fn a_failed_dry_day_read_with_nothing_in_wet_day_is_unavailable_not_clear() {
        let card = reservoir_card(
            &ctx(Precision::BuildingUprn),
            &ReservoirReads {
                wet_day: read_of(vec![]),
                dry_day: Err(failure()),
            },
        );

        assert_eq!(card.severity(), Severity::Unavailable);
    }

    #[test]
    fn a_hit_stands_when_the_other_extent_could_not_be_read() {
        for (wet_day, dry_day) in [
            (read_of(vec![reservoir("Wayoh")]), Err(failure())),
            (Err(failure()), read_of(vec![reservoir("Wayoh")])),
        ] {
            let card = reservoir_card(
                &ctx(Precision::BuildingUprn),
                &ReservoirReads { wet_day, dry_day },
            );

            assert_eq!(card.severity(), Severity::Amber);
            assert!(
                card.caveats()
                    .iter()
                    .any(|c| c.contains("could not be checked")),
                "{:?}",
                card.caveats()
            );
            assert_eq!(card.details().unwrap()["extents_unread"], 1);
        }
    }

    #[test]
    fn both_reservoir_reads_failing_is_unavailable() {
        let card = reservoir_card(
            &ctx(Precision::BuildingUprn),
            &ReservoirReads {
                wet_day: Err(failure()),
                dry_day: Err(failure()),
            },
        );

        assert_eq!(card.severity(), Severity::Unavailable);
    }

    #[test]
    fn many_reservoirs_are_summarised() {
        let found = ["A", "B", "C", "D", "E"].map(reservoir).to_vec();

        assert!(
            reservoirs(found)
                .summary()
                .contains("A, B or 3 other reservoirs")
        );
    }

    #[test]
    fn no_reservoir_extent_is_clear_with_both_caveats() {
        let card = reservoirs(vec![]);

        assert_eq!(card.severity(), Severity::Clear);
        assert!(card.caveats().contains(&OPEN_DATA_CAVEAT.to_owned()));
        assert!(card.caveats().contains(&RESERVOIR_SCOPE.to_owned()));
    }

    fn zone() -> ErosionZone {
        ErosionZone {
            frontage: Some("Kelling Hard to Lowestoft".into()),
            defence: Some("Natural".into()),
            erosion_metres: Some(22.0),
            policy: Some("Managed Realignment".into()),
        }
    }

    #[allow(clippy::unnecessary_wraps)]
    fn read(zones: Vec<ErosionZone>) -> Read {
        Ok((zones, retrieval(Freshness::Live)))
    }

    /// Plan 2055, plan 2105, no-intervention 2055, no-intervention 2105:
    /// `Some(true)` holds the point, `Some(false)` does not, `None` failed.
    fn erosion(
        plan_2055: Option<bool>,
        plan_2105: Option<bool>,
        nfi_2055: Option<bool>,
        nfi_2105: Option<bool>,
    ) -> CatchCard {
        let read = |held: Option<bool>| match held {
            Some(true) => read(vec![zone()]),
            Some(false) => read(vec![]),
            None => Err(failure()),
        };
        erosion_card(
            &ctx(Precision::PostcodeCentroidOnly),
            &Erosion {
                plan_2055: read(plan_2055),
                plan_2105: read(plan_2105),
                no_intervention_2055: read(nfi_2055),
                no_intervention_2105: read(nfi_2105),
            },
        )
    }

    const Y: Option<bool> = Some(true);
    const N: Option<bool> = Some(false);
    const FAIL: Option<bool> = None;

    #[test]
    fn erosion_is_red_by_2055_amber_by_2105_and_clear_outside() {
        let red = erosion(Y, Y, Y, Y);
        assert_eq!(red.severity(), Severity::Red);
        assert_eq!(red.title(), "In a coastal erosion zone by 2055");

        let amber = erosion(N, Y, N, Y);
        assert_eq!(amber.severity(), Severity::Amber);
        assert_eq!(amber.title(), "In a coastal erosion zone by 2105");

        let clear = erosion(N, N, N, N);
        assert_eq!(clear.severity(), Severity::Clear);
        assert!(clear.caveats().contains(&OPEN_DATA_CAVEAT.to_owned()));
        assert!(clear.caveats().contains(&EROSION_SCOPE.to_owned()));
        assert_eq!(
            clear.provenance().unwrap().match_type,
            MatchType::ContainedInPolygon
        );
    }

    #[test]
    fn the_risk_if_defences_fail_is_amber_and_says_so() {
        // Defended in the plans, but inside the zone if nothing is maintained.
        let card = erosion(N, N, Y, Y);

        assert_eq!(card.severity(), Severity::Amber);
        assert_eq!(
            card.title(),
            "In a coastal erosion zone if defences are not maintained"
        );
        assert!(
            card.summary()
                .contains("by 2055 if there is no further intervention")
        );
        let long_term = erosion(N, N, N, Y);
        assert!(
            long_term
                .summary()
                .contains("by 2105 if there is no further intervention")
        );
    }

    #[test]
    fn a_red_finding_stands_when_other_collections_failed() {
        let card = erosion(Y, FAIL, FAIL, FAIL);

        assert_eq!(card.severity(), Severity::Red);
        assert_eq!(card.details().unwrap()["collections_unread"], 3);
    }

    #[test]
    fn an_amber_finding_cannot_hide_an_unread_2055_plan_zone() {
        // The 2105 zone holds the point, but the 2055 one, which would make it
        // RED, was never read: the card must not say AMBER.
        let card = erosion(FAIL, Y, N, Y);

        assert_eq!(card.severity(), Severity::Unavailable);
        assert!(
            card.caveats()
                .iter()
                .any(|c| c.contains("by 2105 with plans delivered")),
            "{:?}",
            card.caveats()
        );
    }

    #[test]
    fn a_clear_cannot_hide_any_unread_collection() {
        for failed in 0..4 {
            let mut reads = [N, N, N, N];
            reads[failed] = FAIL;
            let card = erosion(reads[0], reads[1], reads[2], reads[3]);

            assert_eq!(
                card.severity(),
                Severity::Unavailable,
                "collection {failed}"
            );
            assert!(card.caveats().contains(&EROSION_SCOPE.to_owned()));
        }
    }

    #[test]
    fn an_amber_finding_stands_when_only_lower_collections_failed() {
        // The plan 2055 zone was read and does not hold the point, so nothing
        // unread could make it worse than AMBER.
        let card = erosion(N, Y, FAIL, FAIL);

        assert_eq!(card.severity(), Severity::Amber);
    }

    #[test]
    fn erosion_details_list_each_zone_with_its_scenario_and_epoch() {
        let card = erosion(Y, Y, N, N);

        let zones = card.details().unwrap()["zones"].as_array().unwrap();
        assert_eq!(zones.len(), 2);
        assert_eq!(zones[0]["scenario"], "shoreline_management_plan_delivered");
        assert_eq!(zones[0]["by"], 2055);
        assert_eq!(zones[0]["erosion_metres"], 22.0);
        assert_eq!(zones[0]["frontage"], "Kelling Hard to Lowestoft");
    }

    #[test]
    fn the_erosion_card_is_as_stale_as_its_stalest_collection() {
        let reads = Erosion {
            plan_2055: Ok((vec![], retrieval(Freshness::Live))),
            plan_2105: Ok((vec![], retrieval(Freshness::Stale))),
            no_intervention_2055: Ok((vec![], retrieval(Freshness::Cached))),
            no_intervention_2105: Ok((vec![], retrieval(Freshness::Live))),
        };

        let card = erosion_card(&ctx(Precision::PostcodeCentroidOnly), &reads);

        assert_eq!(card.provenance().unwrap().freshness, Freshness::Stale);
    }

    #[test]
    fn the_wording_follows_the_report_precision() {
        let at_postcode = erosion_card(
            &ctx(Precision::PostcodeCentroidOnly),
            &Erosion {
                plan_2055: read(vec![zone()]),
                plan_2105: read(vec![zone()]),
                no_intervention_2055: read(vec![]),
                no_intervention_2105: read(vec![]),
            },
        );
        assert!(at_postcode.summary().starts_with("This postcode's centre"));
    }
}
