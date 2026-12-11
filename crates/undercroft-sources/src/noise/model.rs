//! The WCS answer for a window of the noise raster, and what a point's
//! neighbourhood in it says.
//!
//! The service is a `GeoServer` WCS 2.0.1. Asked for a small window in British
//! National Grid metres it returns a GML `RectifiedGridCoverage`: the window's
//! cells, as modelled Lden in decibels, row by row from the north-west. Three
//! kinds of cell occur (verified 2026-12-11, see `docs/SOURCES.md`):
//!
//! - a level, from the model's 40 dB cutoff upwards (`40.0` … about `85.0`);
//! - `0.0`: no level modelled here. It means "below the cutoff, or no source
//!   near enough to model", never 0 dB and never proof of quiet;
//! - the declared nil value (`-96.0`): outside the mapped area (Wales,
//!   Scotland, the sea).
//!
//! The GML is read with a handful of exact element lookups, not an XML
//! parser: its shape is fixed by the service. A document that lacks any of
//! them, or whose grid does not add up, is a decode error, never a reading.

use std::cmp::Ordering;

use serde::{Deserialize, Serialize};

/// The most a cell's level may be before the answer is not believed, in dB.
/// Road noise beside a motorway is about 80; nothing is near this.
const MAX_CREDIBLE_DB: f64 = 150.0;

/// Half a cell's side is added to a point's reach so a cell the point's circle
/// merely touches counts.
const HALF: f64 = 0.5;

/// What went wrong reading the coverage.
#[derive(Debug, thiserror::Error, PartialEq)]
pub enum ModelError {
    #[error("the answer is not a WCS grid coverage")]
    NotACoverage,
    #[error("the coverage lacks <{0}>")]
    Missing(&'static str),
    #[error("the coverage's <{0}> could not be read: {1:?}")]
    Unreadable(&'static str, String),
    #[error("the coverage's grid is not north-up with square cells")]
    OddGrid,
    #[error("the coverage holds {found} cells but its limits say {expected}")]
    CellCount { expected: usize, found: usize },
    #[error("the coverage holds an impossible level of {0} dB")]
    Implausible(f64),
    #[error(
        "the coverage's cells {have:?} do not span the {wanted:?} asked for (east and north \
         index ranges)"
    )]
    Clipped {
        have: [(i64, i64); 2],
        wanted: [(i64, i64); 2],
    },
}

/// A window of the raster.
#[derive(Debug, Clone, PartialEq)]
pub struct Grid {
    /// British National Grid metres of the centre of cell (0, 0) of the
    /// service's whole raster.
    origin: (f64, f64),
    /// A cell's side in metres.
    step: f64,
    /// The window's first cell, as raster indices (`i` east, `j` south).
    low: (i64, i64),
    columns: usize,
    rows: usize,
    /// Row by row from the north-west.
    values: Vec<f64>,
    /// The value that means "no data here".
    nil: Option<f64>,
}

/// What one cell holds.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Cell {
    Level(f64),
    /// No level modelled: below the cutoff, or no source in range.
    NoLevel,
    /// Outside the mapped area.
    Nil,
}

/// What a point's neighbourhood in the raster says about one transport
/// mode. This is what is cached.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub enum Outcome {
    /// At least one cell near the point holds a modelled level.
    Level {
        /// The highest level among the cells within reach, to 0.1 dB.
        max_db: f64,
        /// How far the nearest edge of that cell is from the point, in
        /// metres: 0 when the point is in it.
        distance_metres: f64,
        /// The level of the cell the point is in, if it has one.
        at_point_db: Option<f64>,
    },
    /// The point's own cell holds no modelled level, and nor does any other
    /// within reach: below the cutoff or no source in range. Not proof of
    /// quiet.
    NoModelledLevel {
        /// Some cell within reach is outside the mapped area (nil): the
        /// area read is only partly covered, as at the border with Wales or
        /// on the coast.
        partly_unmapped: bool,
    },
    /// The point is outside the mapped area: there is no answer.
    NoCoverage,
}

