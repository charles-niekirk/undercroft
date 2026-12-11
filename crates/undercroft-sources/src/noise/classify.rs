//! Road and rail noise into one Catch Card. Pure functions.
//!
//! The card is rated by the loudest modelled Lden among the cells near the
//! property's point, for road and rail alike: 65 dB or more is AMBER and 75 dB
//! or more is RED, and the worse mode wins. The sample reaches
//! [`BUILDING_REACH_METRES`] at building precision (the raster's cells are
//! 10 m, and a UPRN's point is a few metres off the facade) and
//! [`POSTCODE_REACH_METRES`] at postcode precision, where the property may be
//! anywhere around the postcode's centre. The reach is stated on the card.
//!
//! Three things are never read as "no noise":
//!
//! - a mode that could not be read (the card is `UNAVAILABLE` unless the
//!   other mode already makes it AMBER or RED, and then it says so);
//! - a point outside the mapped area (`UNAVAILABLE` / `NO_PROPERTY_MATCH`);
//! - a modelled absence of any level (`CLEAR`, but only with the caveat that
//!   it is a model with a cutoff, not proof of quiet).

use serde_json::{Map, Value, json};
use undercroft_core::{
    CardId, CatchCard, Category, Freshness, MatchType, OGL_V3, Precision, Rating, SourceId,
    SourceRef, UnavailableReason,
};
use undercroft_engine::{ReportContext, Retrieval, SourceError};

use super::client::Mode;
use super::model::Outcome;

pub const NOISE: CardId = CardId::from_static("environment.noise");

/// Lden at or above which the card is AMBER, in dB.
pub const AMBER_DB: f64 = 65.0;
/// Lden at or above which the card is RED, in dB.
pub const RED_DB: f64 = 75.0;

/// How far from the point cells are read at building precision, in metres.
pub const BUILDING_REACH_METRES: f64 = 10.0;
/// The same at postcode precision.
pub const POSTCODE_REACH_METRES: f64 = 50.0;

/// The model's lower cutoff for Lden: below this nothing is mapped.
pub const CUTOFF_DB: f64 = 40.0;

/// What the noise maps are and are not, on every card that read them.
pub const SCOPE: &str = "These are Defra's round 4 strategic noise maps (the 2022 mapping \
    round), modelled from traffic and railway data, not measured. They show road and rail \
    noise only: not aircraft, industry, building sites, neighbours or local events. Levels \
    are annual averages (Lden: the whole day, weighted for evenings and nights) on a 10 m \
    grid at 4 m above ground, and nothing is mapped below 40 dB. What a home hears depends \
    on its distance from the source, screening and glazing, so only a visit can say how noisy \
    it is.";

/// Added when a mode has no modelled level.
pub const NO_LEVEL_CAVEAT: &str = "No modelled level is not proof of quiet. It means the model \
    found nothing at or above 40 dB here, from the traffic and railway data it was given: \
    roads and services change, and the data can be wrong.";

/// Added when some of the area read lies outside the mapped area.
pub const PARTLY_UNMAPPED_CAVEAT: &str = "Part of the area read lies outside the mapped area \
    (the maps declare no data there, for example over the sea or across the border), so \
    noise there was not assessed.";

/// The reach to read at a report's precision.
pub const fn reach_metres(precision: Precision) -> f64 {
    match precision {
        Precision::BuildingUprn => BUILDING_REACH_METRES,
        Precision::PostcodeCentroidOnly => POSTCODE_REACH_METRES,
    }
}

/// What the two reads found. A mode whose read failed stays an error here,
/// so it is never mistaken for an absence of noise.
#[derive(Debug, Clone)]
pub struct Findings {
    pub road: Read,
    pub rail: Read,
}

pub type Read = Result<(Outcome, Retrieval), SourceError>;

impl Findings {
    fn modes(&self) -> [(Mode, &Read); 2] {
        [(Mode::Road, &self.road), (Mode::Rail, &self.rail)]
    }
}

pub fn source() -> SourceRef {
    SourceRef::new(
        SourceId::DefraNoise,
        "Defra strategic noise mapping, England round 4: road and rail Lden",
        "https://www.gov.uk/government/publications/strategic-noise-mapping-2022",
        OGL_V3,
    )
}

/// The rating a modelled level earns.
pub fn rate(db: f64) -> Rating {
    if db >= RED_DB {
        Rating::Red
    } else if db >= AMBER_DB {
        Rating::Amber
    } else {
        Rating::Clear
    }
}

