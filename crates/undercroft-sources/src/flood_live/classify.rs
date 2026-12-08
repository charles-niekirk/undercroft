//! From tested flood areas to the `flood.live` card.
//!
//! One card per report, whatever is found, so a client can replace it in place
//! (the stand-in `UNAVAILABLE` card has the same id).

use serde_json::{Map, Value, json};
use undercroft_core::{CatchCard, Category, MatchType, Precision, Rating, SourceRef};
use undercroft_engine::{ReportContext, Retrieval};

use super::check::{Checked, Payload, Status};
use super::client::WARNINGS_RADIUS_KM;
use super::model::Warning;
use super::{CARD_TITLE, LIVE_CARD};

/// What the EA says about its own service, on every card.
pub const BETA_CAVEAT: &str = "The Environment Agency's real-time flood data is a beta service \
     with no guaranteed level of service. It is not for safety-critical use and does not \
     replace the EA's own warnings: check gov.uk/check-for-flooding.";

/// What live warnings do not say. A report with no warning in force is not a
/// report of no flood risk.
/// Shown when the warning areas or their boundaries could not be refreshed.
pub const STALE_AREAS_CAVEAT: &str = "The flood warning areas used to place this location could \
    not be refreshed from the Environment Agency, so an older copy was used. Areas rarely \
    change, but one redrawn recently may be out of date here.";

pub const LIVE_ONLY_CAVEAT: &str = "These are live warnings and alerts only. They say nothing \
     about long-term flood risk: a property can be at high risk of flooding with no warning \
     in force today.";

/// What the card says, before it is built.
struct Verdict<'a> {
    rating: Rating,
    match_type: MatchType,
    distance_metres: Option<f64>,
    summary: String,
    covering: Vec<(&'a Warning, &'a Checked)>,
}

pub fn classify(
    ctx: &ReportContext,
    payload: &Payload,
    retrieval: &Retrieval,
    source: &SourceRef,
) -> Vec<CatchCard> {
    let verdict = verdict(ctx, payload);

    let mut provenance = retrieval.provenance(source.clone(), verdict.match_type);
    if let Some(metres) = verdict.distance_metres {
        provenance = provenance.with_distance_metres(metres);
    }
    let mut card = CatchCard::rated(
        LIVE_CARD,
        Category::FloodRisk,
        verdict.rating,
        provenance,
        CARD_TITLE,
        verdict.summary,
    )
    .with_details(details(payload, &verdict.covering))
    .with_caveat(LIVE_ONLY_CAVEAT)
    .with_caveat(BETA_CAVEAT);
    if let Some(geometry) = &payload.display {
        card = card.with_geometry(geometry.clone());
    }
    if ctx.precision == Precision::PostcodeCentroidOnly {
        card = card.with_caveat(
            "This uses the centre of the postcode, not the property. A property elsewhere in \
             the postcode may fall in a different warning area.",
        );
    }
    // What was not checked, said as it is. An area with a warning in force that
    // could not be tested was no more severe than the warning shown (otherwise
    // `fetch` would not have produced a card), but it may cover the property too.
    let count = |active: bool| {
        payload
            .areas
            .iter()
            .filter(|a| a.active == active && matches!(a.status, Status::Unchecked))
            .count()
    };
    let (unchecked_in_force, unchecked_other) = (count(true), count(false));
    if unchecked_in_force > 0 {
        card = card.with_caveat(format!(
            "{unchecked_in_force} nearby flood warning {} with a warning in force could not be \
             checked. None is more severe than the one shown here, but this location may be \
             covered by more than one.",
            if unchecked_in_force == 1 {
                "area"
            } else {
                "areas"
            }
        ));
    }
    if unchecked_other > 0 {
        card = card.with_caveat(format!(
            "{unchecked_other} nearby flood warning {} could not be checked, so \"inside a \
             warning area\" context may be missing.",
            if unchecked_other == 1 {
                "area"
            } else {
                "areas"
            }
        ));
    }
    if payload.areas_stale {
        card = card.with_caveat(STALE_AREAS_CAVEAT);
    }
    vec![card]
}

