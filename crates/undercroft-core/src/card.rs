//! Catch Cards: one finding each, with its severity and provenance.

use std::borrow::Cow;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use time::{Date, OffsetDateTime};
use utoipa::ToSchema;
use utoipa::openapi::RefOr;
use utoipa::openapi::schema::Schema;

use crate::CardId;
use crate::provenance::{Freshness, Provenance, SourceRef};

/// The caveat every `CLEAR` card carries: absence of data is never absence of risk.
pub const OPEN_DATA_CAVEAT: &str =
    "None recorded in national open data; verify with the local council.";

/// What a card is about. Clients group cards by category.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize, ToSchema,
)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum Category {
    /// Listed buildings, conservation areas, Article 4, TPOs and similar.
    RenovationRestrictions,
    /// Planning applications and brownfield land nearby.
    NearbyDevelopment,
    /// Live warnings and long-term flood risk.
    FloodRisk,
    /// Energy performance and fabric.
    RunningCosts,
    /// Broadband coverage.
    Connectivity,
    /// Crime and deprivation.
    Neighbourhood,
    /// Coal mining and radon.
    Ground,
    /// Landfill, noise and coastal erosion.
    Environment,
    /// Sales history and tenure.
    PriceHistory,
}

/// How much a card matters to a buyer.
///
/// The derived order is the order cards appear in a report: `RED` first,
/// `UNAVAILABLE` last.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize, ToSchema,
)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum Severity {
    /// A serious catch: check it before going further.
    Red,
    /// Worth asking about.
    Amber,
    /// Context, not a risk.
    Info,
    /// The source answered and nothing adverse matched. Always carries the
    /// open-data caveat, because absence of data is not absence of risk.
    Clear,
    /// The source could not answer; `unavailable_reason` says why.
    Unavailable,
}

/// Why a source produced no finding.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize, ToSchema,
)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum UnavailableReason {
    /// The upstream failed, returned an error, or sent something we could not read.
    UpstreamError,
    /// The upstream did not answer within the deadline.
    Timeout,
    /// The upstream, or our own limit for it, refused the request.
    RateLimited,
    /// The source does not cover this country.
    OutOfJurisdiction,
    /// The source needs a key or setting this deployment does not have.
    NotConfigured,
    /// The source has no record for this property.
    NoPropertyMatch,
}

/// The severity of a card whose source answered: every [`Severity`] except
/// `UNAVAILABLE`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Rating {
    Red,
    Amber,
    Info,
    Clear,
}

impl Severity {
    /// The rating for this severity; `None` for `UNAVAILABLE`.
    pub const fn rating(self) -> Option<Rating> {
        match self {
            Self::Red => Some(Rating::Red),
            Self::Amber => Some(Rating::Amber),
            Self::Info => Some(Rating::Info),
            Self::Clear => Some(Rating::Clear),
            Self::Unavailable => None,
        }
    }
}

impl From<Rating> for Severity {
    fn from(rating: Rating) -> Self {
        match rating {
            Rating::Red => Self::Red,
            Rating::Amber => Self::Amber,
            Rating::Info => Self::Info,
            Rating::Clear => Self::Clear,
        }
    }
}

/// What a card found, with what each outcome requires: a rated card has full
/// provenance, an unavailable card has a reason and its source.
#[derive(Debug, Clone, PartialEq)]
pub enum Finding {
    Rated {
        rating: Rating,
        provenance: Provenance,
    },
    Unavailable {
        reason: UnavailableReason,
        source: SourceRef,
    },
}

/// One auditable finding about a property.
///
/// The fields are private so the contract's rules hold for every card:
///
/// - Every card has a stable [`CardId`]; an `UNAVAILABLE` card uses the id of the
///   card it stands in for.
/// - `unavailable_reason` is set exactly when the severity is `UNAVAILABLE`.
/// - Every other card says how it matched and when its data was retrieved.
/// - A `CLEAR` card always carries [`OPEN_DATA_CAVEAT`].
/// - `stale` implies `cached`.
///
/// In JSON it is one flat object (`id`, `severity`, `unavailable_reason`,
/// `provenance`, …); deserialising checks the same rules.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(into = "wire::CatchCard", try_from = "wire::CatchCard")]
pub struct CatchCard {
    id: CardId,
    category: Category,
    finding: Finding,
    title: String,
    summary: String,
    caveats: Vec<String>,
    geometry: Option<Value>,
    details: Option<Map<String, Value>>,
}

