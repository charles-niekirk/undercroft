// Real coordinates are easier to check against maps without digit separators.
#![allow(clippy::unreadable_literal)]

use time::macros::{date, datetime};
use undercroft_core::{
    Coordinates, Country, Freshness, OPEN_DATA_CAVEAT, ReportQuery, Severity, Wgs84,
};

use super::*;

const TODAY: Date = date!(2026 - 12 - 07);

fn ctx(precision: Precision) -> ReportContext {
    let mut ctx = ReportContext::new(
        ReportQuery {
            postcode: "BA1 1LN".parse().unwrap(),
            uprn: None,
        },
        precision,
        Coordinates {
            wgs84: Wgs84 {
                latitude: 51.38115,
                longitude: -2.357863,
            },
            bng: None,
        },
        Country::England,
    );
    ctx.admin_district = Some("Bath and North East Somerset".into());
    ctx
}

fn centroid() -> ReportContext {
    ctx(Precision::PostcodeCentroidOnly)
}

fn retrieval() -> Retrieval {
    Retrieval {
        retrieved_at: datetime!(2026-12-07 12:00 UTC),
        freshness: Freshness::Cached,
        data_as_of: None,
    }
}

fn entity(id: u64, dataset: &str, name: &str, distance: Option<f64>) -> Designation {
    Designation {
        entity: id,
        dataset: dataset.into(),
        name: Some(name.into()),
        reference: Some(format!("ref-{id}")),
        start_date: None,
        end_date: None,
        entry_date: None,
        documentation_url: None,
        grade: None,
        site_address: None,
        distance_metres: distance,
        outline: Some(json!({"type": "Point", "coordinates": [-2.358, 51.381]})),
    }
}

fn run(findings: &Findings) -> Vec<CatchCard> {
    classify(&centroid(), findings, &retrieval(), TODAY)
}

fn card<'a>(cards: &'a [CatchCard], id: &str) -> &'a CatchCard {
    cards
        .iter()
        .find(|c| c.id().as_str() == id)
        .unwrap_or_else(|| panic!("no {id} card in {cards:#?}"))
}

fn ids(cards: &[CatchCard]) -> Vec<&str> {
    cards.iter().map(|c| c.id().as_str()).collect()
}

fn areas(entities: Vec<Designation>) -> Findings {
    Findings {
        areas: entities,
        ..Findings::default()
    }
}

fn nearby(entities: Vec<Designation>) -> Findings {
    Findings {
        nearby: entities,
        ..Findings::default()
    }
}

// --- nothing found -----------------------------------------------------------

#[test]
fn nothing_found_is_one_clear_card_with_both_caveats() {
    let cards = run(&Findings::default());

    assert_eq!(ids(&cards), ["planning.constraints"]);
    let clear = &cards[0];
    assert_eq!(clear.severity(), Severity::Clear);
    assert_eq!(clear.category(), Category::RenovationRestrictions);
    assert!(clear.caveats().iter().any(|c| c == OPEN_DATA_CAVEAT));
    assert!(
        clear
            .caveats()
            .iter()
            .any(|c| c.contains("verify with Bath and North East Somerset")),
        "{:?}",
        clear.caveats()
    );
    assert!(clear.summary().contains("this postcode's centre"));
    // A postcode can straddle a boundary, which matters most when nothing
    // was found at its centre.
    assert!(clear.caveats().contains(&POSTCODE_CAVEAT.to_owned()));
    let provenance = clear.provenance().unwrap();
    assert_eq!(provenance.source.id, SourceId::PlanningData);
    assert_eq!(provenance.match_type, MatchType::ProximityMetres);
    assert_eq!(provenance.distance_metres, None);
    assert_eq!(provenance.freshness, Freshness::Cached);
    assert!(clear.details().unwrap().contains_key("checked"));
}

#[test]
fn without_a_district_the_clear_card_names_the_planning_authority() {
    let mut ctx = centroid();
    ctx.admin_district = None;
    let cards = classify(&ctx, &Findings::default(), &retrieval(), TODAY);
    assert!(
        cards[0]
            .caveats()
            .iter()
            .any(|c| c.contains("verify with the local planning authority"))
    );
}

