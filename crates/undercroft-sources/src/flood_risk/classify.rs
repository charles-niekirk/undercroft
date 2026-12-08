//! Flood zone and NaFRA2 matches into Catch Cards. Pure functions.
//!
//! Each dataset gets its own card, because they answer different questions
//! and can disagree: Flood Zones ignore defences (Hull's centre is Flood Zone
//! 3) while the rivers and sea bands account for them (the same point is
//! "Very low"), and surface water is a separate hazard altogether.

use std::collections::BTreeSet;

use serde_json::{Map, Value, json};
use undercroft_core::{
    CardId, CatchCard, Category, MatchType, OGL_V3, Precision, Rating, SourceId, SourceRef,
    UnavailableReason,
};
use undercroft_engine::{ReportContext, Retrieval, SourceError};

use super::model::{BandMatch, FloodZone, RiskBand, ZoneMatch};

pub const ZONE: CardId = CardId::from_static("flood.zone");
pub const RIVERS_AND_SEA: CardId = CardId::from_static("flood.rivers-sea");
pub const SURFACE_WATER: CardId = CardId::from_static("flood.surface-water");

/// The EA's own caveat, carried by every card. The datasets' descriptions
/// say they are "not suitable for identifying whether an individual property
/// will flood".
pub const INDIVIDUAL_PROPERTY_CAVEAT: &str = "The Environment Agency says this data shows the \
    flood risk to areas of land and is not suitable for identifying whether an individual \
    property will flood.";

/// The Flood Zones card's extra caveat.
pub const ZONES_IGNORE_DEFENCES: &str = "Flood zones ignore flood defences and are used for \
    planning decisions. The rivers and sea risk band takes defences into account.";

/// What the three point queries found. A dataset whose query failed is
/// shown as its own `UNAVAILABLE` card, so one slow layer does not hide the
/// others' findings. Each answer comes with its own [`Retrieval`], so each
/// card says how its own dataset was fetched: one served stale does not mark
/// the others stale.
#[derive(Debug, Clone)]
pub struct Findings {
    pub zones: Result<(Vec<ZoneMatch>, Retrieval), SourceError>,
    pub rivers_and_sea: Result<(Vec<BandMatch>, Retrieval), SourceError>,
    pub surface_water: Result<(Vec<BandMatch>, Retrieval), SourceError>,
}

/// The two NaFRA2 layers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Layer {
    RiversAndSea,
    SurfaceWater,
}

impl Layer {
    fn id(self) -> CardId {
        match self {
            Self::RiversAndSea => RIVERS_AND_SEA,
            Self::SurfaceWater => SURFACE_WATER,
        }
    }

    fn hazard(self) -> &'static str {
        match self {
            Self::RiversAndSea => "rivers and the sea",
            Self::SurfaceWater => "surface water",
        }
    }

    fn source(self) -> SourceRef {
        match self {
            Self::RiversAndSea => SourceRef::new(
                SourceId::EaFloodRisk,
                "Risk of Flooding from Rivers and Sea (NaFRA2, rofrs_4band)",
                "https://environment.data.gov.uk/dataset/96ab4342-82c1-4095-87f1-0082e8d84ef1",
                OGL_V3,
            ),
            Self::SurfaceWater => SourceRef::new(
                SourceId::EaFloodRisk,
                "Risk of Flooding from Surface Water (NaFRA2, rofsw)",
                "https://environment.data.gov.uk/dataset/b5aaa28d-6eb9-460e-8d6f-43caa71fbe0e",
                OGL_V3,
            ),
        }
    }
}

/// The Flood Map for Planning dataset.
pub fn zones_source() -> SourceRef {
    SourceRef::new(
        SourceId::EaFloodRisk,
        "Flood Map for Planning: Flood Zones 2 and 3 (rivers and sea)",
        "https://environment.data.gov.uk/dataset/04532375-a198-476e-985e-0579a0a11b47",
        OGL_V3,
    )
}

