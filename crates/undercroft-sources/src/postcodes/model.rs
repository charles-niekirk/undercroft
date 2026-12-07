//! postcodes.io payloads: the raw response, and the record the cache keeps.

use serde::{Deserialize, Serialize};

/// `{"status": 200, "result": {...}}`, and the 404 form
/// `{"status": 404, "error": "...", "terminated": {...}}`.
#[derive(Debug, Deserialize)]
pub(super) struct Envelope<T> {
    pub status: u16,
    pub result: Option<T>,
    pub terminated: Option<Terminated>,
}

/// The fields of a postcode we read. postcodes.io sends about sixty more; they
/// are ignored, notably `index_of_multiple_deprivation`, which is IMD 2019 in
/// England and a different index in each other nation (see `docs/SOURCES.md`).
#[derive(Debug, Deserialize)]
pub(super) struct Raw {
    pub country: Option<String>,
    pub latitude: Option<f64>,
    pub longitude: Option<f64>,
    pub eastings: Option<f64>,
    pub northings: Option<f64>,
    pub admin_district: Option<String>,
    pub codes: Option<RawCodes>,
}

#[derive(Debug, Deserialize)]
pub(super) struct RawCodes {
    pub lsoa21: Option<String>,
}

/// A postcode that no longer exists.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Terminated {
    pub year_terminated: Option<u16>,
    pub month_terminated: Option<u8>,
}

/// What the cache keeps for a postcode: the fields above, decoded but not yet
/// interpreted, so that a change to how they are interpreted (the country
/// mapping, the coordinate checks) takes effect without refetching.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Record {
    pub country: Option<String>,
    pub latitude: Option<f64>,
    pub longitude: Option<f64>,
    pub eastings: Option<f64>,
    pub northings: Option<f64>,
    pub admin_district: Option<String>,
    /// `codes.lsoa21`, the GSS code. (The top-level `lsoa21` is a name.)
    pub lsoa21_code: Option<String>,
}

impl From<Raw> for Record {
    fn from(raw: Raw) -> Self {
        Self {
            country: raw.country,
            latitude: raw.latitude,
            longitude: raw.longitude,
            eastings: raw.eastings,
            northings: raw.northings,
            admin_district: raw.admin_district,
            lsoa21_code: raw.codes.and_then(|codes| codes.lsoa21),
        }
    }
}