#[test]
fn info_only_findings_still_get_the_clear_card() {
    let cards = run(&areas(vec![entity(
        1,
        "area-of-outstanding-natural-beauty",
        "Cotswolds",
        Some(0.0),
    )]));

    assert_eq!(
        ids(&cards),
        ["planning.national-landscape", "planning.constraints"]
    );
    assert_eq!(cards[0].severity(), Severity::Info);
    assert_eq!(cards[0].category(), Category::Environment);
    assert_eq!(cards[1].severity(), Severity::Clear);
}

// --- areas -------------------------------------------------------------------

#[test]
fn every_area_dataset_has_a_rule_and_is_queried() {
    let ruled: Vec<&str> = AREAS.iter().map(|a| a.dataset).collect();
    assert_eq!(ruled, AREA_DATASETS);
}

#[test]
fn area_severities_follow_the_rules() {
    let expected = [
        ("article-4-direction-area", Severity::Red),
        ("conservation-area", Severity::Amber),
        ("green-belt", Severity::Amber),
        ("world-heritage-site", Severity::Amber),
        ("tree-preservation-zone", Severity::Amber),
        ("scheduled-monument", Severity::Info),
        ("world-heritage-site-buffer-zone", Severity::Info),
        ("park-and-garden", Severity::Info),
        ("area-of-outstanding-natural-beauty", Severity::Info),
        ("site-of-special-scientific-interest", Severity::Info),
        ("ancient-woodland", Severity::Info),
    ];
    for (dataset, severity) in expected {
        let cards = run(&areas(vec![entity(1, dataset, "Somewhere", Some(0.0))]));
        assert_eq!(cards[0].severity(), severity, "{dataset}");
        let provenance = cards[0].provenance().unwrap();
        assert_eq!(provenance.match_type, MatchType::ContainedInPolygon);
        assert_eq!(provenance.distance_metres, None);
        assert_eq!(provenance.source.dataset, dataset);
        assert_eq!(
            provenance.source.url,
            format!("https://www.planning.data.gov.uk/dataset/{dataset}")
        );
        let clear = cards.iter().any(|c| c.severity() == Severity::Clear);
        assert_eq!(clear, severity == Severity::Info, "{dataset}");
    }
}

#[test]
fn bath_is_a_world_heritage_site_and_conservation_area() {
    let cards = run(&areas(vec![
        entity(16_100_014, "world-heritage-site", "City of Bath", Some(0.0)),
        entity(44_006_636, "conservation-area", "Bath", Some(0.0)),
    ]));

    assert_eq!(
        ids(&cards),
        ["planning.conservation-area", "planning.world-heritage-site"]
    );
    let conservation = card(&cards, "planning.conservation-area");
    assert_eq!(conservation.severity(), Severity::Amber);
    assert!(
        conservation
            .summary()
            .starts_with("This postcode's centre is inside a conservation area: Bath."),
        "{}",
        conservation.summary()
    );
    assert!(conservation.caveats().contains(&POSTCODE_CAVEAT.to_owned()));
    let details = conservation.details().unwrap();
    assert_eq!(details["matched"], 1);
    assert_eq!(details["entities"][0]["entity"], 44_006_636);
    assert_eq!(
        details["entities"][0]["url"],
        "https://www.planning.data.gov.uk/entity/44006636"
    );
    assert_eq!(details["entities"][0]["distance_metres"], 0.0);
    assert_eq!(conservation.geometry().unwrap()["type"], "Point");
}

#[test]
fn an_area_reported_but_not_around_the_point_is_ignored() {
    // planning.data and Undercroft disagree by more than the tolerance, e.g.
    // because a filter was ignored: no card for it.
    let cards = run(&areas(vec![entity(
        1,
        "article-4-direction-area",
        "Far away",
        Some(1500.0),
    )]));
    assert_eq!(ids(&cards), ["planning.constraints"]);

    // Within the tolerance it still counts.
    let cards = run(&areas(vec![entity(
        1,
        "article-4-direction-area",
        "Edge",
        Some(0.8),
    )]));
    assert_eq!(
        card(&cards, "planning.article-4-direction").severity(),
        Severity::Red
    );
}

#[test]
fn an_area_with_unreadable_geometry_is_trusted() {
    let cards = run(&areas(vec![entity(1, "green-belt", "Somewhere", None)]));
    assert_eq!(
        card(&cards, "planning.green-belt").severity(),
        Severity::Amber
    );
}