fn place(ctx: &ReportContext) -> String {
    match ctx.precision {
        Precision::BuildingUprn => "At this property's location".to_owned(),
        Precision::PostcodeCentroidOnly => format!(
            "Within {} m of this postcode's centre",
            POSTCODE_REACH_METRES.round()
        ),
    }
}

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

fn detail(read: &Read) -> Value {
    match read {
        Ok((
            Outcome::Level {
                max_db,
                distance_metres,
                at_point_db,
            },
            _,
        )) => json!({
            "result": "LEVEL",
            "max_db": max_db,
            "distance_metres": distance_metres,
            "at_point_db": at_point_db,
        }),
        // Said only when true, so the usual answer stays a bare result.
        Ok((Outcome::NoModelledLevel { partly_unmapped }, _)) if *partly_unmapped => json!({
            "result": "NONE_MODELLED",
            "partly_unmapped": true,
        }),
        Ok((Outcome::NoModelledLevel { .. }, _)) => json!({ "result": "NONE_MODELLED" }),
        Ok((Outcome::NoCoverage, _)) => json!({ "result": "NO_COVERAGE" }),
        Err(err) => json!({
            "result": "UNAVAILABLE",
            "reason": err.unavailable_reason(),
        }),
    }
}

fn details(ctx: &ReportContext, findings: &Findings) -> Map<String, Value> {
    let Value::Object(map) = json!({
        "metric": "Lden",
        "unit": "dB",
        "amber_from_db": AMBER_DB,
        "red_from_db": RED_DB,
        "cutoff_db": CUTOFF_DB,
        "cell_metres": 10,
        "sample_reach_metres": reach_metres(ctx.precision),
        "road": detail(&findings.road),
        "rail": detail(&findings.rail),
    }) else {
        unreachable!("a JSON object literal is an object");
    };
    map
}

/// The one card.
pub fn card(ctx: &ReportContext, findings: &Findings) -> CatchCard {
    // The worst level among the modes that were read, with the mode it is in.
    let loudest = findings
        .modes()
        .into_iter()
        .filter_map(|(mode, read)| match read {
            Ok((
                Outcome::Level {
                    max_db,
                    distance_metres,
                    ..
                },
                _,
            )) => Some((mode, *max_db, *distance_metres)),
            _ => None,
        })
        .max_by(|a, b| a.1.total_cmp(&b.1));
    let rating = loudest.map_or(Rating::Clear, |(_, db, _)| rate(db));

    if rating == Rating::Clear {
        // Nothing adverse was found. That is a clear only if both modes were
        // read: an unread mode might have been loud.
        if let Some(blocked) = blocked(findings) {
            return blocked;
        }
    }
    let retrieval = findings
        .modes()
        .into_iter()
        .filter_map(|(_, read)| read.as_ref().ok().map(|(_, retrieval)| *retrieval))
        .reduce(merge)
        .expect("a card is made only when a mode was read");
    let provenance = retrieval.provenance(source(), MatchType::ProximityMetres);

    let (title, summary) = wording(ctx, findings, rating);
    let provenance = match loudest {
        Some((_, _, distance)) => provenance.with_distance_metres(distance),
        None => provenance,
    };
    let mut card = CatchCard::rated(
        NOISE,
        Category::Environment,
        rating,
        provenance,
        title,
        summary,
    )
    .with_caveat(SCOPE);
    if findings
        .modes()
        .iter()
        .any(|(_, read)| matches!(read, Ok((Outcome::NoModelledLevel { .. }, _))))
    {
        card = card.with_caveat(NO_LEVEL_CAVEAT);
    }
    if findings.modes().iter().any(|(_, read)| {
        matches!(
            read,
            Ok((
                Outcome::NoModelledLevel {
                    partly_unmapped: true
                },
                _
            ))
        )
    }) {
        card = card.with_caveat(PARTLY_UNMAPPED_CAVEAT);
    }
    if ctx.precision == Precision::PostcodeCentroidOnly {
        card = card.with_caveat(format!(
            "This is a postcode-level check: it reports the loudest modelled spot within {} m \
             of the postcode's centre, and a property in the postcode may be further from it \
             or nearer to a louder one. Choose the property's address for the level at the \
             building.",
            POSTCODE_REACH_METRES.round()
        ));
    }
    // A mode that could not be read, beside one that found noise.
    for (mode, read) in findings.modes() {
        match read {
            Err(err) => {
                card = card.with_caveat(format!(
                    "{} noise could not be checked this time ({}), so it may add to the level \
                     above.",
                    capitalise(mode.label()),
                    reason_words(err.unavailable_reason()),
                ));
            }
            Ok((Outcome::NoCoverage, _)) => {
                card = card.with_caveat(format!(
                    "The {} noise map has no data for this location, so {} noise is unknown.",
                    mode.label(),
                    mode.label()
                ));
            }
            Ok(_) => {}
        }
    }
    card.with_details(details(ctx, findings))
}

