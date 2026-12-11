//! The indices of deprivation by 2021 LSOA: England's IMD 2025 and Wales's
//! WIMD 2025. Each nation ranks only its own LSOAs, so the two are kept in
//! separate tables and never compared.
//!
//! Both are one-off releases at fixed URLs, so the file, its size and its MD5
//! are pinned here, and a release must hold exactly the nation's LSOAs, with
//! every overall rank from 1 to that number once. Domain ranks need only be
//! in that range: WIMD's have ties.

use std::path::Path;

use calamine::{Data, Ods, OdsError, Reader, open_workbook};

use crate::archive::Archive;
use crate::dataset::Dataset;
use crate::{DatasetMeta, IngestError, Locator, Release, RowWriter, TableSpec};

/// English Indices of Deprivation 2025, File 7 (every rank, score and
/// decile), as corrected on 17 November 2025.
pub struct Imd;

/// Welsh Index of Multiple Deprivation 2025: the overall and domain ranks,
/// and the overall decile.
pub struct Wimd;

/// LSOAs in England in IMD 2025.
pub const IMD_LSOAS: u32 = 33_755;

/// LSOAs in Wales in WIMD 2025.
pub const WIMD_LSOAS: u32 = 1_917;

const IMD_FILE: &str = "File_7_IoD2025_All_Ranks_Scores_Deciles_Population_Denominators.csv";

const IMD_META: DatasetMeta = DatasetMeta {
    name: "imd",
    licence: "Open Government Licence v3.0",
};

const WIMD_META: DatasetMeta = DatasetMeta {
    name: "wimd",
    licence: "Open Government Licence v3.0",
};

const ATTRIBUTION_IMD: &str = "Contains public sector information licensed under the Open \
     Government Licence v3.0: English Indices of Deprivation 2025, Ministry of Housing, \
     Communities and Local Government.";

const ATTRIBUTION_WIMD: &str = "Contains public sector information licensed under the Open \
     Government Licence v3.0: Welsh Index of Multiple Deprivation 2025, Welsh Government.";

/// IMD's domains: the table's column prefix and the name File 7's headers
/// give it.
const IMD_DOMAINS: [(&str, &str); 7] = [
    ("income", "Income"),
    ("employment", "Employment"),
    ("education", "Education, Skills and Training"),
    ("health", "Health Deprivation and Disability"),
    ("crime", "Crime"),
    ("housing", "Barriers to Housing and Services"),
    ("environment", "Living Environment"),
];

const IMD_TABLE: TableSpec = TableSpec {
    name: "imd",
    columns: "lsoa21 text NOT NULL, lsoa_name text NOT NULL, district text NOT NULL, \
              score real NOT NULL, rank integer NOT NULL, decile smallint NOT NULL, \
              income_rank integer NOT NULL, income_decile smallint NOT NULL, \
              employment_rank integer NOT NULL, employment_decile smallint NOT NULL, \
              education_rank integer NOT NULL, education_decile smallint NOT NULL, \
              health_rank integer NOT NULL, health_decile smallint NOT NULL, \
              crime_rank integer NOT NULL, crime_decile smallint NOT NULL, \
              housing_rank integer NOT NULL, housing_decile smallint NOT NULL, \
              environment_rank integer NOT NULL, environment_decile smallint NOT NULL",
    copy_columns: "lsoa21, lsoa_name, district, score, rank, decile, \
                   income_rank, income_decile, employment_rank, employment_decile, \
                   education_rank, education_decile, health_rank, health_decile, \
                   crime_rank, crime_decile, housing_rank, housing_decile, \
                   environment_rank, environment_decile",
    primary_key: Some("lsoa21"),
    indexes: &[],
    min_row_percent: Some(100),
};

/// WIMD's domains: the table's column prefix and the ranks sheet's header.
const WIMD_DOMAINS: [(&str, &str); 8] = [
    ("income", "Income"),
    ("employment", "Employment"),
    ("health", "Health"),
    ("education", "Education"),
    ("access", "Access to Services"),
    ("housing", "Housing"),
    ("community_safety", "Community Safety"),
    ("environment", "Physical Environment"),
];

