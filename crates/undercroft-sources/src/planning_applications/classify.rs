//! What PlanIt and the London Planning Datahub found, as one Catch Card.
//! Pure functions.
//!
//! The card is rated from the applications both upstreams hold, once each
//! application is counted once:
//!
//! - **AMBER**: a major development, approved or still undecided, within
//!   250 m.
//! - **INFO**: other applications within 500 m; the nearest ten are listed.
//! - **CLEAR**: none within 500 m, with the open-data caveat, and only if
//!   every upstream asked answered in full.
//!
//! Nothing that went wrong reads as "nothing nearby". An upstream that
//! failed, a list cut short, a record that could not be read, or a search for
//! major developments that did not finish each leave a caveat on the card,
//! and with nothing found they leave the card `UNAVAILABLE`, not `CLEAR`.

use serde_json::{Map, Value, json};
use time::Date;
use undercroft_core::{
    CardId, CatchCard, Category, MatchType, Precision, Rating, SourceId, SourceRef,
    UnavailableReason,
};
use undercroft_engine::{ReportContext, Retrieval, SourceError};

use super::model::{Application, Page, Size};
use super::planit::RECENT_DAYS;

pub const APPLICATIONS: CardId = CardId::from_static("development.applications");

/// How far from the property applications are listed, in metres.
pub const LIST_METRES: f64 = 500.0;

/// How far from the property a major application makes the card `AMBER`.
pub const MAJOR_METRES: f64 = 250.0;

/// How many applications the card lists.
pub const LISTED: usize = 10;

/// How much farther than asked about the upstreams are asked to search, and
/// the point they are asked from is rounded (to about 10 m), so that an
/// application exactly at the edge, measured from the property itself, is not
/// missed. The classifier measures again from the property.
pub const SLACK_METRES: f64 = 15.0;

/// What a source is to the card.
#[derive(Debug)]
pub enum Part {
    /// Not asked: not turned on.
    Off,
    /// Not asked: the property is outside London, which the Datahub covers.
    OutsideLondon,
    /// Answered.
    Read(Box<Read>),
    /// Asked and failed.
    Failed(SourceError),
}

/// A source's answer.
#[derive(Debug)]
pub struct Read {
    /// The nearest applications within the listing distance.
    pub near: Page,
    /// What the search for major developments within [`MAJOR_METRES`] found.
    pub majors: Majors,
}

/// How one source answered the question "is there a major application within
/// 250 m?".
#[derive(Debug)]
pub enum Majors {
    /// The nearest-first page already reached past 250 m, or was everything.
    Covered,
    /// Asked on its own, because the page ended before 250 m.
    Read(Page),
    /// Asked on its own and failed.
    Missing(SourceError),
}

impl Read {
    fn applications(&self) -> impl Iterator<Item = &Application> {
        let more = match &self.majors {
            Majors::Read(page) => page.applications.as_slice(),
            _ => &[],
        };
        self.near.applications.iter().chain(more)
    }

    /// Whether everything within the listing distance was read.
    fn listed_in_full(&self) -> bool {
        self.near.is_complete()
    }

    /// Whether every major application within 250 m was looked for in full.
    fn majors_checked(&self) -> bool {
        match &self.majors {
            Majors::Covered => true,
            Majors::Read(page) => page.is_complete(),
            Majors::Missing(_) => false,
        }
    }

    /// Why the search for major developments did not run or finish, if it
    /// did not.
    fn majors_error(&self) -> Option<&SourceError> {
        match &self.majors {
            Majors::Missing(error) => Some(error),
            _ => None,
        }
    }

    /// How many records could not be read: at least this many, since the
    /// search for major developments may meet the same ones again.
    fn skipped(&self) -> u32 {
        match &self.majors {
            Majors::Read(page) => self.near.skipped.max(page.skipped),
            _ => self.near.skipped,
        }
    }
}

/// What both sources said.
#[derive(Debug)]
pub struct Findings {
    pub planit: Part,
    pub datahub: Part,
    /// Whether the property is in Greater London, which the Datahub covers.
    pub in_london: bool,
}

