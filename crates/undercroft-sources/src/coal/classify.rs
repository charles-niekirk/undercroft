//! The Coal Authority's reporting-area layers into one Catch Card. Pure
//! functions.
//!
//! The coal mining reporting area is the coalfields where the Coal Authority
//! holds mining records. Inside it, the **Development High Risk Area** is
//! the part with recorded features that could affect the surface (mine
//! entries, shallow workings, hazards, mine gas sites, fissures, past
//! surface mining) and the **Development Low Risk Area** is the rest. The two
//! do not overlap, so a point in neither is outside the reporting area.
//!
//! Only what both layers *said* can read as "outside": a layer that failed
//! leaves the card `UNAVAILABLE`, except that a hit in the high risk layer
//! stands whatever the other did.

use serde_json::{Map, json};
use undercroft_core::{
    CardId, CatchCard, Category, MatchType, OGL_V3, Precision, Rating, SourceId, SourceRef,
    UnavailableReason,
};
use undercroft_engine::{Retrieval, SourceError};

use super::model::Hit;

pub const COAL_MINING: CardId = CardId::from_static("ground.coal-mining");

/// What a property's area map is not.
pub const AREA_CAVEAT: &str = "These areas are mapped for planning, not for individual \
    properties. A Coal Authority mining report gives the record for a specific property.";

/// How far from a postcode's centre a reporting area still counts, in
/// metres: the same reach as the radon source's postcode margin. The
/// property may be this far from the centre, and the high risk polygons are
/// small, so a bare point there could miss one the property is in.
pub const POSTCODE_SEARCH_METRES: u32 = 250;

/// How far from the point the layers were asked about: `None` for the point
/// itself, at building precision.
pub fn search_metres(precision: Precision) -> Option<u32> {
    match precision {
        Precision::BuildingUprn => None,
        Precision::PostcodeCentroidOnly => Some(POSTCODE_SEARCH_METRES),
    }
}

/// What the two point queries found.
#[derive(Debug, Clone)]
pub struct Findings {
    pub high_risk: Result<Vec<Hit>, SourceError>,
    pub low_risk: Result<Vec<Hit>, SourceError>,
    /// The distance from the point the layers were asked about, in metres, if
    /// they were not asked about the point alone.
    pub within_metres: Option<u32>,
}

pub fn source() -> SourceRef {
    SourceRef::new(
        SourceId::CoalAuthority,
        "Coal Authority Development High Risk Area and Development Low Risk Area (coal mining reporting area)",
        "https://www.gov.uk/government/publications/coal-mining-data-development-high-risk-areas",
        OGL_V3,
    )
}

/// Where an area was found, in words that stay true at the report's
/// precision: `area` is what is found ("Coal Authority Development High Risk
/// Area"). At a postcode the property may be anywhere within the search
/// distance of the centre, so the area is only said to be that near.
fn found(findings: &Findings, area: &str) -> String {
    match findings.within_metres {
        None => format!("This property's location is inside a {area}"),
        Some(metres) => format!("A {area} lies within {metres} m of this postcode's centre"),
    }
}

/// The same for a property outside every area.
fn not_found(findings: &Findings) -> String {
    const AREA: &str = "the coal mining reporting area (the coalfields where the Coal Authority \
                        holds records of coal mining)";
    match findings.within_metres {
        None => format!("This property's location is outside {AREA}."),
        Some(metres) => {
            format!("No part of {AREA} lies within {metres} m of this postcode's centre.")
        }
    }
}

/// The caveat for a result matched around a postcode's centre.
const POSTCODE_CAVEAT: &str = "Matched around this postcode's centre, not at the property \
    itself. The property may be inside or outside the area; use the property's UPRN for a \
    check at the building.";

