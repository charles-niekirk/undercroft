//! Planning applications as the two upstreams describe them, and as one
//! record.
//!
//! Each upstream's raw record is decoded leniently into an [`Application`]:
//! the status words, the size of the development and the date formats differ,
//! and a record that cannot be read is counted ([`Page::skipped`]), never
//! quietly dropped, so a short list can never pass for a complete one.
//!
//! Only the fields a card needs are read. Neither upstream's applicant, agent
//! or case officer fields are decoded, so they are never cached, logged or
//! shown.

use serde::{Deserialize, Serialize};
use time::Date;
use time::macros::format_description;
use undercroft_core::SourceId;

/// The longest description kept, in characters.
pub const DESCRIPTION_LIMIT: usize = 240;

/// Where an application stands. Words differ by upstream and by council;
/// anything not recognised is [`Unknown`](Self::Unknown), never guessed to be
/// settled.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    /// Approved (granted, or consent given).
    Permitted,
    /// Not yet decided.
    Pending,
    /// Refused, or an appeal against refusal dismissed.
    Refused,
    /// Withdrawn before a decision.
    Withdrawn,
    /// An approval that has run out.
    Lapsed,
    /// The upstream's words were not recognised.
    Unknown,
}

impl Status {
    /// Whether the application could still lead to building: approved, not
    /// yet decided, or of unknown status. Only refused, withdrawn and lapsed
    /// applications are set aside, so an unrecognised word never hides a
    /// major development.
    pub const fn is_live(self) -> bool {
        !matches!(self, Self::Refused | Self::Withdrawn | Self::Lapsed)
    }

    /// The status in words for a card.
    pub const fn label(self) -> &'static str {
        match self {
            Self::Permitted => "approved",
            Self::Pending => "pending",
            Self::Refused => "refused",
            Self::Withdrawn => "withdrawn",
            Self::Lapsed => "lapsed",
            Self::Unknown => "status not recorded",
        }
    }

    /// How far on it is, to pick between two upstreams that disagree: a
    /// decision is later news than "pending".
    const fn rank(self) -> u8 {
        match self {
            Self::Unknown => 0,
            Self::Pending => 1,
            _ => 2,
        }
    }

    /// PlanIt's `app_state` (see its data dictionary).
    fn from_planit(state: Option<&str>) -> Self {
        match state.map(str::trim) {
            Some("Permitted") => Self::Permitted,
            // Referred: sent to the government or another authority, so
            // still undecided.
            Some("Undecided" | "Referred") => Self::Pending,
            Some("Rejected") => Self::Refused,
            Some("Withdrawn") => Self::Withdrawn,
            // Unresolved (no longer active, no decision) and Other
            // (not known), or nothing.
            _ => Self::Unknown,
        }
    }

    /// The Datahub's `decision` and `status`, which are free text each
    /// borough writes in its own words ("Approved", "TRN", "Application
    /// Under Consideration", "No Objection to Proposal (OBS only)").
    fn from_datahub(decision: Option<&str>, status: Option<&str>) -> Self {
        let (decision, status) = (clean_str(decision), clean_str(status));
        for text in [decision, status].into_iter().flatten() {
            // "Not-approved" and "not_approved" read as "not approved".
            let text = text.to_ascii_lowercase().replace(['-', '_'], " ");
            let has = |needles: &[&str]| needles.iter().any(|n| text.contains(n));
            if has(&["withdraw"]) {
                return Self::Withdrawn;
            }
            // Before "approv", "permit", "grant" and "allowed", which
            // "disapproved", "not permitted" and the like contain: a
            // negated approval is a refusal, never an approval.
            if has(&[
                "refus",
                "reject",
                "dismiss",
                "disapprov",
                "disallow",
                "unapprov",
                "not approv",
                "not permit",
                "not grant",
                "not allow",
                "not consent",
                "no permission",
            ]) {
                return Self::Refused;
            }
            if has(&["lapsed", "expired"]) {
                return Self::Lapsed;
            }
            if has(&[
                "approv",
                "grant",
                "permit",
                "allowed",
                "no objection",
                "not required",
                "commenced",
            ]) {
                return Self::Permitted;
            }
            if has(&["consideration", "pending", "registered", "consult"]) {
                return Self::Pending;
            }
        }
        // No decision at all means it is still with the council.
        if decision.is_none() && status.is_none() {
            Self::Pending
        } else {
            Self::Unknown
        }
    }
}