/// The `UNAVAILABLE` card when a mode could not be read and the other did not
/// find anything adverse, or `None` when both were read.
fn blocked(findings: &Findings) -> Option<CatchCard> {
    let transient = findings
        .modes()
        .into_iter()
        .find_map(|(_, read)| read.as_ref().err());
    let no_coverage = findings
        .modes()
        .into_iter()
        .any(|(_, read)| matches!(read, Ok((Outcome::NoCoverage, _))));
    let reason = match (transient, no_coverage) {
        (Some(err), _) => err.unavailable_reason(),
        (None, true) => UnavailableReason::NoPropertyMatch,
        (None, false) => return None,
    };
    let summary = match reason {
        UnavailableReason::Timeout => {
            "Defra's noise map service did not answer in time, so road and rail noise could \
             not be checked. Try again later."
        }
        UnavailableReason::RateLimited => {
            "Defra's noise map service is busy and turned the request away, so road and rail \
             noise could not be checked. Try again later."
        }
        UnavailableReason::NoPropertyMatch => {
            "Defra's noise maps hold no data for this location, so its road and rail noise \
             are not known from this data."
        }
        _ => {
            "Defra's noise map service failed or sent data that could not be read, so road \
             and rail noise could not be checked. Try again later."
        }
    };
    Some(
        CatchCard::unavailable(
            NOISE,
            Category::Environment,
            reason,
            source(),
            "Road and rail noise",
            summary,
        )
        .with_caveat(SCOPE),
    )
}

fn reason_words(reason: UnavailableReason) -> &'static str {
    match reason {
        UnavailableReason::Timeout => "the noise map service did not answer in time",
        UnavailableReason::RateLimited => "the noise map service was busy",
        _ => "the noise map service failed",
    }
}

fn capitalise(word: &str) -> String {
    let mut chars = word.chars();
    chars.next().map_or_else(String::new, |first| {
        first.to_uppercase().chain(chars).collect()
    })
}

fn db(value: f64) -> String {
    format!("{value:.1} dB")
}

/// What one mode found, as a clause that follows "…".
fn clause(ctx: &ReportContext, mode: Mode, read: &Read) -> Option<String> {
    let label = mode.label();
    match read {
        Ok((
            Outcome::Level {
                max_db,
                distance_metres,
                ..
            },
            _,
        )) => {
            let where_ = match (ctx.precision, *distance_metres > 0.0) {
                (Precision::PostcodeCentroidOnly, true) => {
                    format!(", in a spot {} m away", distance_metres.round())
                }
                _ => String::new(),
            };
            Some(format!(
                "{label} noise is modelled at up to {} Lden{where_}",
                db(*max_db)
            ))
        }
        Ok((Outcome::NoModelledLevel { .. }, _)) => Some(format!(
            "no {label} noise is modelled at or above the {} dB mapping cutoff",
            CUTOFF_DB.round()
        )),
        // Said in a caveat instead.
        Ok((Outcome::NoCoverage, _)) | Err(_) => None,
    }
}

fn wording(ctx: &ReportContext, findings: &Findings, rating: Rating) -> (String, String) {
    // The modes that earn the rating, for the title.
    let loud: Vec<&str> = findings
        .modes()
        .into_iter()
        .filter(|(_, read)| {
            matches!(read, Ok((Outcome::Level { max_db, .. }, _)) if rate(*max_db) == rating)
        })
        .map(|(mode, _)| mode.label())
        .collect();
    let title = match rating {
        Rating::Red => format!("Very high modelled {} noise", loud.join(" and ")),
        Rating::Amber => format!("High modelled {} noise", loud.join(" and ")),
        _ => "No high modelled road or rail noise".to_owned(),
    };
    let clauses: Vec<String> = findings
        .modes()
        .into_iter()
        .filter_map(|(mode, read)| clause(ctx, mode, read))
        .collect();
    let rule = match rating {
        Rating::Red => " Levels of 75 dB or more are rated red.",
        Rating::Amber => " Levels of 65 dB or more are rated amber, and 75 dB or more red.",
        _ => " Levels of 65 dB or more would be rated amber, and 75 dB or more red.",
    };
    let summary = format!("{}, {}.{rule}", place(ctx), clauses.join(", and "));
    (title, summary)
}

