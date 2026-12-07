//! Planning designations into Catch Cards. Pure: no I/O, no clock.
//!
//! Severity follows `docs/ARCHITECTURE.md`:
//!
//! - **RED:** the property is listed (a listed building outline contains the
//!   point, or a listed building's point is within 10 m), or the point is in
//!   an Article 4 direction area.
//! - **AMBER:** conservation area, green belt, World Heritage Site or tree
//!   preservation order area; a listed building within 30 m; brownfield land
//!   within 250 m.
//! - **INFO:** the other designations checked (scheduled monument, registered
//!   park and garden, National Landscape, SSSI, ancient woodland, World
//!   Heritage Site buffer zone, Heritage at Risk within 30 m), which are
//!   context rather than a restriction on the owner's own work.
//! - **CLEAR:** none of the RED or AMBER designations matched. The card says
//!   what was checked and carries the open-data caveat; it appears alongside
//!   any INFO cards.
//!
//! Distances are geodesic metres from the property's point to each entity's
//! full geometry, measured before the geometry was simplified (see
//! [`Designation`]). A designation whose `end-date` has passed is ignored.

use serde_json::{Map, Value, json};
use time::Date;
use time::macros::format_description;
use undercroft_core::{
    CardId, CatchCard, Category, MatchType, OGL_V3, Precision, Provenance, Rating, SourceId,
    SourceRef,
};
use undercroft_engine::{ReportContext, Retrieval};

use super::model::{Designation, Findings};

/// The id of the source's main card: the CLEAR card, and the stand-in.
pub const MAIN: CardId = CardId::from_static("planning.constraints");
const LISTED: CardId = CardId::from_static("planning.listed-building");
const HERITAGE_AT_RISK: CardId = CardId::from_static("planning.heritage-at-risk");
const BROWNFIELD: CardId = CardId::from_static("planning.brownfield-land");

/// planning.data and Undercroft measure the same boundary in slightly
/// different ways; a point this close to an area still counts as inside it.
pub const CONTAINMENT_TOLERANCE_METRES: f64 = 1.0;
/// A listed building's point this close means the property may be the
/// listed building itself.
pub const LISTED_ON_SITE_METRES: f64 = 10.0;
/// A listed building this close affects what can be done next door.
pub const LISTED_NEARBY_METRES: f64 = 30.0;
/// How near a Heritage at Risk site is reported.
pub const HERITAGE_AT_RISK_METRES: f64 = 30.0;
/// How near brownfield land is reported.
pub const BROWNFIELD_NEARBY_METRES: f64 = 250.0;

/// Entities listed in a card's details, nearest first.
const MAX_DETAILED: usize = 20;
/// Outlines drawn on a card, nearest first.
const MAX_OUTLINES: usize = 5;
/// Names written into a card's summary.
const MAX_NAMED: usize = 3;

/// Caveat on every matched card at postcode precision.
pub const POSTCODE_CAVEAT: &str = "Matched at this postcode's centre, not at the property \
    itself. A postcode can straddle a boundary, so check the property's own address.";

/// A designation the point query asks about.
struct Area {
    dataset: &'static str,
    id: CardId,
    category: Category,
    rating: Rating,
    title: &'static str,
    /// "inside {what}".
    what: &'static str,
    /// What it means for the owner.
    consequence: &'static str,
}

