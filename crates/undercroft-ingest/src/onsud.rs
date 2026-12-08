//! ONSUD, the ONS UPRN Directory: every UPRN in Great Britain with its
//! postcode and statistical areas. Undercroft keeps the postcode and LSOA21.
//!
//! The release is a zip with one CSV per region under `Data/`, named
//! `ONSUD_E<epoch>_<MON>_<YYYY>_<region>.csv` (older releases have no epoch),
//! plus code lists and a user guide. Most column names carry the year of their
//! geography (`LAD26CD`), so columns are found by name, not position.

use std::fmt::Write as _;
use std::path::Path;

use undercroft_core::Postcode;

use crate::archive::{Archive, Row};
use crate::dataset::Dataset;
use crate::os_open_uprn::uprn_field;
use crate::{DatasetMeta, IndexSpec, IngestError, Locator, Release, RowWriter, TableSpec};

/// The ONSUD dataset.
pub struct Onsud;

const META: DatasetMeta = DatasetMeta {
    name: "onsud",
    licence: "Open Government Licence v3.0",
};

const TABLE: TableSpec = TableSpec {
    name: "onsud",
    // A UPRN with no postcode (about 1 in 140) is kept, for its LSOA.
    columns: "uprn bigint NOT NULL, postcode text, lsoa21 text",
    copy_columns: "uprn, postcode, lsoa21",
    primary_key: Some("uprn"),
    indexes: &[IndexSpec {
        suffix: "postcode_idx",
        definition: "(postcode)",
    }],
    // A release normally grows; losing a tenth of the rows means a missing
    // region or a broken file.
    min_row_percent: Some(90),
};

const MONTHS: [&str; 12] = [
    "JAN", "FEB", "MAR", "APR", "MAY", "JUN", "JUL", "AUG", "SEP", "OCT", "NOV", "DEC",
];

/// The region codes of ONSUD's data files: the nine English regions, Scotland
/// and Wales. A release must have one file for each.
const REGIONS: [&str; 11] = [
    "EE", "EM", "LN", "NE", "NW", "SC", "SE", "SW", "WA", "WM", "YH",
];

/// The release and region a data file's name gives: `2026-09 (epoch 128)`
/// and `EE` for `Data/ONSUD_E128_SEP_2026_EE.csv`.
fn release_of(name: &str) -> Option<(String, &str)> {
    let stem = name.strip_prefix("Data/ONSUD_")?.strip_suffix(".csv")?;
    let parts: Vec<&str> = stem.split('_').collect();
    let (epoch, month, year, region) = match parts.as_slice() {
        [epoch, month, year, region] => (Some(epoch.strip_prefix('E')?), *month, *year, *region),
        [month, year, region] => (None, *month, *year, *region),
        _ => return None,
    };
    let month = MONTHS.iter().position(|m| m.eq_ignore_ascii_case(month))? + 1;
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    if year.len() != 4 || !digits(year) || epoch.is_some_and(|e| !digits(e)) {
        return None;
    }
    let mut version = format!("{year}-{month:02}");
    if let Some(epoch) = epoch {
        write!(version, " (epoch {epoch})").expect("writing to a String");
    }
    Some((version, region))
}

/// The archive's data files, sorted, and the one release they all belong to.
/// Every region in [`REGIONS`] must have exactly one file.
fn data_files(archive: &Archive) -> Result<(Vec<String>, String), IngestError> {
    let layout = |reason: String| IngestError::Layout {
        file: archive.path().display().to_string(),
        reason,
    };
    let mut files: Vec<String> = archive
        .file_names()?
        .into_iter()
        .filter(|name| {
            name.starts_with("Data/")
                && Path::new(name)
                    .extension()
                    .is_some_and(|ext| ext.eq_ignore_ascii_case("csv"))
        })
        .collect();
    files.sort();

    let mut version: Option<String> = None;
    let mut regions = Vec::new();
    for file in &files {
        let (this, region) = release_of(file)
            .ok_or_else(|| layout(format!("unexpected data file name `{file}`")))?;
        if !REGIONS.contains(&region) {
            return Err(layout(format!("unknown region `{region}` in `{file}`")));
        }
        if regions.contains(&region) {
            return Err(layout(format!("two data files for region {region}")));
        }
        regions.push(region);
        match &version {
            Some(seen) if *seen != this => {
                return Err(layout(format!(
                    "data files from two releases: {seen} and {this}"
                )));
            }
            Some(_) => {}
            None => version = Some(this),
        }
    }
    let version = version.ok_or_else(|| layout("no Data/ONSUD_*.csv files".to_owned()))?;
    let missing: Vec<&str> = REGIONS
        .into_iter()
        .filter(|region| !regions.contains(region))
        .collect();
    if !missing.is_empty() {
        return Err(layout(format!("no data file for regions {missing:?}")));
    }
    Ok((files, version))
}

