//! data.police.uk's monthly archive: the street-level crimes of the latest
//! [`MONTHS`] months, as points, and the neighbourhood (LSOA) baselines
//! computed from them.
//!
//! # The archive
//!
//! `https://data.police.uk/data/archive/latest.zip` redirects to the month's
//! file on S3 (`…/archive/2026-10.zip`, about 1.7 GB), whose
//! `x-amz-meta-md5` header gives its MD5. It holds the last 36 months, one
//! directory per month, with three CSV files per force:
//! `2026-10/2026-10-avon-and-somerset-street.csv`, `…-outcomes.csv` and
//! `…-stop-and-search.csv`. Only the street files are read: they are the same
//! records the API's `crimes-street` answers with.
//!
//! A force that did not publish a month has no file for it. Greater
//! Manchester Police has none at all, British Transport Police none since
//! January 2025, and the latest month often lacks a force or two that have
//! not published it yet. So no month is assumed complete:
//!
//! # Tables
//!
//! - `police_crimes`: one row per crime, with its month, force (the file's),
//!   category (the API's slug), last outcome, LSOA21, district (the LSOA
//!   name's) and point. Rows without a location keep a NULL point.
//! - `police_area_months`: crimes per territorial force, district and month,
//!   and whether that month looks complete: a month with fewer than two
//!   thirds of the area's upper-quartile month (or none at all) is a gap. An
//!   area too small to judge (an upper quartile under [`MIN_AREA_MONTH`]) is
//!   never complete. That is mostly another force's few crimes placed in a
//!   district it does not police, and it matters: Greater Manchester Police
//!   publishes nothing, so Manchester's LSOAs appear only through a handful
//!   of other forces' crimes, and ranked on those they would look like the
//!   safest in the country.
//! - `police_lsoa_crime`: per English and Welsh LSOA, its crimes in the
//!   latest 12 months and the 12 before (territorial forces only; British
//!   Transport Police's railway crimes are left out because it stopped
//!   publishing), the gap months of its home area (the force and district
//!   with most of its crimes) in each window, and, for an LSOA with no gap in
//!   the latest 12 months, its national percentile among those that have
//!   none. `top_decile_from` is the count at which an LSOA is in the top
//!   decile of those, which a gappy LSOA's count (a lower bound) can still
//!   reach.
//!
//!   Only the home area's gaps count. Another force's crimes in the LSOA (a
//!   border, a motorway) are added to its total but not judged: they are few,
//!   so judged as an area of their own every month would be a gap and every
//!   border LSOA would go unranked. A month that other force left out is
//!   therefore not seen.

use std::collections::BTreeMap;
use std::fmt::Write as _;

use crate::archive::{Archive, Row};
use crate::dataset::Dataset;
use crate::{
    DatasetMeta, DerivedSpec, IndexSpec, IngestError, Locator, Release, RowWriter, TableSpec,
};

/// The police archive dataset.
pub struct PoliceArchive;

/// How many months are loaded: the latest 12 for the baseline, and the 12
/// before them for the trend.
pub const MONTHS: usize = 24;

/// An area whose upper-quartile month has fewer crimes than this is too small
/// for a gap to be told from a quiet month, so its LSOAs are never ranked.
pub const MIN_AREA_MONTH: u32 = 30;

const META: DatasetMeta = DatasetMeta {
    name: "police-archive",
    licence: "Open Government Licence v3.0",
};

const TABLE: TableSpec = TableSpec {
    name: "police_crimes",
    columns: "month date NOT NULL, force text NOT NULL, category text NOT NULL, \
              outcome text, lsoa21 text, district text, geog geography(Point, 4326)",
    copy_columns: "month, force, category, outcome, lsoa21, district, geog",
    primary_key: None,
    indexes: &[IndexSpec {
        suffix: "geog_idx",
        definition: "USING gist (geog)",
    }],
    // A release normally holds about as many crimes as the last; losing a
    // tenth means a missing force or a broken file.
    min_row_percent: Some(90),
};

