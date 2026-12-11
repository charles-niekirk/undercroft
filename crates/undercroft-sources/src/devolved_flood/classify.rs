//! Band matches into Catch Cards. Pure functions.

use serde_json::{Map, Value, json};
use undercroft_core::{
    CardId, CatchCard, Category, MatchType, Precision, Rating, SourceRef, UnavailableReason,
};
use undercroft_engine::{ReportContext, SourceError};

use super::{Band, BandMatch, Hazard, Layer, Read, distinct};

/// The stand-in id every flood source shares (`flood.zone`: the Environment
/// Agency's, NRW's and SEPA's). The engine drops the stand-ins of the
/// sources that do not cover the report's country.
pub const ZONE: CardId = CardId::from_static("flood.zone");
const RIVERS_AND_SEA: CardId = CardId::from_static("flood.rivers-sea");
const SURFACE_WATER: CardId = CardId::from_static("flood.surface-water");

/// What differs between the agencies: who they are, how their bands read, and
/// what they say about using the maps.
pub struct Agency {
    /// For people, e.g. `Natural Resources Wales`.
    pub name: &'static str,
    /// The short form, e.g. `NRW`.
    pub short: &'static str,
    /// The map, as a noun phrase, e.g. `Flood Risk Assessment Wales map`.
    pub map: &'static str,
    /// `risk` or `likelihood`: the agency's word for its bands.
    pub noun: &'static str,
    /// Said on every card: the agency's own warning about the maps.
    pub caveats: &'static [&'static str],
    /// Added to the rivers and sea summary, when the maps say whether flood
    /// defences are taken into account.
    pub defences: Option<&'static str>,
    /// The dataset behind a hazard's card.
    pub dataset: fn(Hazard) -> SourceRef,
    /// What a band means for a layer, as a phrase that follows "at high
    /// risk of flooding from rivers (" and ends the bracket.
    pub chance: fn(Layer, Band) -> &'static str,
}

/// What the point reads found. A hazard that failed (and could not be rated
/// from what was read) is its own `UNAVAILABLE` card, so one failing hazard
/// does not hide the other's findings.
#[derive(Debug, Clone)]
pub struct Findings {
    pub rivers_and_sea: Result<Read, SourceError>,
    pub surface_water: Result<Read, SourceError>,
}

/// The rivers and sea card, then the surface water card.
pub fn cards(ctx: &ReportContext, agency: &Agency, findings: &Findings) -> Vec<CatchCard> {
    vec![
        hazard_card(ctx, agency, Hazard::RiversAndSea, &findings.rivers_and_sea),
        hazard_card(ctx, agency, Hazard::SurfaceWater, &findings.surface_water),
    ]
}