/// The point query's datasets, in the order their cards are produced.
const AREAS: &[Area] = &[
    Area {
        dataset: "article-4-direction-area",
        id: CardId::from_static("planning.article-4-direction"),
        category: Category::RenovationRestrictions,
        rating: Rating::Red,
        title: "Article 4 direction",
        what: "an Article 4 direction area",
        consequence: "An Article 4 direction removes permitted development rights, so work \
            that would not normally need planning permission (such as replacing windows, \
            doors or roofs, building an extension, or a change of use) may need it here. \
            Each direction covers different work: check what this one restricts.",
    },
    Area {
        dataset: "conservation-area",
        id: CardId::from_static("planning.conservation-area"),
        category: Category::RenovationRestrictions,
        rating: Rating::Amber,
        title: "Conservation area",
        what: "a conservation area",
        consequence: "Demolition, some extensions, cladding and work to trees need extra \
            permission, and changes are expected to preserve the area's character.",
    },
    Area {
        dataset: "green-belt",
        id: CardId::from_static("planning.green-belt"),
        category: Category::RenovationRestrictions,
        rating: Rating::Amber,
        title: "Green belt",
        what: "the green belt",
        consequence: "New building is strictly limited, so extensions, outbuildings and \
            replacement buildings face tighter planning rules.",
    },
    Area {
        dataset: "world-heritage-site",
        id: CardId::from_static("planning.world-heritage-site"),
        category: Category::RenovationRestrictions,
        rating: Rating::Amber,
        title: "World Heritage Site",
        what: "a World Heritage Site",
        consequence: "Planning decisions must protect the site's outstanding universal \
            value, which can constrain alterations and new building.",
    },
    Area {
        dataset: "tree-preservation-zone",
        id: CardId::from_static("planning.tree-preservation-zone"),
        category: Category::RenovationRestrictions,
        rating: Rating::Amber,
        title: "Tree preservation order",
        what: "an area covered by a tree preservation order",
        consequence: "Protected trees cannot be cut down, pruned or uprooted without the \
            council's consent.",
    },
    Area {
        dataset: "scheduled-monument",
        id: CardId::from_static("planning.scheduled-monument"),
        category: Category::RenovationRestrictions,
        rating: Rating::Info,
        title: "Scheduled monument",
        what: "a scheduled monument",
        consequence: "Works to a scheduled monument need scheduled monument consent, on top \
            of any planning permission.",
    },
    Area {
        dataset: "world-heritage-site-buffer-zone",
        id: CardId::from_static("planning.world-heritage-site-buffer-zone"),
        category: Category::RenovationRestrictions,
        rating: Rating::Info,
        title: "World Heritage Site buffer zone",
        what: "a World Heritage Site buffer zone",
        consequence: "Development here is weighed for its effect on the setting of the \
            World Heritage Site.",
    },
    Area {
        dataset: "park-and-garden",
        id: CardId::from_static("planning.park-and-garden"),
        category: Category::RenovationRestrictions,
        rating: Rating::Info,
        title: "Registered park and garden",
        what: "a registered park and garden",
        consequence: "Development is weighed for its effect on the significance of the \
            registered landscape.",
    },
    Area {
        dataset: "area-of-outstanding-natural-beauty",
        id: CardId::from_static("planning.national-landscape"),
        category: Category::Environment,
        rating: Rating::Info,
        title: "National Landscape",
        what: "a National Landscape (an Area of Outstanding Natural Beauty)",
        consequence: "Development must conserve and enhance the landscape's natural beauty, \
            and planning applications are judged with that in mind.",
    },
    Area {
        dataset: "site-of-special-scientific-interest",
        id: CardId::from_static("planning.sssi"),
        category: Category::Environment,
        rating: Rating::Info,
        title: "Site of Special Scientific Interest",
        what: "a Site of Special Scientific Interest",
        consequence: "Activities that could damage the site's special interest need Natural \
            England's consent.",
    },
    Area {
        dataset: "ancient-woodland",
        id: CardId::from_static("planning.ancient-woodland"),
        category: Category::Environment,
        rating: Rating::Info,
        title: "Ancient woodland",
        what: "ancient woodland",
        consequence: "Ancient woodland is irreplaceable, and development that would harm it \
            is refused except in wholly exceptional cases.",
    },
];

/// The datasets of the point query.
pub const AREA_DATASETS: [&str; 11] = [
    "article-4-direction-area",
    "conservation-area",
    "green-belt",
    "world-heritage-site",
    "tree-preservation-zone",
    "scheduled-monument",
    "world-heritage-site-buffer-zone",
    "park-and-garden",
    "area-of-outstanding-natural-beauty",
    "site-of-special-scientific-interest",
    "ancient-woodland",
];

pub const LISTED_BUILDING: &str = "listed-building";
pub const LISTED_BUILDING_OUTLINE: &str = "listed-building-outline";
pub const HERITAGE_AT_RISK_DATASET: &str = "heritage-at-risk";
/// The datasets of the near buffer query.
pub const NEARBY_DATASETS: [&str; 3] = [
    LISTED_BUILDING,
    LISTED_BUILDING_OUTLINE,
    HERITAGE_AT_RISK_DATASET,
];
pub const BROWNFIELD_DATASET: &str = "brownfield-land";

/// How far the near buffer query reaches.
pub const NEARBY_RADIUS_METRES: f64 = LISTED_NEARBY_METRES.max(HERITAGE_AT_RISK_METRES);