const DERIVED: &[DerivedSpec] = &[
    DerivedSpec {
        name: "police_area_months",
        select: "WITH latest AS (SELECT max(month) AS m FROM {police_crimes}), \
                 months AS (SELECT generate_series(m - interval '23 months', m, interval '1 month')::date AS month FROM latest), \
                 territorial AS (SELECT * FROM {police_crimes} WHERE force <> 'btp' AND district IS NOT NULL), \
                 areas AS (SELECT DISTINCT force, district FROM territorial), \
                 counts AS (SELECT force, district, month, count(*)::int AS crimes FROM territorial GROUP BY 1, 2, 3), \
                 grid AS (SELECT a.force, a.district, m.month, coalesce(c.crimes, 0) AS crimes \
                          FROM areas a CROSS JOIN months m \
                          LEFT JOIN counts c ON c.force = a.force AND c.district = a.district AND c.month = m.month), \
                 typical AS (SELECT force, district, \
                                    percentile_cont(0.75) WITHIN GROUP (ORDER BY crimes) AS upper_quartile \
                             FROM grid GROUP BY 1, 2) \
                 SELECT g.force, g.district, g.month, g.crimes, t.upper_quartile::real AS upper_quartile, \
                        t.upper_quartile >= 30 AND 3 * g.crimes >= 2 * t.upper_quartile AS complete \
                 FROM grid g JOIN typical t USING (force, district)",
        primary_key: Some("force, district, month"),
        indexes: &[],
    },
    DerivedSpec {
        name: "police_lsoa_crime",
        select: "WITH latest AS (SELECT max(month) AS m FROM {police_crimes}), \
                 territorial AS ( \
                     SELECT c.lsoa21, c.force, c.district, \
                            count(*) FILTER (WHERE c.month > l.m - interval '12 months')::int AS recent, \
                            count(*) FILTER (WHERE c.month <= l.m - interval '12 months')::int AS previous \
                     FROM {police_crimes} c CROSS JOIN latest l \
                     WHERE c.lsoa21 ~ '^[EW]01[0-9]{6}$' AND c.district IS NOT NULL AND c.force <> 'btp' \
                     GROUP BY 1, 2, 3), \
                 home AS (SELECT DISTINCT ON (lsoa21) lsoa21, force, district FROM territorial \
                          ORDER BY lsoa21, recent + previous DESC, force, district), \
                 totals AS (SELECT lsoa21, sum(recent)::int AS recent, sum(previous)::int AS previous \
                            FROM territorial GROUP BY 1), \
                 gaps AS ( \
                     SELECT h.lsoa21, \
                            coalesce(array_agg(a.month ORDER BY a.month) \
                                FILTER (WHERE NOT a.complete AND a.month > l.m - interval '12 months'), '{}') AS recent_gaps, \
                            coalesce(array_agg(a.month ORDER BY a.month) \
                                FILTER (WHERE NOT a.complete AND a.month <= l.m - interval '12 months'), '{}') AS previous_gaps \
                     FROM home h CROSS JOIN latest l \
                     JOIN {police_area_months} a ON a.force = h.force AND a.district = h.district \
                     GROUP BY h.lsoa21), \
                 base AS (SELECT t.lsoa21, h.force, h.district, t.recent, t.previous, g.recent_gaps, g.previous_gaps \
                          FROM totals t JOIN home h USING (lsoa21) JOIN gaps g USING (lsoa21)), \
                 ranked AS (SELECT lsoa21, rank() OVER (ORDER BY recent) - 1 AS below \
                            FROM base WHERE cardinality(recent_gaps) = 0), \
                 n AS (SELECT count(*) AS compared FROM ranked), \
                 threshold AS (SELECT min(b.recent) AS top_decile_from \
                               FROM base b JOIN ranked r USING (lsoa21) CROSS JOIN n \
                               WHERE r.below * 10 >= n.compared * 9) \
                 SELECT b.lsoa21, b.force, b.district, b.recent, b.previous, b.recent_gaps, b.previous_gaps, \
                        (l.m - interval '11 months')::date AS recent_from, l.m AS recent_to, \
                        (100 * r.below / n.compared)::int AS percentile, \
                        n.compared::int AS compared, t.top_decile_from \
                 FROM base b CROSS JOIN latest l CROSS JOIN n CROSS JOIN threshold t \
                 LEFT JOIN ranked r USING (lsoa21)",
        primary_key: Some("lsoa21"),
        indexes: &[],
    },
];

