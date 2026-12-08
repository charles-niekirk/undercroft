//! Locks the public JSON contract: an example report and the OpenAPI schemas.

use serde_json::{Map, Value, json};
use time::OffsetDateTime;
use time::macros::{date, datetime};
use undercroft_core::{
    Attribution, Bng, CardId, CatchCard, Category, Coordinates, Country, Freshness, Jurisdiction,
    MatchType, OGL_V3, Precision, PropertyReport, Provenance, Rating, ReportQuery, SourceId,
    SourceRef, Summary, UnavailableReason, Wgs84,
};
use utoipa::OpenApi;

const RETRIEVED_AT: OffsetDateTime = datetime!(2026-12-07 09:30 UTC);

fn planning(dataset: &str, url: &str) -> SourceRef {
    SourceRef::new(SourceId::PlanningData, dataset, url, OGL_V3)
}

fn planning_cards() -> Vec<CatchCard> {
    vec![
        CatchCard::rated(
            CardId::from_static("planning.conservation-area"),
            Category::RenovationRestrictions,
            Rating::Amber,
            Provenance::new(
                planning(
                    "conservation-area",
                    "https://www.planning.data.gov.uk/entity/44000001",
                ),
                MatchType::ContainedInPolygon,
                RETRIEVED_AT,
            )
            .with_data_as_of(date!(2024 - 03 - 12)),
            "Conservation area",
            "This postcode's centre is inside the Bath conservation area.",
        )
        .with_geometry(json!({
            "type": "Polygon",
            "coordinates": [[
                [-2.365, 51.378], [-2.352, 51.378], [-2.352, 51.386],
                [-2.365, 51.386], [-2.365, 51.378]
            ]]
        })),
        CatchCard::rated(
            CardId::from_static("planning.listed-building.nearby"),
            Category::RenovationRestrictions,
            Rating::Amber,
            Provenance::new(
                planning(
                    "listed-building",
                    "https://www.planning.data.gov.uk/entity/31400001",
                ),
                MatchType::ProximityMetres,
                RETRIEVED_AT,
            )
            .with_distance_metres(24.6)
            .with_freshness(Freshness::Cached),
            "Listed building nearby",
            "A Grade II listed building is 25 m from this postcode's centre.",
        ),
    ]
}

fn other_cards() -> Vec<CatchCard> {
    vec![
        CatchCard::rated(
            CardId::from_static("crime.street"),
            Category::Neighbourhood,
            Rating::Info,
            Provenance::new(
                SourceRef::new(
                    SourceId::PoliceUk,
                    "street-level crime",
                    "https://data.police.uk/data/",
                    OGL_V3,
                ),
                MatchType::AreaStatistic,
                RETRIEVED_AT,
            )
            .with_data_as_of(date!(2026 - 10 - 01))
            .with_freshness(Freshness::Stale),
            "Crime",
            "118 crimes were recorded near this postcode in the 12 months to October 2026.",
        )
        .with_details(Map::from_iter([
            ("total".to_owned(), json!(118)),
            (
                "by_category".to_owned(),
                json!({ "anti-social-behaviour": 41, "shoplifting": 23, "other-theft": 54 }),
            ),
        ])),
        CatchCard::rated(
            CardId::from_static("flood.zone"),
            Category::FloodRisk,
            Rating::Clear,
            Provenance::new(
                SourceRef::new(
                    SourceId::EaFloodRisk,
                    "Flood Zones 2 and 3 (Rivers and Sea)",
                    "https://environment.data.gov.uk/dataset/04532375-a198-476e-985e-0579a0a11b47",
                    OGL_V3,
                ),
                MatchType::ContainedInPolygon,
                RETRIEVED_AT,
            ),
            "Flood zone",
            "This postcode's centre is in Flood Zone 1, at low risk from rivers and the sea.",
        )
        .with_caveat("Not suitable for identifying whether an individual property will flood."),
        CatchCard::unavailable(
            CardId::from_static("epc.rating"),
            Category::RunningCosts,
            UnavailableReason::NotConfigured,
            SourceRef::new(
                SourceId::Epc,
                "domestic energy performance certificates",
                "https://get-energy-performance-data.communities.gov.uk/",
                OGL_V3,
            ),
            "Energy performance",
            "This service is not set up to read the EPC register.",
        ),
    ]
}

