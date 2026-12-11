//! The radon atlas's grid squares into one Catch Card. Pure functions.
//!
//! The atlas gives each 1 km grid square the *highest* radon potential found
//! within it, so a square says what the worst part of its square is like, not
//! what a home in it is like. It is indicative by design, and so is read
//! conservatively, in two ways:
//!
//! - **Near an edge, the neighbour counts.** Every square within the
//!   [margin](margin_metres) of the property's point is looked at, and the
//!   card is rated by the highest class among them.
//! - **A missing square is not "low".** If only a neighbour within the margin
//!   is missing a low class is not reported as `CLEAR`. If the property's own
//!   square is missing, a high (10%+) neighbour within the margin still
//!   rates the card, with a note of the gap; otherwise there is no finding.

use std::ops::RangeInclusive;

use serde_json::{Map, json};
use undercroft_core::{
    CardId, CatchCard, Category, MatchType, OGL_V3, Precision, Rating, SourceId, SourceRef,
    UnavailableReason,
};
use undercroft_engine::{ReportContext, Retrieval};
use undercroft_ingest::RadonSquare;

pub const RADON: CardId = CardId::from_static("ground.radon");

/// The atlas's own caveat, in other words: it is indicative.
pub const INDICATIVE_CAVEAT: &str = "The atlas is indicative: it shows the highest radon \
    potential found anywhere in each 1 km grid square, not the level in an individual home. \
    Only a radon test measures a home's level.";

/// How far from the property's point a neighbouring square still counts, in
/// metres, for a report at building precision. A UPRN's point is accurate to
/// a few metres, but the atlas is drawn at about 1:1,000,000.
pub const BUILDING_MARGIN_METRES: f64 = 100.0;

/// The same for a report at postcode precision, where the point is the
/// postcode's centre and the property may be a few hundred metres from it.
pub const POSTCODE_MARGIN_METRES: f64 = 250.0;

/// A square's side, in metres.
const SQUARE_METRES: f64 = 1000.0;

/// What the radon grid said about a property's point.
#[derive(Debug, Clone, PartialEq)]
pub struct Findings {
    /// The point, in British National Grid metres.
    pub easting: f64,
    pub northing: f64,
    /// How far from the point squares were looked for.
    pub margin_metres: f64,
    /// The squares the atlas has among those looked for.
    pub squares: Vec<RadonSquare>,
}

pub fn margin_metres(precision: Precision) -> f64 {
    match precision {
        Precision::BuildingUprn => BUILDING_MARGIN_METRES,
        Precision::PostcodeCentroidOnly => POSTCODE_MARGIN_METRES,
    }
}

/// The squares (as the kilometres of their south-west corners) that lie
/// within `margin` metres, in each direction, of the point.
#[allow(clippy::cast_possible_truncation)]
pub fn wanted(
    easting: f64,
    northing: f64,
    margin: f64,
) -> (RangeInclusive<i32>, RangeInclusive<i32>) {
    let km = |metres: f64| (metres / SQUARE_METRES).floor() as i32;
    (
        km(easting - margin)..=km(easting + margin),
        km(northing - margin)..=km(northing + margin),
    )
}

pub fn source() -> SourceRef {
    SourceRef::new(
        SourceId::Radon,
        "BGS/UKHSA Indicative Atlas of Radon in Great Britain (1 km grid, v3)",
        "https://www.bgs.ac.uk/datasets/radon-data-indicative-atlas-of-radon/",
        OGL_V3,
    )
}

/// The card for a property the atlas has no square for.
fn no_square() -> CatchCard {
    CatchCard::unavailable(
        RADON,
        Category::Ground,
        UnavailableReason::NoPropertyMatch,
        source(),
        "Radon potential",
        "The radon atlas has no grid square for this location, so its radon potential is \
         not known from this data. Check with the local council, or order a radon report \
         from UKHSA.",
    )
}