pub fn card(findings: &Findings, retrieval: &Retrieval) -> CatchCard {
    let provenance = || match findings.within_metres {
        None => retrieval.provenance(source(), MatchType::ContainedInPolygon),
        // Found within the search distance, not at the point: "within".
        Some(metres) => retrieval
            .provenance(source(), MatchType::ProximityMetres)
            .with_distance_metres(f64::from(metres)),
    };
    let mut details = Map::new();
    details.insert("high_risk_area".into(), json!(state(&findings.high_risk)));
    details.insert("low_risk_area".into(), json!(state(&findings.low_risk)));
    details.insert(
        "search_distance_metres".into(),
        json!(findings.within_metres),
    );
    // A match around a postcode's centre does not say the property is in it.
    let rated = |card: CatchCard| {
        let card = card.with_caveat(AREA_CAVEAT);
        match findings.within_metres {
            None => card,
            Some(_) => card.with_caveat(POSTCODE_CAVEAT),
        }
    };

    match (&findings.high_risk, &findings.low_risk) {
        (Ok(high), _) if !high.is_empty() => {
            details.insert("coal_mining_area".into(), json!("development_high_risk"));
            rated(CatchCard::rated(
                COAL_MINING,
                Category::Ground,
                Rating::Amber,
                provenance(),
                "Coal mining: Development High Risk Area",
                format!(
                    "{}: land in the coal mining reporting area with recorded coal mining \
                     features at or near the surface (such as mine entries, shallow workings \
                     or mining-related hazards) that could affect ground stability. New \
                     development here should be supported by a Coal Mining Risk Assessment. \
                     This does not mean this property itself is affected.",
                    found(findings, "Coal Authority Development High Risk Area"),
                ),
            ))
            .with_details(details)
        }
        (Ok(_), Ok(low)) if !low.is_empty() => {
            details.insert("coal_mining_area".into(), json!("development_low_risk"));
            rated(CatchCard::rated(
                COAL_MINING,
                Category::Ground,
                Rating::Info,
                provenance(),
                "Coal mining: reporting area, low risk",
                format!(
                    "{}, the part of the coal mining reporting area where the Coal \
                     Authority's records show no coal mining features at or near the surface. \
                     Unrecorded features may still be present, so the Coal Authority's \
                     standing advice applies to planning applications here.",
                    found(findings, "Coal Authority Development Low Risk Area"),
                ),
            ))
            .with_details(details)
        }
        (Ok(_), Ok(_)) => {
            details.insert("coal_mining_area".into(), json!("outside_reporting_area"));
            rated(CatchCard::rated(
                COAL_MINING,
                Category::Ground,
                Rating::Clear,
                provenance(),
                "Coal mining: outside the reporting area",
                not_found(findings),
            ))
            .with_details(details)
        }
        // A layer failed, and the other did not find the property in the
        // high risk area: neither "low risk" nor "outside" can be said.
        (high, low) => {
            let err = high.as_ref().err().or(low.as_ref().err());
            unavailable(err.expect("one of the two layers failed"))
        }
    }
}

/// How one layer's answer reads, for the card's details.
fn state(layer: &Result<Vec<Hit>, SourceError>) -> &'static str {
    match layer {
        Ok(hits) if hits.is_empty() => "outside",
        Ok(_) => "inside",
        Err(_) => "unavailable",
    }
}

/// The `UNAVAILABLE` card for a layer that failed.
fn unavailable(err: &SourceError) -> CatchCard {
    let reason = err.unavailable_reason();
    let summary = match reason {
        UnavailableReason::Timeout => {
            "The Coal Authority's map service did not answer in time, so this check could not \
             be made. Try again later."
        }
        UnavailableReason::RateLimited => {
            "The Coal Authority's map service is busy and turned the request away, so this check \
             could not be made. Try again later."
        }
        _ => {
            "The Coal Authority's map service failed or sent data that could not be read, so \
             this check could not be made. Try again later."
        }
    };
    CatchCard::unavailable(
        COAL_MINING,
        Category::Ground,
        reason,
        source(),
        "Coal mining legacy",
        summary,
    )
}

#[cfg(test)]
mod tests {
    use undercroft_core::{Finding, OPEN_DATA_CAVEAT, Severity};
    use undercroft_upstream::UpstreamError;

    use super::*;

    fn hit() -> Vec<Hit> {
        vec![Hit {
            feature_type: Some("Development High Risk Area - Subject to Change".into()),
        }]
    }

    fn failed() -> SourceError {
        SourceError::from(UpstreamError::decode("boom"))
    }

    fn card_at(
        precision: Precision,
        high: Result<Vec<Hit>, SourceError>,
        low: Result<Vec<Hit>, SourceError>,
    ) -> CatchCard {
        card(
            &Findings {
                high_risk: high,
                low_risk: low,
                within_metres: search_metres(precision),
            },
            &Retrieval::live_now(),
        )
    }

    fn card_for(
        high: Result<Vec<Hit>, SourceError>,
        low: Result<Vec<Hit>, SourceError>,
    ) -> CatchCard {
        card_at(Precision::BuildingUprn, high, low)
    }