/// The cards for `findings`. Never empty: with no RED or AMBER finding there
/// is a CLEAR card.
pub fn classify(
    ctx: &ReportContext,
    findings: &Findings,
    retrieval: &Retrieval,
    today: Date,
) -> Vec<CatchCard> {
    let place = Place::of(ctx);
    let mut cards = Vec::new();

    for area in AREAS {
        for outside in in_force(&findings.areas, area.dataset, today, |d| {
            d.is_some_and(|d| d > CONTAINMENT_TOLERANCE_METRES)
        }) {
            tracing::warn!(
                entity = outside.entity,
                dataset = area.dataset,
                distance_metres = outside.distance_metres,
                "planning.data says this area contains the point, but its boundary measures \
                 farther away; it is not reported"
            );
        }
        let matched = in_force(&findings.areas, area.dataset, today, |d| {
            d.is_none_or(|d| d <= CONTAINMENT_TOLERANCE_METRES)
        });
        if matched.is_empty() {
            continue;
        }
        let summary = format!(
            "{} is inside {}: {}. {}",
            place.subject(),
            area.what,
            names(&matched),
            area.consequence
        );
        let provenance = provenance(
            retrieval,
            source_ref(area.dataset),
            MatchType::ContainedInPolygon,
            &matched,
        );
        cards.push(finish(
            CatchCard::rated(
                area.id.clone(),
                area.category,
                area.rating,
                provenance,
                area.title,
                summary,
            ),
            &matched,
            place,
        ));
    }

    if let Some(card) = listed(&findings.nearby, retrieval, place, today) {
        cards.push(card);
    }
    if let Some(card) = heritage_at_risk(&findings.nearby, retrieval, place, today) {
        cards.push(card);
    }
    if let Some(card) = brownfield(&findings.brownfield, retrieval, place, today) {
        cards.push(card);
    }

    let restricted = cards
        .iter()
        .any(|card| matches!(card.severity().rating(), Some(Rating::Red | Rating::Amber)));
    if !restricted {
        cards.push(clear(ctx, retrieval, place));
    }
    cards
}

/// The listed building card: RED if the property may itself be listed, AMBER
/// if one is within 30 m.
fn listed(
    nearby: &[Designation],
    retrieval: &Retrieval,
    place: Place,
    today: Date,
) -> Option<CatchCard> {
    let within = |d: Option<f64>| d.is_none_or(|d| d <= LISTED_NEARBY_METRES);
    let mut matched = in_force(nearby, LISTED_BUILDING, today, within);
    matched.extend(in_force(nearby, LISTED_BUILDING_OUTLINE, today, within));
    sort_nearest(&mut matched);
    let nearest = *matched.first()?;

    let outline = matched.iter().find(|d| {
        d.dataset == LISTED_BUILDING_OUTLINE
            && d.distance_metres
                .is_some_and(|d| d <= CONTAINMENT_TOLERANCE_METRES)
    });
    let on_site = matched.iter().find(|d| {
        d.dataset == LISTED_BUILDING
            && d.distance_metres
                .is_some_and(|d| d <= LISTED_ON_SITE_METRES)
    });

    let card = if let Some(building) = outline {
        let provenance = provenance(
            retrieval,
            source_ref(LISTED_BUILDING_OUTLINE),
            MatchType::ContainedInPolygon,
            &matched,
        );
        CatchCard::rated(
            LISTED,
            Category::RenovationRestrictions,
            Rating::Red,
            provenance,
            "Listed building",
            format!(
                "{} is inside the outline of a listed building: {}. {} Listed building \
                 consent is needed for any work that affects its character, inside or out, \
                 and doing such work without it is a criminal offence.",
                place.subject(),
                label_with_grade(building),
                place.may_be_listed(),
            ),
        )
    } else if let Some(building) = on_site {
        let metres = building.distance_metres.unwrap_or_default();
        let provenance = provenance(
            retrieval,
            source_ref(LISTED_BUILDING),
            MatchType::ProximityMetres,
            &matched,
        )
        .with_distance_metres(round_tenth(metres));
        CatchCard::rated(
            LISTED,
            Category::RenovationRestrictions,
            Rating::Red,
            provenance,
            "Listed building",
            format!(
                "A listed building is recorded {} from {}: {}. {} Listed building consent \
                 is needed for any work that affects its character, inside or out, and \
                 doing such work without it is a criminal offence.",
                metres_text(metres),
                place.object(),
                label_with_grade(building),
                place.may_be_listed(),
            ),
        )
    } else {
        let mut provenance = provenance(
            retrieval,
            source_ref(&nearest.dataset),
            MatchType::ProximityMetres,
            &matched,
        );
        if let Some(metres) = nearest.distance_metres {
            provenance = provenance.with_distance_metres(round_tenth(metres));
        }
        CatchCard::rated(
            LISTED,
            Category::RenovationRestrictions,
            Rating::Amber,
            provenance,
            "Listed building nearby",
            format!(
                // A building can have both a point and an outline, so this
                // counts records, not buildings.
                "Listed buildings are recorded within {} of {} ({}), the nearest {}{}. \
                 Work near a listed building is weighed for its effect on the building's \
                 setting.",
                metres_text(LISTED_NEARBY_METRES),
                place.object(),
                count_text(matched.len(), "record", "records"),
                label_with_grade(nearest),
                nearest
                    .distance_metres
                    .map_or_else(String::new, |d| format!(" at {}", metres_text(d))),
            ),
        )
    };
    Some(finish(card, &matched, place))
}