/// Three cards, one per dataset, in a fixed order, each stamped with its own
/// dataset's retrieval.
pub fn cards(ctx: &ReportContext, findings: &Findings) -> Vec<CatchCard> {
    let (zones, zones_retrieval) = split(&findings.zones);
    let (rivers_and_sea, rivers_and_sea_retrieval) = split(&findings.rivers_and_sea);
    let (surface_water, surface_water_retrieval) = split(&findings.surface_water);
    vec![
        zone_card(ctx, &zones, &zones_retrieval),
        band_card(
            ctx,
            Layer::RiversAndSea,
            &rivers_and_sea,
            &rivers_and_sea_retrieval,
        ),
        band_card(
            ctx,
            Layer::SurfaceWater,
            &surface_water,
            &surface_water_retrieval,
        ),
    ]
}

/// One dataset's answer and its retrieval. A failed query has no retrieval;
/// its card is `UNAVAILABLE` and carries no provenance, so any will do.
fn split<T: Clone>(
    read: &Result<(T, Retrieval), SourceError>,
) -> (Result<T, SourceError>, Retrieval) {
    match read {
        Ok((value, retrieval)) => (Ok(value.clone()), *retrieval),
        Err(err) => (Err(err.clone()), Retrieval::live_now()),
    }
}

/// Where the check was made, in words that stay true at the report's
/// precision.
fn place(ctx: &ReportContext) -> &'static str {
    match ctx.precision {
        Precision::BuildingUprn => "This property's location",
        Precision::PostcodeCentroidOnly => "This postcode's centre",
    }
}

pub fn zone_card(
    ctx: &ReportContext,
    zones: &Result<Vec<ZoneMatch>, SourceError>,
    retrieval: &Retrieval,
) -> CatchCard {
    let source = zones_source();
    let matches = match zones {
        Ok(matches) => matches,
        Err(err) => {
            return unavailable(ZONE, "Flood zone (rivers and the sea)", source, err)
                .with_caveat(INDIVIDUAL_PROPERTY_CAVEAT);
        }
    };
    let place = place(ctx);
    let worst = matches.iter().map(|m| m.zone).max();
    let (rating, title, summary) = match worst {
        Some(FloodZone::Zone3) => (
            Rating::Red,
            "Flood Zone 3 (rivers and the sea)",
            format!(
                "{place} is in Flood Zone 3: land with a 1% (1 in 100) or greater chance of \
                 flooding from rivers each year, or 0.5% (1 in 200) or greater from the sea, \
                 ignoring flood defences."
            ),
        ),
        Some(FloodZone::Zone2) => (
            Rating::Amber,
            "Flood Zone 2 (rivers and the sea)",
            format!(
                "{place} is in Flood Zone 2: land with between a 0.1% (1 in 1,000) and 1% \
                 (1 in 100) chance of flooding from rivers each year, or between 0.1% and \
                 0.5% (1 in 200) from the sea, ignoring flood defences."
            ),
        ),
        None => (
            Rating::Clear,
            "Flood Zone 1 (rivers and the sea)",
            format!(
                "{place} is in Flood Zone 1: outside Flood Zones 2 and 3, with less than a \
                 0.1% (1 in 1,000) chance of flooding from rivers or the sea each year."
            ),
        ),
    };
    let of_worst: Vec<&ZoneMatch> = matches.iter().filter(|m| Some(m.zone) == worst).collect();
    let mut details = Map::new();
    details.insert(
        "flood_zone".into(),
        json!(worst.map_or("FZ1", FloodZone::code)),
    );
    details.insert(
        "flood_sources".into(),
        distinct(of_worst.iter().filter_map(|m| m.flood_source.as_deref())),
    );
    details.insert(
        "origins".into(),
        distinct(of_worst.iter().filter_map(|m| m.origin.as_deref())),
    );

    CatchCard::rated(
        ZONE,
        Category::FloodRisk,
        rating,
        retrieval.provenance(source, MatchType::ContainedInPolygon),
        title,
        summary,
    )
    .with_caveat(INDIVIDUAL_PROPERTY_CAVEAT)
    .with_caveat(ZONES_IGNORE_DEFENCES)
    .with_details(details)
}