    fn rating(card: &CatchCard) -> Option<Rating> {
        match card.finding() {
            Finding::Rated { rating, .. } => Some(*rating),
            Finding::Unavailable { .. } => None,
        }
    }

    #[test]
    fn the_high_risk_area_is_amber() {
        let card = card_for(Ok(hit()), Ok(vec![]));

        assert_eq!(rating(&card), Some(Rating::Amber));
        assert_eq!(card.severity(), Severity::Amber);
        assert!(
            card.summary()
                .starts_with("This property's location is inside")
        );
        assert_eq!(
            card.details().unwrap()["coal_mining_area"],
            "development_high_risk"
        );
    }

    #[test]
    fn a_high_risk_hit_stands_when_the_other_layer_failed() {
        let card = card_for(Ok(hit()), Err(failed()));

        assert_eq!(rating(&card), Some(Rating::Amber));
        assert_eq!(card.details().unwrap()["low_risk_area"], "unavailable");
    }

    #[test]
    fn the_low_risk_area_is_info() {
        let card = card_for(Ok(vec![]), Ok(hit()));

        assert_eq!(rating(&card), Some(Rating::Info));
        assert_eq!(
            card.details().unwrap()["coal_mining_area"],
            "development_low_risk"
        );
    }

    #[test]
    fn outside_both_is_clear_with_the_open_data_caveat() {
        let card = card_for(Ok(vec![]), Ok(vec![]));

        assert_eq!(rating(&card), Some(Rating::Clear));
        assert!(card.caveats().iter().any(|c| c == OPEN_DATA_CAVEAT));
        assert_eq!(
            card.details().unwrap()["coal_mining_area"],
            "outside_reporting_area"
        );
    }

    #[test]
    fn a_failed_layer_never_reads_as_outside_or_low_risk() {
        for (high, low) in [
            (Err(failed()), Ok(vec![])),
            (Err(failed()), Ok(hit())),
            (Ok(vec![]), Err(failed())),
            (Err(failed()), Err(failed())),
        ] {
            let card = card_for(high, low);

            assert!(
                matches!(card.finding(), Finding::Unavailable { .. }),
                "{card:?}"
            );
        }
    }

    #[test]
    fn at_a_postcode_a_high_risk_area_nearby_is_amber_and_says_how_near() {
        let card = card_at(Precision::PostcodeCentroidOnly, Ok(hit()), Ok(vec![]));

        assert_eq!(rating(&card), Some(Rating::Amber));
        assert!(
            card.summary().starts_with(
                "A Coal Authority Development High Risk Area lies within 250 m of this \
                 postcode's centre"
            ) || card
                .summary()
                .contains("lies within 250 m of this postcode's centre"),
            "{}",
            card.summary()
        );
        assert!(!card.summary().contains("is inside"));
        assert!(card.caveats().iter().any(|c| c == POSTCODE_CAVEAT));
        let provenance = card.provenance().unwrap();
        assert_eq!(provenance.match_type, MatchType::ProximityMetres);
        assert_eq!(provenance.distance_metres, Some(250.0));
        assert_eq!(card.details().unwrap()["search_distance_metres"], 250);
    }

    #[test]
    fn at_a_postcode_clear_says_only_that_nothing_is_within_the_distance() {
        let card = card_at(Precision::PostcodeCentroidOnly, Ok(vec![]), Ok(vec![]));

        assert_eq!(rating(&card), Some(Rating::Clear));
        let summary = card.summary();
        assert!(
            summary.starts_with("No part of the coal mining reporting area"),
            "{summary}"
        );
        assert!(
            summary.ends_with("lies within 250 m of this postcode's centre."),
            "{summary}"
        );
        assert!(card.caveats().iter().any(|c| c == OPEN_DATA_CAVEAT));
        assert!(card.caveats().iter().any(|c| c == POSTCODE_CAVEAT));
    }

    #[test]
    fn at_a_building_the_point_alone_is_asked_about() {
        let card = card_for(Ok(vec![]), Ok(vec![]));

        assert!(card.caveats().iter().all(|c| c != POSTCODE_CAVEAT));
        assert_eq!(
            card.provenance().unwrap().match_type,
            MatchType::ContainedInPolygon
        );
        assert_eq!(
            card.details().unwrap()["search_distance_metres"],
            serde_json::Value::Null
        );
    }
}
