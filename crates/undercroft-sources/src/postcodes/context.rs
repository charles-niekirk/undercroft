//! Pure mapping from a decoded postcodes.io record to a [`ReportContext`].

use std::sync::Arc;

use undercroft_core::{
    Attribution, Bng, Coordinates, Country, Postcode, Precision, ReportQuery, Wgs84,
};
use undercroft_engine::ReportContext;
use undercroft_upstream::UpstreamError;

use super::GeocodeError;
use super::model::Record;

/// The UK's extent in WGS84, with a margin: Shetland's north, the Scilly
/// Isles' south, Northern Ireland's west, Lowestoft's east. A point outside
/// it is a bad record (postcodes.io has used 0, 0 for "unknown" before),
/// never a property.
const LATITUDES: std::ops::RangeInclusive<f64> = 49.5..=61.0;
const LONGITUDES: std::ops::RangeInclusive<f64> = -9.0..=2.5;

const OGL: &str = "https://www.nationalarchives.gov.uk/doc/open-government-licence/version/3/";

/// Crown territories outside the United Kingdom that postcodes.io geocodes
/// with a country but no coordinates.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Territory {
    ChannelIslands,
    IsleOfMan,
}

impl Territory {
    /// The Royal Mail postcode areas of the Crown dependencies (`JE`, `GY`
    /// and `IM`). Every postcode in them is in one.
    pub fn of_postcode(postcode: &Postcode) -> Option<Self> {
        let outward = postcode.outward();
        let area = &outward[..outward.bytes().take_while(u8::is_ascii_alphabetic).count()];
        match area {
            "JE" | "GY" => Some(Self::ChannelIslands),
            "IM" => Some(Self::IsleOfMan),
            _ => None,
        }
    }

    /// postcodes.io's `country` for these.
    fn of_country(country: &str) -> Option<Self> {
        match country {
            "Channel Islands" => Some(Self::ChannelIslands),
            "Isle of Man" => Some(Self::IsleOfMan),
            _ => None,
        }
    }
}

impl std::fmt::Display for Territory {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::ChannelIslands => "the Channel Islands",
            Self::IsleOfMan => "the Isle of Man",
        })
    }
}

/// The report context for `query`, at postcode-centroid precision. `year` is
/// the year in the geocoder's copyright attribution.
///
/// - The coordinates are the postcode centroid's. Eastings and northings are
///   British National Grid only for Great Britain: for Northern Ireland
///   postcodes.io gives Irish Grid (EPSG:29902), which is not BNG, so `bng` is
///   left empty and nothing downstream can mistake one grid for the other.
/// - `lsoa21` is set only for a real LSOA (an `E01` or `W01` GSS code).
///   Scotland's data zones and Northern Ireland's small areas come under the
///   same field but are different geographies, and joining them to LSOA data
///   would match the wrong areas.
/// - `uprn` stays empty: it is set only once resolved to a building (3.3).
pub(super) fn context(
    query: ReportQuery,
    record: &Record,
    year: i32,
) -> Result<ReportContext, GeocodeError> {
    let country = country(&query.postcode, record)?;
    let wgs84 = wgs84(&query.postcode, record)?;
    let bng = match (country, record.eastings, record.northings) {
        (Country::NorthernIreland, ..) | (_, None, _) | (_, _, None) => None,
        (_, Some(easting), Some(northing)) => Some(Bng { easting, northing }),
    };

    let mut context = ReportContext::new(
        query,
        Precision::PostcodeCentroidOnly,
        Coordinates { wgs84, bng },
        country,
    );
    context.admin_district = record
        .admin_district
        .as_deref()
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .map(str::to_owned);
    context.lsoa21 = record
        .lsoa21_code
        .as_deref()
        .filter(|code| is_lsoa21_code(code))
        .map(str::to_owned);
    context.attributions = vec![attribution(year)];
    Ok(context)
}

/// Whether `record` can become a context at all: it is in a country we cover
/// and has a usable point. The geocoder does not cache a record that fails,
/// so a postcode that postcodes.io has no coordinates for yet is asked about
/// again, not pinned for the cache's TTL.
pub(super) fn check(postcode: &Postcode, record: &Record) -> Result<(), GeocodeError> {
    country(postcode, record)?;
    wgs84(postcode, record)?;
    Ok(())
}