impl CatchCard {
    /// A card from a source that answered. A `CLEAR` card starts with
    /// [`OPEN_DATA_CAVEAT`].
    ///
    /// `summary` must stay true at the report's precision: write "this postcode's
    /// centre is inside…", not "your home is inside…", unless the match was by UPRN.
    pub fn rated(
        id: CardId,
        category: Category,
        rating: Rating,
        provenance: Provenance,
        title: impl Into<String>,
        summary: impl Into<String>,
    ) -> Self {
        let caveats = match rating {
            Rating::Clear => vec![OPEN_DATA_CAVEAT.to_owned()],
            _ => Vec::new(),
        };
        Self {
            id,
            category,
            finding: Finding::Rated { rating, provenance },
            title: title.into(),
            summary: summary.into(),
            caveats,
            geometry: None,
            details: None,
        }
    }

    /// A card for a source that could not answer.
    pub fn unavailable(
        id: CardId,
        category: Category,
        reason: UnavailableReason,
        source: SourceRef,
        title: impl Into<String>,
        summary: impl Into<String>,
    ) -> Self {
        Self {
            id,
            category,
            finding: Finding::Unavailable { reason, source },
            title: title.into(),
            summary: summary.into(),
            caveats: Vec::new(),
            geometry: None,
            details: None,
        }
    }

    /// Adds a caveat, e.g. a source's own disclaimer.
    #[must_use]
    pub fn with_caveat(mut self, caveat: impl Into<String>) -> Self {
        self.caveats.push(caveat.into());
        self
    }

    /// Attaches the matched feature as a GeoJSON geometry (WGS84).
    #[must_use]
    pub fn with_geometry(mut self, geometry: Value) -> Self {
        self.geometry = Some(geometry);
        self
    }

    /// Attaches source-specific structured facts, e.g. crime counts by month.
    #[must_use]
    pub fn with_details(mut self, details: Map<String, Value>) -> Self {
        self.details = Some(details);
        self
    }

    /// Restamps a rated card with how its source's data was retrieved: when it
    /// was fetched from the upstream and whether it was served from cache. The
    /// data's own date is filled in only where the card has none. An
    /// `UNAVAILABLE` card is returned unchanged.
    ///
    /// The report engine applies this to every card a source returns, so a
    /// source cannot misreport its cards' freshness.
    #[must_use]
    pub fn with_retrieval(
        mut self,
        retrieved_at: OffsetDateTime,
        freshness: Freshness,
        data_as_of: Option<Date>,
    ) -> Self {
        if let Finding::Rated { provenance, .. } = &mut self.finding {
            provenance.retrieved_at = retrieved_at;
            provenance.freshness = freshness;
            provenance.data_as_of = provenance.data_as_of.or(data_as_of);
        }
        self
    }

    /// The card as served again from a cache of assembled reports: a `Live`
    /// finding becomes `Cached`, keeping its `retrieved_at`. `Cached` and
    /// `Stale` findings, and `UNAVAILABLE` cards, are returned unchanged.
    #[must_use]
    pub fn served_from_cache(mut self) -> Self {
        if let Finding::Rated { provenance, .. } = &mut self.finding
            && provenance.freshness == Freshness::Live
        {
            provenance.freshness = Freshness::Cached;
        }
        self
    }

    pub fn id(&self) -> &CardId {
        &self.id
    }

    pub fn category(&self) -> Category {
        self.category
    }

    pub fn finding(&self) -> &Finding {
        &self.finding
    }

    pub fn severity(&self) -> Severity {
        match &self.finding {
            Finding::Rated { rating, .. } => (*rating).into(),
            Finding::Unavailable { .. } => Severity::Unavailable,
        }
    }

    pub fn unavailable_reason(&self) -> Option<UnavailableReason> {
        match &self.finding {
            Finding::Rated { .. } => None,
            Finding::Unavailable { reason, .. } => Some(*reason),
        }
    }

    /// Provenance of a rated card; `None` when unavailable.
    pub fn provenance(&self) -> Option<&Provenance> {
        match &self.finding {
            Finding::Rated { provenance, .. } => Some(provenance),
            Finding::Unavailable { .. } => None,
        }
    }