pub fn band_card(
    ctx: &ReportContext,
    layer: Layer,
    bands: &Result<Vec<BandMatch>, SourceError>,
    retrieval: &Retrieval,
) -> CatchCard {
    let hazard = layer.hazard();
    let source = layer.source();
    let matches = match bands {
        Ok(matches) => matches,
        Err(err) => {
            let title = format!("Flood risk from {hazard}");
            return unavailable(layer.id(), title, source, err)
                .with_caveat(INDIVIDUAL_PROPERTY_CAVEAT);
        }
    };
    let place = place(ctx);
    let worst = matches.iter().map(|m| m.band).max();
    let defences = match layer {
        Layer::RiversAndSea => ", taking flood defences into account",
        Layer::SurfaceWater => "",
    };
    let (rating, title, summary) = match worst {
        Some(band) => {
            let rating = match band {
                RiskBand::High => Rating::Red,
                RiskBand::Medium => Rating::Amber,
                RiskBand::Low | RiskBand::VeryLow => Rating::Clear,
            };
            let level = band.label().to_lowercase();
            let chance = match band {
                RiskBand::High => "a 3.3% (1 in 30) or greater chance",
                RiskBand::Medium => "between a 1% (1 in 100) and 3.3% (1 in 30) chance",
                RiskBand::Low => "between a 0.1% (1 in 1,000) and 1% (1 in 100) chance",
                RiskBand::VeryLow => "less than a 0.1% (1 in 1,000) chance",
            };
            (
                rating,
                format!("{} risk of flooding from {hazard}", band.label()),
                format!(
                    "{place} is in an area at {level} risk of flooding from {hazard}: \
                     {chance} each year{defences}."
                ),
            )
        }
        // Outside every band polygon: what the EA's long-term flood risk
        // service calls very low risk, for both layers. (The rivers and sea
        // layer also has explicit "Very low" polygons, e.g. behind defences.)
        None => (
            Rating::Clear,
            format!("Very low risk of flooding from {hazard}"),
            format!(
                "{place} is outside the areas the Environment Agency's national flood risk \
                 assessment shows at risk of flooding from {hazard}, which it describes as \
                 very low risk: less than a 0.1% (1 in 1,000) chance each year."
            ),
        ),
    };
    let mut details = Map::new();
    details.insert(
        "risk_band".into(),
        worst.map_or(Value::Null, |band| json!(band.label())),
    );
    let confidences: Vec<&str> = matches
        .iter()
        .filter(|m| Some(m.band) == worst)
        .filter_map(|m| m.confidence.as_deref())
        .collect();
    if !confidences.is_empty() {
        details.insert("confidence".into(), distinct(confidences.into_iter()));
    }

    CatchCard::rated(
        layer.id(),
        Category::FloodRisk,
        rating,
        retrieval.provenance(source, MatchType::ContainedInPolygon),
        title,
        summary,
    )
    .with_caveat(INDIVIDUAL_PROPERTY_CAVEAT)
    .with_details(details)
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
    CatchCard::unavailable(id, Category::FloodRisk, reason, source, title, summary)
}

/// Sorted, de-duplicated strings as a JSON array.
fn distinct<'a>(values: impl Iterator<Item = &'a str>) -> Value {
    json!(values.collect::<BTreeSet<_>>())
}

#[cfg(test)]
mod tests {
    use time::macros::datetime;
    use undercroft_core::{
        Coordinates, Country, Freshness, OPEN_DATA_CAVEAT, ReportQuery, Severity, Wgs84,
    };
    use undercroft_upstream::UpstreamError;

    use super::*;