/// The Heritage at Risk card (INFO).
fn heritage_at_risk(
    nearby: &[Designation],
    retrieval: &Retrieval,
    place: Place,
    today: Date,
) -> Option<CatchCard> {
    let mut matched = in_force(nearby, HERITAGE_AT_RISK_DATASET, today, |d| {
        d.is_none_or(|d| d <= HERITAGE_AT_RISK_METRES)
    });
    sort_nearest(&mut matched);
    let nearest = *matched.first()?;

    let inside = nearest
        .distance_metres
        .is_some_and(|d| d <= CONTAINMENT_TOLERANCE_METRES);
    let (match_type, relation) = if inside {
        (MatchType::ContainedInPolygon, "is inside".to_owned())
    } else {
        (
            MatchType::ProximityMetres,
            format!("is within {} of", metres_text(HERITAGE_AT_RISK_METRES)),
        )
    };
    let mut provenance = provenance(
        retrieval,
        source_ref(HERITAGE_AT_RISK_DATASET),
        match_type,
        &matched,
    );
    if !inside && let Some(metres) = nearest.distance_metres {
        provenance = provenance.with_distance_metres(round_tenth(metres));
    }
    let card = CatchCard::rated(
        HERITAGE_AT_RISK,
        Category::RenovationRestrictions,
        Rating::Info,
        provenance,
        "Heritage at Risk",
        format!(
            "{} {relation} a site on Historic England's Heritage at Risk Register: {}. \
             The register lists heritage at risk of loss through neglect, decay or \
             unsuitable development.",
            place.subject(),
            names(&matched),
        ),
    );
    Some(finish(card, &matched, place))
}

/// The brownfield land card (AMBER).
fn brownfield(
    sites: &[Designation],
    retrieval: &Retrieval,
    place: Place,
    today: Date,
) -> Option<CatchCard> {
    let mut matched = in_force(sites, BROWNFIELD_DATASET, today, |d| {
        d.is_none_or(|d| d <= BROWNFIELD_NEARBY_METRES)
    });
    sort_nearest(&mut matched);
    let nearest = *matched.first()?;

    let mut provenance = provenance(
        retrieval,
        source_ref(BROWNFIELD_DATASET),
        MatchType::ProximityMetres,
        &matched,
    );
    if let Some(metres) = nearest.distance_metres {
        provenance = provenance.with_distance_metres(round_tenth(metres));
    }
    let card = CatchCard::rated(
        BROWNFIELD,
        Category::NearbyDevelopment,
        Rating::Amber,
        provenance,
        "Brownfield land nearby",
        format!(
            "{} within {} of {}, the nearest {}{}. Councils list brownfield land as \
             suitable for housing, so building work may follow.",
            count_text(matched.len(), "brownfield site is", "brownfield sites are"),
            metres_text(BROWNFIELD_NEARBY_METRES),
            place.object(),
            brownfield_label(nearest),
            nearest
                .distance_metres
                .map_or_else(String::new, |d| format!(" at {}", metres_text(d))),
        ),
    );
    Some(finish(card, &matched, place))
}