const WIMD_TABLE: TableSpec = TableSpec {
    name: "wimd",
    columns: "lsoa21 text NOT NULL, lsoa_name text NOT NULL, district text NOT NULL, \
              rank integer NOT NULL, decile smallint NOT NULL, \
              income_rank integer NOT NULL, employment_rank integer NOT NULL, \
              health_rank integer NOT NULL, education_rank integer NOT NULL, \
              access_rank integer NOT NULL, housing_rank integer NOT NULL, \
              community_safety_rank integer NOT NULL, environment_rank integer NOT NULL",
    copy_columns: "lsoa21, lsoa_name, district, rank, decile, income_rank, employment_rank, \
                   health_rank, education_rank, access_rank, housing_rank, \
                   community_safety_rank, environment_rank",
    primary_key: Some("lsoa21"),
    indexes: &[],
    min_row_percent: Some(100),
};

/// Ranks seen so far: each from 1 to `n` exactly once.
struct Ranks {
    seen: Vec<bool>,
}

impl Ranks {
    fn new(n: u32) -> Self {
        Self {
            seen: vec![false; n as usize + 1],
        }
    }

    /// Parses `value` as a rank from 1 to n not seen before.
    fn take(&mut self, value: &str) -> Result<u32, String> {
        let rank = whole(value).ok_or_else(|| format!("rank `{value}` is not a whole number"))?;
        let n = self.seen.len() - 1;
        let slot = self
            .seen
            .get_mut(rank as usize)
            .filter(|_| rank >= 1)
            .ok_or_else(|| format!("rank {rank} is outside 1 to {n}"))?;
        if std::mem::replace(slot, true) {
            return Err(format!("rank {rank} appears twice"));
        }
        Ok(rank)
    }
}

/// Parses `value` as a domain rank: from 1 to `n`, ties allowed.
fn domain_rank(value: &str, n: u32) -> Result<u32, String> {
    whole(value)
        .filter(|rank| (1..=n).contains(rank))
        .ok_or_else(|| format!("domain rank `{value}` is not 1 to {n}"))
}

/// `value` as a whole number, accepting a spreadsheet's `570` or `570.0`.
fn whole(value: &str) -> Option<u32> {
    let number: f64 = value.trim().parse().ok()?;
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    (number.fract() == 0.0 && (0.0..=f64::from(u32::MAX)).contains(&number))
        .then_some(number as u32)
}

fn parse_decile(value: &str) -> Result<u32, String> {
    whole(value)
        .filter(|d| (1..=10).contains(d))
        .ok_or_else(|| format!("decile `{value}` is not 1 to 10"))
}

/// A 2021 LSOA code of `nation` (`E` or `W`): `E01000001`.
fn lsoa_code(value: &str, nation: u8) -> Result<&str, String> {
    let bytes = value.as_bytes();
    if bytes.len() == 9
        && bytes[0] == nation
        && bytes.starts_with(&[nation, b'0', b'1'])
        && bytes[1..].iter().all(u8::is_ascii_digit)
    {
        Ok(value)
    } else {
        Err(format!(
            "`{value}` is not a {} LSOA code",
            if nation == b'E' { "English" } else { "Welsh" }
        ))
    }
}

/// File 7's columns, found by their full header.
struct ImdColumns {
    lsoa21: usize,
    name: usize,
    district: usize,
    score: usize,
    rank: usize,
    decile: usize,
    /// Each domain's rank and decile, in [`IMD_DOMAINS`] order.
    domains: Vec<(usize, usize)>,
}