fn country(postcode: &Postcode, record: &Record) -> Result<Country, GeocodeError> {
    match record.country.as_deref() {
        Some("England") => Ok(Country::England),
        Some("Wales") => Ok(Country::Wales),
        Some("Scotland") => Ok(Country::Scotland),
        Some("Northern Ireland") => Ok(Country::NorthernIreland),
        Some(other) => match Territory::of_country(other) {
            Some(territory) => Err(GeocodeError::Unsupported {
                postcode: postcode.clone(),
                territory,
            }),
            None => Err(bad_record(format!("unknown country {other:?}"))),
        },
        None => Err(bad_record("no country")),
    }
}

fn wgs84(postcode: &Postcode, record: &Record) -> Result<Wgs84, GeocodeError> {
    let (Some(latitude), Some(longitude)) = (record.latitude, record.longitude) else {
        // postcodes.io has no point for some valid postcodes, mostly new ones.
        return Err(GeocodeError::NoLocation {
            postcode: postcode.clone(),
        });
    };
    if !LATITUDES.contains(&latitude) || !LONGITUDES.contains(&longitude) {
        return Err(bad_record(format!(
            "coordinates ({latitude}, {longitude}) are outside the UK"
        )));
    }
    Ok(Wgs84 {
        latitude,
        longitude,
    })
}

/// `E01…` (England) or `W01…` (Wales) followed by digits: a 2021 LSOA's GSS code.
pub fn is_lsoa21_code(code: &str) -> bool {
    code.len() == 9
        && (code.starts_with("E01") || code.starts_with("W01"))
        && code[3..].bytes().all(|b| b.is_ascii_digit())
}

pub(super) fn attribution(year: i32) -> Attribution {
    Attribution {
        text: format!(
            "Contains OS data © Crown copyright and database right {year}. \
             Contains Royal Mail data © Royal Mail copyright and database right {year}. \
             Source: Office for National Statistics licensed under the Open Government Licence v3.0."
        ),
        url: Some(OGL.to_owned()),
    }
}