impl Hazard {
    fn id(self) -> CardId {
        match self {
            Self::RiversAndSea => RIVERS_AND_SEA,
            Self::SurfaceWater => SURFACE_WATER,
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::RiversAndSea => "rivers and the sea",
            Self::SurfaceWater => "surface water",
        }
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

fn hazard_card(
    ctx: &ReportContext,
    agency: &Agency,
    hazard: Hazard,
    read: &Result<Read, SourceError>,
) -> CatchCard {
    let source = (agency.dataset)(hazard);
    let read = match read {
        Ok(read) => read,
        Err(err) => {
            return unavailable(agency, hazard, source, err).with_caveats(agency.caveats);
        }
    };
    let place = place(ctx);
    let what = hazard.label();
    let worst = read.matches.iter().map(|m| m.band).max();
    let of_worst: Vec<&BandMatch> = read
        .matches
        .iter()
        .filter(|m| Some(m.band) == worst)
        .collect();
    let (rating, title, summary) = match worst {
        Some(band) => {
            let rating = match band {
                Band::High => Rating::Red,
                Band::Medium => Rating::Amber,
                Band::Low => Rating::Clear,
            };
            let level = band.label().to_lowercase();
            let (short, map, noun) = (agency.short, agency.map, agency.noun);
            let defences = match hazard {
                Hazard::RiversAndSea => agency.defences.unwrap_or(""),
                Hazard::SurfaceWater => "",
            };
            (
                rating,
                format!("{} {noun} of flooding from {what}", band.label()),
                format!(
                    "{place} is in an area shown on {short}'s {map} at {level} {noun} of \
                     flooding from {what} ({}){defences}.",
                    chances(agency, &of_worst, band)
                ),
            )
        }
        None => (
            Rating::Clear,
            format!("No mapped flood risk from {what}"),
            format!(
                "{place} is outside every area shown on {}'s {} as at risk of flooding \
                 from {what}. That does not rule flooding out: the maps cover only what the \
                 agency has modelled.",
                agency.short, agency.map
            ),
        ),
    };
    let mut details = Map::new();
    details.insert(
        "risk_band".into(),
        worst.map_or(Value::Null, |band| json!(band.label())),
    );
    details.insert(
        "layers".into(),
        json!(distinct(of_worst.iter().map(|m| m.layer.label()))),
    );
    let references = distinct(of_worst.iter().filter_map(|m| m.reference.as_deref()));
    if !references.is_empty() {
        details.insert("references".into(), json!(references));
    }
    let mut card = CatchCard::rated(
        hazard.id(),
        Category::FloodRisk,
        rating,
        read_provenance(read, source),
        title,
        summary,
    )
    .with_caveats(agency.caveats);
    // A layer that could not be read might have put the point in a worse band.
    // The rating (never reassuring: see `combine`) stands, but says so.
    if !read.unchecked.is_empty() {
        let layers: Vec<&str> = read.unchecked.iter().map(|l| l.label()).collect();
        details.insert("unchecked_layers".into(), json!(layers));
        if worst != Some(Band::High) {
            card = card.with_caveat(format!(
                "Part of the {} flood map for {} could not be read, so the risk here may be \
                 higher than shown.",
                agency.short,
                layers.join(" and "),
            ));
        }
    }
    card.with_details(details)
}

fn read_provenance(read: &Read, source: SourceRef) -> undercroft_core::Provenance {
    read.retrieval
        .provenance(source, MatchType::ContainedInPolygon)
}

/// What the worst band means, for each layer that put the point in it.
fn chances(agency: &Agency, of_worst: &[&BandMatch], band: Band) -> String {
    let layers: std::collections::BTreeSet<Layer> = of_worst.iter().map(|m| m.layer).collect();
    if layers.len() == 1 {
        let layer = layers.first().copied().unwrap_or(Layer::Rivers);
        return (agency.chance)(layer, band).to_owned();
    }
    layers
        .iter()
        .map(|&layer| format!("{}: {}", layer.label(), (agency.chance)(layer, band)))
        .collect::<Vec<_>>()
        .join("; ")
}

/// The `UNAVAILABLE` card for a hazard whose reads failed. (When both fail,
/// the engine shows the source's stand-in instead.)
fn unavailable(agency: &Agency, hazard: Hazard, source: SourceRef, err: &SourceError) -> CatchCard {
    let reason = err.unavailable_reason();
    let name = agency.name;
    let summary = match reason {
        UnavailableReason::Timeout => format!(
            "{name} did not answer in time, so this check could not be made. Try again later."
        ),
        UnavailableReason::RateLimited => format!(
            "{name} is busy and turned the request away, so this check could not be made. \
             Try again later."
        ),
        _ => format!(
            "{name}'s service failed or sent data that could not be read, so this check \
             could not be made. Try again later."
        ),
    };
    CatchCard::unavailable(
        hazard.id(),
        Category::FloodRisk,
        reason,
        source,
        format!("Flood risk from {}", hazard.label()),
        summary,
    )
}

trait WithCaveats {
    fn with_caveats(self, caveats: &[&str]) -> Self;
}

impl WithCaveats for CatchCard {
    fn with_caveats(self, caveats: &[&str]) -> Self {
        caveats
            .iter()
            .fold(self, |card, caveat| card.with_caveat(*caveat))
    }
}

#[cfg(test)]
#[allow(clippy::needless_pass_by_value, clippy::unnecessary_wraps)]
mod tests {
    use time::macros::datetime;
    use undercroft_core::{
        Coordinates, Country, Freshness, OGL_V3, OPEN_DATA_CAVEAT, ReportQuery, Severity, SourceId,
        Wgs84,
    };
    use undercroft_engine::Retrieval;
    use undercroft_upstream::UpstreamError;

    use super::super::{LayerRead, combine};
    use super::*;

    fn ctx(precision: Precision) -> ReportContext {
        ReportContext::new(
            ReportQuery {
                postcode: "CF10 3RB".parse().unwrap(),
                uprn: None,
            },
            precision,
            Coordinates {
                wgs84: Wgs84 {
                    latitude: 51.47,
                    longitude: -3.17,
                },
                bng: None,
            },
            Country::Wales,
        )
    }

    fn agency() -> Agency {
        Agency {
            name: "Natural Resources Wales",
            short: "NRW",
            map: "Flood Risk Assessment Wales map",
            noun: "risk",
            caveats: &["Not for individual properties."],
            defences: Some(", taking flood defences into account"),
            dataset: |_| {
                SourceRef::new(
                    SourceId::NrwFlood,
                    "test dataset",
                    "https://example.org",
                    OGL_V3,
                )
            },
            chance: |layer, band| match (layer, band) {
                (_, Band::High) => "more than 3.3% a year",
                (Layer::Sea, Band::Medium) => "0.5% to 3.3% a year",
                (_, Band::Medium) => "1% to 3.3% a year",
                (_, Band::Low) => "0.1% to 1% a year",
            },
        }
    }

    fn retrieval() -> Retrieval {
        Retrieval {
            retrieved_at: datetime!(2026-12-11 12:00 UTC),
            freshness: Freshness::Live,
            data_as_of: None,
        }
    }

    fn m(layer: Layer, band: Band) -> BandMatch {
        BandMatch {
            band,
            layer,
            reference: None,
        }
    }

    fn read(matches: Vec<BandMatch>, unchecked: Vec<Layer>) -> Result<Read, SourceError> {
        Ok(Read {
            matches,
            retrieval: retrieval(),
            unchecked,
        })
    }

    fn rivers_and_sea(read: Result<Read, SourceError>) -> CatchCard {
        hazard_card(
            &ctx(Precision::PostcodeCentroidOnly),
            &agency(),
            Hazard::RiversAndSea,
            &read,
        )
    }

    fn failure() -> SourceError {
        SourceError::from(UpstreamError::decode("garbled"))
    }

    #[test]
    fn high_is_red_medium_amber_low_and_none_clear() {
        let high = rivers_and_sea(read(
            vec![m(Layer::Rivers, Band::Low), m(Layer::Sea, Band::High)],
            vec![],
        ));
        assert_eq!(high.severity(), Severity::Red);
        assert_eq!(
            high.title(),
            "High risk of flooding from rivers and the sea"
        );
        assert_eq!(
            high.summary(),
            "This postcode's centre is in an area shown on NRW's Flood Risk Assessment Wales \
             map at high risk of flooding from rivers and the sea (more than 3.3% a year), \
             taking flood defences into account."
        );
        assert_eq!(high.details().unwrap()["risk_band"], "High");
        assert_eq!(high.details().unwrap()["layers"], json!(["the sea"]));

        let medium = rivers_and_sea(read(vec![m(Layer::Rivers, Band::Medium)], vec![]));
        assert_eq!(medium.severity(), Severity::Amber);

        for card in [
            rivers_and_sea(read(vec![m(Layer::Rivers, Band::Low)], vec![])),
            rivers_and_sea(read(vec![], vec![])),
        ] {
            assert_eq!(card.severity(), Severity::Clear);
            // A clear card always carries the open-data caveat, and the
            // agency's own.
            assert!(card.caveats().iter().any(|c| c == OPEN_DATA_CAVEAT));
            assert!(
                card.caveats()
                    .iter()
                    .any(|c| c == "Not for individual properties.")
            );
        }
        let none = rivers_and_sea(read(vec![], vec![]));
        assert_eq!(none.title(), "No mapped flood risk from rivers and the sea");
        assert_eq!(none.details().unwrap()["risk_band"], Value::Null);
    }

    #[test]
    fn a_covering_low_band_does_not_hide_a_medium_one() {
        // The worst of every layer that holds the point decides.
        let card = rivers_and_sea(read(
            vec![
                m(Layer::Rivers, Band::Low),
                m(Layer::Rivers, Band::Medium),
                m(Layer::Sea, Band::Low),
            ],
            vec![],
        ));
        assert_eq!(card.severity(), Severity::Amber);
    }

    #[test]
    fn layers_in_the_worst_band_each_say_what_it_means_for_them() {
        let card = rivers_and_sea(read(
            vec![m(Layer::Rivers, Band::Medium), m(Layer::Sea, Band::Medium)],
            vec![],
        ));
        assert!(
            card.summary()
                .contains("(rivers: 1% to 3.3% a year; the sea: 0.5% to 3.3% a year)"),
            "{}",
            card.summary()
        );
        assert_eq!(
            card.details().unwrap()["layers"],
            json!(["rivers", "the sea"])
        );
    }

    #[test]
    fn building_precision_says_the_property() {
        let card = hazard_card(
            &ctx(Precision::BuildingUprn),
            &agency(),
            Hazard::SurfaceWater,
            &read(vec![], vec![]),
        );
        assert!(card.summary().starts_with("This property's location"));
    }

    #[test]
    fn an_unread_layer_never_makes_a_clear_card() {
        // Nothing worse than low found and a layer failed: unavailable.
        let card = rivers_and_sea(Err(failure()));
        assert_eq!(card.severity(), Severity::Unavailable);
        assert_eq!(
            card.unavailable_reason(),
            Some(UnavailableReason::UpstreamError)
        );
        assert!(
            card.caveats()
                .contains(&"Not for individual properties.".to_owned())
        );
    }

    #[test]
    fn a_known_amber_survives_an_unread_layer_and_says_so() {
        let card = rivers_and_sea(read(vec![m(Layer::Rivers, Band::Medium)], vec![Layer::Sea]));
        assert_eq!(card.severity(), Severity::Amber);
        assert_eq!(
            card.details().unwrap()["unchecked_layers"],
            json!(["the sea"])
        );
        assert!(
            card.caveats()
                .iter()
                .any(|c| c.contains("may be higher than shown")),
            "{:?}",
            card.caveats()
        );
        // A known red cannot be made worse, so it carries no such caveat.
        let red = rivers_and_sea(read(vec![m(Layer::Rivers, Band::High)], vec![Layer::Sea]));
        assert_eq!(red.severity(), Severity::Red);
        assert!(!red.caveats().iter().any(|c| c.contains("may be higher")));
    }

    #[test]
    fn combine_keeps_a_worrying_read_beside_a_failure_and_nothing_else() {
        let ok = |band| -> LayerRead { Ok((vec![m(Layer::Rivers, band)], retrieval())) };
        let both = combine(vec![
            (Layer::Rivers, ok(Band::High)),
            (Layer::Sea, Err(failure())),
        ])
        .unwrap();
        assert_eq!(both.unchecked, [Layer::Sea]);
        assert_eq!(both.matches.len(), 1);

        // Low and a failure: not reassuring, so an error.
        assert!(
            combine(vec![
                (Layer::Rivers, ok(Band::Low)),
                (Layer::Sea, Err(failure())),
            ])
            .is_err()
        );
        // Empty and a failure: an error.
        assert!(
            combine(vec![
                (Layer::Rivers, Ok((vec![], retrieval()))),
                (Layer::Sea, Err(failure())),
            ])
            .is_err()
        );
        // Everything failed.
        assert!(combine(vec![(Layer::Rivers, Err(failure()))]).is_err());
        // Nothing asked.
        assert!(combine(vec![]).is_err());
    }

    #[test]
    fn combine_takes_the_most_conservative_retrieval() {
        let early = Retrieval {
            retrieved_at: datetime!(2026-12-01 00:00 UTC),
            freshness: Freshness::Stale,
            data_as_of: None,
        };
        let read = combine(vec![
            (Layer::Rivers, Ok((vec![], retrieval()))),
            (Layer::Sea, Ok((vec![], early))),
        ])
        .unwrap();
        assert_eq!(read.retrieval.retrieved_at, early.retrieved_at);
        assert_eq!(read.retrieval.freshness, Freshness::Stale);
    }
}