/// Whether an application is a major development.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Size {
    /// Major: PlanIt's `Large`, or a Datahub development type starting
    /// "Major".
    Major,
    /// Not major.
    Other,
    /// The upstream does not say.
    Unknown,
}

impl Size {
    fn from_planit(size: Option<&str>) -> Self {
        match size.map(str::trim) {
            Some("Large") => Self::Major,
            Some("Medium" | "Small") => Self::Other,
            _ => Self::Unknown,
        }
    }

    fn from_datahub(development_type: Option<&str>) -> Self {
        match development_type.map(str::trim).filter(|t| !t.is_empty()) {
            Some(t) if t.to_ascii_lowercase().starts_with("major") => Self::Major,
            Some(_) => Self::Other,
            None => Self::Unknown,
        }
    }

    /// Two upstreams' words for one application: major if either says so.
    fn merge(self, other: Self) -> Self {
        match (self, other) {
            (Self::Major, _) | (_, Self::Major) => Self::Major,
            (Self::Other, _) | (_, Self::Other) => Self::Other,
            _ => Self::Unknown,
        }
    }
}

/// One planning application, from either upstream.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Application {
    /// The council's own reference, e.g. `24/01964/FULL`.
    pub reference: String,
    /// Other references the upstream gives the same application.
    pub alt_references: Vec<String>,
    /// The council, as the upstream names it.
    pub authority: String,
    pub address: String,
    /// What is proposed, shortened to [`DESCRIPTION_LIMIT`] characters.
    pub description: String,
    pub status: Status,
    pub size: Size,
    pub longitude: f64,
    pub latitude: f64,
    /// The date the application was made or validated.
    pub start_date: Option<Date>,
    pub decided_date: Option<Date>,
    /// The council's page for it, or failing that PlanIt's.
    pub url: Option<String>,
    /// Which upstreams hold it.
    pub sources: Vec<SourceId>,
}

impl Application {
    /// Whether `self` and `other` are one application: the same council and
    /// a reference in common. Both upstreams name the council their own way
    /// ("City Of Westminster", "Westminster", "London Borough of Sutton"), so
    /// councils are compared by their distinctive words, and a reference that
    /// is the same but at a different council is a different application.
    pub fn same_as(&self, other: &Self) -> bool {
        authorities_match(&self.authority, &other.authority)
            && self
                .references()
                .any(|a| other.references().any(|b| !a.is_empty() && a == b))
    }

    /// Whether `other`, from a single upstream already held by `self`, is
    /// the same record as `self`: the same reference at the same council
    /// name, written exactly as the upstream does. Used for the pages one
    /// upstream gives, which need no fuzzy matching of councils (and so work
    /// for "City of London" and for a blank name).
    pub fn same_record_as(&self, other: &Self) -> bool {
        other.sources.iter().all(|s| self.sources.contains(s))
            && !other.sources.is_empty()
            && normalise_reference(&self.reference) == normalise_reference(&other.reference)
            && !self.reference.trim().is_empty()
            && authority_text(&self.authority) == authority_text(&other.authority)
    }

    fn references(&self) -> impl Iterator<Item = String> + '_ {
        std::iter::once(&self.reference)
            .chain(&self.alt_references)
            .map(|r| normalise_reference(r))
    }

    /// Folds `other`, the same application from the other upstream, into
    /// `self`: it is held by both, major if either says so, and as far on as
    /// the furthest status. The Datahub's point, taken from the site's
    /// polygon, is kept over PlanIt's, which is sometimes only the
    /// postcode's centre.
    pub fn absorb(&mut self, mut other: Self) {
        if other.sources.contains(&SourceId::LondonPlanningDatahub)
            && !self.sources.contains(&SourceId::LondonPlanningDatahub)
        {
            std::mem::swap(&mut self.longitude, &mut other.longitude);
            std::mem::swap(&mut self.latitude, &mut other.latitude);
        }
        if other.status.rank() > self.status.rank() {
            self.status = other.status;
        }
        self.size = self.size.merge(other.size);
        self.start_date = self.start_date.or(other.start_date);
        self.decided_date = self.decided_date.or(other.decided_date);
        if self.url.is_none() {
            self.url = other.url.take();
        }
        if self.address.is_empty() {
            self.address = other.address;
        }
        if self.description.is_empty() {
            self.description = other.description;
        }
        for source in other.sources {
            if !self.sources.contains(&source) {
                self.sources.push(source);
            }
        }
    }
}

/// A reference compared without case or spacing.
fn normalise_reference(reference: &str) -> String {
    reference
        .chars()
        .filter(|c| !c.is_whitespace())
        .flat_map(char::to_uppercase)
        .collect()
}