fn verdict<'a>(ctx: &ReportContext, payload: &'a Payload) -> Verdict<'a> {
    let place = place(ctx);
    let covering = payload.covering();

    // A warning or alert in force for an area that contains the point.
    if let Some(&(worst, area)) = covering.first() {
        let mut summary = format!(
            "{} is in force for {}. {} lies inside this area.",
            in_force(worst.level),
            area.label,
            capitalised(&place),
        );
        if covering.len() > 1 {
            let (more, verb) = (
                covering.len() - 1,
                if covering.len() == 2 { "is" } else { "are" },
            );
            summary = format!("{summary} {more} more {verb} also in force here.");
        }
        return Verdict {
            rating: if worst.level <= 2 {
                Rating::Red
            } else {
                Rating::Amber
            },
            match_type: MatchType::ContainedInPolygon,
            distance_metres: None,
            summary,
            covering,
        };
    }

    // Inside an area, but nothing in force for it.
    let inside = payload
        .areas
        .iter()
        .find(|a| matches!(a.status, Status::Inside { .. }));
    if let Some(area) = inside {
        return Verdict {
            rating: Rating::Info,
            match_type: MatchType::ContainedInPolygon,
            distance_metres: None,
            summary: format!(
                "{} lies inside the flood warning area \"{}\", but no warnings or alerts are \
                 in force for it now.",
                capitalised(&place),
                area.label
            ),
            covering,
        };
    }

    // Warnings in force close by, none of them covering the point.
    if let Some((count, nearest)) = nearby(payload) {
        let (noun, verb) = if count == 1 {
            ("warning or alert", "is")
        } else {
            ("warnings and alerts", "are")
        };
        return Verdict {
            rating: Rating::Info,
            match_type: MatchType::ProximityMetres,
            distance_metres: nearest,
            summary: format!(
                "{count} flood {noun} {verb} in force within about {WARNINGS_RADIUS_KM} km, but \
                 none covers {place}."
            ),
            covering,
        };
    }

    // Nothing in force within the search radius: no polygon matched, so the
    // honest match is the search itself (a radius, with no distance to report).
    Verdict {
        rating: Rating::Clear,
        match_type: MatchType::ProximityMetres,
        distance_metres: None,
        summary: format!("No flood warnings or alerts are in force for {place}."),
        covering,
    }
}

/// How many warnings are in force within the search radius, and how far the
/// nearest area is. `None` if none is.
fn nearby(payload: &Payload) -> Option<(usize, Option<f64>)> {
    let active: Vec<&Warning> = payload.warnings.iter().filter(|w| w.is_active()).collect();
    if active.is_empty() {
        return None;
    }
    let nearest = active
        .iter()
        .filter_map(|w| {
            let area = payload.areas.iter().find(|a| a.notation == w.area)?;
            match area.status {
                Status::Outside { distance_metres } => distance_metres,
                _ => None,
            }
        })
        .min_by(f64::total_cmp);
    Some((active.len(), nearest))
}

fn details(payload: &Payload, covering: &[(&Warning, &Checked)]) -> Map<String, Value> {
    let mut details = Map::new();
    details.insert(
        "warnings_as_of".to_owned(),
        json!(
            payload
                .warnings_as_of
                .format(&time::format_description::well_known::Rfc3339)
                .unwrap_or_default()
        ),
    );
    details.insert(
        "warnings_in_force_within_km".to_owned(),
        json!({
            "radius_km": WARNINGS_RADIUS_KM,
            "count": payload.warnings.iter().filter(|w| w.is_active()).count(),
        }),
    );
    if !covering.is_empty() {
        let covering: Vec<Value> = covering
            .iter()
            .map(|(warning, area)| {
                json!({
                    "area": area.label,
                    "area_code": warning.area,
                    "severity": warning.severity,
                    "severity_level": warning.level,
                    "is_tidal": warning.is_tidal,
                    "message": warning.message,
                    "time_raised": warning.time_raised,
                    "time_severity_changed": warning.time_severity_changed,
                    "time_message_changed": warning.time_message_changed,
                })
            })
            .collect();
        details.insert("covering_warnings".to_owned(), Value::Array(covering));
    }
    let inside: Vec<Value> = payload
        .areas
        .iter()
        .filter(|a| matches!(a.status, Status::Inside { .. }))
        .map(|a| json!({ "area": a.label, "area_code": a.notation }))
        .collect();
    if !inside.is_empty() {
        details.insert("inside_areas".to_owned(), Value::Array(inside));
    }
    details
}

fn in_force(level: u8) -> &'static str {
    match level {
        1 => "A Severe Flood Warning (danger to life)",
        2 => "A Flood Warning (flooding is expected)",
        _ => "A Flood Alert (flooding is possible)",
    }
}