pub fn source(findings: &Findings) -> SourceRef {
    let (dataset, url) = match (reads(&findings.planit), reads(&findings.datahub)) {
        (true, true) => (
            "PlanIt and London Planning Datahub planning applications",
            "https://www.planit.org.uk/",
        ),
        (false, true) => (
            "London Planning Datahub planning applications",
            "https://planningdata.london.gov.uk/",
        ),
        _ => ("PlanIt planning applications", "https://www.planit.org.uk/"),
    };
    SourceRef::new(SourceId::Planit, dataset, url, LICENCE)
}

fn reads(part: &Part) -> bool {
    !matches!(part, Part::Off | Part::OutsideLondon)
}

/// Neither upstream publishes a licence for its data (PlanIt's FAQ says the
/// data may be used "for anything you want", without a licence; the
/// documents it links are copyright).
pub const LICENCE: &str = "No published licence";

/// The caveat every card carries, worded for the sources that were read.
pub fn coverage_caveat(findings: &Findings) -> String {
    let mut text = String::from("Open planning data is incomplete.");
    if reads(&findings.planit) {
        text.push_str(
            " PlanIt reads each council's own website, so it misses applications the council \
             has not published or that PlanIt cannot read, and it places roughly a quarter of \
             applications only by their postcode, and some not at all.",
        );
    }
    if reads(&findings.datahub) {
        text.push_str(
            " The London Planning Datahub holds what the London boroughs send the Greater \
             London Authority, which can lag their own registers, and each borough words an \
             application's decision, and whether it is major, in its own way.",
        );
    }
    text.push_str(
        " Only applications started in the last three years, within 500 m, are searched. \
         Check the council's planning register for anything that matters.",
    );
    text
}

/// What the two sources' answers add up to.
struct Gathered<'a> {
    /// The applications within the listing distance, each once, nearest
    /// first.
    found: Vec<Nearby>,
    failures: Vec<(SourceId, &'a SourceError)>,
    /// Every source that answered returned everything within 500 m.
    listed_in_full: bool,
    /// Every source that answered looked in full for major developments
    /// within 250 m.
    majors_checked: bool,
    /// The search for major developments was held back by a source's pacing
    /// (PlanIt's one request a minute), not by a failure: a later report
    /// will run it.
    majors_waiting: bool,
    /// Records that could not be read.
    skipped: u32,
}

impl<'a> Gathered<'a> {
    fn new(point: geo::Point<f64>, findings: &'a Findings) -> Self {
        let parts = [
            (SourceId::Planit, &findings.planit),
            (SourceId::LondonPlanningDatahub, &findings.datahub),
        ];
        let reads: Vec<&Read> = parts
            .iter()
            .filter_map(|(_, part)| match part {
                Part::Read(read) => Some(&**read),
                _ => None,
            })
            .collect();
        let failures = parts
            .iter()
            .filter_map(|(id, part)| match part {
                Part::Failed(error) => Some((*id, error)),
                _ => None,
            })
            .collect();
        Self {
            found: applications_near(point, &reads),
            failures,
            listed_in_full: reads.iter().all(|read| read.listed_in_full()),
            majors_checked: reads.iter().all(|read| read.majors_checked()),
            majors_waiting: reads.iter().any(|read| {
                read.majors_error()
                    .is_some_and(|e| e.unavailable_reason() == UnavailableReason::RateLimited)
            }),
            skipped: reads.iter().map(|read| read.skipped()).sum(),
        }
    }

    /// A major development, approved or undecided, within 250 m.
    fn majors(&self) -> Vec<&Nearby> {
        self.found
            .iter()
            .filter(|n| {
                n.application.size == Size::Major
                    && n.application.status.is_live()
                    && n.metres <= MAJOR_METRES
            })
            .collect()
    }

    /// Whether the count of applications is a lower bound.
    fn count_is_minimum(&self) -> bool {
        !self.listed_in_full || !self.failures.is_empty() || self.skipped > 0
    }
}