#[cfg(test)]
#[allow(clippy::unnecessary_wraps)]
mod tests {
    use time::macros::date;
    use undercroft_core::{
        Bng, Coordinates, Country, Freshness, Precision, ReportQuery, Severity, Wgs84,
    };

    use super::*;

    fn ctx(precision: Precision) -> ReportContext {
        ReportContext::new(
            ReportQuery {
                postcode: "BA1 1LN".parse().unwrap(),
                uprn: None,
            },
            precision,
            Coordinates {
                wgs84: Wgs84 {
                    latitude: 51.38,
                    longitude: -2.36,
                },
                bng: Some(Bng {
                    easting: 375_000.0,
                    northing: 164_000.0,
                }),
            },
            Country::England,
        )
    }

    fn retrieval() -> Retrieval {
        Retrieval {
            retrieved_at: time::macros::datetime!(2026-12-11 12:00 UTC),
            freshness: Freshness::Live,
            data_as_of: Some(date!(2023 - 12 - 08)),
        }
    }

    fn level(max_db: f64, distance_metres: f64) -> Read {
        Ok((
            Outcome::Level {
                max_db,
                distance_metres,
                at_point_db: None,
            },
            retrieval(),
        ))
    }

    fn none() -> Read {
        Ok((
            Outcome::NoModelledLevel {
                partly_unmapped: false,
            },
            retrieval(),
        ))
    }

    fn none_partly_unmapped() -> Read {
        Ok((
            Outcome::NoModelledLevel {
                partly_unmapped: true,
            },
            retrieval(),
        ))
    }

    fn no_coverage() -> Read {
        Ok((Outcome::NoCoverage, retrieval()))
    }

    fn failed() -> Read {
        Err(SourceError::from(
            undercroft_upstream::UpstreamError::Timeout,
        ))
    }

    fn card_of(road: Read, rail: Read) -> CatchCard {
        card(&ctx(Precision::BuildingUprn), &Findings { road, rail })
    }

    #[test]
    fn thresholds_are_65_amber_and_75_red() {
        assert_eq!(rate(64.9), Rating::Clear);
        assert_eq!(rate(65.0), Rating::Amber);
        assert_eq!(rate(74.9), Rating::Amber);
        assert_eq!(rate(75.0), Rating::Red);
        assert_eq!(rate(82.3), Rating::Red);
    }

    #[test]
    fn the_worse_mode_wins() {
        let card = card_of(level(66.0, 0.0), level(76.4, 0.0));
        assert_eq!(card.severity(), Severity::Red);
        assert_eq!(card.title(), "Very high modelled rail noise");
        assert!(
            card.summary()
                .contains("road noise is modelled at up to 66.0 dB")
        );
        assert!(
            card.summary()
                .contains("rail noise is modelled at up to 76.4 dB")
        );

        let card = card_of(level(76.0, 0.0), level(70.0, 0.0));
        assert_eq!(card.severity(), Severity::Red);
        assert_eq!(card.title(), "Very high modelled road noise");

        let both = card_of(level(67.0, 0.0), level(66.0, 0.0));
        assert_eq!(both.severity(), Severity::Amber);
        assert_eq!(both.title(), "High modelled road and rail noise");
    }

    #[test]
    fn each_mode_alone_can_rate_the_card() {
        assert_eq!(
            card_of(level(65.0, 0.0), none()).severity(),
            Severity::Amber
        );
        assert_eq!(
            card_of(none(), level(65.0, 0.0)).severity(),
            Severity::Amber
        );
    }

    #[test]
    fn a_clear_card_beside_unmapped_cells_says_part_of_the_area_was_not_assessed() {
        let card = card_of(none_partly_unmapped(), none());
        assert_eq!(card.severity(), Severity::Clear);
        assert!(card.caveats().iter().any(|c| c == PARTLY_UNMAPPED_CAVEAT));
        let plain = card_of(none(), none());
        assert!(!plain.caveats().iter().any(|c| c == PARTLY_UNMAPPED_CAVEAT));
    }

    #[test]
    fn nothing_modelled_is_clear_only_with_the_not_proof_of_quiet_caveat() {
        let card = card_of(none(), none());
        assert_eq!(card.severity(), Severity::Clear);
        assert!(card.caveats().iter().any(|c| c == NO_LEVEL_CAVEAT));
        assert!(card.caveats().iter().any(|c| c == SCOPE));
        assert!(
            card.caveats()
                .iter()
                .any(|c| c == undercroft_core::OPEN_DATA_CAVEAT)
        );
        assert!(card.summary().contains("no road noise is modelled"));
        assert!(card.summary().contains("no rail noise is modelled"));
    }