#[test]
fn ended_designations_are_ignored() {
    let mut revoked = entity(1, "conservation-area", "Revoked", Some(0.0));
    revoked.end_date = Some("2020-01-01".into());
    let mut ends_today = entity(2, "article-4-direction-area", "Ends today", Some(0.0));
    ends_today.end_date = Some("2026-12-07".into());
    let mut ends_later = entity(3, "green-belt", "Ends later", Some(0.0));
    ends_later.end_date = Some("2027-06-01".into());
    let mut unreadable = entity(4, "tree-preservation-zone", "Odd date", Some(0.0));
    unreadable.end_date = Some("sometime".into());

    let cards = run(&areas(vec![revoked, ends_today, ends_later, unreadable]));
    assert_eq!(
        ids(&cards),
        ["planning.green-belt", "planning.tree-preservation-zone"]
    );
}

#[test]
fn a_card_is_dated_by_its_newest_entity() {
    let mut old = entity(1, "conservation-area", "Old", Some(0.0));
    old.entry_date = Some(date!(2019 - 05 - 29));
    let mut new = entity(2, "conservation-area", "New", Some(0.0));
    new.entry_date = Some(date!(2026 - 10 - 10));
    let mut listed = entity(3, LISTED_BUILDING, "HOUSE", Some(20.0));
    listed.entry_date = Some(date!(2010 - 10 - 15));
    let mut undated = entity(4, BROWNFIELD_DATASET, "SITE", Some(20.0));
    undated.entry_date = None;
    let retrieval = Retrieval {
        data_as_of: Some(date!(2001 - 01 - 01)),
        ..retrieval()
    };

    let cards = classify(
        &centroid(),
        &Findings {
            areas: vec![old, new],
            nearby: vec![listed],
            brownfield: vec![undated],
        },
        &retrieval,
        TODAY,
    );
    let dated = |id| card(&cards, id).provenance().unwrap().data_as_of;
    assert_eq!(
        dated("planning.conservation-area"),
        Some(date!(2026 - 10 - 10))
    );
    assert_eq!(
        dated("planning.listed-building"),
        Some(date!(2010 - 10 - 15))
    );
    // No entry-date of its own: the fetch's date stands.
    assert_eq!(
        dated("planning.brownfield-land"),
        Some(date!(2001 - 01 - 01))
    );
}

#[test]
fn several_areas_of_one_dataset_share_a_card() {
    let mut matched = vec![
        entity(4, "article-4-direction-area", "Campsites", Some(0.0)),
        entity(
            5,
            "article-4-direction-area",
            "National Park boundary",
            Some(0.0),
        ),
        entity(
            6,
            "article-4-direction-area",
            "National Park boundary",
            Some(0.0),
        ),
        entity(7, "article-4-direction-area", "Basements", Some(0.0)),
        entity(8, "article-4-direction-area", "Shopfronts", Some(0.0)),
    ];
    matched[0].outline = None;
    let cards = run(&areas(matched));

    assert_eq!(cards.len(), 1);
    let article4 = &cards[0];
    assert!(
        article4.summary().contains(
            "an Article 4 direction area: Campsites; National Park boundary; Basements and 1 more."
        ),
        "{}",
        article4.summary()
    );
    assert_eq!(article4.details().unwrap()["matched"], 5);
    let geometry = article4.geometry().unwrap();
    assert_eq!(geometry["type"], "GeometryCollection");
    assert_eq!(geometry["geometries"].as_array().unwrap().len(), 4);
}

#[test]
fn building_precision_speaks_of_the_property() {
    let cards = classify(
        &ctx(Precision::BuildingUprn),
        &areas(vec![entity(1, "conservation-area", "Bath", Some(0.0))]),
        &retrieval(),
        TODAY,
    );
    assert!(
        cards[0]
            .summary()
            .starts_with("The property's location is inside")
    );
    assert!(!cards[0].caveats().contains(&POSTCODE_CAVEAT.to_owned()));

    let clear = classify(
        &ctx(Precision::BuildingUprn),
        &Findings::default(),
        &retrieval(),
        TODAY,
    );
    assert!(!clear[0].caveats().contains(&POSTCODE_CAVEAT.to_owned()));
    assert!(clear[0].caveats().contains(&OPEN_DATA_CAVEAT.to_owned()));
}

// --- listed buildings --------------------------------------------------------