/// The columns Undercroft reads.
struct Columns {
    uprn: usize,
    postcode: usize,
    lsoa21: usize,
}

impl Dataset for Onsud {
    fn meta(&self) -> &'static DatasetMeta {
        &META
    }

    fn table(&self) -> &'static TableSpec {
        &TABLE
    }

    fn locator(&self) -> Locator {
        // `ONSUD_LATEST` on the ONS Open Geography Portal, which is replaced
        // with each release. Each release also gets an item of its own.
        Locator::ArcGisItem {
            id: "9beb2361978146f8ac85da18d21ee266",
        }
    }

    fn inspect(&self, archive: &mut Archive) -> Result<Release, IngestError> {
        let (files, version) = data_files(archive)?;
        for file in &files {
            columns(archive, file)?;
        }
        let year = &version[..4];
        Ok(Release {
            attribution: format!(
                "Contains OS data © Crown copyright and database right {year}; \
                 Contains Royal Mail data © Royal Mail copyright and database right {year}; \
                 Contains GeoPlace data © Local Government Information House Limited \
                 copyright and database right {year}; \
                 Source: Office for National Statistics licensed under the Open Government \
                 Licence v.3.0"
            ),
            version,
        })
    }

    fn write_rows(&self, archive: &mut Archive, out: &mut RowWriter) -> Result<(), IngestError> {
        let (files, _) = data_files(archive)?;
        let mut uprn = String::new();
        for file in &files {
            let columns = columns(archive, file)?;
            archive.csv(file)?.for_each_row(|row| {
                uprn.clear();
                write!(uprn, "{}", uprn_field(row, row.get(columns.uprn)?)?)
                    .expect("writing to a String");
                let postcode = postcode(row, row.get(columns.postcode)?)?;
                let lsoa21 = lsoa21(row, row.get(columns.lsoa21)?)?;
                out.field(&uprn)
                    .optional(postcode.as_ref().map(Postcode::as_str))
                    .optional(lsoa21)
                    .end_row()
            })?;
        }
        Ok(())
    }
}

fn columns(archive: &mut Archive, file: &str) -> Result<Columns, IngestError> {
    let csv = archive.csv(file)?;
    Ok(Columns {
        uprn: csv.column("UPRN")?,
        postcode: csv.column("PCDS")?,
        lsoa21: csv.column("LSOA21CD")?,
    })
}

/// `PCDS`, the postcode in its usual form, or `None` where ONSUD has none.
fn postcode(row: Row<'_>, value: &str) -> Result<Option<Postcode>, IngestError> {
    if value.is_empty() {
        return Ok(None);
    }
    value
        .parse()
        .map(Some)
        .map_err(|_| row.error(format!("PCDS `{value}` is not a postcode")))
}

/// `LSOA21CD`: a GSS code (`E01014370`), or a Scottish 2022 data zone
/// (`S01015152`), which ONSUD puts in the same column.
fn lsoa21<'r>(row: Row<'r>, value: &'r str) -> Result<Option<&'r str>, IngestError> {
    if value.is_empty() {
        return Ok(None);
    }
    let bytes = value.as_bytes();
    if bytes.len() == 9
        && bytes[0].is_ascii_uppercase()
        && bytes[1..].iter().all(u8::is_ascii_digit)
    {
        Ok(Some(value))
    } else {
        Err(row.error(format!("LSOA21CD `{value}` is not a GSS code")))
    }
}

#[cfg(test)]
mod tests {
    use super::release_of;

    #[test]
    fn reads_the_release_from_data_file_names() {
        assert_eq!(
            release_of("Data/ONSUD_E128_SEP_2026_EE.csv"),
            Some(("2026-09 (epoch 128)".to_owned(), "EE"))
        );
        assert_eq!(
            release_of("Data/ONSUD_NOV_2025_WA.csv"),
            Some(("2025-11".to_owned(), "WA"))
        );
    }

    #[test]
    fn rejects_other_names() {
        for name in [
            "Documents/ONSUD_E128_SEP_2026_EE.csv",
            "Data/ONSUD_E128_SEPT_2026_EE.csv",
            "Data/ONSUD_E128_SEP_26_EE.csv",
            "Data/ONSUD_X128_SEP_2026_EE.csv",
            "Data/ONSUD_SEP_2026.csv",
            "Data/ONSUD_E128_SEP_2026_EE.txt",
        ] {
            assert_eq!(release_of(name), None, "{name}");
        }
    }
}