/// A street file's name, `2026-10/2026-10-avon-and-somerset-street.csv`, as
/// its month (`2026-10`) and force (`avon-and-somerset`).
fn street_file(name: &str) -> Option<(&str, &str)> {
    let (month, file) = name.split_once('/')?;
    let force = file
        .strip_prefix(month)?
        .strip_prefix('-')?
        .strip_suffix("-street.csv")?;
    let valid_month = month.len() == 7
        && month.as_bytes()[4] == b'-'
        && month
            .bytes()
            .enumerate()
            .all(|(i, b)| i == 4 || b.is_ascii_digit());
    let valid_force =
        !force.is_empty() && force.bytes().all(|b| b.is_ascii_lowercase() || b == b'-');
    (valid_month && valid_force).then_some((month, force))
}

/// The month after `month` (`YYYY-MM`).
fn next_month(month: &str) -> String {
    let year: u32 = month[..4].parse().unwrap_or(0);
    let number: u32 = month[5..].parse().unwrap_or(0);
    if number >= 12 {
        format!("{:04}-01", year + 1)
    } else {
        format!("{year:04}-{:02}", number + 1)
    }
}

/// The street files of the latest [`MONTHS`] months, sorted, and the latest
/// month. Every one of those months must have at least one street file.
fn street_files(archive: &Archive) -> Result<(Vec<(String, String)>, String), IngestError> {
    let layout = |reason: String| IngestError::Layout {
        file: archive.path().display().to_string(),
        reason,
    };
    let mut by_month: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for name in archive.file_names()? {
        if let Some((month, force)) = street_file(&name) {
            by_month
                .entry(month.to_owned())
                .or_default()
                .push(force.to_owned());
        } else if name.ends_with("-street.csv") {
            return Err(layout(format!("unexpected street file name `{name}`")));
        }
    }
    let latest = by_month
        .keys()
        .next_back()
        .cloned()
        .ok_or_else(|| layout("no <month>/<month>-<force>-street.csv files".to_owned()))?;
    let window: Vec<&String> = by_month.keys().rev().take(MONTHS).collect();
    let first = window.last().map_or_else(String::new, |m| (*m).clone());
    // The window's months must run on from one another, with none missing.
    let mut expected = first.clone();
    for month in window.iter().rev() {
        if **month != expected {
            return Err(layout(format!(
                "no street files for {expected}; {MONTHS} consecutive months are needed"
            )));
        }
        expected = next_month(month);
    }
    if window.len() < MONTHS {
        return Err(layout(format!(
            "{} months of street files, {MONTHS} are needed",
            window.len()
        )));
    }
    let mut files = Vec::new();
    for (month, forces) in by_month.range(first..) {
        for force in forces {
            files.push((month.clone(), force.clone()));
        }
    }
    files.sort();
    Ok((files, latest))
}

fn path_of(month: &str, force: &str) -> String {
    format!("{month}/{month}-{force}-street.csv")
}

/// The columns read from a street file.
struct Columns {
    month: usize,
    longitude: usize,
    latitude: usize,
    lsoa_code: usize,
    lsoa_name: usize,
    crime_type: usize,
    outcome: usize,
}