/// What a radon class means: the share of homes estimated to be at or above
/// the Action Level (200 Bq/m³), from the atlas's user guide.
fn band(class: i16) -> &'static str {
    match class {
        1 => "less than 1%",
        2 => "1% to less than 3%",
        3 => "3% to less than 5%",
        4 => "5% to less than 10%",
        5 => "10% to less than 30%",
        _ => "30% or more",
    }
}

fn place(ctx: &ReportContext) -> &'static str {
    match ctx.precision {
        Precision::BuildingUprn => "This property's location",
        Precision::PostcodeCentroidOnly => "This postcode's centre",
    }
}

#[allow(clippy::cast_possible_truncation)]
pub fn card(ctx: &ReportContext, findings: &Findings, retrieval: &Retrieval) -> CatchCard {
    let (east, north) = wanted(findings.easting, findings.northing, findings.margin_metres);
    let looked_for =
        i32::try_from(east.clone().count() * north.clone().count()).unwrap_or(i32::MAX);
    // Only the squares within the margin, whatever else the lookup returned.
    let squares: Vec<&RadonSquare> = findings
        .squares
        .iter()
        .filter(|s| east.contains(&s.easting_km) && north.contains(&s.northing_km))
        .collect();
    let own = (
        (findings.easting / SQUARE_METRES).floor() as i32,
        (findings.northing / SQUARE_METRES).floor() as i32,
    );
    let own_class = squares
        .iter()
        .find(|s| (s.easting_km, s.northing_km) == own)
        .map(|s| s.class_max);
    let highest = squares.iter().map(|s| s.class_max).max();
    let Some(highest) = highest else {
        return no_square();
    };
    // The property's own square is missing (coast, a gap, or a point outside
    // Great Britain). No class there is no finding, unless a neighbour within
    // the margin is already high enough to say something: a gap must not hide
    // that.
    if own_class.is_none() && highest < 5 {
        return no_square();
    }
    let missing = looked_for - i32::try_from(squares.len()).unwrap_or(i32::MAX);
    let place = place(ctx);
    let margin = findings.margin_metres;

    // Where the highest class came from, in words.
    let own_missing = own_class.is_none();
    let reach = if own_missing {
        format!(
            "The atlas has no grid square for {}, but it is within {margin:.0} m of a square \
             with {} (class {highest}).",
            place.to_lowercase(),
            band_phrase(highest),
        )
    } else if let Some(own_class) = own_class.filter(|own| *own < highest) {
        format!(
            "{place} is in a 1 km grid square with radon potential {} (class {own_class}), but \
             is within {margin:.0} m of a square with {} (class {highest}).",
            band_phrase(own_class),
            band_phrase(highest),
        )
    } else {
        format!(
            "{place} is in a 1 km grid square where the highest radon potential is {} \
             (class {highest}).",
            band_phrase(highest),
        )
    };

    let (rating, title, summary) = match highest {
        5 | 6 => (
            Rating::Amber,
            "High radon potential",
            format!(
                "{reach} That is the share of homes estimated to be at or above the radon \
                 Action Level, for the worst part of the square, so this property's own \
                 potential may be lower. UKHSA recommends testing homes in areas like this, \
                 and new buildings here need radon protective measures."
            ),
        ),
        2..=4 => (
            Rating::Info,
            "Radon Affected Area",
            format!(
                "{reach} Areas where 1% or more of homes are estimated to be at or above the \
                 radon Action Level are UKHSA's radon Affected Areas. A radon test shows a \
                 home's actual level."
            ),
        ),
        _ if missing > 0 => (
            Rating::Info,
            "Radon potential could not be fully checked",
            format!(
                "{reach} The atlas has no data for {missing} neighbouring square{} within \
                 {margin:.0} m, so a low potential cannot be confirmed here.",
                if missing == 1 { "" } else { "s" }
            ),
        ),
        _ => (
            Rating::Clear,
            "Low radon potential",
            format!("{reach} UKHSA does not class areas below 1% as radon Affected Areas."),
        ),
    };

    let details = details((own_class, highest), own, margin, (looked_for, missing));

    CatchCard::rated(
        RADON,
        Category::Ground,
        rating,
        retrieval.provenance(source(), MatchType::ContainedInPolygon),
        title,
        summary,
    )
    .with_caveat(INDICATIVE_CAVEAT)
    .with_details(details)
}

