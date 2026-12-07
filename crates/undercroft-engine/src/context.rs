//! What every source is given about the property.

use undercroft_core::{Attribution, Coordinates, Country, Precision, ReportQuery, Uprn};

/// The geocoded property a report is built for. Geocoding (roadmap 2.1, and
/// UPRN resolution in 3.3) produces it; every source reads it.
#[derive(Debug, Clone, PartialEq)]
pub struct ReportContext {
    /// What the report was asked for.
    pub query: ReportQuery,
    /// How precisely `coordinates` locate the property. Card wording must stay
    /// true at this precision.
    pub precision: Precision,
    /// The property's point. Every report has one.
    pub coordinates: Coordinates,
    /// The nation the property is in. It decides which sources apply.
    pub country: Country,
    /// The local authority district's name, as the geocoder gives it.
    pub admin_district: Option<String>,
    /// The 2021 Lower Layer Super Output Area's GSS code, e.g. `E01014371`.
    pub lsoa21: Option<String>,
    /// The property's UPRN, when the request named one and it was resolved.
    /// Sources that declare [`Requirements::uprn`](crate::Requirements::uprn)
    /// only run when this is set.
    pub uprn: Option<Uprn>,
    /// Attributions owed for the geocoding itself (e.g. OS and Royal Mail data
    /// in postcodes.io). They lead the report's `attributions`.
    pub attributions: Vec<Attribution>,
}

impl ReportContext {
    /// A context with no district, LSOA, UPRN or attributions.
    pub fn new(
        query: ReportQuery,
        precision: Precision,
        coordinates: Coordinates,
        country: Country,
    ) -> Self {
        Self {
            query,
            precision,
            coordinates,
            country,
            admin_district: None,
            lsoa21: None,
            uprn: None,
            attributions: Vec::new(),
        }
    }
}