/// The CLEAR card: none of the RED or AMBER designations matched.
fn clear(ctx: &ReportContext, retrieval: &Retrieval, place: Place) -> CatchCard {
    let council = ctx.admin_district.as_deref().map_or_else(
        || "the local planning authority".to_owned(),
        ToOwned::to_owned,
    );
    let mut details = Map::new();
    details.insert(
        "checked".into(),
        json!({
            "contains_point": AREA_DATASETS,
            "within_metres": {
                LISTED_BUILDING: LISTED_NEARBY_METRES,
                LISTED_BUILDING_OUTLINE: LISTED_NEARBY_METRES,
                HERITAGE_AT_RISK_DATASET: HERITAGE_AT_RISK_METRES,
                BROWNFIELD_DATASET: BROWNFIELD_NEARBY_METRES,
            },
        }),
    );
    let card = CatchCard::rated(
        MAIN,
        Category::RenovationRestrictions,
        Rating::Clear,
        // The point and buffer queries are all proximity checks: 0 m for the
        // areas, up to 250 m for brownfield land (see `details.checked`).
        retrieval.provenance(stand_in_source(), MatchType::ProximityMetres),
        "Planning constraints",
        format!(
            "No Article 4 direction, conservation area, green belt, World Heritage Site or \
             tree preservation order is recorded at {}, and no listed building within {} \
             or brownfield land within {}.",
            place.object(),
            metres_text(LISTED_NEARBY_METRES),
            metres_text(BROWNFIELD_NEARBY_METRES),
        ),
    )
    .with_caveat(format!(
        "Conservation areas, Article 4 directions and tree preservation orders are \
         supplied by each council, and national coverage is incomplete: verify with \
         {council}."
    ))
    .with_details(details);
    if place.0 == Precision::PostcodeCentroidOnly {
        card.with_caveat(POSTCODE_CAVEAT)
    } else {
        card
    }
}

/// The source as a whole, for the stand-in and CLEAR cards.
pub fn stand_in_source() -> SourceRef {
    SourceRef::new(
        SourceId::PlanningData,
        "planning.data.gov.uk entities",
        "https://www.planning.data.gov.uk/",
        OGL_V3,
    )
}

/// Provenance for a card built from `matched`, dated by the newest
/// `entry-date` among them. (The engine's own date for the source is the
/// oldest over all three queries, which would date a conservation area by a
/// listed building's entry.) Without one, the fetch's date stands.
fn provenance(
    retrieval: &Retrieval,
    source: SourceRef,
    match_type: MatchType,
    matched: &[&Designation],
) -> Provenance {
    let provenance = Provenance::new(source, match_type, retrieval.retrieved_at)
        .with_freshness(retrieval.freshness);
    match matched
        .iter()
        .filter_map(|d| d.entry_date)
        .max()
        .or(retrieval.data_as_of)
    {
        Some(date) => provenance.with_data_as_of(date),
        None => provenance,
    }
}

fn source_ref(dataset: &str) -> SourceRef {
    SourceRef::new(
        SourceId::PlanningData,
        dataset,
        format!("https://www.planning.data.gov.uk/dataset/{dataset}"),
        OGL_V3,
    )
}

/// How the property's point is described, true at its precision.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Place(Precision);

impl Place {
    fn of(ctx: &ReportContext) -> Self {
        Self(ctx.precision)
    }

    /// As a sentence's subject.
    fn subject(self) -> &'static str {
        match self.0 {
            Precision::PostcodeCentroidOnly => "This postcode's centre",
            Precision::BuildingUprn => "The property's location",
        }
    }

    /// After a preposition.
    fn object(self) -> &'static str {
        match self.0 {
            Precision::PostcodeCentroidOnly => "this postcode's centre",
            Precision::BuildingUprn => "the property's location",
        }
    }

    fn may_be_listed(self) -> &'static str {
        match self.0 {
            Precision::PostcodeCentroidOnly => {
                "A property at this postcode may itself be listed: check its address against \
                 the listing."
            }
            Precision::BuildingUprn => "The property may itself be listed.",
        }
    }
}

/// The entities of `dataset` in force on `today` whose distance passes
/// `near`, in response order.
fn in_force<'a>(
    entities: &'a [Designation],
    dataset: &str,
    today: Date,
    near: impl Fn(Option<f64>) -> bool,
) -> Vec<&'a Designation> {
    entities
        .iter()
        .filter(|d| d.dataset == dataset && !ended(d, today) && near(d.distance_metres))
        .collect()
}