/// The card's `details`.
fn details(
    (own_class, highest): (Option<i16>, i16),
    own: (i32, i32),
    margin: f64,
    (looked_for, missing): (i32, i32),
) -> Map<String, serde_json::Value> {
    let mut details = Map::new();
    details.insert("radon_class".into(), json!(own_class));
    details.insert("highest_class_nearby".into(), json!(highest));
    details.insert("potential".into(), json!(band(highest)));
    details.insert("grid_square_km".into(), json!([own.0, own.1]));
    details.insert("margin_metres".into(), json!(margin));
    details.insert("squares_checked".into(), json!(looked_for));
    details.insert("squares_missing".into(), json!(missing));
    details
}

/// `a potential of 10% to less than 30%`-style phrase for a class.
fn band_phrase(class: i16) -> String {
    format!("{} of homes at or above the Action Level", band(class))
}

#[cfg(test)]
mod tests {
    use undercroft_core::{
        Bng, Coordinates, Country, Finding, OPEN_DATA_CAVEAT, ReportQuery, Severity, Wgs84,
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
                    northing: 165_000.0,
                }),
            },
            Country::England,
        )
    }

    fn square(e: i32, n: i32, class_max: i16) -> RadonSquare {
        RadonSquare {
            easting_km: e,
            northing_km: n,
            class_max,
        }
    }

    fn findings(easting: f64, northing: f64, margin: f64, squares: &[RadonSquare]) -> Findings {
        Findings {
            easting,
            northing,
            margin_metres: margin,
            squares: squares.to_vec(),
        }
    }

    fn rated(findings: &Findings) -> CatchCard {
        card(
            &ctx(Precision::BuildingUprn),
            findings,
            &Retrieval::live_now(),
        )
    }

    fn rating(card: &CatchCard) -> Option<Rating> {
        match card.finding() {
            Finding::Rated { rating, .. } => Some(*rating),
            Finding::Unavailable { .. } => None,
        }
    }

    #[test]
    fn the_squares_within_the_margin() {
        // In the middle of a square: just that one.
        assert_eq!(wanted(375_500.0, 165_500.0, 100.0), (375..=375, 165..=165));
        // 50 m from the west edge and 20 m from the south edge: four squares.
        assert_eq!(wanted(375_050.0, 165_020.0, 100.0), (374..=375, 164..=165));
        // Exactly 100 m from the east edge counts the neighbour.
        assert_eq!(wanted(375_900.0, 165_500.0, 100.0), (375..=376, 165..=165));
        // Just inside the margin does not.
        assert_eq!(wanted(375_899.0, 165_500.0, 100.0), (375..=375, 165..=165));
        // Exactly on an edge.
        assert_eq!(wanted(375_000.0, 165_000.0, 0.0), (375..=375, 165..=165));
    }

    #[test]
    fn ten_percent_or_more_is_amber() {
        for class in [5, 6] {
            let card = rated(&findings(
                375_500.0,
                165_500.0,
                100.0,
                &[square(375, 165, class)],
            ));

            assert_eq!(rating(&card), Some(Rating::Amber), "class {class}");
            assert_eq!(card.severity(), Severity::Amber);
        }
    }

    #[test]
    fn classes_two_to_four_are_info() {
        for class in [2, 3, 4] {
            let card = rated(&findings(
                375_500.0,
                165_500.0,
                100.0,
                &[square(375, 165, class)],
            ));

            assert_eq!(rating(&card), Some(Rating::Info), "class {class}");
        }
    }

    #[test]
    fn class_one_with_every_square_present_is_clear_with_the_open_data_caveat() {
        let card = rated(&findings(
            375_500.0,
            165_500.0,
            100.0,
            &[square(375, 165, 1)],
        ));

        assert_eq!(rating(&card), Some(Rating::Clear));
        assert!(card.caveats().iter().any(|c| c == OPEN_DATA_CAVEAT));
        assert!(card.caveats().iter().any(|c| c == INDICATIVE_CAVEAT));
    }

    #[test]
    fn a_high_neighbour_within_the_margin_beats_a_low_own_square() {
        // 50 m from the east edge: the square to the east has class 6.
        let card = rated(&findings(
            375_950.0,
            165_500.0,
            100.0,
            &[square(375, 165, 1), square(376, 165, 6)],
        ));

        assert_eq!(rating(&card), Some(Rating::Amber));
        let details = card.details().unwrap();
        assert_eq!(details["radon_class"], 1);
        assert_eq!(details["highest_class_nearby"], 6);
        assert!(
            card.summary().contains("within 100 m of a square"),
            "{}",
            card.summary()
        );
    }

    #[test]
    fn a_high_neighbour_beyond_the_margin_does_not_count() {
        let card = rated(&findings(
            375_500.0,
            165_500.0,
            100.0,
            &[square(375, 165, 1), square(376, 165, 6)],
        ));

        assert_eq!(rating(&card), Some(Rating::Clear));
    }

    #[test]
    fn a_missing_neighbour_within_the_margin_is_never_clear() {
        // 50 m from the east edge, class 1 here, and no square to the east.
        let card = rated(&findings(
            375_950.0,
            165_500.0,
            100.0,
            &[square(375, 165, 1)],
        ));

        assert_eq!(rating(&card), Some(Rating::Info));
        assert_eq!(card.details().unwrap()["squares_missing"], 1);
        assert!(card.summary().contains("cannot be confirmed"));
    }

    #[test]
    fn a_missing_neighbour_does_not_hide_a_higher_class() {
        let card = rated(&findings(
            375_950.0,
            165_500.0,
            100.0,
            &[square(375, 165, 5)],
        ));

        assert_eq!(rating(&card), Some(Rating::Amber));
    }

    #[test]
    fn a_missing_own_square_with_nothing_high_nearby_is_no_finding() {
        // The neighbours are there, the property's own square is not.
        for squares in [
            vec![],
            vec![square(376, 165, 1)],
            vec![square(376, 165, 4), square(374, 165, 2)],
        ] {
            let card = rated(&findings(375_950.0, 165_500.0, 100.0, &squares));

            assert_eq!(rating(&card), None, "{squares:?}");
            assert_eq!(
                card.unavailable_reason(),
                Some(UnavailableReason::NoPropertyMatch)
            );
        }
    }

    #[test]
    fn a_missing_own_square_does_not_hide_a_high_neighbour() {
        let card = rated(&findings(
            375_950.0,
            165_500.0,
            100.0,
            &[square(376, 165, 6)],
        ));

        assert_eq!(rating(&card), Some(Rating::Amber));
        assert!(
            card.summary().contains("no grid square"),
            "{}",
            card.summary()
        );
        let details = card.details().unwrap();
        assert_eq!(details["radon_class"], serde_json::Value::Null);
        assert_eq!(details["highest_class_nearby"], 6);
        assert_eq!(details["squares_missing"], 1);
    }

    #[test]
    fn a_wider_margin_at_postcode_precision() {
        assert!(
            margin_metres(Precision::PostcodeCentroidOnly) > margin_metres(Precision::BuildingUprn)
        );
        let card = card(
            &ctx(Precision::PostcodeCentroidOnly),
            &findings(
                375_800.0,
                165_500.0,
                POSTCODE_MARGIN_METRES,
                &[square(375, 165, 1), square(376, 165, 5)],
            ),
            &Retrieval::live_now(),
        );

        assert_eq!(rating(&card), Some(Rating::Amber));
        assert!(card.summary().starts_with("This postcode's centre"));
    }
}