#[test]
fn an_outline_containing_the_point_is_red() {
    let mut outline = entity(9, LISTED_BUILDING_OUTLINE, "ELM HOUSE", Some(0.0));
    outline.grade = None;
    let cards = run(&nearby(vec![
        outline,
        entity(10, LISTED_BUILDING, "NEXT DOOR", Some(12.0)),
    ]));

    assert_eq!(ids(&cards), ["planning.listed-building"]);
    let listed = &cards[0];
    assert_eq!(listed.severity(), Severity::Red);
    assert!(
        listed
            .summary()
            .contains("inside the outline of a listed building: ELM HOUSE.")
    );
    assert!(
        listed
            .summary()
            .contains("A property at this postcode may itself be listed")
    );
    let provenance = listed.provenance().unwrap();
    assert_eq!(provenance.match_type, MatchType::ContainedInPolygon);
    assert_eq!(provenance.source.dataset, LISTED_BUILDING_OUTLINE);
    assert_eq!(listed.details().unwrap()["matched"], 2);
}

#[test]
fn a_listed_point_within_10_m_is_red() {
    let mut church = entity(11, LISTED_BUILDING, "ADVENT CHURCH", Some(9.96));
    church.grade = Some("II*".into());
    let cards = run(&nearby(vec![church]));

    let listed = &cards[0];
    assert_eq!(listed.severity(), Severity::Red);
    assert!(
        listed
            .summary()
            .starts_with("A listed building is recorded 10 m from this postcode's centre: ADVENT CHURCH (grade II*)."),
        "{}",
        listed.summary()
    );
    let provenance = listed.provenance().unwrap();
    assert_eq!(provenance.match_type, MatchType::ProximityMetres);
    assert_eq!(provenance.distance_metres, Some(10.0));
}

#[test]
fn a_listed_point_on_the_spot_reads_naturally() {
    let cards = run(&nearby(vec![entity(
        11,
        LISTED_BUILDING,
        "HOUSE",
        Some(0.2),
    )]));
    assert!(
        cards[0]
            .summary()
            .starts_with("A listed building is recorded less than 1 m from")
    );
}

#[test]
fn a_listed_building_within_30_m_is_amber() {
    let mut nearest = entity(12, LISTED_BUILDING, "ADVENT CHURCH", Some(21.04));
    nearest.grade = Some("II".into());
    let cards = run(&nearby(vec![
        entity(13, LISTED_BUILDING, "RAILINGS", Some(28.0)),
        nearest,
        entity(14, LISTED_BUILDING_OUTLINE, "SHED", Some(10.5)),
        entity(15, LISTED_BUILDING, "TOO FAR", Some(30.2)),
    ]));

    let listed = card(&cards, "planning.listed-building");
    assert_eq!(listed.severity(), Severity::Amber);
    assert_eq!(
        listed.summary(),
        "Listed buildings are recorded within 30 m of this postcode's centre (3 records), \
         the nearest SHED at 10 m. Work near a listed building is weighed for its effect on \
         the building's setting."
    );
    let provenance = listed.provenance().unwrap();
    assert_eq!(provenance.match_type, MatchType::ProximityMetres);
    assert_eq!(provenance.distance_metres, Some(10.5));
    assert_eq!(provenance.source.dataset, LISTED_BUILDING_OUTLINE);
    let entities = listed.details().unwrap()["entities"].as_array().unwrap();
    let order: Vec<u64> = entities
        .iter()
        .map(|e| e["entity"].as_u64().unwrap())
        .collect();
    assert_eq!(order, [14, 12, 13]);
    // No listed building restricts the property itself, but AMBER is a
    // restriction, so there is no CLEAR card.
    assert!(!ids(&cards).contains(&"planning.constraints"));
}

#[test]
fn an_outline_near_but_not_containing_the_point_is_amber() {
    let cards = run(&nearby(vec![entity(
        16,
        LISTED_BUILDING_OUTLINE,
        "BARN",
        Some(4.0),
    )]));
    assert_eq!(cards[0].severity(), Severity::Amber);
}

#[test]
fn a_listed_building_without_a_distance_counts_as_nearby() {
    // planning.data matched it to the ~30 m buffer; we could not measure it.
    let cards = run(&nearby(vec![entity(17, LISTED_BUILDING, "HOUSE", None)]));
    let listed = &cards[0];
    assert_eq!(listed.severity(), Severity::Amber);
    assert_eq!(listed.provenance().unwrap().distance_metres, None);
    assert!(listed.summary().contains("the nearest HOUSE. Work near"));
}