fn imd_columns(archive: &mut Archive) -> Result<ImdColumns, IngestError> {
    let csv = archive.csv(IMD_FILE)?;
    let mut domains = Vec::new();
    for (_, name) in IMD_DOMAINS {
        let rank = csv.column(&format!("{name} Rank (where 1 is most deprived)"))?;
        let decile = csv.column(&format!(
            "{name} Decile (where 1 is most deprived 10% of LSOAs)"
        ))?;
        domains.push((rank, decile));
    }
    Ok(ImdColumns {
        lsoa21: csv.column("LSOA code (2021)")?,
        name: csv.column("LSOA name (2021)")?,
        district: csv.column("Local Authority District name (2024)")?,
        score: csv.column("Index of Multiple Deprivation (IMD) Score")?,
        rank: csv.column("Index of Multiple Deprivation (IMD) Rank (where 1 is most deprived)")?,
        decile: csv.column(
            "Index of Multiple Deprivation (IMD) Decile (where 1 is most deprived 10% of LSOAs)",
        )?,
        domains,
    })
}

impl Dataset for Imd {
    fn meta(&self) -> &'static DatasetMeta {
        &IMD_META
    }

    fn table(&self) -> &'static TableSpec {
        &IMD_TABLE
    }

    fn locator(&self) -> Locator {
        Locator::File {
            url: "https://assets.publishing.service.gov.uk/media/691ded56d140bbbaa59a2a7d/\
                  File_7_IoD2025_All_Ranks_Scores_Deciles_Population_Denominators.csv",
            file_name: IMD_FILE,
            size: Some(9_897_666),
            md5: Some("5d2f8d8e5c944a9be5a2ca691062fb8a"),
        }
    }

    fn inspect(&self, archive: &mut Archive) -> Result<Release, IngestError> {
        imd_columns(archive)?;
        Ok(Release {
            // The corrected ("v2") release of 17 November 2025.
            version: "2025-11".to_owned(),
            attribution: ATTRIBUTION_IMD.to_owned(),
        })
    }

    fn write_rows(&self, archive: &mut Archive, out: &mut RowWriter) -> Result<(), IngestError> {
        let columns = imd_columns(archive)?;
        let mut ranks = Ranks::new(IMD_LSOAS);
        let rows = archive.csv(IMD_FILE)?.for_each_row(|row| {
            let lsoa21 = lsoa_code(row.get(columns.lsoa21)?, b'E').map_err(|e| row.error(e))?;
            let score = row.get(columns.score)?;
            if !score.parse::<f64>().is_ok_and(f64::is_finite) {
                return Err(row.error(format!("score `{score}` is not a number")));
            }
            let rank = ranks
                .take(row.get(columns.rank)?)
                .map_err(|e| row.error(e))?;
            let decile = parse_decile(row.get(columns.decile)?).map_err(|e| row.error(e))?;
            out.field(lsoa21)
                .field(row.get(columns.name)?)
                .field(row.get(columns.district)?)
                .field(score)
                .field(&rank.to_string())
                .field(&decile.to_string());
            for (rank, decile_column) in &columns.domains {
                let rank = domain_rank(row.get(*rank)?, IMD_LSOAS).map_err(|e| row.error(e))?;
                let decile = parse_decile(row.get(*decile_column)?).map_err(|e| row.error(e))?;
                out.field(&rank.to_string()).field(&decile.to_string());
            }
            out.end_row()
        })?;
        exactly(archive.path(), rows, IMD_LSOAS)
    }
}

/// A release must rank every LSOA of its nation, and no other.
fn exactly(path: &Path, rows: u64, expected: u32) -> Result<(), IngestError> {
    if rows == u64::from(expected) {
        Ok(())
    } else {
        Err(IngestError::Layout {
            file: path.display().to_string(),
            reason: format!("{rows} LSOAs, expected exactly {expected}"),
        })
    }
}

const WIMD_FILE: &str = "wimd-2025-index-and-domain-ranks-by-small-area.ods";
const WIMD_RANKS_SHEET: &str = "WIMD_2025_ranks";
const WIMD_DECILES_SHEET: &str = "Deciles_quintiles_quartiles";