/// The words of a council's name that tell it from another, lowercase.
fn authority_words(name: &str) -> Vec<String> {
    const FILLER: &[&str] = &[
        "london",
        "borough",
        "of",
        "the",
        "city",
        "royal",
        "council",
        "custodian",
        "code",
        "metropolitan",
        "district",
        "county",
        "unitary",
        "authority",
        "corporation",
        "and",
    ];
    name.split(|c: char| !c.is_alphanumeric())
        .map(str::to_lowercase)
        .filter(|w| !w.is_empty() && !FILLER.contains(&w.as_str()))
        .collect()
}

/// A council's name as it is written, compared without case, punctuation or
/// spacing.
fn authority_text(name: &str) -> String {
    all_words(name).join(" ")
}

/// Every word of a name, lowercase.
fn all_words(name: &str) -> Vec<String> {
    name.split(|c: char| !c.is_alphanumeric())
        .map(str::to_lowercase)
        .filter(|w| !w.is_empty())
        .collect()
}

/// Whether one list of words is within the other.
fn within(a: &[String], b: &[String]) -> bool {
    a.iter().all(|w| b.contains(w)) || b.iter().all(|w| a.contains(w))
}

/// Whether two names are one council: one's distinctive words are all in the
/// other's. A name with none (every word filler, as in "City of London") is
/// compared by all its words, and only with another such name. A blank name
/// matches nothing.
fn authorities_match(a: &str, b: &str) -> bool {
    let (da, db) = (authority_words(a), authority_words(b));
    match (da.is_empty(), db.is_empty()) {
        (false, false) => within(&da, &db),
        (true, true) => {
            let (fa, fb) = (all_words(a), all_words(b));
            !fa.is_empty() && !fb.is_empty() && within(&fa, &fb)
        }
        _ => false,
    }
}

/// What one query returned.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Page {
    /// The applications returned, nearest the query point first.
    pub applications: Vec<Application>,
    /// How many the upstream says matched the whole query, more than
    /// `applications` when the answer was cut short.
    pub total: u64,
    /// Records returned that could not be read, or had no location.
    pub skipped: u32,
    /// How far from the query point the farthest application returned lies,
    /// in metres.
    pub reach_metres: f64,
}

impl Page {
    /// The page for what was `collected` for a query at `point`, which the
    /// upstream says matched `total` applications. Nearest first.
    ///
    /// A short list is acceptable only if it is the nearest, so a list that
    /// was cut off and is not ordered by distance is an error.
    pub(super) fn build(
        point: geo::Point<f64>,
        collected: Collected,
        total: u64,
    ) -> Result<Self, undercroft_upstream::UpstreamError> {
        use undercroft_upstream::UpstreamError;

        let Collected {
            applications,
            skipped,
        } = collected;
        let found = applications.len() as u64 + u64::from(skipped);
        if found > total {
            return Err(UpstreamError::decode(format!(
                "{found} records but a total of {total}"
            )));
        }
        let mut measured: Vec<(f64, Application)> = applications
            .into_iter()
            .map(|app| {
                let at = geo::Point::new(app.longitude, app.latitude);
                (
                    undercroft_geo::measure::geodesic_distance_metres(point, at),
                    app,
                )
            })
            .collect();
        let cut_off = found < total;
        if cut_off && measured.windows(2).any(|w| w[1].0 + 1.0 < w[0].0) {
            return Err(UpstreamError::decode(
                "a cut-off answer was not ordered nearest first",
            ));
        }
        measured.sort_by(|a, b| a.0.total_cmp(&b.0));
        let reach_metres = measured.last().map_or(0.0, |(metres, _)| *metres);
        Ok(Self {
            applications: measured.into_iter().map(|(_, app)| app).collect(),
            total,
            skipped,
            reach_metres,
        })
    }

    /// Whether every match is in `applications`: the upstream's count is
    /// covered and no record was unreadable.
    pub fn is_complete(&self) -> bool {
        self.skipped == 0 && self.applications.len() as u64 >= self.total
    }

    /// Whether every match within `metres` of the query point is here: the
    /// page is complete, or it was cut off beyond that distance (the
    /// upstream answers nearest first).
    pub fn covers(&self, metres: f64) -> bool {
        self.is_complete() || (self.skipped == 0 && self.reach_metres >= metres)
    }
}

/// How one query's raw records become a [`Page`], for either upstream.
pub(super) struct Collected {
    pub applications: Vec<Application>,
    pub skipped: u32,
}