    fn ctx(precision: Precision) -> ReportContext {
        ReportContext::new(
            ReportQuery {
                postcode: "GL20 5SL".parse().unwrap(),
                uprn: None,
            },
            precision,
            Coordinates {
                wgs84: Wgs84 {
                    latitude: 51.992_084,
                    longitude: -2.159_33,
                },
                bng: None,
            },
            Country::England,
        )
    }

    fn retrieval() -> Retrieval {
        Retrieval {
            retrieved_at: datetime!(2026-12-07 21:00 UTC),
            freshness: Freshness::Live,
            data_as_of: None,
        }
    }

    fn zone(zone: FloodZone, source: &str, origin: &str) -> ZoneMatch {
        ZoneMatch {
            zone,
            flood_source: Some(source.into()),
            origin: Some(origin.into()),
        }
    }

    fn band(band: RiskBand) -> BandMatch {
        BandMatch {
            band,
            confidence: None,
        }
    }

    fn zones(matches: Vec<ZoneMatch>) -> CatchCard {
        zone_card(
            &ctx(Precision::PostcodeCentroidOnly),
            &Ok(matches),
            &retrieval(),
        )
    }

    fn bands(layer: Layer, matches: Vec<BandMatch>) -> CatchCard {
        band_card(
            &ctx(Precision::PostcodeCentroidOnly),
            layer,
            &Ok(matches),
            &retrieval(),
        )
    }

    fn upstream(err: UpstreamError) -> SourceError {
        SourceError::from(err)
    }

    #[test]
    fn flood_zones_rate_three_red_two_amber_one_clear() {
        let fz3 = zones(vec![
            zone(FloodZone::Zone2, "river", "modelled"),
            zone(FloodZone::Zone3, "river and sea", "modelled and recorded"),
            zone(FloodZone::Zone3, "river", "modelled"),
        ]);
        assert_eq!(fz3.severity(), Severity::Red);
        assert_eq!(fz3.title(), "Flood Zone 3 (rivers and the sea)");
        assert!(
            fz3.summary()
                .starts_with("This postcode's centre is in Flood Zone 3")
        );
        let details = fz3.details().unwrap();
        assert_eq!(details["flood_zone"], "FZ3");
        // Only the worst zone's sources and origins, sorted and distinct.
        assert_eq!(details["flood_sources"], json!(["river", "river and sea"]));
        assert_eq!(
            details["origins"],
            json!(["modelled", "modelled and recorded"])
        );

        let fz2 = zones(vec![zone(FloodZone::Zone2, "river", "recorded")]);
        assert_eq!(fz2.severity(), Severity::Amber);
        assert_eq!(fz2.details().unwrap()["flood_zone"], "FZ2");

        let fz1 = zones(vec![]);
        assert_eq!(fz1.severity(), Severity::Clear);
        assert_eq!(fz1.title(), "Flood Zone 1 (rivers and the sea)");
        assert_eq!(fz1.details().unwrap()["flood_zone"], "FZ1");
        assert_eq!(fz1.details().unwrap()["flood_sources"], json!([]));
    }

    #[test]
    fn bands_rate_high_red_medium_amber_and_the_rest_clear() {
        for layer in [Layer::RiversAndSea, Layer::SurfaceWater] {
            for (matches, severity, risk_band) in [
                (
                    vec![band(RiskBand::Low), band(RiskBand::High)],
                    Severity::Red,
                    json!("High"),
                ),
                (
                    vec![band(RiskBand::Medium)],
                    Severity::Amber,
                    json!("Medium"),
                ),
                (vec![band(RiskBand::Low)], Severity::Clear, json!("Low")),
                (
                    vec![band(RiskBand::VeryLow)],
                    Severity::Clear,
                    json!("Very low"),
                ),
                (vec![], Severity::Clear, Value::Null),
            ] {
                let card = bands(layer, matches);
                assert_eq!(card.severity(), severity, "{layer:?} {risk_band}");
                assert_eq!(card.id(), &layer.id());
                assert_eq!(card.details().unwrap()["risk_band"], risk_band);
            }
        }
    }