/// One sheet's table: the row with `LSOA code` in its first cell is the
/// header, and every row after it with a code is data.
struct Sheet {
    name: &'static str,
    /// The header row's line (1-based), for errors.
    header_line: usize,
    headers: Vec<String>,
    rows: Vec<Vec<String>>,
}

impl Sheet {
    fn read(path: &Path, name: &'static str) -> Result<Self, IngestError> {
        let layout = |reason: String| IngestError::Layout {
            file: format!("{}: {name}", path.display()),
            reason,
        };
        let mut book: Ods<_> = open_workbook(path).map_err(|e: OdsError| layout(e.to_string()))?;
        let range = book
            .worksheet_range(name)
            .map_err(|e| layout(e.to_string()))?;
        let mut header = None;
        let mut rows = Vec::new();
        for (i, row) in range.rows().enumerate() {
            let cells: Vec<String> = row.iter().map(text).collect();
            if header.is_none() {
                if cells.first().is_some_and(|c| c == "LSOA code") {
                    header = Some((i + 1, cells));
                }
            } else if cells.first().is_some_and(|c| !c.is_empty()) {
                rows.push(cells);
            }
        }
        let (header_line, headers) =
            header.ok_or_else(|| layout("no `LSOA code` header row".to_owned()))?;
        Ok(Self {
            name,
            header_line,
            headers,
            rows,
        })
    }

    fn column(&self, name: &str) -> Result<usize, IngestError> {
        self.headers
            .iter()
            .position(|h| h.trim().eq_ignore_ascii_case(name))
            .ok_or_else(|| IngestError::Layout {
                file: self.name.to_owned(),
                reason: format!("no `{name}` column in {:?}", self.headers),
            })
    }

    /// Data row `i`'s error.
    fn error(&self, i: usize, reason: String) -> IngestError {
        IngestError::Row {
            file: self.name.to_owned(),
            line: (self.header_line + 1 + i) as u64,
            reason,
        }
    }
}

/// A cell as text: numbers as a spreadsheet shows them (`570`, `0.5`).
fn text(cell: &Data) -> String {
    match cell {
        Data::Empty => String::new(),
        Data::String(s) => s.trim().to_owned(),
        Data::Float(f) => f.to_string(),
        other => other.to_string(),
    }
}

/// The ranks and deciles sheets, checked.
struct WimdSheets {
    ranks: Sheet,
    deciles: Sheet,
}

fn wimd_sheets(archive: &Archive) -> Result<WimdSheets, IngestError> {
    let path = archive.path();
    let ranks = Sheet::read(path, WIMD_RANKS_SHEET)?;
    let deciles = Sheet::read(path, WIMD_DECILES_SHEET)?;
    ranks.column("LSOA name (Eng)")?;
    ranks.column("Local Authority name (Eng)")?;
    ranks.column("WIMD 2025")?;
    for (_, name) in WIMD_DOMAINS {
        ranks.column(name)?;
    }
    deciles.column("WIMD 2025 overall rank")?;
    deciles.column("WIMD 2025 overall decile")?;
    Ok(WimdSheets { ranks, deciles })
}