/// The card for what was found.
pub fn card(ctx: &ReportContext, findings: &Findings, retrieval: &Retrieval) -> CatchCard {
    let wgs84 = ctx.coordinates.wgs84;
    let gathered = Gathered::new(geo::Point::new(wgs84.longitude, wgs84.latitude), findings);
    let source = source(findings);

    let mut details = Map::new();
    details.insert("search_radius_metres".into(), json!(LIST_METRES));
    details.insert("major_radius_metres".into(), json!(MAJOR_METRES));
    details.insert("started_within_days".into(), json!(RECENT_DAYS));
    details.insert(
        "sources".into(),
        json!({
            "planit": part_state(&findings.planit),
            "london_planning_datahub": part_state(&findings.datahub),
        }),
    );

    // Nothing found: only a full answer from everyone asked may say so.
    if gathered.found.is_empty() {
        if gathered.failures.is_empty()
            && gathered.listed_in_full
            && gathered.majors_checked
            && gathered.skipped == 0
        {
            return clear(&source, retrieval, findings, ctx, details);
        }
        let reason = gathered
            .failures
            .first()
            .map_or(UnavailableReason::UpstreamError, |(_, e)| {
                e.unavailable_reason()
            });
        let summary = if gathered.failures.is_empty() {
            "Planning applications nearby could not be checked in full: the source's answer \
             was cut short or could not be read, so this does not say there are none."
                .to_owned()
        } else {
            format!(
                "Planning applications nearby could not be checked in full: {}. Nothing was \
                 found in what could be read, which does not say there are none.",
                failure_words(&gathered.failures)
            )
        };
        return CatchCard::unavailable(
            APPLICATIONS,
            Category::NearbyDevelopment,
            reason,
            source,
            TITLE,
            summary,
        );
    }

    let count = gathered.found.len();
    details.insert("count".into(), json!(count));
    details.insert(
        "count_is_minimum".into(),
        json!(gathered.count_is_minimum()),
    );
    details.insert(
        "applications".into(),
        Value::Array(
            gathered
                .found
                .iter()
                .take(LISTED)
                .map(Nearby::to_json)
                .collect(),
        ),
    );
    let majors = gathered.majors();
    details.insert(
        "major_applications".into(),
        Value::Array(majors.iter().map(|n| n.to_json()).collect()),
    );

    let (rating, shown, summary) = rating_and_summary(ctx, &gathered, &majors);
    let provenance = retrieval
        .provenance(source, MatchType::ProximityMetres)
        .with_distance_metres(shown.metres.round());
    let card = CatchCard::rated(
        APPLICATIONS,
        Category::NearbyDevelopment,
        rating,
        provenance,
        TITLE,
        summary,
    )
    .with_details(details)
    .with_caveat(coverage_caveat(findings));
    with_gaps(with_notes(card, ctx, findings), &gathered, rating)
}

/// How bad, which application to cite, and what to say, for a property with
/// applications nearby.
fn rating_and_summary<'a>(
    ctx: &ReportContext,
    gathered: &'a Gathered<'_>,
    majors: &[&'a Nearby],
) -> (Rating, &'a Nearby, String) {
    let place = place(ctx);
    let count = gathered.found.len();
    let at_least = if gathered.count_is_minimum() {
        "at least "
    } else {
        ""
    };
    let plural = if count == 1 { "" } else { "s" };
    let verb = if count == 1 && !gathered.count_is_minimum() {
        "lies"
    } else {
        "lie"
    };

    if let Some(&major) = majors.first() {
        let more = match majors.len() - 1 {
            0 => String::new(),
            1 => ", and one more major application within 250 m".to_owned(),
            n => format!(", and {n} more major applications within 250 m"),
        };
        return (
            Rating::Amber,
            major,
            format!(
                "A major planning application ({}) lies {:.0} m from {place}{more}: {}. In all, \
                 {at_least}{count} planning application{plural} started in the last three years \
                 {verb} within 500 m.",
                major.application.status.label(),
                major.metres,
                describe(&major.application),
            ),
        );
    }
    let nearest = &gathered.found[0];
    // "None is major" is said only of what was looked for in full, and of
    // applications whose size is known.
    let size_unknown_close = gathered
        .found
        .iter()
        .any(|n| n.application.size == Size::Unknown && n.metres <= MAJOR_METRES);
    let majors_note = if gathered.majors_checked && !size_unknown_close {
        " None within 250 m is recorded as a major development."
    } else {
        ""
    };
    (
        Rating::Info,
        nearest,
        format!(
            "{} planning application{plural} started in the last three years {verb} within \
             500 m of {place}; the nearest is {:.0} m away: {}.{majors_note}",
            capitalise(&format!("{at_least}{count}")),
            nearest.metres,
            describe(&nearest.application),
        ),
    )
}