/// What the match is about, at the report's precision: never "your home" for
/// a postcode.
fn place(ctx: &ReportContext) -> String {
    match ctx.precision {
        Precision::BuildingUprn => "this property".to_owned(),
        Precision::PostcodeCentroidOnly => {
            format!("the centre of {}", ctx.query.postcode.as_str())
        }
    }
}

fn capitalised(text: &str) -> String {
    let mut chars = text.chars();
    chars.next().map_or_else(String::new, |first| {
        first.to_uppercase().chain(chars).collect()
    })
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use time::macros::datetime;
    use undercroft_core::{
        Coordinates, Country, Freshness, OPEN_DATA_CAVEAT, Severity, SourceId, Wgs84,
    };

    use super::*;

    fn context(precision: Precision) -> ReportContext {
        ReportContext::new(
            undercroft_core::ReportQuery {
                postcode: "OX18 2RZ".parse().unwrap(),
                uprn: None,
            },
            precision,
            Coordinates {
                wgs84: Wgs84 {
                    latitude: 51.5,
                    longitude: -1.5,
                },
                bng: None,
            },
            Country::England,
        )
    }

    fn warning(area: &str, level: u8) -> Warning {
        Warning {
            area: area.to_owned(),
            description: None,
            level,
            severity: Some("Flood alert".to_owned()),
            message: Some("High river levels.".to_owned()),
            is_tidal: Some(false),
            time_raised: Some("2026-12-07T16:30:08".to_owned()),
            time_severity_changed: None,
            time_message_changed: None,
        }
    }

    fn inside(area: &str, active: bool) -> Checked {
        Checked {
            notation: area.to_owned(),
            label: format!("{area} area"),
            active,
            status: Status::Inside {
                geometry: json!({
                    "type": "MultiPolygon",
                    "coordinates": [[[[-2.0, 51.0], [-1.0, 51.0], [-1.0, 52.0], [-2.0, 52.0], [-2.0, 51.0]]]]
                }),
            },
        }
    }

    fn outside(area: &str, distance_metres: Option<f64>) -> Checked {
        Checked {
            notation: area.to_owned(),
            label: format!("{area} area"),
            active: distance_metres.is_some(),
            status: Status::Outside { distance_metres },
        }
    }

    fn unchecked(area: &str) -> Checked {
        Checked {
            notation: area.to_owned(),
            label: format!("{area} area"),
            active: false,
            status: Status::Unchecked,
        }
    }

    fn payload(warnings: Vec<Warning>, areas: Vec<Checked>) -> Payload {
        let mut payload = Payload {
            warnings_as_of: datetime!(2026-12-07 20:00 UTC),
            warnings,
            areas,
            display: None,
            areas_stale: false,
        };
        // What `fetch` does for the area the card is about.
        payload.display = payload
            .shown_area()
            .map(|_| json!({ "type": "MultiPolygon", "coordinates": [] }));
        payload
    }

    fn retrieval() -> Retrieval {
        Retrieval {
            retrieved_at: datetime!(2026-12-07 20:00 UTC),
            freshness: Freshness::Live,
            data_as_of: None,
        }
    }

    fn only_card(ctx: &ReportContext, payload: &Payload) -> CatchCard {
        let cards = classify(ctx, payload, &retrieval(), &super::super::source_ref());
        assert_eq!(cards.len(), 1);
        cards.into_iter().next().unwrap()
    }

    #[test]
    fn warnings_and_severe_warnings_are_red() {
        for level in [1, 2] {
            let card = only_card(
                &context(Precision::PostcodeCentroidOnly),
                &payload(vec![warning("a", level)], vec![inside("a", true)]),
            );
            assert_eq!(card.severity(), Severity::Red, "level {level}");
            assert_eq!(card.id().as_str(), "flood.live");
            assert!(card.geometry().is_some());
            assert!(
                card.summary()
                    .contains("The centre of OX18 2RZ lies inside")
            );
        }
    }

    #[test]
    fn an_alert_is_amber() {
        let card = only_card(
            &context(Precision::PostcodeCentroidOnly),
            &payload(vec![warning("a", 3)], vec![inside("a", true)]),
        );
        assert_eq!(card.severity(), Severity::Amber);
        assert!(card.summary().starts_with("A Flood Alert"));
        let provenance = card.provenance().unwrap();
        assert_eq!(provenance.match_type, MatchType::ContainedInPolygon);
        assert_eq!(provenance.source.id, SourceId::EaFloodWarnings);
        assert_eq!(provenance.source.licence, "OGL-UK-3.0");
    }

    #[test]
    fn the_most_severe_warning_decides() {
        let card = only_card(
            &context(Precision::BuildingUprn),
            &payload(
                vec![warning("alert", 3), warning("warning", 2)],
                vec![inside("alert", true), inside("warning", true)],
            ),
        );
        assert_eq!(card.severity(), Severity::Red);
        assert!(card.summary().contains("warning area"));
        assert!(card.summary().contains("This property lies inside"));
        assert!(card.summary().ends_with("1 more is also in force here."));
        let covering = card.details().unwrap()["covering_warnings"]
            .as_array()
            .unwrap()
            .clone();
        assert_eq!(covering.len(), 2);
        assert_eq!(covering[0]["severity_level"], 2);
    }

    #[test]
    fn a_warning_whose_area_misses_the_point_is_not_a_warning_for_it() {
        let card = only_card(
            &context(Precision::PostcodeCentroidOnly),
            &payload(vec![warning("a", 1)], vec![outside("a", Some(1_800.0))]),
        );
        assert_eq!(card.severity(), Severity::Info);
        let provenance = card.provenance().unwrap();
        assert_eq!(provenance.match_type, MatchType::ProximityMetres);
        assert_eq!(provenance.distance_metres, Some(1_800.0));
        assert!(
            card.summary()
                .contains("none covers the centre of OX18 2RZ")
        );
        assert!(card.geometry().is_none());
    }

    #[test]
    fn inside_an_area_with_nothing_in_force_is_info() {
        let card = only_card(
            &context(Precision::PostcodeCentroidOnly),
            // A withdrawn warning is not in force.
            &payload(vec![warning("a", 4)], vec![inside("a", false)]),
        );
        assert_eq!(card.severity(), Severity::Info);
        assert!(
            card.summary()
                .contains("no warnings or alerts are in force")
        );
        assert!(card.geometry().is_some());
    }

    #[test]
    fn nothing_in_force_is_clear_but_never_says_no_flood_risk() {
        let card = only_card(
            &context(Precision::PostcodeCentroidOnly),
            &payload(vec![warning("a", 4)], vec![outside("a", None)]),
        );
        assert_eq!(card.severity(), Severity::Clear);
        let provenance = card.provenance().unwrap();
        assert_eq!(provenance.match_type, MatchType::ProximityMetres);
        assert_eq!(provenance.distance_metres, None);
        assert!(card.caveats().contains(&OPEN_DATA_CAVEAT.to_owned()));
        assert!(
            card.caveats()
                .iter()
                .any(|c| c.contains("long-term flood risk"))
        );
        assert!(!card.summary().to_lowercase().contains("no flood risk"));
    }

    #[test]
    fn every_card_carries_the_beta_disclaimer() {
        let ctx = context(Precision::PostcodeCentroidOnly);
        for payload in [
            payload(vec![], vec![]),
            payload(vec![warning("a", 3)], vec![inside("a", true)]),
            payload(vec![], vec![inside("a", false)]),
        ] {
            let card = only_card(&ctx, &payload);
            assert!(
                card.caveats().iter().any(|c| c.contains("beta service")),
                "{:?}",
                card.caveats()
            );
        }
    }

    #[test]
    fn areas_that_could_not_be_checked_are_admitted() {
        let card = only_card(
            &context(Precision::BuildingUprn),
            &payload(vec![], vec![unchecked("a"), unchecked("b")]),
        );
        assert_eq!(card.severity(), Severity::Clear);
        assert!(
            card.caveats()
                .iter()
                .any(|c| c.starts_with("2 nearby flood warning areas could not be checked"))
        );
        // At building precision there is no postcode-centre caveat.
        assert!(
            !card
                .caveats()
                .iter()
                .any(|c| c.contains("centre of the postcode"))
        );
    }

    #[test]
    fn an_unchecked_area_with_a_warning_in_force_is_described_as_such() {
        let mut unchecked_active = unchecked("b");
        unchecked_active.active = true;
        let card = only_card(
            &context(Precision::BuildingUprn),
            &payload(
                vec![warning("a", 2), warning("b", 3)],
                vec![inside("a", true), unchecked_active],
            ),
        );
        assert_eq!(card.severity(), Severity::Red);
        assert!(card.caveats().iter().any(|c| c.starts_with(
            "1 nearby flood warning area with a warning in force could not be checked. None is \
             more severe"
        )));
    }
}