impl Dataset for Wimd {
    fn meta(&self) -> &'static DatasetMeta {
        &WIMD_META
    }

    fn table(&self) -> &'static TableSpec {
        &WIMD_TABLE
    }

    fn locator(&self) -> Locator {
        Locator::File {
            url: "https://www.gov.wales/sites/default/files/statistics-and-research/2025-11/\
                  wimd-2025-index-and-domain-ranks-by-small-area.ods",
            file_name: WIMD_FILE,
            size: Some(242_742),
            md5: Some("3c8deda9da30194d973abe048f4f82c8"),
        }
    }

    fn inspect(&self, archive: &mut Archive) -> Result<Release, IngestError> {
        wimd_sheets(archive)?;
        Ok(Release {
            version: "2025-11".to_owned(),
            attribution: ATTRIBUTION_WIMD.to_owned(),
        })
    }

    fn write_rows(&self, archive: &mut Archive, out: &mut RowWriter) -> Result<(), IngestError> {
        let WimdSheets { ranks, deciles } = wimd_sheets(archive)?;
        let (name, district, overall) = (
            ranks.column("LSOA name (Eng)")?,
            ranks.column("Local Authority name (Eng)")?,
            ranks.column("WIMD 2025")?,
        );
        let domains: Vec<usize> = WIMD_DOMAINS
            .iter()
            .map(|(_, header)| ranks.column(header))
            .collect::<Result<_, _>>()?;

        // Each LSOA's decile, checked against the rank beside it.
        let (rank_column, decile_column) = (
            deciles.column("WIMD 2025 overall rank")?,
            deciles.column("WIMD 2025 overall decile")?,
        );
        let mut decile_of = std::collections::HashMap::new();
        for (i, row) in deciles.rows.iter().enumerate() {
            let cell = |c: usize| row.get(c).map_or("", String::as_str);
            let code = lsoa_code(cell(0), b'W').map_err(|e| deciles.error(i, e))?;
            let rank = whole(cell(rank_column));
            let decile = parse_decile(cell(decile_column)).map_err(|e| deciles.error(i, e))?;
            if decile_of.insert(code.to_owned(), (rank, decile)).is_some() {
                return Err(deciles.error(i, format!("{code} appears twice")));
            }
        }

        let mut seen = Ranks::new(WIMD_LSOAS);
        for (i, row) in ranks.rows.iter().enumerate() {
            let cell = |c: usize| row.get(c).map_or("", String::as_str);
            let code = lsoa_code(cell(0), b'W').map_err(|e| ranks.error(i, e))?;
            let rank = seen.take(cell(overall)).map_err(|e| ranks.error(i, e))?;
            let decile = match decile_of.get(code) {
                Some((Some(r), decile)) if *r == rank => *decile,
                Some(_) => {
                    return Err(ranks.error(i, format!("{code}'s deciles sheet has another rank")));
                }
                None => return Err(ranks.error(i, format!("{code} has no decile"))),
            };
            out.field(code)
                .field(cell(name))
                .field(cell(district))
                .field(&rank.to_string())
                .field(&decile.to_string());
            for column in &domains {
                let rank = domain_rank(cell(*column), WIMD_LSOAS).map_err(|e| ranks.error(i, e))?;
                out.field(&rank.to_string());
            }
            out.end_row()?;
        }
        exactly(archive.path(), ranks.rows.len() as u64, WIMD_LSOAS)?;
        exactly(archive.path(), decile_of.len() as u64, WIMD_LSOAS)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ranks_run_from_one_to_n_once_each() {
        let mut ranks = Ranks::new(3);
        assert_eq!(ranks.take("2"), Ok(2));
        assert_eq!(ranks.take("1.0"), Ok(1));
        assert!(ranks.take("2").unwrap_err().contains("twice"));
        assert!(ranks.take("0").is_err());
        assert!(ranks.take("4").is_err());
        assert!(ranks.take("2.5").is_err());
        assert!(ranks.take("").is_err());
    }

    #[test]
    fn domain_ranks_may_tie_but_stay_in_range() {
        assert_eq!(domain_rank("1592", 1917), Ok(1592));
        assert_eq!(domain_rank("1592.0", 1917), Ok(1592));
        assert!(domain_rank("0", 1917).is_err());
        assert!(domain_rank("1918", 1917).is_err());
    }

    #[test]
    fn deciles_are_one_to_ten() {
        assert_eq!(parse_decile("10"), Ok(10));
        assert!(parse_decile("0").is_err());
        assert!(parse_decile("11").is_err());
    }

    #[test]
    fn lsoa_codes_belong_to_their_nation() {
        assert_eq!(lsoa_code("E01000001", b'E'), Ok("E01000001"));
        assert!(lsoa_code("W01000001", b'E').is_err());
        assert!(lsoa_code("E02000001", b'E').is_err());
        assert!(lsoa_code("E0100001", b'E').is_err());
        assert_eq!(lsoa_code("W01000003", b'W'), Ok("W01000003"));
    }
}