#[test]
fn a_delisted_building_is_ignored() {
    let mut delisted = entity(18, LISTED_BUILDING, "GONE", Some(2.0));
    delisted.end_date = Some("2019-03-01".into());
    assert_eq!(ids(&run(&nearby(vec![delisted]))), ["planning.constraints"]);
}

// --- Heritage at Risk --------------------------------------------------------

#[test]
fn heritage_at_risk_nearby_is_info() {
    let cards = run(&nearby(vec![entity(
        19,
        HERITAGE_AT_RISK_DATASET,
        "Roman fort",
        Some(12.3),
    )]));
    assert_eq!(
        ids(&cards),
        ["planning.heritage-at-risk", "planning.constraints"]
    );
    let risk = &cards[0];
    assert_eq!(risk.severity(), Severity::Info);
    assert!(risk.summary().contains(
        "is within 30 m of a site on Historic England's Heritage at Risk Register: Roman fort."
    ));
    assert_eq!(risk.provenance().unwrap().distance_metres, Some(12.3));

    let cards = run(&nearby(vec![entity(
        19,
        HERITAGE_AT_RISK_DATASET,
        "Area",
        Some(0.0),
    )]));
    assert!(cards[0].summary().contains("is inside a site"));
    assert_eq!(
        cards[0].provenance().unwrap().match_type,
        MatchType::ContainedInPolygon
    );
}

// --- brownfield --------------------------------------------------------------

#[test]
fn brownfield_within_250_m_is_amber_nearby_development() {
    let mut site = entity(20, BROWNFIELD_DATASET, "BFR001", Some(140.0));
    site.site_address = Some("Glendaragh, Barn Park Road".into());
    let cards = run(&Findings {
        brownfield: vec![site, entity(21, BROWNFIELD_DATASET, "BFR002", Some(251.0))],
        ..Findings::default()
    });

    assert_eq!(ids(&cards), ["planning.brownfield-land"]);
    let brownfield = &cards[0];
    assert_eq!(brownfield.severity(), Severity::Amber);
    assert_eq!(brownfield.category(), Category::NearbyDevelopment);
    assert!(brownfield.summary().starts_with(
        "1 brownfield site is within 250 m of this postcode's centre, the nearest \
         Glendaragh, Barn Park Road at 140 m."
    ));
    assert_eq!(
        brownfield.provenance().unwrap().distance_metres,
        Some(140.0)
    );
}

#[test]
fn brownfield_beyond_250_m_is_clear() {
    let cards = run(&Findings {
        brownfield: vec![entity(21, BROWNFIELD_DATASET, "BFR002", Some(250.3))],
        ..Findings::default()
    });
    assert_eq!(ids(&cards), ["planning.constraints"]);
}

// --- every card --------------------------------------------------------------

#[test]
fn every_card_round_trips_through_the_wire_format() {
    let findings = Findings {
        areas: AREA_DATASETS
            .iter()
            .enumerate()
            .map(|(i, d)| entity(i as u64, d, "Area", Some(0.0)))
            .collect(),
        nearby: vec![
            entity(100, LISTED_BUILDING, "Listed", Some(3.0)),
            entity(101, HERITAGE_AT_RISK_DATASET, "Risk", Some(5.0)),
        ],
        brownfield: vec![entity(102, BROWNFIELD_DATASET, "Site", Some(100.0))],
    };
    let cards = run(&findings);
    assert_eq!(cards.len(), AREA_DATASETS.len() + 3);
    for card in &cards {
        let json = serde_json::to_value(card).unwrap();
        let back: CatchCard = serde_json::from_value(json).unwrap();
        assert_eq!(&back, card);
        assert!(card.caveats().contains(&POSTCODE_CAVEAT.to_owned()));
    }
    let mut unique = ids(&cards);
    unique.sort_unstable();
    unique.dedup();
    assert_eq!(unique.len(), cards.len());
}

// The near query reaches every near threshold.
const _: () = {
    assert!(NEARBY_RADIUS_METRES >= LISTED_NEARBY_METRES);
    assert!(NEARBY_RADIUS_METRES >= HERITAGE_AT_RISK_METRES);
    assert!(LISTED_ON_SITE_METRES < LISTED_NEARBY_METRES);
};
