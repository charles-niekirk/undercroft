//! The property report: the API's top-level response.

use serde::{Deserialize, Serialize};
use time::OffsetDateTime;
use utoipa::{IntoParams, ToSchema};

use crate::{CatchCard, Postcode, Severity, SourceId, Uprn};

/// What a report was asked for.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize, ToSchema, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct ReportQuery {
    /// The property's postcode.
    pub postcode: Postcode,
    /// The property's UPRN, for building-level precision in Great Britain.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub uprn: Option<Uprn>,
}

/// How precisely the report's point locates the property.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize, ToSchema,
)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum Precision {
    /// The building's own point, from OS Open UPRN (Great Britain only).
    BuildingUprn,
    /// The postcode's centroid. Card wording speaks of "this postcode's centre",
    /// never "your home".
    PostcodeCentroidOnly,
}

/// Why a report that named a UPRN is only at postcode precision.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize, ToSchema,
)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum PrecisionFallback {
    /// OS Open UPRN has no point for the UPRN.
    UprnNotFound,
    /// The ONS UPRN Directory does not place the UPRN in the report's
    /// postcode, so it may be another building.
    UprnNotInPostcode,
    /// The postcode is outside Great Britain, which OS Open UPRN covers.
    OutsideGreatBritain,
    /// The UPRN datasets could not be read (not loaded, or the database
    /// failed), so the UPRN could not be checked.
    UprnLookupUnavailable,
}

/// Explains a report's precision when it is not what the request asked for:
/// a UPRN was named, but the report is for the postcode's centre.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct PrecisionNote {
    pub reason: PrecisionFallback,
    /// A sentence for people, e.g. "This UPRN is not in this postcode, so
    /// the report is for the postcode's centre."
    pub message: String,
}

/// A WGS84 point in decimal degrees.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct Wgs84 {
    pub latitude: f64,
    pub longitude: f64,
}

/// A British National Grid (EPSG:27700) point in metres.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct Bng {
    pub easting: f64,
    pub northing: f64,
}

/// The point the report was built around, as supplied upstream. Undercroft never
/// converts between the two systems itself.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct Coordinates {
    pub wgs84: Wgs84,
    /// Absent where the upstream gives no British National Grid reference, as for
    /// Northern Ireland.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bng: Option<Bng>,
}

/// A nation of the United Kingdom.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize, ToSchema,
)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum Country {
    England,
    Wales,
    Scotland,
    NorthernIreland,
}

/// Which sources cover the property's country.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct Jurisdiction {
    pub country: Country,
    /// Sources that do not cover this country. Each also appears as an
    /// `UNAVAILABLE` / `OUT_OF_JURISDICTION` card.
    #[serde(default)]
    #[schema(required = true)]
    pub unsupported_sources: Vec<SourceId>,
    /// Explains coverage outside England, for clients to show above the cards.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub banner_message: Option<String>,
}

/// Card counts by severity.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct Summary {
    pub red: u32,
    pub amber: u32,
    pub info: u32,
    pub clear: u32,
    pub unavailable: u32,
}

impl Summary {
    /// Counts the cards by severity.
    pub fn from_cards<'a>(cards: impl IntoIterator<Item = &'a CatchCard>) -> Self {
        let mut summary = Self::default();
        for card in cards {
            let count = match card.severity() {
                Severity::Red => &mut summary.red,
                Severity::Amber => &mut summary.amber,
                Severity::Info => &mut summary.info,
                Severity::Clear => &mut summary.clear,
                Severity::Unavailable => &mut summary.unavailable,
            };
            *count = count.saturating_add(1);
        }
        summary
    }
}

/// An attribution a source's licence requires the report to show.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize, ToSchema)]
pub struct Attribution {
    /// The exact text the licence asks for, e.g. "Contains OS data © Crown
    /// copyright and database right 2026".
    pub text: String,
    /// A link to the licence or terms, where one exists.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
}

/// Everything Undercroft found about one property.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct PropertyReport {
    pub query: ReportQuery,
    /// When the report was assembled.
    #[serde(with = "time::serde::rfc3339")]
    pub generated_at: OffsetDateTime,
    pub precision: Precision,
    /// Set when the request named a UPRN but the report fell back to the
    /// postcode's centre, saying why.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub precision_note: Option<PrecisionNote>,
    pub coordinates: Coordinates,
    pub jurisdiction: Jurisdiction,
    pub summary: Summary,
    /// Ordered `RED` first, `UNAVAILABLE` last. Card ids are unique within a report.
    pub cards: Vec<CatchCard>,
    /// Attributions required by the sources used, de-duplicated.
    pub attributions: Vec<Attribution>,
}

impl PropertyReport {
    /// The report as served again from a cache of assembled reports: every
    /// card fetched live for it is marked cached ([`CatchCard::served_from_cache`]).
    /// `generated_at` and each card's `retrieved_at` are kept, so a reader can
    /// tell how old it is.
    #[must_use]
    pub fn served_from_cache(mut self) -> Self {
        self.cards = self
            .cards
            .into_iter()
            .map(CatchCard::served_from_cache)
            .collect();
        self
    }
}

#[cfg(test)]
mod tests {
    use time::macros::datetime;

    use super::*;
    use crate::{
        CardId, Category, MatchType, OGL_V3, Provenance, Rating, SourceRef, UnavailableReason,
    };

    #[test]
    fn summary_counts_cards_by_severity() {
        let source = SourceRef::new(
            SourceId::PlanningData,
            "conservation-area",
            "https://x",
            OGL_V3,
        );
        let provenance = Provenance::new(
            source.clone(),
            MatchType::ContainedInPolygon,
            datetime!(2026-12-07 09:30 UTC),
        );
        let id = CardId::from_static("planning.conservation-area");
        let rated = |rating| {
            CatchCard::rated(
                id.clone(),
                Category::RenovationRestrictions,
                rating,
                provenance.clone(),
                "",
                "",
            )
        };
        let cards = [
            rated(Rating::Amber),
            rated(Rating::Amber),
            rated(Rating::Clear),
            CatchCard::unavailable(
                CardId::from_static("flood.zone"),
                Category::FloodRisk,
                UnavailableReason::Timeout,
                source,
                "",
                "",
            ),
        ];
        assert_eq!(
            Summary::from_cards(&cards),
            Summary {
                red: 0,
                amber: 2,
                info: 0,
                clear: 1,
                unavailable: 1,
            }
        );
    }

    #[test]
    fn query_omits_a_missing_uprn() {
        let query = ReportQuery {
            postcode: "ba11ln".parse().unwrap(),
            uprn: None,
        };
        assert_eq!(
            serde_json::to_string(&query).unwrap(),
            r#"{"postcode":"BA1 1LN"}"#
        );
    }
}
