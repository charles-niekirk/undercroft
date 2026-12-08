//! OS Open UPRN: every UPRN in Great Britain with its point, in British
//! National Grid and WGS84.
//!
//! The release is a zip holding `osopenuprn_<YYYYMM>.csv` (about 41M rows),
//! `licence.txt` and `versions.txt`. Both coordinate pairs come from OS; neither
//! is converted here.

use std::fmt::Write as _;

use undercroft_core::Uprn;

use crate::archive::{Archive, Row};
use crate::dataset::Dataset;
use crate::{DatasetMeta, IngestError, Locator, Release, RowWriter, TableSpec};

/// The OS Open UPRN dataset.
pub struct OsOpenUprn;

const META: DatasetMeta = DatasetMeta {
    name: "os-open-uprn",
    licence: "OS OpenData, under the Open Government Licence v3.0",
};

const TABLE: TableSpec = TableSpec {
    name: "os_open_uprn",
    columns: "uprn bigint NOT NULL, \
              geom geometry(Point, 27700) NOT NULL, \
              geog geography(Point, 4326) NOT NULL",
    copy_columns: "uprn, geom, geog",
    primary_key: Some("uprn"),
    indexes: &[],
    // A release normally grows; losing a tenth of the rows means a broken file.
    min_row_percent: Some(90),
};

const HEADERS: [&str; 5] = [
    "UPRN",
    "X_COORDINATE",
    "Y_COORDINATE",
    "LATITUDE",
    "LONGITUDE",
];

/// Generous bounds for Great Britain, from Scilly to Shetland and St Kilda to
/// Lowestoft. They catch swapped or misread columns, not stray buildings.
const EASTING: (f64, f64) = (0.0, 700_000.0);
const NORTHING: (f64, f64) = (0.0, 1_250_000.0);
const LATITUDE: (f64, f64) = (49.0, 61.5);
const LONGITUDE: (f64, f64) = (-9.5, 2.5);

impl Dataset for OsOpenUprn {
    fn meta(&self) -> &'static DatasetMeta {
        &META
    }

    fn table(&self) -> &'static TableSpec {
        &TABLE
    }

    fn locator(&self) -> Locator {
        Locator::OsDownloads {
            product: "OpenUPRN",
            area: "GB",
            format: "CSV",
        }
    }

    fn inspect(&self, archive: &mut Archive) -> Result<Release, IngestError> {
        let (file, version) = data_file(archive)?;
        let csv = archive.csv(&file)?;
        if csv.headers() != HEADERS {
            return Err(IngestError::Layout {
                file,
                reason: format!("expected headers {HEADERS:?}, found {:?}", csv.headers()),
            });
        }
        let year = &version[..4];
        Ok(Release {
            attribution: format!("Contains OS data © Crown copyright and database right {year}"),
            version,
        })
    }

    fn write_rows(&self, archive: &mut Archive, out: &mut RowWriter) -> Result<(), IngestError> {
        let (file, _) = data_file(archive)?;
        let mut uprn = String::new();
        let mut bng = String::new();
        let mut wgs84 = String::new();
        archive.csv(&file)?.for_each_row(|row| {
            if row.len() != HEADERS.len() {
                return Err(row.error(format!("expected 5 fields, found {}", row.len())));
            }
            uprn.clear();
            write!(uprn, "{}", uprn_field(row, row.get(0)?)?).expect("writing to a String");
            let [x, y, latitude, longitude] = [1, 2, 3, 4].map(|i| row.get(i));
            let (x, y, latitude, longitude) = (x?, y?, latitude?, longitude?);
            coordinate(row, "X_COORDINATE", x, EASTING)?;
            coordinate(row, "Y_COORDINATE", y, NORTHING)?;
            coordinate(row, "LATITUDE", latitude, LATITUDE)?;
            coordinate(row, "LONGITUDE", longitude, LONGITUDE)?;

            // EWKT, which PostGIS parses on the way in. The numbers are passed
            // through as OS wrote them.
            bng.clear();
            bng.push_str("SRID=27700;POINT(");
            bng.push_str(x);
            bng.push(' ');
            bng.push_str(y);
            bng.push(')');
            wgs84.clear();
            wgs84.push_str("SRID=4326;POINT(");
            wgs84.push_str(longitude);
            wgs84.push(' ');
            wgs84.push_str(latitude);
            wgs84.push(')');
            out.field(&uprn).field(&bng).field(&wgs84).end_row()
        })?;
        Ok(())
    }
}

/// The archive's one data file, and the release its name gives (`2026-10`
/// for `osopenuprn_202610.csv`).
fn data_file(archive: &Archive) -> Result<(String, String), IngestError> {
    let candidates: Vec<(String, String)> = archive
        .file_names()?
        .into_iter()
        .filter_map(|name| {
            let stamp = name.strip_prefix("osopenuprn_")?.strip_suffix(".csv")?;
            let valid = stamp.len() == 6 && stamp.bytes().all(|b| b.is_ascii_digit());
            let version = format!("{}-{}", stamp.get(..4)?, stamp.get(4..)?);
            valid.then_some((name, version))
        })
        .collect();
    match <[_; 1]>::try_from(candidates) {
        Ok([found]) => Ok(found),
        Err(found) => Err(IngestError::Layout {
            file: archive.path().display().to_string(),
            reason: format!(
                "expected one osopenuprn_<YYYYMM>.csv, found {:?}",
                found.iter().map(|(name, _)| name).collect::<Vec<_>>()
            ),
        }),
    }
}

/// Parses a UPRN field: 1 to 12 digits, not zero.
pub(crate) fn uprn_field(row: Row<'_>, value: &str) -> Result<Uprn, IngestError> {
    value
        .parse()
        .map_err(|_| row.error(format!("`{value}` is not a UPRN")))
}

fn coordinate(
    row: Row<'_>,
    column: &str,
    value: &str,
    (min, max): (f64, f64),
) -> Result<(), IngestError> {
    match value.parse::<f64>() {
        Ok(number) if (min..=max).contains(&number) => Ok(()),
        _ => Err(row.error(format!(
            "{column} `{value}` is not a number from {min} to {max}"
        ))),
    }
}