    /// The source, whatever the outcome.
    pub fn source(&self) -> &SourceRef {
        match &self.finding {
            Finding::Rated { provenance, .. } => &provenance.source,
            Finding::Unavailable { source, .. } => source,
        }
    }

    pub fn title(&self) -> &str {
        &self.title
    }

    pub fn summary(&self) -> &str {
        &self.summary
    }

    pub fn caveats(&self) -> &[String] {
        &self.caveats
    }

    pub fn geometry(&self) -> Option<&Value> {
        self.geometry.as_ref()
    }

    pub fn details(&self) -> Option<&Map<String, Value>> {
        self.details.as_ref()
    }
}

/// A card's JSON breaks one of the rules in [`CatchCard`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum InvalidCard {
    #[error("an UNAVAILABLE card needs an unavailable_reason")]
    MissingUnavailableReason,
    #[error("only an UNAVAILABLE card may have an unavailable_reason")]
    UnexpectedUnavailableReason,
    #[error("a rated card needs provenance.match_type and provenance.retrieved_at")]
    MissingMatch,
    #[error("an UNAVAILABLE card cannot carry match, retrieval or cache details")]
    UnexpectedMatch,
    #[error("provenance.stale requires provenance.cached")]
    StaleWithoutCached,
    #[error("a CLEAR card must carry the open-data caveat")]
    MissingOpenDataCaveat,
}

impl From<CatchCard> for wire::CatchCard {
    fn from(card: CatchCard) -> Self {
        let (severity, unavailable_reason, provenance) = match card.finding {
            Finding::Rated { rating, provenance } => (
                rating.into(),
                None,
                wire::Provenance {
                    source_id: provenance.source.id,
                    source_dataset: provenance.source.dataset,
                    source_url: provenance.source.url,
                    licence: provenance.source.licence,
                    match_type: Some(provenance.match_type),
                    distance_metres: provenance.distance_metres,
                    retrieved_at: Some(provenance.retrieved_at),
                    data_as_of: provenance.data_as_of,
                    cached: provenance.freshness.cached(),
                    stale: provenance.freshness.stale(),
                },
            ),
            Finding::Unavailable { reason, source } => (
                Severity::Unavailable,
                Some(reason),
                wire::Provenance {
                    source_id: source.id,
                    source_dataset: source.dataset,
                    source_url: source.url,
                    licence: source.licence,
                    match_type: None,
                    distance_metres: None,
                    retrieved_at: None,
                    data_as_of: None,
                    cached: false,
                    stale: false,
                },
            ),
        };
        Self {
            id: card.id,
            category: card.category,
            severity,
            unavailable_reason,
            title: card.title,
            summary: card.summary,
            caveats: card.caveats,
            provenance,
            geometry: card.geometry,
            details: card.details,
        }
    }
}

impl TryFrom<wire::CatchCard> for CatchCard {
    type Error = InvalidCard;

    fn try_from(card: wire::CatchCard) -> Result<Self, Self::Error> {
        let p = card.provenance;
        let source = SourceRef {
            id: p.source_id,
            dataset: p.source_dataset,
            url: p.source_url,
            licence: p.licence,
        };
        let finding = match (card.severity.rating(), card.unavailable_reason) {
            (None, None) => return Err(InvalidCard::MissingUnavailableReason),
            (Some(_), Some(_)) => return Err(InvalidCard::UnexpectedUnavailableReason),
            (Some(rating), None) => {
                let (Some(match_type), Some(retrieved_at)) = (p.match_type, p.retrieved_at) else {
                    return Err(InvalidCard::MissingMatch);
                };
                if rating == Rating::Clear && card.caveats.is_empty() {
                    return Err(InvalidCard::MissingOpenDataCaveat);
                }
                Finding::Rated {
                    rating,
                    provenance: Provenance {
                        source,
                        match_type,
                        distance_metres: p.distance_metres,
                        retrieved_at,
                        data_as_of: p.data_as_of,
                        freshness: Freshness::from_flags(p.cached, p.stale)
                            .ok_or(InvalidCard::StaleWithoutCached)?,
                    },
                }
            }
            (None, Some(reason)) => {
                let has_match = p.match_type.is_some()
                    || p.distance_metres.is_some()
                    || p.retrieved_at.is_some()
                    || p.data_as_of.is_some()
                    || p.cached
                    || p.stale;
                if has_match {
                    return Err(InvalidCard::UnexpectedMatch);
                }
                Finding::Unavailable { reason, source }
            }
        };
        Ok(Self {
            id: card.id,
            category: card.category,
            finding,
            title: card.title,
            summary: card.summary,
            caveats: card.caveats,
            geometry: card.geometry,
            details: card.details,
        })
    }
}