fn columns(archive: &mut Archive, file: &str) -> Result<Columns, IngestError> {
    let csv = archive.csv(file)?;
    Ok(Columns {
        month: csv.column("Month")?,
        longitude: csv.column("Longitude")?,
        latitude: csv.column("Latitude")?,
        lsoa_code: csv.column("LSOA code")?,
        lsoa_name: csv.column("LSOA name")?,
        crime_type: csv.column("Crime type")?,
        outcome: csv.column("Last outcome category")?,
    })
}

impl Dataset for PoliceArchive {
    fn meta(&self) -> &'static DatasetMeta {
        &META
    }

    fn table(&self) -> &'static TableSpec {
        &TABLE
    }

    fn locator(&self) -> Locator {
        Locator::Latest {
            url: "https://data.police.uk/data/archive/latest.zip",
            md5_header: Some("x-amz-meta-md5"),
        }
    }

    fn inspect(&self, archive: &mut Archive) -> Result<Release, IngestError> {
        let (files, latest) = street_files(archive)?;
        for (month, force) in &files {
            columns(archive, &path_of(month, force))?;
        }
        Ok(Release {
            version: latest,
            attribution: "Contains public sector information from data.police.uk licensed under \
                          the Open Government Licence v3.0."
                .to_owned(),
        })
    }

    fn write_rows(&self, archive: &mut Archive, out: &mut RowWriter) -> Result<(), IngestError> {
        let (files, _) = street_files(archive)?;
        let mut day = String::new();
        let mut point = String::new();
        let mut crimes: BTreeMap<&str, u64> = BTreeMap::new();
        for (month, force) in &files {
            let file = path_of(month, force);
            let columns = columns(archive, &file)?;
            day.clear();
            write!(day, "{month}-01").expect("writing to a String");
            *crimes.entry(month).or_default() += archive.csv(&file)?.for_each_row(|row| {
                let found = row.get(columns.month)?;
                if found != month {
                    return Err(row.error(format!("a crime from {found} in the {month} file")));
                }
                let category = category(row.get(columns.crime_type)?);
                let outcome = Some(row.get(columns.outcome)?).filter(|o| !o.is_empty());
                let lsoa21 = lsoa21(row, row.get(columns.lsoa_code)?)?;
                let district = district(row.get(columns.lsoa_name)?);
                let has_point = location(
                    row,
                    row.get(columns.longitude)?,
                    row.get(columns.latitude)?,
                    &mut point,
                )?;
                out.field(&day)
                    .field(force)
                    .field(&category)
                    .optional(outcome)
                    .optional(lsoa21)
                    .optional(district)
                    .optional(has_point.then_some(point.as_str()))
                    .end_row()
            })?;
        }
        // The window is read back from the crimes' months, so a month with
        // none would silently move it.
        if let Some((month, _)) = crimes.iter().find(|(_, n)| **n == 0) {
            return Err(IngestError::Layout {
                file: archive.path().display().to_string(),
                reason: format!("no street crimes at all for {month}"),
            });
        }
        Ok(())
    }

    fn derived(&self) -> &'static [DerivedSpec] {
        DERIVED
    }
}

/// The API's slug for a street file's "Crime type", so that crimes from the
/// archive and the API are counted alike. A type added since is slugged the
/// same way the API slugs most (`Bicycle theft` → `bicycle-theft`).
pub fn category(label: &str) -> String {
    match label {
        "Violence and sexual offences" => "violent-crime".to_owned(),
        "Criminal damage and arson" => "criminal-damage-arson".to_owned(),
        other => other
            .to_ascii_lowercase()
            .split(|c: char| !c.is_ascii_alphanumeric())
            .filter(|word| !word.is_empty())
            .collect::<Vec<_>>()
            .join("-"),
    }
}

/// `LSOA code`: a 2021 GSS code (`E01014399`), or `None` where the street
/// file has none (Northern Ireland's, and crimes without a location).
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
        Err(row.error(format!("LSOA code `{value}` is not a GSS code")))
    }
}