/// The text of every `<tag …>…</tag>` in `xml`, in order. The tag's name
/// must end where given: `<gml:low>` is not `<gml:lowerCorner>`.
fn all_between<'a>(xml: &'a str, tag: &'static str) -> Vec<&'a str> {
    let (open, close) = (format!("<{tag}"), format!("</{tag}>"));
    let mut found = Vec::new();
    let mut rest = xml;
    while let Some(at) = rest.find(&open) {
        let tail = &rest[at + open.len()..];
        let Some(end_of_open) = tail.find('>') else {
            break;
        };
        let named = tail.starts_with(['>', ' ', '\n', '\t']);
        let body = &tail[end_of_open + 1..];
        // Another element whose name starts the same, or `<tag/>`, which
        // holds nothing and has no closing tag to find.
        if !named || tail[..end_of_open].ends_with('/') {
            rest = body;
            continue;
        }
        let Some(end) = body.find(&close) else { break };
        found.push(&body[..end]);
        rest = &body[end + close.len()..];
    }
    found
}

fn between<'a>(xml: &'a str, tag: &'static str) -> Option<&'a str> {
    all_between(xml, tag).into_iter().next()
}

fn numbers<const N: usize>(tag: &'static str, text: &str) -> Result<[f64; N], ModelError> {
    let unreadable = || ModelError::Unreadable(tag, text.trim().to_owned());
    let parts: Vec<f64> = text
        .split_whitespace()
        .map(|part| part.parse::<f64>().map_err(|_| unreadable()))
        .collect::<Result<_, _>>()?;
    parts.try_into().map_err(|_| unreadable())
}

fn indices(tag: &'static str, text: &str) -> Result<(i64, i64), ModelError> {
    let unreadable = || ModelError::Unreadable(tag, text.trim().to_owned());
    let mut parts = text.split_whitespace().map(str::parse::<i64>);
    match (parts.next(), parts.next(), parts.next()) {
        (Some(Ok(i)), Some(Ok(j)), None) => Ok((i, j)),
        _ => Err(unreadable()),
    }
}

impl Grid {
    /// Reads a WCS 2.0.1 `application/gml+xml` coverage.
    #[allow(clippy::cast_precision_loss, clippy::float_cmp)]
    pub fn parse(xml: &str) -> Result<Self, ModelError> {
        if !xml.contains("RectifiedGridCoverage") {
            return Err(ModelError::NotACoverage);
        }
        let low = indices(
            "gml:low",
            between(xml, "gml:low").ok_or(ModelError::Missing("gml:low"))?,
        )?;
        let high = indices(
            "gml:high",
            between(xml, "gml:high").ok_or(ModelError::Missing("gml:high"))?,
        )?;
        let origin = numbers::<2>(
            "gml:pos",
            between(xml, "gml:pos").ok_or(ModelError::Missing("gml:pos"))?,
        )?;
        let vectors = all_between(xml, "gml:offsetVector");
        let [east, south] = vectors[..] else {
            return Err(ModelError::Missing("gml:offsetVector"));
        };
        let east = numbers::<2>("gml:offsetVector", east)?;
        let south = numbers::<2>("gml:offsetVector", south)?;
        // North-up with square cells: one vector east, one the same length
        // south. Anything else would put cells where this does not look.
        let step = east[0];
        if step <= 0.0 || east[1] != 0.0 || south[0] != 0.0 || south[1] != -step {
            return Err(ModelError::OddGrid);
        }
        let nil = match all_between(xml, "swe:nilValue").first() {
            Some(text) => Some(numbers::<1>("swe:nilValue", text)?[0]),
            None => None,
        };

        let columns = usize::try_from(high.0 - low.0 + 1).map_err(|_| ModelError::OddGrid)?;
        let rows = usize::try_from(high.1 - low.1 + 1).map_err(|_| ModelError::OddGrid)?;
        let tuples = between(xml, "tupleList").ok_or(ModelError::Missing("tupleList"))?;
        let values: Vec<f64> = tuples
            .split_whitespace()
            .map(|v| {
                v.parse::<f64>()
                    .ok()
                    .filter(|v| v.is_finite())
                    .ok_or_else(|| ModelError::Unreadable("tupleList", v.to_owned()))
            })
            .collect::<Result<_, _>>()?;
        if columns == 0 || rows == 0 || values.len() != columns * rows {
            return Err(ModelError::CellCount {
                expected: columns * rows,
                found: values.len(),
            });
        }
        let grid = Self {
            origin: (origin[0], origin[1]),
            step,
            low,
            columns,
            rows,
            values,
            nil,
        };
        // Check every cell now, so a bad one cannot be read as "no noise".
        for &value in &grid.values {
            match grid.cell_value(value) {
                Cell::Level(db) if db > MAX_CREDIBLE_DB => {
                    return Err(ModelError::Implausible(db));
                }
                _ => {}
            }
            if value < 0.0 && grid.nil != Some(value) {
                return Err(ModelError::Implausible(value));
            }
        }
        Ok(grid)
    }

