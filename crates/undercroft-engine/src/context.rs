//! What every source is given about the property.

use undercroft_core::{
    Attribution, Coordinates, Country, Precision, PrecisionNote, ReportQuery, Uprn,
};

use crate::Retrieval;

/// The geocoded property a report is built for. Geocoding (roadmap 2.1, and
/// UPRN resolution in 3.3) produces it; every source reads it.
#[derive(Debug, Clone, PartialEq)]
pub struct ReportContext {
    /// What the report was asked for.
    pub query: ReportQuery,
    /// How precisely `coordinates` locate the property. Card wording must stay
    /// true at this precision.
    pub precision: Precision,
    /// Why `precision` is the postcode's centre although the request named a
    /// UPRN. `None` otherwise. Carried into the report as is.
    pub precision_note: Option<PrecisionNote>,
    /// The property's point. Every report has one.
    pub coordinates: Coordinates,
    /// The nation the property is in. It decides which sources apply.
    pub country: Country,
    /// The local authority district's name, as the geocoder gives it.
    pub admin_district: Option<String>,
    /// The 2021 Lower Layer Super Output Area's GSS code, e.g. `E01014371`.
    pub lsoa21: Option<String>,
    /// The property's UPRN, set only once it has been resolved to a building
    /// point, i.e. when `precision` is
    /// [`BuildingUprn`](Precision::BuildingUprn). A UPRN the request named
    /// but that did not resolve (and so fell back to the postcode centroid)
    /// must be left `None`; it stays visible in `query.uprn`.
    ///
    /// Sources that declare [`Requirements::uprn`](crate::Requirements::uprn)
    /// run only when this is set, and match records to the property by it, so
    /// setting it at postcode precision would show one building's findings
    /// for a postcode.
    pub uprn: Option<Uprn>,
    /// Attributions owed for the geocoding itself (e.g. OS and Royal Mail data
    /// in postcodes.io). They lead the report's `attributions`.
    pub attributions: Vec<Attribution>,
    /// How the geocode was retrieved, where the geocoder says. A report on a
    /// geocode served stale (postcodes.io failed and an expired record
    /// answered) is not cached, so the next request tries again.
    pub geocode: Option<Retrieval>,
}

impl ReportContext {
    /// A context with no district, LSOA, UPRN, attributions or geocode
    /// retrieval.
    pub fn new(
        query: ReportQuery,
        precision: Precision,
        coordinates: Coordinates,
        country: Country,
    ) -> Self {
        Self {
            query,
            precision,
            precision_note: None,
            coordinates,
            country,
            admin_district: None,
            lsoa21: None,
            uprn: None,
            attributions: Vec::new(),
            geocode: None,
        }
    }
}