/// The caveats for what is missing from a card that found something.
fn with_gaps(mut card: CatchCard, gathered: &Gathered<'_>, rating: Rating) -> CatchCard {
    if !gathered.failures.is_empty() {
        card = card.with_caveat(format!(
            "Some sources could not be read: {}. Applications they hold are missing here, so \
             this is not a full picture.",
            failure_words(&gathered.failures)
        ));
    }
    if !gathered.listed_in_full {
        card = card.with_caveat(
            "A source returned only the nearest of its matches, so this list is not complete: \
             there are more applications nearby than are counted.",
        );
    }
    if gathered.skipped > 0 {
        card = card.with_caveat(
            "Some records from the sources could not be read, or had no usable location, and \
             were left out.",
        );
    }
    if !gathered.majors_checked && rating != Rating::Amber {
        card = card.with_caveat(if gathered.majors_waiting {
            "Major developments within 250 m have not been checked yet: a source allows only a \
             request a minute, and this one was used for the nearest applications. A major \
             application nearby may not be shown. Ask again in a minute or two."
        } else {
            "The search for major developments within 250 m did not finish, so a major \
             application nearby may not be shown."
        });
    }
    let unsized_listed = gathered
        .found
        .iter()
        .take(LISTED)
        .filter(|n| n.application.size == Size::Unknown)
        .count();
    if unsized_listed > 0 {
        card = card.with_caveat(format!(
            "{unsized_listed} of the listed applications have no recorded size, so a major \
             development could be among them."
        ));
    }
    card
}

/// Where the distances are from, in words.
fn place(ctx: &ReportContext) -> &'static str {
    match ctx.precision {
        Precision::BuildingUprn => "this property",
        Precision::PostcodeCentroidOnly => "this postcode's centre",
    }
}

const TITLE: &str = "Nearby planning applications";

fn clear(
    source: &SourceRef,
    retrieval: &Retrieval,
    findings: &Findings,
    ctx: &ReportContext,
    details: Map<String, Value>,
) -> CatchCard {
    let place = place(ctx);
    let provenance = retrieval
        .provenance(source.clone(), MatchType::ProximityMetres)
        .with_distance_metres(LIST_METRES);
    let card = CatchCard::rated(
        APPLICATIONS,
        Category::NearbyDevelopment,
        Rating::Clear,
        provenance,
        TITLE,
        format!(
            "No planning applications started in the last three years were found within 500 m \
             of {place} in {}. This does not mean there are none.",
            consulted(findings)
        ),
    )
    .with_details(details)
    .with_caveat(coverage_caveat(findings));
    with_notes(card, ctx, findings)
}

/// The caveats about what was not searched.
fn with_notes(mut card: CatchCard, ctx: &ReportContext, findings: &Findings) -> CatchCard {
    if ctx.precision == Precision::PostcodeCentroidOnly {
        card = card.with_caveat(
            "Distances are measured from this postcode's centre, not from the property. Choose \
             the address for distances from the building.",
        );
    }
    if matches!(findings.planit, Part::Off) {
        card = card.with_caveat(
            "PlanIt is not turned on in this service, so applications outside London are not \
             searched.",
        );
    }
    if matches!(findings.datahub, Part::Off) && findings.in_london {
        card = card.with_caveat(
            "The London Planning Datahub is not turned on in this service, so the boroughs' own \
             feed to the Greater London Authority was not searched.",
        );
    }
    card
}