    /// Checks that the window holds every cell whose centre lies strictly
    /// inside the one asked for (east and north in metres: low, high). A
    /// grid the service clipped or cut short would otherwise be read as the
    /// whole neighbourhood, and a loud cell outside it never looked at.
    ///
    /// Cells whose centres lie exactly on the window's edge are left out of
    /// what is required: the service's handling of them is not specified.
    #[allow(clippy::cast_possible_truncation, clippy::cast_possible_wrap)]
    pub fn check_covers(&self, east: (f64, f64), north: (f64, f64)) -> Result<(), ModelError> {
        // Centre of cell (i, j) is (origin.0 + i * step, origin.1 - j * step).
        let first = |low: f64, origin: f64| ((low - origin) / self.step).floor() as i64 + 1;
        let last = |high: f64, origin: f64| ((high - origin) / self.step).ceil() as i64 - 1;
        let columns = (first(east.0, self.origin.0), last(east.1, self.origin.0));
        // Northing falls as `j` rises.
        let rows = (
            first(-north.1, -self.origin.1),
            last(-north.0, -self.origin.1),
        );
        let have_columns = (self.low.0, self.low.0 + self.columns as i64 - 1);
        let have_rows = (self.low.1, self.low.1 + self.rows as i64 - 1);
        if columns.0 > columns.1
            || rows.0 > rows.1
            || have_columns.0 > columns.0
            || have_columns.1 < columns.1
            || have_rows.0 > rows.0
            || have_rows.1 < rows.1
        {
            return Err(ModelError::Clipped {
                have: [have_columns, have_rows],
                wanted: [columns, rows],
            });
        }
        Ok(())
    }

    fn cell_value(&self, value: f64) -> Cell {
        if self.nil == Some(value) {
            Cell::Nil
        } else if value > 0.0 {
            Cell::Level(value)
        } else {
            Cell::NoLevel
        }
    }

    /// The window's cells with their centre, in British National Grid metres.
    #[allow(clippy::cast_precision_loss, clippy::cast_possible_wrap)]
    fn cells(&self) -> impl Iterator<Item = ((f64, f64), Cell)> + '_ {
        self.values.iter().enumerate().map(move |(n, &value)| {
            let (column, row) = ((n % self.columns) as i64, (n / self.columns) as i64);
            let (i, j) = (self.low.0 + column, self.low.1 + row);
            let centre = (
                self.origin.0 + i as f64 * self.step,
                self.origin.1 - j as f64 * self.step,
            );
            (centre, self.cell_value(value))
        })
    }

    /// What the cells within `reach` metres of the point say. A cell counts
    /// when any part of it is within `reach` of the point. The point's own
    /// cell decides between "no level modelled" and "no coverage": with no
    /// level anywhere, a point whose own cell is outside the mapped area (or
    /// missing from the window) has no answer.
    pub fn sample(&self, easting: f64, northing: f64, reach: f64) -> Outcome {
        let half = self.step * HALF;
        let mut loudest: Option<(f64, f64)> = None;
        let mut own = None;
        let mut at_point = None;
        let mut saw_nil = false;
        for ((cx, cy), cell) in self.cells() {
            let (dx, dy) = ((cx - easting).abs(), (cy - northing).abs());
            let distance = (dx - half).max(0.0).hypot((dy - half).max(0.0));
            if dx <= half && dy <= half {
                own = Some(cell);
                if let Cell::Level(db) = cell {
                    at_point = Some(round_tenth(db));
                }
            }
            if distance > reach {
                continue;
            }
            saw_nil |= cell == Cell::Nil;
            if let Cell::Level(db) = cell {
                let db = round_tenth(db);
                // The nearer of equally loud cells.
                let louder = |(best, at): (f64, f64)| match db.total_cmp(&best) {
                    Ordering::Greater => true,
                    Ordering::Equal => distance < at,
                    Ordering::Less => false,
                };
                if loudest.is_none_or(louder) {
                    loudest = Some((db, distance));
                }
            }
        }
        if let Some((max_db, distance)) = loudest {
            return Outcome::Level {
                max_db,
                distance_metres: round_tenth(distance),
                at_point_db: at_point,
            };
        }
        match own {
            Some(Cell::NoLevel) => Outcome::NoModelledLevel {
                partly_unmapped: saw_nil,
            },
            _ => Outcome::NoCoverage,
        }
    }
}