impl Collected {
    pub fn new() -> Self {
        Self {
            applications: Vec::new(),
            skipped: 0,
        }
    }

    pub fn push(&mut self, application: Option<Application>) {
        match application {
            Some(application) => self.applications.push(application),
            None => self.skipped += 1,
        }
    }
}

// --- PlanIt ---------------------------------------------------------------

/// The envelope of PlanIt's `/api/applics/json`.
#[derive(Debug, Deserialize)]
pub(super) struct PlanitResponse {
    pub total: u64,
    #[serde(default)]
    pub from: u64,
    /// Raw records, decoded one at a time so one bad record is counted, not
    /// fatal.
    pub records: Vec<serde_json::Value>,
}

#[derive(Debug, Deserialize)]
struct PlanitRecord {
    uid: Option<String>,
    reference: Option<String>,
    altid: Option<String>,
    area_name: Option<String>,
    address: Option<String>,
    description: Option<String>,
    app_size: Option<String>,
    app_state: Option<String>,
    start_date: Option<String>,
    decided_date: Option<String>,
    location: Option<PlanitPoint>,
    url: Option<String>,
    link: Option<String>,
}

#[derive(Debug, Deserialize)]
struct PlanitPoint {
    coordinates: Vec<f64>,
}

/// A PlanIt record as an application; `None` if it has no reference or no
/// usable location.
pub(super) fn planit_application(raw: serde_json::Value) -> Option<Application> {
    let record: PlanitRecord = serde_json::from_value(raw).ok()?;
    let reference = clean(record.uid.as_deref())?;
    let [longitude, latitude] = record.location?.coordinates[..] else {
        return None;
    };
    if !valid_point(longitude, latitude) {
        return None;
    }
    let alt_references = [record.reference.as_deref(), record.altid.as_deref()]
        .into_iter()
        .filter_map(clean)
        .filter(|r| *r != reference)
        .collect();
    Some(Application {
        reference,
        alt_references,
        authority: clean(record.area_name.as_deref()).unwrap_or_default(),
        address: clean(record.address.as_deref()).unwrap_or_default(),
        description: shorten(record.description.as_deref()),
        status: Status::from_planit(record.app_state.as_deref()),
        size: Size::from_planit(record.app_size.as_deref()),
        longitude,
        latitude,
        start_date: iso_date(record.start_date.as_deref()),
        decided_date: iso_date(record.decided_date.as_deref()),
        url: web_url(record.url.as_deref()).or_else(|| web_url(record.link.as_deref())),
        sources: vec![SourceId::Planit],
    })
}

// --- London Planning Datahub ----------------------------------------------

/// The envelope of an Elasticsearch `_search`.
#[derive(Debug, Deserialize)]
pub(super) struct DatahubResponse {
    /// Elasticsearch answers with what it had when it ran out of time.
    #[serde(default)]
    pub timed_out: bool,
    #[serde(rename = "_shards", default)]
    pub shards: Option<DatahubShards>,
    pub hits: DatahubHits,
}

#[derive(Debug, Deserialize)]
pub(super) struct DatahubShards {
    #[serde(default)]
    pub failed: u64,
}

#[derive(Debug, Deserialize)]
pub(super) struct DatahubHits {
    pub total: DatahubTotal,
    pub hits: Vec<DatahubHit>,
}

#[derive(Debug, Deserialize)]
pub(super) struct DatahubTotal {
    pub value: u64,
    /// `eq`, or `gte` when the count stopped at a limit.
    pub relation: String,
}

#[derive(Debug, Deserialize)]
pub(super) struct DatahubHit {
    #[serde(rename = "_source")]
    pub source: serde_json::Value,
}

#[derive(Debug, Deserialize)]
struct DatahubRecord {
    lpa_app_no: Option<String>,
    lpa_name: Option<String>,
    borough: Option<String>,
    description: Option<String>,
    decision: Option<String>,
    status: Option<String>,
    decision_date: Option<String>,
    valid_date: Option<String>,
    development_type: Option<String>,
    site_name: Option<String>,
    site_number: Option<String>,
    street_name: Option<String>,
    secondary_street_name: Option<String>,
    locality: Option<String>,
    postcode: Option<String>,
    url_planning_app: Option<String>,
    centroid: Option<DatahubCentroid>,
}

/// The Datahub writes the centroid's coordinates as strings.
#[derive(Debug, Deserialize)]
struct DatahubCentroid {
    lat: Number,
    lon: Number,
}