    #[test]
    fn band_wording_names_the_hazard_and_the_chance() {
        let high = bands(Layer::RiversAndSea, vec![band(RiskBand::High)]);
        assert_eq!(
            high.title(),
            "High risk of flooding from rivers and the sea"
        );
        assert_eq!(
            high.summary(),
            "This postcode's centre is in an area at high risk of flooding from rivers and \
             the sea: a 3.3% (1 in 30) or greater chance each year, taking flood defences \
             into account."
        );

        let medium = bands(Layer::SurfaceWater, vec![band(RiskBand::Medium)]);
        assert_eq!(medium.title(), "Medium risk of flooding from surface water");
        assert!(
            medium
                .summary()
                .contains("medium risk of flooding from surface water")
        );
        assert!(!medium.summary().contains("defences"));

        let very_low = bands(Layer::RiversAndSea, vec![band(RiskBand::VeryLow)]);
        assert!(very_low.summary().contains("very low risk"));
        assert!(
            very_low
                .summary()
                .contains("less than a 0.1% (1 in 1,000) chance")
        );

        let none = bands(Layer::SurfaceWater, vec![]);
        assert_eq!(none.title(), "Very low risk of flooding from surface water");
        let none = bands(Layer::RiversAndSea, vec![]);
        assert_eq!(
            none.title(),
            "Very low risk of flooding from rivers and the sea"
        );
        assert!(none.summary().contains("outside the areas"));
    }

    #[test]
    fn wording_follows_the_precision() {
        let card = zone_card(&ctx(Precision::BuildingUprn), &Ok(vec![]), &retrieval());
        assert!(
            card.summary()
                .starts_with("This property's location is in Flood Zone 1")
        );
        let card = band_card(
            &ctx(Precision::BuildingUprn),
            Layer::SurfaceWater,
            &Ok(vec![]),
            &retrieval(),
        );
        assert!(
            card.summary()
                .starts_with("This property's location is outside")
        );
    }

    #[test]
    fn every_card_carries_the_individual_property_caveat() {
        let failed: Result<(), _> = Err(upstream(UpstreamError::Timeout));
        let cards = [
            zones(vec![zone(FloodZone::Zone3, "sea", "modelled")]),
            zones(vec![]),
            bands(Layer::RiversAndSea, vec![band(RiskBand::High)]),
            bands(Layer::SurfaceWater, vec![]),
            zone_card(
                &ctx(Precision::PostcodeCentroidOnly),
                &failed.clone().map(|()| vec![]),
                &retrieval(),
            ),
            band_card(
                &ctx(Precision::PostcodeCentroidOnly),
                Layer::SurfaceWater,
                &failed.map(|()| vec![]),
                &retrieval(),
            ),
        ];
        for card in cards {
            assert!(
                card.caveats()
                    .iter()
                    .any(|c| c == INDIVIDUAL_PROPERTY_CAVEAT),
                "{}",
                card.id()
            );
        }
    }

    #[test]
    fn clear_cards_also_carry_the_open_data_caveat() {
        for card in [
            zones(vec![]),
            bands(Layer::RiversAndSea, vec![band(RiskBand::Low)]),
            bands(Layer::SurfaceWater, vec![]),
        ] {
            assert_eq!(card.severity(), Severity::Clear);
            assert_eq!(card.caveats()[0], OPEN_DATA_CAVEAT);
        }
    }

    #[test]
    fn rated_cards_state_how_they_matched() {
        for card in [
            zones(vec![zone(FloodZone::Zone2, "river", "modelled")]),
            bands(Layer::SurfaceWater, vec![]),
        ] {
            let provenance = card.provenance().unwrap();
            assert_eq!(provenance.match_type, MatchType::ContainedInPolygon);
            assert_eq!(provenance.source.id, SourceId::EaFloodRisk);
            assert_eq!(provenance.source.licence, OGL_V3);
            assert_eq!(provenance.retrieved_at, retrieval().retrieved_at);
            assert_eq!(provenance.distance_metres, None);
        }
    }