fn round_tenth(value: f64) -> f64 {
    (value * 10.0).round() / 10.0
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A real answer: 60 m around Westway, London (E 525800, N 181900),
    /// recorded 2026-12-11 from the road Lden layer.
    pub(crate) const WESTWAY: &str = include_str!("../../tests/noise/westway.gml");

    #[test]
    fn a_real_window_reads_cell_by_cell() {
        let grid = Grid::parse(WESTWAY).unwrap();
        assert_eq!((grid.columns, grid.rows), (6, 6));
        // The point's cell holds 60.18, as GetFeatureInfo says there.
        assert_eq!(
            grid.sample(525_800.0, 181_900.0, 0.0),
            Outcome::Level {
                max_db: 60.2,
                distance_metres: 0.0,
                at_point_db: Some(60.2),
            }
        );
    }

    #[test]
    fn a_grid_must_span_every_cell_centre_inside_the_window_asked_for() {
        // The recorded grid is 6×6 cells: centres 525780..525830 east and
        // 181870..181920 north.
        let grid = Grid::parse(WESTWAY).unwrap();
        let (east, north) = ((525_775.0, 525_835.0), (181_865.0, 181_925.0));
        grid.check_covers(east, north).unwrap();
        // A smaller window is covered too…
        grid.check_covers((525_795.0, 525_805.0), (181_895.0, 181_905.0))
            .unwrap();
        // …a wider one, or one shifted off an edge, is not.
        for (east, north) in [
            ((525_765.0, 525_835.0), (181_865.0, 181_925.0)),
            ((525_775.0, 525_845.0), (181_865.0, 181_925.0)),
            ((525_775.0, 525_835.0), (181_855.0, 181_925.0)),
            ((525_775.0, 525_835.0), (181_865.0, 181_935.0)),
        ] {
            assert!(
                matches!(
                    grid.check_covers(east, north),
                    Err(ModelError::Clipped { .. })
                ),
                "{east:?} {north:?}"
            );
        }
    }

    #[test]
    fn a_window_holding_no_cell_centre_is_not_covered_by_anything() {
        let grid = Grid::parse(WESTWAY).unwrap();
        assert!(matches!(
            grid.check_covers((525_801.0, 525_809.0), (181_901.0, 181_909.0)),
            Err(ModelError::Clipped { .. })
        ));
    }

    #[test]
    fn unmapped_cells_within_reach_of_a_quiet_point_are_remembered() {
        // A 2×2 grid (centres 318000/318010 east, 177000/176990 north) whose
        // own cell is 0 and whose neighbours are declared nil.
        let nil = include_str!("../../tests/noise/nil.gml");
        let grid =
            Grid::parse(&nil.replace("-96.0 -96.0 \n-96.0 -96.0 \n", "0.0 -96.0\n-96.0 -96.0"))
                .unwrap();
        assert_eq!(
            grid.sample(318_000.0, 177_000.0, 10.0),
            Outcome::NoModelledLevel {
                partly_unmapped: true
            }
        );
        // Out of reach, they are not part of what was read.
        assert_eq!(
            grid.sample(318_000.0, 177_000.0, 0.0),
            Outcome::NoModelledLevel {
                partly_unmapped: false
            }
        );
        // And a point that is itself unmapped has no coverage.
        assert_eq!(grid.sample(318_010.0, 177_000.0, 0.0), Outcome::NoCoverage);
    }

    #[test]
    fn the_loudest_cell_within_reach_is_found_with_its_distance() {
        let grid = Grid::parse(WESTWAY).unwrap();
        // The loudest cell in reach is 60.32, centred (525810, 181910): 10 m
        // east and 10 m north of the point.
        let Outcome::Level {
            max_db,
            distance_metres,
            at_point_db,
        } = grid.sample(525_800.0, 181_900.0, 30.0)
        else {
            panic!("a level is modelled here");
        };
        assert!((max_db - 60.3).abs() < 1e-9, "{max_db}");
        // Its nearest corner is 5 m east and 5 m north of the point.
        assert!((distance_metres - 7.1).abs() < 1e-9, "{distance_metres}");
        assert_eq!(at_point_db, Some(60.2));
    }

    #[test]
    fn a_small_reach_stays_inside_the_point_s_own_cell() {
        let grid = Grid::parse(WESTWAY).unwrap();
        // No reach: only the cell the point is in, here the one centred
        // (525810, 181900), which holds 58.46, not its louder neighbour.
        let Outcome::Level { max_db, .. } = grid.sample(525_805.5, 181_900.0, 0.0) else {
            panic!("a level is modelled here");
        };
        assert!((max_db - 58.5).abs() < 1e-9, "{max_db}");
    }

    fn coverage(low: &str, high: &str, nil: bool, tuples: &str) -> String {
        let nil = if nil {
            "<swe:nilValues><swe:NilValues><swe:nilValue reason=\"x\">-96.0</swe:nilValue>\
             </swe:NilValues></swe:nilValues>"
        } else {
            ""
        };
        format!(
            "<gml:RectifiedGridCoverage><gml:limits><gml:GridEnvelope><gml:low>{low}</gml:low>\
             <gml:high>{high}</gml:high></gml:GridEnvelope></gml:limits><gml:origin><gml:Point>\
             <gml:pos>82650.0 657600.0</gml:pos></gml:Point></gml:origin>\
             <gml:offsetVector srsName=\"x\">10.0 0.0</gml:offsetVector>\
             <gml:offsetVector srsName=\"x\">0.0 -10.0</gml:offsetVector>{nil}\
             <tupleList>{tuples}</tupleList></gml:RectifiedGridCoverage>"
        )
    }

    /// The raster index of the cell whose centre is (525800, 181900).
    const HERE: &str = "44315 47570";

    #[test]
    fn zero_is_no_modelled_level_and_nil_is_no_coverage() {
        let quiet = Grid::parse(&coverage(HERE, HERE, true, "0.0")).unwrap();
        assert_eq!(
            quiet.sample(525_800.0, 181_900.0, 10.0),
            Outcome::NoModelledLevel {
                partly_unmapped: false
            }
        );
        let outside = Grid::parse(&coverage(HERE, HERE, true, "-96.0")).unwrap();
        assert_eq!(
            outside.sample(525_800.0, 181_900.0, 10.0),
            Outcome::NoCoverage
        );
    }

    #[test]
    fn a_level_beside_the_point_is_found_even_when_its_own_cell_is_empty() {
        // Two cells wide: the point's cell empty, the one east of it 66.04.
        let grid = Grid::parse(&coverage(HERE, "44316 47570", true, "0.0 66.04")).unwrap();
        let Outcome::Level {
            max_db,
            distance_metres,
            at_point_db,
        } = grid.sample(525_800.0, 181_900.0, 10.0)
        else {
            panic!("the neighbour's level must count");
        };
        assert!((max_db - 66.0).abs() < 1e-9);
        // The neighbour's edge is 5 m from the point, at its cell's centre.
        assert!((distance_metres - 5.0).abs() < 1e-9, "{distance_metres}");
        assert_eq!(at_point_db, None);
        // Out of reach it is not counted.
        assert_eq!(
            grid.sample(525_796.0, 181_900.0, 1.0),
            Outcome::NoModelledLevel {
                partly_unmapped: false
            }
        );
    }

    #[test]
    fn a_point_outside_every_cell_is_no_coverage_not_quiet() {
        let grid = Grid::parse(&coverage(HERE, HERE, true, "0.0")).unwrap();
        assert_eq!(grid.sample(526_800.0, 181_900.0, 10.0), Outcome::NoCoverage);
    }

    #[test]
    fn a_grid_that_does_not_add_up_is_an_error_not_a_reading() {
        for (name, xml) in [
            (
                "html",
                "<html>You are making too many requests</html>".to_owned(),
            ),
            (
                "exception",
                "<ows:ExceptionReport><ows:Exception exceptionCode=\"NoSuchCoverage\"/>\
                 </ows:ExceptionReport>"
                    .to_owned(),
            ),
            ("short", coverage(HERE, "44316 47570", true, "0.0")),
            ("long", coverage(HERE, HERE, true, "0.0 0.0")),
            ("not a number", coverage(HERE, HERE, true, "loud")),
            ("negative", coverage(HERE, HERE, true, "-5.0")),
            ("absurd", coverage(HERE, HERE, true, "999.0")),
            (
                "no tuples",
                coverage(HERE, HERE, true, "").replace("<tupleList></tupleList>", ""),
            ),
            (
                "south-up",
                coverage(HERE, HERE, true, "0.0").replace("0.0 -10.0", "0.0 10.0"),
            ),
        ] {
            assert!(Grid::parse(&xml).is_err(), "{name} must not parse");
        }
    }

    #[test]
    fn a_negative_level_other_than_the_declared_nil_is_not_believed() {
        // No nil declared at all: -96 is then just an impossible value.
        assert!(Grid::parse(&coverage(HERE, HERE, false, "-96.0")).is_err());
    }
}