    #[test]
    fn a_modelled_level_below_the_threshold_is_clear_and_says_the_level() {
        let card = card_of(level(58.3, 0.0), none());
        assert_eq!(card.severity(), Severity::Clear);
        assert!(card.summary().contains("58.3 dB"));
        assert_eq!(
            card.provenance().unwrap().distance_metres,
            Some(0.0),
            "the loudest cell's distance is still stated"
        );
    }

    #[test]
    fn an_unread_mode_never_leaves_a_clear_card() {
        for (road, rail) in [
            (none(), failed()),
            (failed(), none()),
            (level(60.0, 0.0), failed()),
            (failed(), failed()),
        ] {
            let card = card_of(road, rail);
            assert_eq!(card.severity(), Severity::Unavailable);
            assert_eq!(card.unavailable_reason(), Some(UnavailableReason::Timeout));
        }
    }

    #[test]
    fn an_unread_mode_beside_a_loud_one_is_said_in_the_card() {
        let card = card_of(level(67.0, 0.0), failed());
        assert_eq!(card.severity(), Severity::Amber);
        assert!(
            card.caveats()
                .iter()
                .any(|c| c.starts_with("Rail noise could not be checked"))
        );
        assert_eq!(card.details().unwrap()["rail"]["result"], "UNAVAILABLE");
        assert_eq!(card.details().unwrap()["rail"]["reason"], "TIMEOUT");
    }

    #[test]
    fn a_point_outside_the_map_is_never_clear() {
        let card = card_of(no_coverage(), no_coverage());
        assert_eq!(card.severity(), Severity::Unavailable);
        assert_eq!(
            card.unavailable_reason(),
            Some(UnavailableReason::NoPropertyMatch)
        );
        // One mode with no data does not make the other's silence a clear.
        let card = card_of(none(), no_coverage());
        assert_eq!(card.severity(), Severity::Unavailable);
        // But it does not hide a loud one.
        let card = card_of(level(70.0, 0.0), no_coverage());
        assert_eq!(card.severity(), Severity::Amber);
        assert!(
            card.caveats()
                .iter()
                .any(|c| c.contains("rail noise map has no data"))
        );
    }

    #[test]
    fn a_transient_failure_outranks_a_gap_in_the_map() {
        let card = card_of(no_coverage(), failed());
        assert_eq!(card.unavailable_reason(), Some(UnavailableReason::Timeout));
    }

    #[test]
    fn a_postcode_card_states_its_reach_and_the_distance_to_the_loudest_cell() {
        let ctx = ctx(Precision::PostcodeCentroidOnly);
        let card = card(
            &ctx,
            &Findings {
                road: level(68.2, 40.0),
                rail: none(),
            },
        );
        assert_eq!(card.severity(), Severity::Amber);
        assert!(
            card.summary()
                .starts_with("Within 50 m of this postcode's centre, ")
        );
        assert!(card.summary().contains("68.2 dB Lden, in a spot 40 m away"));
        assert!(!card.summary().contains("your home"));
        assert_eq!(card.provenance().unwrap().distance_metres, Some(40.0));
        assert!(
            card.caveats()
                .iter()
                .any(|c| c.contains("postcode-level check"))
        );
        assert_eq!(card.details().unwrap()["sample_reach_metres"], 50.0);
    }

    #[test]
    fn a_building_card_has_no_postcode_caveat() {
        let card = card_of(level(66.0, 0.0), none());
        assert!(card.summary().starts_with("At this property's location, "));
        assert!(
            !card
                .caveats()
                .iter()
                .any(|c| c.contains("postcode-level check"))
        );
    }

    #[test]
    fn provenance_dates_the_data_not_the_read() {
        let card = card_of(level(66.0, 0.0), none());
        let provenance = card.provenance().unwrap();
        assert_eq!(provenance.data_as_of, Some(date!(2023 - 12 - 08)));
        assert_eq!(provenance.match_type, MatchType::ProximityMetres);
        assert_eq!(provenance.source.licence, OGL_V3);
    }

    #[test]
    fn the_stalest_read_dates_the_card() {
        let stale = Retrieval {
            freshness: Freshness::Stale,
            ..retrieval()
        };
        let card = card_of(
            level(66.0, 0.0),
            Ok((
                Outcome::NoModelledLevel {
                    partly_unmapped: false,
                },
                stale,
            )),
        );
        assert_eq!(card.provenance().unwrap().freshness, Freshness::Stale);
    }
}