fn bad_record(reason: impl Into<String>) -> GeocodeError {
    GeocodeError::Upstream(Arc::new(UpstreamError::decode(format!(
        "postcodes.io record is unusable: {}",
        reason.into()
    ))))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn query(postcode: &str) -> ReportQuery {
        ReportQuery {
            postcode: postcode.parse().unwrap(),
            uprn: None,
        }
    }

    fn record(country: &str, lat: f64, lon: f64, e: f64, n: f64, lsoa: &str) -> Record {
        Record {
            country: Some(country.into()),
            latitude: Some(lat),
            longitude: Some(lon),
            eastings: Some(e),
            northings: Some(n),
            admin_district: Some("Bath and North East Somerset".into()),
            lsoa21_code: Some(lsoa.into()),
        }
    }

    fn bath() -> Record {
        record(
            "England",
            51.381_15,
            -2.357_863,
            375_191.0,
            164_739.0,
            "E01014370",
        )
    }

    #[test]
    fn a_postcode_in_england_gets_a_centroid_context() {
        let context = context(query("ba11ln"), &bath(), 2026).unwrap();

        assert_eq!(context.query.postcode.as_str(), "BA1 1LN");
        assert_eq!(context.precision, Precision::PostcodeCentroidOnly);
        assert_eq!(context.country, Country::England);
        assert_eq!(context.coordinates.wgs84.latitude, 51.381_15);
        assert_eq!(context.coordinates.wgs84.longitude, -2.357_863);
        assert_eq!(
            context.coordinates.bng,
            Some(Bng {
                easting: 375_191.0,
                northing: 164_739.0
            })
        );
        assert_eq!(
            context.admin_district.as_deref(),
            Some("Bath and North East Somerset")
        );
        assert_eq!(context.lsoa21.as_deref(), Some("E01014370"));
        assert_eq!(context.uprn, None);
        assert_eq!(context.attributions.len(), 1);
        assert!(context.attributions[0].text.contains("database right 2026"));
    }

    #[test]
    fn wales_and_scotland_have_bng() {
        for country in ["Wales", "Scotland"] {
            let r = record(country, 55.95, -3.19, 325_597.0, 673_676.0, "S01014710");
            let context = context(query("EH1 1YZ"), &r, 2026).unwrap();
            assert!(context.coordinates.bng.is_some(), "{country}");
        }
    }

    #[test]
    fn northern_ireland_eastings_are_irish_grid_so_bng_stays_empty() {
        // BT1 5GS: postcodes.io's 333832, 374014 are Irish Grid, not BNG.
        let r = record(
            "Northern Ireland",
            54.596_633,
            -5.930_077,
            333_832.0,
            374_014.0,
            "N21000251",
        );
        let context = context(query("BT1 5GS"), &r, 2026).unwrap();

        assert_eq!(context.country, Country::NorthernIreland);
        assert_eq!(context.coordinates.bng, None);
        assert_eq!(context.coordinates.wgs84.latitude, 54.596_633);
    }

    #[test]
    fn only_real_lsoa_codes_are_kept() {
        for (code, kept) in [
            ("E01014370", true),
            ("W01002019", true),
            ("S01014710", false), // Scottish data zone
            ("N21000251", false), // Northern Ireland small area
            ("E02002991", false), // an MSOA
            ("E0101437", false),
            ("E01O14370", false),
            ("L99999999", false),
            ("", false),
        ] {
            let mut r = bath();
            r.lsoa21_code = Some(code.into());
            let context = context(query("BA1 1LN"), &r, 2026).unwrap();
            assert_eq!(context.lsoa21.is_some(), kept, "{code:?}");
        }
        let mut r = bath();
        r.lsoa21_code = None;
        assert_eq!(context(query("BA1 1LN"), &r, 2026).unwrap().lsoa21, None);
    }

    #[test]
    fn a_blank_district_is_none() {
        let mut r = bath();
        r.admin_district = Some("  ".into());
        assert_eq!(
            context(query("BA1 1LN"), &r, 2026).unwrap().admin_district,
            None
        );
    }

    #[test]
    fn crown_dependencies_are_not_supported() {
        for (country, territory) in [
            ("Channel Islands", Territory::ChannelIslands),
            ("Isle of Man", Territory::IsleOfMan),
        ] {
            let r = Record {
                country: Some(country.into()),
                latitude: None,
                longitude: None,
                eastings: None,
                northings: None,
                admin_district: Some(country.into()),
                lsoa21_code: None,
            };
            let err = context(query("JE2 3QF"), &r, 2026).unwrap_err();
            assert!(
                matches!(&err, GeocodeError::Unsupported { territory: t, .. } if *t == territory),
                "{err:?}"
            );
        }
    }

    #[test]
    fn crown_dependency_postcode_areas() {
        for (postcode, expected) in [
            ("JE2 3QF", Some(Territory::ChannelIslands)),
            ("GY1 1AA", Some(Territory::ChannelIslands)),
            ("IM1 1EF", Some(Territory::IsleOfMan)),
            ("IM99 1AA", Some(Territory::IsleOfMan)),
            ("BA1 1LN", None),
            ("BT1 5GS", None),
            ("G1 1AA", None), // not GY
            ("E1 6AN", None),
            ("I1 1AA", None),
        ] {
            let postcode: Postcode = postcode.parse().unwrap();
            assert_eq!(Territory::of_postcode(&postcode), expected, "{postcode}");
        }
    }

    #[test]
    fn unusable_records_are_upstream_errors() {
        let mut no_country = bath();
        no_country.country = None;
        let mut unknown_country = bath();
        unknown_country.country = Some("Atlantis".into());
        let null_island = record("England", 0.0, 0.0, 0.0, 0.0, "E01014370");
        let swapped = record("England", -2.35, 51.38, 375_191.0, 164_739.0, "E01014370");

        for (name, r) in [
            ("no country", no_country),
            ("unknown country", unknown_country),
            ("0, 0", null_island),
            ("swapped", swapped),
        ] {
            let err = context(query("BA1 1LN"), &r, 2026).unwrap_err();
            assert!(matches!(err, GeocodeError::Upstream(_)), "{name}: {err:?}");
        }
    }

    #[test]
    fn a_postcode_without_coordinates_has_no_location() {
        for (latitude, longitude) in [(None, None), (Some(51.38), None), (None, Some(-2.35))] {
            let mut r = bath();
            r.latitude = latitude;
            r.longitude = longitude;
            let err = context(query("BA1 1LN"), &r, 2026).unwrap_err();
            assert!(matches!(err, GeocodeError::NoLocation { .. }), "{err:?}");
        }
    }

    #[test]
    fn partial_grid_references_are_dropped() {
        let mut r = bath();
        r.northings = None;
        assert_eq!(
            context(query("BA1 1LN"), &r, 2026).unwrap().coordinates.bng,
            None
        );
    }
}
