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
use undercroft_engine::{ReportContext, Retrieval, SourceError};

use super::model::Hit;

pub const COAL_MINING: CardId = CardId::from_static("ground.coal-mining");

/// What a property's area map is not.
pub const AREA_CAVEAT: &str = "These areas are mapped for planning, not for individual \
    properties. A Coal Authority mining report gives the record for a specific property.";

/// What the two point queries found.
#[derive(Debug, Clone)]
pub struct Findings {
    pub high_risk: Result<Vec<Hit>, SourceError>,
    pub low_risk: Result<Vec<Hit>, SourceError>,
}

pub fn source() -> SourceRef {
    SourceRef::new(
        SourceId::CoalAuthority,
        "Coal Authority Development High Risk Area and Development Low Risk Area (coal mining reporting area)",
        "https://www.gov.uk/government/publications/coal-mining-data-development-high-risk-areas",
        OGL_V3,
    )
}

/// Where the check was made, in words that stay true at the report's
/// precision.
fn place(ctx: &ReportContext) -> &'static str {
    match ctx.precision {
        Precision::BuildingUprn => "This property's location",
        Precision::PostcodeCentroidOnly => "This postcode's centre",
    }
}

pub fn card(ctx: &ReportContext, findings: &Findings, retrieval: &Retrieval) -> CatchCard {
    let place = place(ctx);
    let provenance = || retrieval.provenance(source(), MatchType::ContainedInPolygon);
    let mut details = Map::new();
    details.insert("high_risk_area".into(), json!(state(&findings.high_risk)));
    details.insert("low_risk_area".into(), json!(state(&findings.low_risk)));

    match (&findings.high_risk, &findings.low_risk) {
        (Ok(high), _) if !high.is_empty() => {
            details.insert("coal_mining_area".into(), json!("development_high_risk"));
            CatchCard::rated(
                COAL_MINING,
                Category::Ground,
                Rating::Amber,
                provenance(),
                "Coal mining: Development High Risk Area",
                format!(
                    "{place} is inside a Coal Authority Development High Risk Area: land in the \
                     coal mining reporting area with recorded coal mining features at or near the \
                     surface (such as mine entries, shallow workings or mining-related hazards) \
                     that could affect ground stability. New development here should be supported \
                     by a Coal Mining Risk Assessment. This does not mean this property itself \
                     is affected."
                ),
            )
            .with_caveat(AREA_CAVEAT)
            .with_details(details)
        }
        (Ok(_), Ok(low)) if !low.is_empty() => {
            details.insert("coal_mining_area".into(), json!("development_low_risk"));
            CatchCard::rated(
                COAL_MINING,
                Category::Ground,
                Rating::Info,
                provenance(),
                "Coal mining: reporting area, low risk",
                format!(
                    "{place} is inside the coal mining reporting area, in the part where the \
                     Coal Authority's records show no coal mining features at or near the \
                     surface (a Development Low Risk Area). Unrecorded features may still be \
                     present, so the Coal Authority's standing advice applies to planning \
                     applications here."
                ),
            )
            .with_caveat(AREA_CAVEAT)
            .with_details(details)
        }
        (Ok(_), Ok(_)) => {
            details.insert("coal_mining_area".into(), json!("outside_reporting_area"));
            CatchCard::rated(
                COAL_MINING,
                Category::Ground,
                Rating::Clear,
                provenance(),
                "Coal mining: outside the reporting area",
                format!(
                    "{place} is outside the coal mining reporting area, the coalfields where the \
                     Coal Authority holds records of coal mining."
                ),
            )
            .with_caveat(AREA_CAVEAT)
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
    use undercroft_core::{
        Coordinates, Country, Finding, OPEN_DATA_CAVEAT, ReportQuery, Severity, Wgs84,
    };
    use undercroft_upstream::UpstreamError;

    use super::*;

    fn ctx(precision: Precision) -> ReportContext {
        ReportContext::new(
            ReportQuery {
                postcode: "S70 1AA".parse().unwrap(),
                uprn: None,
            },
            precision,
            Coordinates {
                wgs84: Wgs84 {
                    latitude: 53.55,
                    longitude: -1.48,
                },
                bng: None,
            },
            Country::England,
        )
    }

    fn hit() -> Vec<Hit> {
        vec![Hit {
            feature_type: Some("Development High Risk Area - Subject to Change".into()),
        }]
    }

    fn failed() -> SourceError {
        SourceError::from(UpstreamError::decode("boom"))
    }

    fn card_for(
        high: Result<Vec<Hit>, SourceError>,
        low: Result<Vec<Hit>, SourceError>,
    ) -> CatchCard {
        card(
            &ctx(Precision::PostcodeCentroidOnly),
            &Findings {
                high_risk: high,
                low_risk: low,
            },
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
    fn the_high_risk_area_is_amber() {
        let card = card_for(Ok(hit()), Ok(vec![]));

        assert_eq!(rating(&card), Some(Rating::Amber));
        assert_eq!(card.severity(), Severity::Amber);
        assert!(
            card.summary()
                .starts_with("This postcode's centre is inside")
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
    fn the_wording_follows_the_precision() {
        let card = card(
            &ctx(Precision::BuildingUprn),
            &Findings {
                high_risk: Ok(hit()),
                low_risk: Ok(vec![]),
            },
            &Retrieval::live_now(),
        );

        assert!(
            card.summary()
                .starts_with("This property's location is inside")
        );
    }
}