/// Whether the designation's `end-date` has passed. An unreadable date is
/// taken to mean it is still in force: a designation is never dropped on a
/// guess.
fn ended(designation: &Designation, today: Date) -> bool {
    let Some(end) = designation.end_date.as_deref() else {
        return false;
    };
    if let Ok(end) = Date::parse(end, format_description!("[year]-[month]-[day]")) {
        end <= today
    } else {
        tracing::warn!(
            entity = designation.entity,
            end,
            "planning.data entity has an unreadable end-date"
        );
        false
    }
}

/// Nearest first; unknown distances last; then by entity, so output is
/// stable.
fn sort_nearest(entities: &mut [&Designation]) {
    entities.sort_by(|a, b| {
        let key = |d: &Designation| d.distance_metres.unwrap_or(f64::INFINITY);
        key(a).total_cmp(&key(b)).then(a.entity.cmp(&b.entity))
    });
}

/// Adds the caveat, details and outline every matched card carries.
fn finish(card: CatchCard, matched: &[&Designation], place: Place) -> CatchCard {
    let mut ordered = matched.to_vec();
    sort_nearest(&mut ordered);

    let mut details = Map::new();
    details.insert("matched".into(), json!(ordered.len()));
    details.insert(
        "entities".into(),
        Value::Array(
            ordered
                .iter()
                .take(MAX_DETAILED)
                .map(|d| detail(d))
                .collect(),
        ),
    );
    let mut card = card.with_details(details);

    let outlines: Vec<Value> = ordered
        .iter()
        .filter_map(|d| d.outline.clone())
        .take(MAX_OUTLINES)
        .collect();
    card = match outlines.len() {
        0 => card,
        1 => card.with_geometry(outlines.into_iter().next().unwrap_or_default()),
        _ => card.with_geometry(json!({ "type": "GeometryCollection", "geometries": outlines })),
    };

    if place.0 == Precision::PostcodeCentroidOnly {
        card = card.with_caveat(POSTCODE_CAVEAT);
    }
    card
}

fn detail(d: &Designation) -> Value {
    let mut entry = Map::new();
    entry.insert("entity".into(), json!(d.entity));
    entry.insert("dataset".into(), json!(d.dataset));
    let optional = [
        ("name", &d.name),
        ("reference", &d.reference),
        ("grade", &d.grade),
        ("site_address", &d.site_address),
        ("start_date", &d.start_date),
        ("end_date", &d.end_date),
        ("documentation_url", &d.documentation_url),
    ];
    for (key, value) in optional {
        if let Some(value) = value {
            entry.insert(key.into(), json!(value));
        }
    }
    if let Some(metres) = d.distance_metres {
        entry.insert("distance_metres".into(), json!(round_tenth(metres)));
    }
    entry.insert(
        "url".into(),
        json!(format!(
            "https://www.planning.data.gov.uk/entity/{}",
            d.entity
        )),
    );
    Value::Object(entry)
}

/// A short label: the name, else the reference, else the entity number.
fn label(d: &Designation) -> String {
    d.name
        .clone()
        .or_else(|| d.reference.clone())
        .unwrap_or_else(|| format!("planning.data entity {}", d.entity))
}

fn label_with_grade(d: &Designation) -> String {
    match &d.grade {
        Some(grade) => format!("{} (grade {grade})", label(d)),
        None => label(d),
    }
}

/// Brownfield names are often bare codes; the address says more.
fn brownfield_label(d: &Designation) -> String {
    match (&d.site_address, &d.name) {
        (Some(address), _) => address.clone(),
        _ => label(d),
    }
}

/// Up to [`MAX_NAMED`] distinct labels, then how many more.
fn names(matched: &[&Designation]) -> String {
    let mut labels: Vec<String> = Vec::new();
    for d in matched {
        let label = label(d);
        if !labels.contains(&label) {
            labels.push(label);
        }
    }
    let more = labels.len().saturating_sub(MAX_NAMED);
    labels.truncate(MAX_NAMED);
    let text = labels.join("; ");
    if more > 0 {
        format!("{text} and {more} more")
    } else {
        text
    }
}

fn count_text(n: usize, one: &str, many: &str) -> String {
    if n == 1 {
        format!("1 {one}")
    } else {
        format!("{n} {many}")
    }
}

fn metres_text(metres: f64) -> String {
    if metres < 0.5 {
        "less than 1 m".to_owned()
    } else {
        format!("{metres:.0} m")
    }
}

fn round_tenth(metres: f64) -> f64 {
    (metres * 10.0).round() / 10.0
}

#[cfg(test)]
mod tests;