    #[test]
    fn surface_water_confidence_is_kept_when_set() {
        let card = bands(
            Layer::SurfaceWater,
            vec![
                BandMatch {
                    band: RiskBand::High,
                    confidence: Some("High".into()),
                },
                BandMatch {
                    band: RiskBand::Low,
                    confidence: Some("Low".into()),
                },
            ],
        );
        assert_eq!(card.details().unwrap()["confidence"], json!(["High"]));

        let unset = bands(Layer::SurfaceWater, vec![band(RiskBand::High)]);
        assert!(!unset.details().unwrap().contains_key("confidence"));
    }

    #[test]
    fn a_failed_dataset_is_its_own_unavailable_card() {
        let findings = Findings {
            zones: Ok((
                vec![zone(FloodZone::Zone3, "river", "modelled")],
                retrieval(),
            )),
            rivers_and_sea: Err(upstream(UpstreamError::Timeout)),
            surface_water: Err(upstream(UpstreamError::decode(
                "feature has no `risk_band`",
            ))),
        };

        let cards = cards(&ctx(Precision::PostcodeCentroidOnly), &findings);

        let ids: Vec<&str> = cards.iter().map(|c| c.id().as_str()).collect();
        assert_eq!(
            ids,
            ["flood.zone", "flood.rivers-sea", "flood.surface-water"]
        );
        assert_eq!(cards[0].severity(), Severity::Red);
        assert_eq!(
            cards[1].unavailable_reason(),
            Some(UnavailableReason::Timeout)
        );
        assert_eq!(cards[1].title(), "Flood risk from rivers and the sea");
        assert!(cards[1].summary().contains("did not answer in time"));
        assert_eq!(
            cards[2].unavailable_reason(),
            Some(UnavailableReason::UpstreamError)
        );
        assert_eq!(cards[2].source().id, SourceId::EaFloodRisk);

        let limited = zone_card(
            &ctx(Precision::PostcodeCentroidOnly),
            &Err(upstream(UpstreamError::RateLimited { retry_after: None })),
            &retrieval(),
        );
        assert_eq!(
            limited.unavailable_reason(),
            Some(UnavailableReason::RateLimited)
        );
    }

    #[test]
    fn each_card_is_stamped_with_its_own_datasets_retrieval() {
        let stale = Retrieval {
            retrieved_at: datetime!(2026-12-01 09:00 UTC),
            freshness: Freshness::Stale,
            data_as_of: None,
        };
        let findings = Findings {
            zones: Ok((vec![], retrieval())),
            rivers_and_sea: Ok((vec![], retrieval())),
            surface_water: Ok((vec![band(RiskBand::High)], stale)),
        };

        let cards = cards(&ctx(Precision::PostcodeCentroidOnly), &findings);

        let stamps: Vec<_> = cards
            .iter()
            .map(|card| {
                let provenance = card.provenance().unwrap();
                (provenance.freshness, provenance.retrieved_at)
            })
            .collect();
        assert_eq!(
            stamps,
            [
                (Freshness::Live, retrieval().retrieved_at),
                (Freshness::Live, retrieval().retrieved_at),
                (Freshness::Stale, stale.retrieved_at),
            ]
        );
    }

    #[test]
    fn cards_survive_the_wire_rules() {
        let findings = Findings {
            zones: Ok((vec![], retrieval())),
            rivers_and_sea: Ok((vec![band(RiskBand::Medium)], retrieval())),
            surface_water: Err(upstream(UpstreamError::Timeout)),
        };
        for card in cards(&ctx(Precision::PostcodeCentroidOnly), &findings) {
            let json = serde_json::to_value(&card).unwrap();
            let back: CatchCard = serde_json::from_value(json).unwrap();
            assert_eq!(back, card);
        }
    }
}