impl utoipa::PartialSchema for CatchCard {
    fn schema() -> RefOr<Schema> {
        <wire::CatchCard as utoipa::PartialSchema>::schema()
    }
}

impl ToSchema for CatchCard {
    fn name() -> Cow<'static, str> {
        <wire::CatchCard as ToSchema>::name()
    }

    fn schemas(schemas: &mut Vec<(String, RefOr<Schema>)>) {
        <wire::CatchCard as ToSchema>::schemas(schemas);
    }
}

/// The flat JSON shape of a card. It carries the OpenAPI schema; [`CatchCard`]
/// converts to and from it.
mod wire {
    use serde::{Deserialize, Serialize};
    use serde_json::{Map, Value};
    use time::{Date, OffsetDateTime};
    use utoipa::ToSchema;

    use super::{Category, Severity, UnavailableReason};
    use crate::{CardId, MatchType, SourceId};

    time::serde::format_description!(iso_date, Date, "[year]-[month]-[day]");

    /// One auditable finding about a property.
    #[derive(Serialize, Deserialize, ToSchema)]
    #[schema(as = CatchCard)]
    pub(super) struct CatchCard {
        /// Stable across releases and unique within a report, e.g.
        /// `planning.conservation-area`. An `UNAVAILABLE` card has the id of the card
        /// it stands in for.
        pub id: CardId,
        pub category: Category,
        pub severity: Severity,
        /// Present exactly when `severity` is `UNAVAILABLE`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub unavailable_reason: Option<UnavailableReason>,
        /// A short heading, e.g. "Conservation area".
        pub title: String,
        /// One or two sentences, true at the report's precision.
        pub summary: String,
        /// Limits on what the finding means. A `CLEAR` card always has the
        /// open-data caveat.
        #[serde(default)]
        #[schema(required = true)]
        pub caveats: Vec<String>,
        pub provenance: Provenance,
        /// The matched feature as a GeoJSON geometry (RFC 7946, WGS84), simplified.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[schema(value_type = Option<std::collections::BTreeMap<String, Value>>)]
        pub geometry: Option<Value>,
        /// Source-specific structured facts, e.g. crime counts by month.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[schema(value_type = Option<std::collections::BTreeMap<String, Value>>)]
        pub details: Option<Map<String, Value>>,
    }