#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum Number {
    Float(f64),
    Text(String),
}

impl Number {
    fn get(&self) -> Option<f64> {
        match self {
            Self::Float(n) => Some(*n),
            Self::Text(t) => t.trim().parse().ok(),
        }
    }
}

/// A Datahub record as an application; `None` if it has no reference or no
/// usable location.
pub(super) fn datahub_application(raw: serde_json::Value) -> Option<Application> {
    let record: DatahubRecord = serde_json::from_value(raw).ok()?;
    let reference = clean(record.lpa_app_no.as_deref())?;
    let centroid = record.centroid?;
    let (latitude, longitude) = (centroid.lat.get()?, centroid.lon.get()?);
    if !valid_point(longitude, latitude) {
        return None;
    }
    let address = [
        record.site_name.as_deref(),
        record.site_number.as_deref(),
        record.street_name.as_deref(),
        record.secondary_street_name.as_deref(),
        record.locality.as_deref(),
        record.postcode.as_deref(),
    ]
    .into_iter()
    .filter_map(clean)
    .collect::<Vec<_>>()
    .join(", ");
    Some(Application {
        reference,
        alt_references: Vec::new(),
        authority: clean(record.lpa_name.as_deref())
            .or_else(|| clean(record.borough.as_deref()))
            .unwrap_or_default(),
        address,
        description: shorten(record.description.as_deref()),
        status: Status::from_datahub(record.decision.as_deref(), record.status.as_deref()),
        size: Size::from_datahub(record.development_type.as_deref()),
        longitude,
        latitude,
        start_date: slash_date(record.valid_date.as_deref()),
        decided_date: slash_date(record.decision_date.as_deref()),
        url: web_url(record.url_planning_app.as_deref()),
        sources: vec![SourceId::LondonPlanningDatahub],
    })
}

// --- Helpers ----------------------------------------------------------------

fn valid_point(longitude: f64, latitude: f64) -> bool {
    longitude.is_finite()
        && latitude.is_finite()
        && (-180.0..=180.0).contains(&longitude)
        && (-90.0..=90.0).contains(&latitude)
}

/// Trimmed text, `None` if there is none.
fn clean_str(text: Option<&str>) -> Option<&str> {
    text.map(str::trim).filter(|t| !t.is_empty())
}

/// Trimmed text, `None` if there is none.
fn clean(text: Option<&str>) -> Option<String> {
    text.map(str::trim)
        .filter(|t| !t.is_empty())
        .map(str::to_owned)
}

/// A description on one line, shortened to [`DESCRIPTION_LIMIT`] characters.
fn shorten(text: Option<&str>) -> String {
    let text = text
        .unwrap_or_default()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    if text.chars().count() <= DESCRIPTION_LIMIT {
        return text;
    }
    let mut cut: String = text.chars().take(DESCRIPTION_LIMIT).collect();
    cut.truncate(cut.trim_end().len());
    cut.push('…');
    cut
}

/// A link, if it is an http(s) one.
fn web_url(text: Option<&str>) -> Option<String> {
    let url = clean(text)?;
    let lower = url.to_ascii_lowercase();
    (lower.starts_with("https://") || lower.starts_with("http://")).then_some(url)
}

fn iso_date(text: Option<&str>) -> Option<Date> {
    Date::parse(text?.trim(), format_description!("[year]-[month]-[day]")).ok()
}