/// The district an LSOA name gives: `Bath and North East Somerset` for
/// `Bath and North East Somerset 001A`.
fn district(lsoa_name: &str) -> Option<&str> {
    let (district, code) = lsoa_name.rsplit_once(' ')?;
    let is_code = code.len() == 4
        && code[..3].bytes().all(|b| b.is_ascii_digit())
        && code.as_bytes()[3].is_ascii_uppercase();
    (is_code && !district.is_empty()).then_some(district)
}

/// Writes the point as EWKT into `out`, or returns `false` when the crime has
/// no location (both fields empty).
fn location(
    row: Row<'_>,
    longitude: &str,
    latitude: &str,
    out: &mut String,
) -> Result<bool, IngestError> {
    if longitude.is_empty() && latitude.is_empty() {
        return Ok(false);
    }
    let parse = |value: &str| value.parse::<f64>().ok().filter(|v| v.is_finite());
    let (Some(lon), Some(lat)) = (parse(longitude), parse(latitude)) else {
        return Err(row.error(format!(
            "location `{longitude}`, `{latitude}` is not a longitude and latitude"
        )));
    };
    // The United Kingdom, generously.
    if !(-11.0..=3.0).contains(&lon) || !(49.0..=61.5).contains(&lat) {
        return Err(row.error(format!("location {lon}, {lat} is outside the UK")));
    }
    out.clear();
    // The text as published, so the point is exactly the API's.
    write!(out, "SRID=4326;POINT({longitude} {latitude})").expect("writing to a String");
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn street_file_names_give_month_and_force() {
        assert_eq!(
            street_file("2026-10/2026-10-avon-and-somerset-street.csv"),
            Some(("2026-10", "avon-and-somerset"))
        );
        assert_eq!(
            street_file("2026-10/2026-10-btp-street.csv"),
            Some(("2026-10", "btp"))
        );
        for other in [
            "2026-10/2026-10-avon-and-somerset-outcomes.csv",
            "2026-10/2026-09-kent-street.csv",
            "2026-10/2026-10--street.csv",
            "2026-1/2026-1-kent-street.csv",
            "2026-10/2026-10-Kent-street.csv",
            "2026-10-kent-street.csv",
        ] {
            assert_eq!(street_file(other), None, "{other}");
        }
    }

    #[test]
    fn the_small_area_rule_matches_its_constant() {
        assert!(
            DERIVED[0]
                .select
                .contains(&format!("upper_quartile >= {MIN_AREA_MONTH} ")),
            "police_area_months must use MIN_AREA_MONTH"
        );
    }

    #[test]
    fn months_step_over_the_year() {
        assert_eq!(next_month("2025-12"), "2026-01");
        assert_eq!(next_month("2026-09"), "2026-10");
    }

    #[test]
    fn crime_types_become_the_api_slugs() {
        for (label, slug) in [
            ("Anti-social behaviour", "anti-social-behaviour"),
            ("Bicycle theft", "bicycle-theft"),
            ("Burglary", "burglary"),
            ("Criminal damage and arson", "criminal-damage-arson"),
            ("Drugs", "drugs"),
            ("Other theft", "other-theft"),
            ("Possession of weapons", "possession-of-weapons"),
            ("Public order", "public-order"),
            ("Robbery", "robbery"),
            ("Shoplifting", "shoplifting"),
            ("Theft from the person", "theft-from-the-person"),
            ("Vehicle crime", "vehicle-crime"),
            ("Violence and sexual offences", "violent-crime"),
            ("Other crime", "other-crime"),
        ] {
            assert_eq!(category(label), slug);
        }
    }

    #[test]
    fn districts_come_from_lsoa_names() {
        assert_eq!(
            district("Bath and North East Somerset 001A"),
            Some("Bath and North East Somerset")
        );
        assert_eq!(district("Tewkesbury 002D"), Some("Tewkesbury"));
        assert_eq!(district(""), None);
        assert_eq!(district("Tewkesbury"), None);
        assert_eq!(district("Tewkesbury 02D"), None);
    }
}