/// "PlanIt", "the London Planning Datahub" or both.
fn consulted(findings: &Findings) -> &'static str {
    match (reads(&findings.planit), reads(&findings.datahub)) {
        (true, true) => "PlanIt and the London Planning Datahub",
        (false, true) => "the London Planning Datahub",
        _ => "PlanIt",
    }
}

/// How each failed source failed, in words.
fn failure_words(failures: &[(SourceId, &SourceError)]) -> String {
    failures
        .iter()
        .map(|(id, error)| {
            let name = match id {
                SourceId::LondonPlanningDatahub => "the London Planning Datahub",
                _ => "PlanIt",
            };
            let why = match error.unavailable_reason() {
                UnavailableReason::Timeout => "it did not answer in time",
                UnavailableReason::RateLimited => {
                    "it is busy, or this service is holding requests back to stay within its \
                     limits"
                }
                _ => "it failed or sent an answer that could not be read",
            };
            format!("{name} could not be read ({why})")
        })
        .collect::<Vec<_>>()
        .join("; ")
}

fn part_state(part: &Part) -> Value {
    match part {
        Part::Off => json!({"status": "not_enabled"}),
        Part::OutsideLondon => json!({"status": "outside_london"}),
        Part::Read(read) => json!({
            "status": "read",
            "matched": read.near.total,
            "listed_in_full": read.listed_in_full(),
            "major_search_complete": read.majors_checked(),
        }),
        Part::Failed(error) => json!({
            "status": "unavailable",
            "reason": error.unavailable_reason(),
        }),
    }
}

/// An application and how far it is from the property.
struct Nearby {
    application: Application,
    metres: f64,
}

impl Nearby {
    fn to_json(&self) -> Value {
        let app = &self.application;
        json!({
            "reference": app.reference,
            "authority": app.authority,
            "address": app.address,
            "description": app.description,
            "status": app.status,
            "size": app.size,
            "distance_metres": self.metres.round(),
            "started": app.start_date.map(iso),
            "decided": app.decided_date.map(iso),
            "url": app.url,
            "sources": app.sources,
        })
    }
}

fn iso(date: Date) -> String {
    format!(
        "{:04}-{:02}-{:02}",
        date.year(),
        u8::from(date.month()),
        date.day()
    )
}

/// Every application the sources read, once, within the listing distance of
/// `point`, nearest first.
fn applications_near(point: geo::Point<f64>, reads: &[&Read]) -> Vec<Nearby> {
    let mut merged: Vec<Application> = Vec::new();
    for application in reads.iter().flat_map(|read| read.applications()) {
        // The same record on another page of one upstream (the nearest, and
        // the majors), or the same application from the other upstream.
        let same =
            |seen: &Application| seen.same_record_as(application) || seen.same_as(application);
        match merged.iter_mut().find(|seen| same(seen)) {
            Some(seen) => seen.absorb(application.clone()),
            None => merged.push(application.clone()),
        }
    }
    let mut found: Vec<Nearby> = merged
        .into_iter()
        .map(|application| {
            let at = geo::Point::new(application.longitude, application.latitude);
            let metres = undercroft_geo::measure::geodesic_distance_metres(point, at);
            Nearby {
                application,
                metres,
            }
        })
        .filter(|n| n.metres <= LIST_METRES)
        .collect();
    found.sort_by(|a, b| a.metres.total_cmp(&b.metres));
    found
}

/// What the application is, for a sentence: its description, reference and
/// council.
fn describe(app: &Application) -> String {
    let what = if app.description.is_empty() {
        "no description given".to_owned()
    } else {
        format!("\"{}\"", app.description.trim_end_matches('.'))
    };
    let council = if app.authority.is_empty() {
        String::new()
    } else {
        format!(", {}", app.authority)
    };
    format!("{what} (reference {}{council})", app.reference)
}

fn capitalise(text: &str) -> String {
    let mut chars = text.chars();
    chars.next().map_or_else(String::new, |first| {
        first.to_uppercase().chain(chars).collect()
    })
}