fn slash_date(text: Option<&str>) -> Option<Date> {
    Date::parse(text?.trim(), format_description!("[day]/[month]/[year]")).ok()
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use time::macros::date;

    use super::*;

    fn planit(overrides: &serde_json::Value) -> serde_json::Value {
        let mut record = json!({
            "uid": "26/00123/FUL",
            "area_name": "Exampleton",
            "address": "1 Example Street Exampleton EX1 1AA",
            "description": "Erection of a rear extension",
            "app_size": "Small",
            "app_state": "Permitted",
            "start_date": "2026-01-05",
            "decided_date": "2026-03-01",
            "location": {"type": "Point", "coordinates": [-1.5, 52.5]},
            "url": "https://council.example/app/1",
            "link": "https://planit.example/planapplic/1/",
        });
        for (key, value) in overrides.as_object().unwrap() {
            record[key] = value.clone();
        }
        record
    }

    #[test]
    fn a_planit_record_becomes_an_application() {
        let app = planit_application(planit(&json!({}))).unwrap();
        assert_eq!(app.reference, "26/00123/FUL");
        assert_eq!(app.authority, "Exampleton");
        assert_eq!(app.status, Status::Permitted);
        assert_eq!(app.size, Size::Other);
        assert_eq!((app.longitude, app.latitude), (-1.5, 52.5));
        assert_eq!(app.start_date, Some(date!(2026 - 01 - 05)));
        assert_eq!(app.decided_date, Some(date!(2026 - 03 - 01)));
        assert_eq!(app.url.as_deref(), Some("https://council.example/app/1"));
        assert_eq!(app.sources, [SourceId::Planit]);
    }

    #[test]
    fn planit_words_map_onto_statuses_and_sizes() {
        for (word, status) in [
            ("Permitted", Status::Permitted),
            ("Undecided", Status::Pending),
            ("Referred", Status::Pending),
            ("Rejected", Status::Refused),
            ("Withdrawn", Status::Withdrawn),
            ("Unresolved", Status::Unknown),
            ("Other", Status::Unknown),
            ("something new", Status::Unknown),
        ] {
            let app = planit_application(planit(&json!({"app_state": word}))).unwrap();
            assert_eq!(app.status, status, "{word}");
        }
        assert_eq!(
            planit_application(planit(&json!({"app_state": null})))
                .unwrap()
                .status,
            Status::Unknown
        );
        for (word, size) in [
            ("Large", Size::Major),
            ("Medium", Size::Other),
            ("Small", Size::Other),
            ("Huge", Size::Unknown),
        ] {
            let app = planit_application(planit(&json!({"app_size": word}))).unwrap();
            assert_eq!(app.size, size, "{word}");
        }
    }

    #[test]
    fn a_planit_record_without_a_reference_or_a_point_is_skipped() {
        for bad in [
            json!({"uid": null}),
            json!({"uid": "  "}),
            json!({"location": null}),
            json!({"location": {"type": "Point", "coordinates": []}}),
            json!({"location": {"type": "Point", "coordinates": [-1.5]}}),
            json!({"location": {"type": "Point", "coordinates": [500.0, 52.5]}}),
        ] {
            assert!(planit_application(planit(&bad)).is_none(), "{bad}");
        }
        assert!(planit_application(json!("not a record")).is_none());
    }

    #[test]
    fn a_link_that_is_not_http_is_not_kept() {
        let app = planit_application(planit(&json!({
            "url": "javascript:alert(1)",
            "link": "https://planit.example/planapplic/1/",
        })))
        .unwrap();
        assert_eq!(
            app.url.as_deref(),
            Some("https://planit.example/planapplic/1/")
        );
        let app = planit_application(planit(&json!({"url": null, "link": "ftp://x"}))).unwrap();
        assert_eq!(app.url, None);
    }

    #[test]
    fn descriptions_are_one_line_and_shortened() {
        let app = planit_application(planit(&json!({"description": "a\r\n  b\tc"}))).unwrap();
        assert_eq!(app.description, "a b c");
        let long = "word ".repeat(100);
        let app = planit_application(planit(&json!({"description": long}))).unwrap();
        assert!(app.description.chars().count() <= DESCRIPTION_LIMIT + 1);
        assert!(app.description.ends_with('…'));
    }

    fn datahub(overrides: &serde_json::Value) -> serde_json::Value {
        let mut record = json!({
            "lpa_app_no": "26/00123/FUL",
            "lpa_name": "Exampleton",
            "borough": "London Borough of Exampleton",
            "description": "Erection of a rear extension",
            "decision": "Approved",
            "status": "Approved",
            "decision_date": "01/03/2026",
            "valid_date": "05/01/2026",
            "development_type": "Major dwellings",
            "site_name": "",
            "site_number": "1",
            "street_name": "Example Street",
            "postcode": "EX1 1AA",
            "url_planning_app": null,
            "centroid": {"lat": "52.5", "lon": "-1.5"},
        });
        for (key, value) in overrides.as_object().unwrap() {
            record[key] = value.clone();
        }
        record
    }

    #[test]
    fn a_datahub_record_becomes_an_application() {
        let app = datahub_application(datahub(&json!({}))).unwrap();
        assert_eq!(app.reference, "26/00123/FUL");
        assert_eq!(app.authority, "Exampleton");
        assert_eq!(app.address, "1, Example Street, EX1 1AA");
        assert_eq!(app.status, Status::Permitted);
        assert_eq!(app.size, Size::Major);
        // The centroid's coordinates are strings.
        assert_eq!((app.longitude, app.latitude), (-1.5, 52.5));
        assert_eq!(app.start_date, Some(date!(2026 - 01 - 05)));
        assert_eq!(app.decided_date, Some(date!(2026 - 03 - 01)));
        assert_eq!(app.sources, [SourceId::LondonPlanningDatahub]);
        // Numbers are accepted too.
        let app =
            datahub_application(datahub(&json!({"centroid": {"lat": 52.5, "lon": -1.5}}))).unwrap();
        assert_eq!(app.latitude, 52.5);
    }

    #[test]
    fn datahub_words_map_onto_statuses() {
        let status = |decision: Option<&str>, status: Option<&str>| {
            datahub_application(datahub(&json!({"decision": decision, "status": status})))
                .unwrap()
                .status
        };
        for (decision, text, expected) in [
            (Some("Approved"), Some("Approved"), Status::Permitted),
            (Some("Granted with conditions"), None, Status::Permitted),
            (
                Some("No Objection to Proposal (OBS only)"),
                None,
                Status::Permitted,
            ),
            (Some("Refused"), Some("Refused"), Status::Refused),
            (None, Some("Dismissed"), Status::Refused),
            (Some("Withdrawn"), None, Status::Withdrawn),
            (Some("Disapproved"), None, Status::Refused),
            // A negated approval is never an approval.
            (Some("Not approved"), None, Status::Refused),
            (None, Some("Not Permitted"), Status::Refused),
            (Some("Not-granted"), None, Status::Refused),
            (Some("NOT_ALLOWED"), None, Status::Refused),
            (Some("Not approved"), Some("Approved"), Status::Refused),
            (Some("Prior approval not required"), None, Status::Permitted),
            (None, Some("Appeal Allowed"), Status::Permitted),
            (None, Some("Invalid - incomplete"), Status::Unknown),
            (None, Some("Lapsed"), Status::Lapsed),
            (
                None,
                Some("Application Under Consideration"),
                Status::Pending,
            ),
            (None, None, Status::Pending),
            // An unrecognised code never settles an application either way.
            (Some("TRN"), None, Status::Unknown),
            (Some("zzz"), Some("qqq"), Status::Unknown),
        ] {
            assert_eq!(status(decision, text), expected, "{decision:?} {text:?}");
        }
    }

    #[test]
    fn datahub_sizes_follow_the_development_type() {
        let size = |development_type: serde_json::Value| {
            datahub_application(datahub(&json!({"development_type": development_type})))
                .unwrap()
                .size
        };
        assert_eq!(size(json!("Major dwellings")), Size::Major);
        assert_eq!(
            size(json!("Major all other major developments")),
            Size::Major
        );
        assert_eq!(size(json!("Minor dwellings")), Size::Other);
        assert_eq!(size(json!("Other house holder developments")), Size::Other);
        assert_eq!(size(json!(null)), Size::Unknown);
        assert_eq!(size(json!("")), Size::Unknown);
    }

    #[test]
    fn a_datahub_record_without_a_reference_or_a_centroid_is_skipped() {
        for bad in [
            json!({"lpa_app_no": null}),
            json!({"centroid": null}),
            json!({"centroid": {"lat": "north", "lon": "-1.5"}}),
            json!({"centroid": {"lat": "95", "lon": "-1.5"}}),
        ] {
            assert!(datahub_application(datahub(&bad)).is_none(), "{bad}");
        }
    }

    #[test]
    fn councils_are_compared_by_their_distinctive_words() {
        for (a, b) in [
            ("Westminster", "City Of Westminster"),
            ("Bromley", "Bromley Custodian Code"),
            ("Sutton", "London Borough of Sutton"),
            (
                "Kensington and Chelsea",
                "Royal Borough of Kensington and Chelsea",
            ),
            (
                "Barking and Dagenham",
                "London Borough of Barking and Dagenham",
            ),
        ] {
            assert!(authorities_match(a, b), "{a} / {b}");
            assert!(authorities_match(b, a), "{b} / {a}");
        }
        for (a, b) in [
            ("Camden", "Islington"),
            ("Richmond upon Thames", "Kingston upon Thames"),
            ("", "Camden"),
            ("London Borough of", "Camden"),
            // Names with no distinctive word match only each other, and a
            // blank name matches nothing, not even another.
            ("City of London", "Camden"),
            ("City of London", "London Borough of Camden"),
            ("", ""),
            ("", "City of London"),
        ] {
            assert!(!authorities_match(a, b), "{a} / {b}");
        }
    }

    #[test]
    fn a_council_of_only_filler_words_still_matches_itself() {
        assert!(authorities_match("City of London", "City Of London"));
        assert!(authorities_match(
            "City of London",
            "City of London Corporation"
        ));
    }

    #[test]
    fn one_upstreams_two_pages_dedupe_by_exact_reference_and_council() {
        let record = |authority: &str, uid: &str| {
            planit_application(planit(&json!({"area_name": authority, "uid": uid}))).unwrap()
        };
        // "City of London" has no distinctive word, and a blank council has
        // none either: the same record is still the same record.
        for authority in ["City of London", "", "Exampleton"] {
            let a = record(authority, "26/00123/FUL");
            assert!(
                a.same_record_as(&record(authority, "26/00123/FUL")),
                "{authority}"
            );
            assert!(
                a.same_record_as(&record(authority, "26/00123/ful")),
                "{authority}"
            );
            assert!(
                !a.same_record_as(&record(authority, "26/00124/FUL")),
                "{authority}"
            );
        }
        // A reference at another council is not the same record.
        assert!(
            !record("Camden", "26/00123/FUL").same_record_as(&record("Islington", "26/00123/FUL"))
        );
        // And the other upstream's is not "the same upstream".
        let from_datahub = datahub_application(datahub(&json!({}))).unwrap();
        let from_planit = planit_application(planit(&json!({}))).unwrap();
        assert!(!from_planit.same_record_as(&from_datahub));
    }

    #[test]
    fn one_application_from_both_upstreams_is_recognised_and_merged() {
        let mut from_planit = planit_application(planit(&json!({
            "area_name": "Exampleton",
            "app_state": "Undecided",
            "app_size": "Large",
            "decided_date": null,
            "location": {"type": "Point", "coordinates": [-1.5004, 52.5004]},
        })))
        .unwrap();
        let from_datahub = datahub_application(datahub(&json!({
            "lpa_name": "London Borough of Exampleton",
            "lpa_app_no": "26/00123/ful",
            "development_type": null,
        })))
        .unwrap();
        assert!(from_planit.same_as(&from_datahub));
        assert!(from_datahub.same_as(&from_planit));

        from_planit.absorb(from_datahub);
        // Held by both, major (PlanIt's word), decided (the Datahub's), at
        // the Datahub's point.
        assert_eq!(
            from_planit.sources,
            [SourceId::Planit, SourceId::LondonPlanningDatahub]
        );
        assert_eq!(from_planit.size, Size::Major);
        assert_eq!(from_planit.status, Status::Permitted);
        assert_eq!((from_planit.longitude, from_planit.latitude), (-1.5, 52.5));
        assert_eq!(from_planit.decided_date, Some(date!(2026 - 03 - 01)));
    }

    #[test]
    fn the_same_reference_at_another_council_is_another_application() {
        let a = planit_application(planit(&json!({"area_name": "Exampleton"}))).unwrap();
        let b = datahub_application(datahub(&json!({"lpa_name": "Elsewhere"}))).unwrap();
        assert!(!a.same_as(&b));
        // A different reference at the same council is another too.
        let c = datahub_application(datahub(&json!({"lpa_app_no": "26/00999/FUL"}))).unwrap();
        assert!(!a.same_as(&c));
    }

    #[test]
    fn an_alternative_reference_matches() {
        let a = planit_application(planit(&json!({"reference": "REF/2026/1"}))).unwrap();
        let b = datahub_application(datahub(&json!({"lpa_app_no": "ref/2026/1"}))).unwrap();
        assert!(a.same_as(&b));
    }

    fn page(found: usize, total: u64, skipped: u32, reach: f64) -> Page {
        Page {
            applications: (0..found)
                .map(|_| planit_application(planit(&json!({}))).unwrap())
                .collect(),
            total,
            skipped,
            reach_metres: reach,
        }
    }

    #[test]
    fn a_page_is_complete_only_if_every_match_was_read() {
        assert!(page(3, 3, 0, 100.0).is_complete());
        assert!(page(0, 0, 0, 0.0).is_complete());
        assert!(!page(3, 5, 0, 100.0).is_complete());
        assert!(!page(3, 3, 1, 100.0).is_complete());
    }

    #[test]
    fn a_cut_off_page_covers_the_distance_it_reached() {
        let cut_off = page(100, 900, 0, 310.0);
        assert!(cut_off.covers(260.0));
        assert!(!cut_off.covers(320.0));
        // An unreadable record may have been anywhere.
        assert!(!page(100, 900, 1, 310.0).covers(260.0));
        assert!(page(3, 3, 0, 20.0).covers(260.0));
    }
}