    /// Where a card's finding came from and how it matched the property.
    #[derive(Serialize, Deserialize, ToSchema)]
    #[schema(as = Provenance)]
    pub(super) struct Provenance {
        pub source_id: SourceId,
        /// The dataset the finding came from.
        pub source_dataset: String,
        /// Where the record, or failing that the dataset, can be checked.
        pub source_url: String,
        /// A short licence name, the SPDX identifier where one exists.
        pub licence: String,
        /// How the finding matched the property. Absent on `UNAVAILABLE` cards.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub match_type: Option<MatchType>,
        /// Geodesic distance from the property's point to the feature, in metres.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub distance_metres: Option<f64>,
        /// When the data was fetched from the upstream. Absent on `UNAVAILABLE` cards.
        #[serde(
            default,
            with = "time::serde::rfc3339::option",
            skip_serializing_if = "Option::is_none"
        )]
        pub retrieved_at: Option<OffsetDateTime>,
        /// The data's own date, such as the crime month or dataset release. A month
        /// or year is given as its first day.
        #[serde(
            default,
            with = "iso_date::option",
            skip_serializing_if = "Option::is_none"
        )]
        pub data_as_of: Option<Date>,
        /// Served from cache rather than fetched for this report.
        pub cached: bool,
        /// Served from cache past its TTL because the upstream failed. Implies
        /// `cached`.
        pub stale: bool,
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use time::macros::{date, datetime};

    use super::*;
    use crate::{MatchType, OGL_V3, SourceId};

    fn source() -> SourceRef {
        SourceRef::new(
            SourceId::PoliceUk,
            "street-level crime",
            "https://data.police.uk/",
            OGL_V3,
        )
    }

    fn provenance() -> Provenance {
        Provenance::new(
            source(),
            MatchType::AreaStatistic,
            datetime!(2026-12-07 09:30 UTC),
        )
        .with_data_as_of(date!(2026 - 10 - 01))
    }

    fn crime_card(rating: Rating) -> CatchCard {
        CatchCard::rated(
            CardId::from_static("crime.street"),
            Category::Neighbourhood,
            rating,
            provenance(),
            "Crime",
            "42 crimes recorded near this postcode in the last 12 months.",
        )
    }

    fn timeout_card() -> CatchCard {
        CatchCard::unavailable(
            CardId::from_static("crime.street"),
            Category::Neighbourhood,
            UnavailableReason::Timeout,
            source(),
            "Crime",
            "data.police.uk did not answer in time.",
        )
    }

    #[test]
    fn served_from_cache_marks_live_findings_cached_and_keeps_their_time() {
        let freshness = |card: &CatchCard| card.provenance().unwrap().freshness;
        let at = datetime!(2026-12-01 08:00 UTC);

        let live = crime_card(Rating::Amber).with_retrieval(at, Freshness::Live, None);
        let served = live.served_from_cache();
        assert_eq!(freshness(&served), Freshness::Cached);
        assert_eq!(served.provenance().unwrap().retrieved_at, at);

        for kept in [Freshness::Cached, Freshness::Stale] {
            let card = crime_card(Rating::Amber).with_retrieval(at, kept, None);
            assert_eq!(freshness(&card.served_from_cache()), kept);
        }
        assert_eq!(timeout_card().served_from_cache(), timeout_card());
    }

    #[test]
    fn with_retrieval_restamps_rated_cards_only() {
        let at = datetime!(2026-12-01 08:00 UTC);
        let card = crime_card(Rating::Amber).with_retrieval(at, Freshness::Stale, None);
        let provenance = card.provenance().unwrap();
        assert_eq!(provenance.retrieved_at, at);
        assert_eq!(provenance.freshness, Freshness::Stale);
        // The card's own data date wins over the retrieval's.
        assert_eq!(provenance.data_as_of, Some(date!(2026 - 10 - 01)));

        let undated = CatchCard::rated(
            CardId::from_static("crime.street"),
            Category::Neighbourhood,
            Rating::Info,
            Provenance::new(source(), MatchType::AreaStatistic, at),
            "Crime",
            "",
        )
        .with_retrieval(at, Freshness::Live, Some(date!(2026 - 09 - 01)));
        assert_eq!(
            undated.provenance().unwrap().data_as_of,
            Some(date!(2026 - 09 - 01))
        );

        let unavailable = timeout_card();
        assert_eq!(
            unavailable
                .clone()
                .with_retrieval(at, Freshness::Cached, None),
            unavailable
        );
    }

    fn round_trip(card: &CatchCard) -> CatchCard {
        serde_json::from_value(serde_json::to_value(card).unwrap()).unwrap()
    }

    #[test]
    fn rated_card_serialises_flat() {
        let card = crime_card(Rating::Info)
            .with_details(Map::from_iter([("total".to_owned(), json!(42))]));
        assert_eq!(
            serde_json::to_value(&card).unwrap(),
            json!({
                "id": "crime.street",
                "category": "NEIGHBOURHOOD",
                "severity": "INFO",
                "title": "Crime",
                "summary": "42 crimes recorded near this postcode in the last 12 months.",
                "caveats": [],
                "provenance": {
                    "source_id": "POLICE_UK",
                    "source_dataset": "street-level crime",
                    "source_url": "https://data.police.uk/",
                    "licence": "OGL-UK-3.0",
                    "match_type": "AREA_STATISTIC",
                    "retrieved_at": "2026-12-07T09:30:00Z",
                    "data_as_of": "2026-10-01",
                    "cached": false,
                    "stale": false
                },
                "details": { "total": 42 }
            })
        );
        assert_eq!(round_trip(&card), card);
    }

    #[test]
    fn unavailable_card_carries_its_reason_and_source() {
        let card = timeout_card();
        assert_eq!(card.severity(), Severity::Unavailable);
        assert_eq!(card.unavailable_reason(), Some(UnavailableReason::Timeout));
        assert_eq!(card.source().id, SourceId::PoliceUk);
        assert!(card.provenance().is_none());
        assert_eq!(
            serde_json::to_value(&card).unwrap(),
            json!({
                "id": "crime.street",
                "category": "NEIGHBOURHOOD",
                "severity": "UNAVAILABLE",
                "unavailable_reason": "TIMEOUT",
                "title": "Crime",
                "summary": "data.police.uk did not answer in time.",
                "caveats": [],
                "provenance": {
                    "source_id": "POLICE_UK",
                    "source_dataset": "street-level crime",
                    "source_url": "https://data.police.uk/",
                    "licence": "OGL-UK-3.0",
                    "cached": false,
                    "stale": false
                }
            })
        );
        assert_eq!(round_trip(&card), card);
    }

    #[test]
    fn clear_card_starts_with_the_open_data_caveat() {
        let card = crime_card(Rating::Clear).with_caveat("Beta service.");
        assert_eq!(card.caveats(), [OPEN_DATA_CAVEAT, "Beta service."]);
        assert_eq!(crime_card(Rating::Red).caveats(), [] as [&str; 0]);
    }

    #[test]
    fn stale_card_round_trips_as_cached_and_stale() {
        let card = CatchCard::rated(
            CardId::from_static("crime.street"),
            Category::Neighbourhood,
            Rating::Amber,
            provenance()
                .with_freshness(Freshness::Stale)
                .with_distance_metres(12.5),
            "Crime",
            "Rising.",
        );
        let json = serde_json::to_value(&card).unwrap();
        assert_eq!(json["provenance"]["cached"], true);
        assert_eq!(json["provenance"]["stale"], true);
        assert_eq!(json["provenance"]["distance_metres"], 12.5);
        assert_eq!(round_trip(&card), card);
    }

    #[test]
    fn deserialising_enforces_the_card_rules() {
        let rated = serde_json::to_value(crime_card(Rating::Clear)).unwrap();
        let unavailable = serde_json::to_value(timeout_card()).unwrap();
        let cases = [
            (
                &unavailable,
                "/unavailable_reason",
                None,
                InvalidCard::MissingUnavailableReason,
            ),
            (
                &rated,
                "/unavailable_reason",
                Some(json!("TIMEOUT")),
                InvalidCard::UnexpectedUnavailableReason,
            ),
            (
                &rated,
                "/provenance/match_type",
                None,
                InvalidCard::MissingMatch,
            ),
            (
                &rated,
                "/provenance/retrieved_at",
                None,
                InvalidCard::MissingMatch,
            ),
            (
                &unavailable,
                "/provenance/match_type",
                Some(json!("UPRN_MATCH")),
                InvalidCard::UnexpectedMatch,
            ),
            (
                &unavailable,
                "/provenance/cached",
                Some(json!(true)),
                InvalidCard::UnexpectedMatch,
            ),
            (
                &rated,
                "/provenance/stale",
                Some(json!(true)),
                InvalidCard::StaleWithoutCached,
            ),
            (
                &rated,
                "/caveats",
                Some(json!([])),
                InvalidCard::MissingOpenDataCaveat,
            ),
        ];
        for (base, pointer, value, expected) in cases {
            let mut json = base.clone();
            let (parent, key) = pointer.rsplit_once('/').unwrap();
            let object = json.pointer_mut(parent).unwrap().as_object_mut().unwrap();
            match value {
                Some(value) => object.insert(key.to_owned(), value),
                None => object.remove(key),
            };
            let error = serde_json::from_value::<CatchCard>(json).unwrap_err();
            assert_eq!(error.to_string(), expected.to_string(), "{pointer}");
        }
    }

    #[test]
    fn severity_orders_red_first() {
        let mut all = [
            Severity::Unavailable,
            Severity::Clear,
            Severity::Info,
            Severity::Amber,
            Severity::Red,
        ];
        all.sort();
        assert_eq!(
            serde_json::to_string(&all).unwrap(),
            r#"["RED","AMBER","INFO","CLEAR","UNAVAILABLE"]"#
        );
    }

    #[test]
    fn enums_use_screaming_snake_case() {
        assert_eq!(
            serde_json::to_string(&Category::RenovationRestrictions).unwrap(),
            r#""RENOVATION_RESTRICTIONS""#
        );
        assert_eq!(
            serde_json::to_string(&UnavailableReason::OutOfJurisdiction).unwrap(),
            r#""OUT_OF_JURISDICTION""#
        );
    }
}