/// An illustrative report for a Bath postcode. The findings are made up; the shape
/// is what matters.
fn example_report() -> PropertyReport {
    let cards = [planning_cards(), other_cards()].concat();

    PropertyReport {
        query: ReportQuery {
            postcode: "ba1 1ln".parse().unwrap(),
            uprn: None,
        },
        generated_at: datetime!(2026-12-07 09:30:02 UTC),
        precision: Precision::PostcodeCentroidOnly,
        precision_note: None,
        coordinates: Coordinates {
            wgs84: Wgs84 {
                latitude: 51.381_1,
                longitude: -2.359_8,
            },
            bng: Some(Bng {
                easting: 374_960.0,
                northing: 164_800.0,
            }),
        },
        jurisdiction: Jurisdiction {
            country: Country::England,
            unsupported_sources: vec![],
            banner_message: None,
        },
        summary: Summary::from_cards(&cards),
        cards,
        attributions: vec![
            Attribution {
                text: "Contains public sector information licensed under the Open Government \
                       Licence v3.0."
                    .to_owned(),
                url: Some(
                    "https://www.nationalarchives.gov.uk/doc/open-government-licence/version/3/"
                        .to_owned(),
                ),
            },
            Attribution {
                text: "Contains OS data © Crown copyright and database right 2026.".to_owned(),
                url: None,
            },
        ],
    }
}

#[derive(OpenApi)]
#[openapi(components(schemas(PropertyReport)))]
struct ContractDoc;

fn schemas() -> Value {
    let components = ContractDoc::openapi().components.expect("components");
    serde_json::to_value(components.schemas).unwrap()
}

#[test]
fn example_report_snapshot() {
    insta::assert_json_snapshot!(example_report());
}

#[test]
fn example_report_round_trips() {
    let report = example_report();
    let json = serde_json::to_string(&report).unwrap();
    assert_eq!(
        serde_json::from_str::<PropertyReport>(&json).unwrap(),
        report
    );
}

#[test]
fn openapi_schemas_snapshot() {
    insta::assert_json_snapshot!(schemas());
}

/// Every object in the example has only the properties its schema declares, and
/// every property the schema requires.
#[test]
fn example_report_matches_its_schemas() {
    let schemas = schemas();
    let report = serde_json::to_value(example_report()).unwrap();
    let card = &report["cards"][0];

    let objects = [
        ("PropertyReport", &report),
        ("ReportQuery", &report["query"]),
        ("Coordinates", &report["coordinates"]),
        ("Wgs84", &report["coordinates"]["wgs84"]),
        ("Bng", &report["coordinates"]["bng"]),
        ("Jurisdiction", &report["jurisdiction"]),
        ("Summary", &report["summary"]),
        ("Attribution", &report["attributions"][0]),
        ("CatchCard", card),
        ("Provenance", &card["provenance"]),
    ];
    for (name, object) in objects {
        let schema = &schemas[name];
        let declared = schema["properties"].as_object().expect(name);
        let object = object.as_object().expect(name);
        for key in object.keys() {
            assert!(
                declared.contains_key(key),
                "{name}.{key} is not in the schema"
            );
        }
        for required in schema["required"].as_array().into_iter().flatten() {
            let required = required.as_str().unwrap();
            assert!(
                object.contains_key(required),
                "{name}.{required} is missing"
            );
        }
    }

    let ids: Vec<&str> = report["cards"]
        .as_array()
        .unwrap()
        .iter()
        .map(|card| card["id"].as_str().unwrap())
        .collect();
    let unique: std::collections::BTreeSet<_> = ids.iter().collect();
    assert_eq!(unique.len(), ids.len(), "card ids must be unique: {ids:?}");

    for card in report["cards"].as_array().unwrap() {
        let schema = &schemas["CatchCard"]["properties"];
        let provenance = &schemas["Provenance"]["properties"];
        for key in card.as_object().unwrap().keys() {
            assert!(schema.get(key).is_some(), "CatchCard.{key}");
        }
        for key in card["provenance"].as_object().unwrap().keys() {
            assert!(provenance.get(key).is_some(), "Provenance.{key}");
        }
    }
}
