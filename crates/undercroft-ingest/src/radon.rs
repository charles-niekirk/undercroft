//! The BGS/UKHSA Indicative Atlas of Radon for Great Britain: one record for
//! each 1 km square of the British National Grid, with the highest radon
//! class found within it.
//!
//! The release is the free ESRI shapefile download. Every polygon in it is a
//! 1,000 m square aligned to the grid (checked here, for every record), so
//! Undercroft keeps just the square's south-west corner in kilometres and its
//! class, and looks a point up by integer arithmetic, with no geometry.

use std::io::Read;

use time::{Date, macros::date};

use crate::archive::Archive;
use crate::dataset::Dataset;
use crate::{DatasetMeta, IngestError, Locator, Release, RowWriter, TableSpec};

/// The radon atlas.
pub struct Radon;

const META: DatasetMeta = DatasetMeta {
    name: "radon",
    licence: "Open Government Licence v3.0",
};

const TABLE: TableSpec = TableSpec {
    name: "radon_grid",
    columns: "easting_km integer NOT NULL, northing_km integer NOT NULL, \
              class_max smallint NOT NULL, tile text NOT NULL",
    copy_columns: "easting_km, northing_km, class_max, tile",
    primary_key: Some("easting_km, northing_km"),
    indexes: &[],
    // Squares only change when the atlas is remade, and then by a few.
    min_row_percent: Some(95),
};

/// The free shapefile download on the BGS Indicative Atlas of Radon page.
/// The file keeps its name across releases.
const URL: &str = "https://www.bgs.ac.uk/download/radon-potential-indicative-atlas-data-for-great-britain/?wpdmdl=11858";

/// The release is 7 MB zipped; this bounds a body that is not it.
const MAX_BYTES: u64 = 64 << 20;

/// The releases whose licence acknowledgement is known: the label in the
/// `VERSION` column, and the year BGS gives for the acknowledgement
/// (<https://www.bgs.ac.uk/bgs-intellectual-property-rights/open-government-licence-and-ukhsa-acknowledgement/>).
/// A release not listed here is refused, not guessed at, because its
/// acknowledgement would need checking.
const KNOWN_RELEASES: [KnownRelease; 1] = [KnownRelease {
    label: "Radon Indicative Atlas GB v3",
    year: "2022",
    released: date!(2022 - 12 - 01),
}];

struct KnownRelease {
    /// The `VERSION` column's text.
    label: &'static str,
    /// The year in BGS's acknowledgement.
    year: &'static str,
    /// When BGS released it (the atlas page: "GB v3, 1 December 2022").
    released: Date,
}

/// The acknowledgement BGS asks for with the atlas, for the release it gives
/// `year` for. The one place the wording lives.
fn attribution(year: &str) -> String {
    format!(
        "Contains British Geological Survey materials © UKRI {year}. \
         Radon Potential classification UK Health Security Agency © Crown copyright {year}"
    )
}

/// The acknowledgement for the newest release this build knows. It is what a
/// report credits, as the report does not know which release is loaded; a
/// newer release is refused at ingest until it is added here.
#[must_use]
pub fn radon_attribution() -> String {
    attribution(KNOWN_RELEASES[KNOWN_RELEASES.len() - 1].year)
}

/// When BGS released the atlas whose `datasets.version` is `version` (for
/// example `GB v3`), if it is one this build knows.
#[must_use]
pub fn radon_release_date(version: &str) -> Option<Date> {
    KNOWN_RELEASES
        .iter()
        .find(|known| known.label.strip_prefix("Radon Indicative Atlas ") == Some(version))
        .map(|known| known.released)
}

/// The OS grid's letters, without `I`, in order.
const GRID_LETTERS: &[u8; 25] = b"ABCDEFGHJKLMNOPQRSTUVWXYZ";

/// A 1 km square's side, in metres.
const SQUARE: i64 = 1000;

impl Dataset for Radon {
    fn meta(&self) -> &'static DatasetMeta {
        &META
    }

    fn table(&self) -> &'static TableSpec {
        &TABLE
    }

    fn locator(&self) -> Locator {
        Locator::Url {
            url: URL,
            file_name: "radon-indicative-atlas-gb.zip",
            max_size: MAX_BYTES,
        }
    }

    fn inspect(&self, archive: &mut Archive) -> Result<Release, IngestError> {
        let mut label: Option<String> = None;
        read_squares(archive, |square| {
            match &label {
                Some(seen) if *seen != square.version => {
                    return Err(layout(format!(
                        "two releases in one file: `{seen}` and `{}`",
                        square.version
                    )));
                }
                Some(_) => {}
                None => label = Some(square.version.to_owned()),
            }
            Ok(())
        })?;
        let label = label.ok_or_else(|| layout("no squares".to_owned()))?;
        let known = KNOWN_RELEASES
            .iter()
            .find(|known| known.label == label)
            .ok_or_else(|| {
                layout(format!(
                    "unknown release `{label}`; check BGS's licence acknowledgement for it \
                     before adding it to the known releases"
                ))
            })?;
        Ok(Release {
            version: label
                .strip_prefix("Radon Indicative Atlas ")
                .unwrap_or(&label)
                .to_owned(),
            attribution: attribution(known.year),
        })
    }

    fn write_rows(&self, archive: &mut Archive, out: &mut RowWriter) -> Result<(), IngestError> {
        read_squares(archive, |square| {
            out.field(&square.easting_km.to_string())
                .field(&square.northing_km.to_string())
                .field(&square.class_max.to_string())
                .field(square.tile)
                .end_row()
        })?;
        Ok(())
    }
}

fn layout(reason: String) -> IngestError {
    IngestError::Layout {
        file: "radon atlas".to_owned(),
        reason,
    }
}

/// One record of the atlas.
struct Square<'a> {
    easting_km: i32,
    northing_km: i32,
    class_max: i16,
    tile: &'a str,
    version: &'a str,
}

/// Calls `each` with every square of the shapefile in `archive`, after
/// checking that its `.dbf` and `.shp` agree record by record: the tile name
/// must be the square the polygon covers, and the polygon must be exactly
/// that square.
fn read_squares(
    archive: &mut Archive,
    mut each: impl FnMut(Square<'_>) -> Result<(), IngestError>,
) -> Result<u64, IngestError> {
    let (shp_name, dbf_name) = file_names(archive)?;
    // A zip entry borrows the archive, so read the small attribute table into
    // memory first, then stream the polygons.
    let mut dbf = Vec::new();
    archive
        .entry(&dbf_name)?
        .read_to_end(&mut dbf)
        .map_err(|error| layout(format!("{dbf_name}: {error}")))?;
    let mut shp = Shp::new(archive.entry(&shp_name)?, &shp_name)?;
    let table = Dbf::new(&dbf, &dbf_name)?;

    let mut count = 0;
    for index in 0..table.records {
        let (tile, class, version) = table.record(index)?;
        let (easting, northing) = shp
            .next_square()?
            .ok_or_else(|| layout(format!("{shp_name} has fewer records than {dbf_name}")))?;
        let (e_km, n_km) = tile_origin(tile)
            .ok_or_else(|| layout(format!("record {}: `{tile}` is not a 1 km tile", index + 1)))?;
        if (e_km, n_km) != (easting, northing) {
            return Err(layout(format!(
                "record {}: tile {tile} is not the square {easting},{northing} km its polygon covers",
                index + 1
            )));
        }
        let class_max = i16::try_from(class)
            .ok()
            .filter(|class| (1..=6).contains(class))
            .ok_or_else(|| {
                layout(format!(
                    "record {}: CLASS_MAX {class} is not a radon class (1 to 6)",
                    index + 1
                ))
            })?;
        each(Square {
            easting_km: easting,
            northing_km: northing,
            class_max,
            tile,
            version,
        })?;
        count += 1;
    }
    if shp.next_square()?.is_some() {
        return Err(layout(format!(
            "{shp_name} has more records than {dbf_name}"
        )));
    }
    Ok(count)
}

/// The names of the one `.shp` in the archive and its `.dbf`.
fn file_names(archive: &Archive) -> Result<(String, String), IngestError> {
    let names = archive.file_names()?;
    let shapes: Vec<&String> = names
        .iter()
        .filter(|name| name.to_ascii_lowercase().ends_with(".shp") && !name.contains('/'))
        .collect();
    let [shp] = shapes.as_slice() else {
        return Err(layout(format!(
            "expected one .shp at the top of the archive, found {}",
            shapes.len()
        )));
    };
    let dbf = format!("{}.dbf", &shp[..shp.len() - ".shp".len()]);
    if !names.contains(&dbf) {
        return Err(layout(format!("no {dbf} beside {shp}")));
    }
    Ok(((*shp).clone(), dbf))
}

/// The south-west corner, in kilometres, of the 1 km square an OS tile name
/// such as `NL5479` gives: two grid letters, then the easting and northing
/// within their 100 km square, each to the kilometre.
fn tile_origin(tile: &str) -> Option<(i32, i32)> {
    let bytes = tile.as_bytes();
    if bytes.len() != 6 || !bytes[2..].iter().all(u8::is_ascii_digit) {
        return None;
    }
    let letter = |byte: u8| {
        GRID_LETTERS
            .iter()
            .position(|&l| l == byte)
            .and_then(|i| i32::try_from(i).ok())
    };
    let (first, second) = (letter(bytes[0])?, letter(bytes[1])?);
    // The first letter picks a 500 km square, the second a 100 km square
    // within it; the grid's true origin lies 1,000 km west and 500 km south
    // of letter `A`'s corner.
    let east_100 = ((first - 2).rem_euclid(5)) * 5 + second % 5;
    let north_100 = (19 - (first / 5) * 5) - second / 5;
    let two = |range: std::ops::Range<usize>| tile[range].parse::<i32>().ok();
    Some((east_100 * 100 + two(2..4)?, north_100 * 100 + two(4..6)?))
}

/// A dBASE III attribute table, in memory.
struct Dbf<'a> {
    bytes: &'a [u8],
    records: usize,
    header_len: usize,
    record_len: usize,
    tile: (usize, usize),
    class: (usize, usize),
    version: (usize, usize),
}

impl<'a> Dbf<'a> {
    fn new(bytes: &'a [u8], name: &str) -> Result<Self, IngestError> {
        let bad = |reason: &str| layout(format!("{name}: {reason}"));
        let u16_at = |at: usize| {
            bytes
                .get(at..at + 2)
                .map(|b| usize::from(u16::from_le_bytes([b[0], b[1]])))
        };
        let u32_at = |at: usize| {
            bytes.get(at..at + 4).map(|b| {
                usize::try_from(u32::from_le_bytes([b[0], b[1], b[2], b[3]])).unwrap_or(usize::MAX)
            })
        };
        let (Some(records), Some(header_len), Some(record_len)) =
            (u32_at(4), u16_at(8), u16_at(10))
        else {
            return Err(bad("too short to be a dBASE file"));
        };
        // Field descriptors are 32 bytes each, from byte 32 to a 0x0D.
        let mut offset = 1; // within a record: after the deletion flag
        let (mut tile, mut class, mut version) = (None, None, None);
        let mut at = 32;
        while bytes.get(at).copied() != Some(0x0D) {
            let field = bytes
                .get(at..at + 32)
                .ok_or_else(|| bad("the field list is cut short"))?;
            let len = usize::from(field[16]);
            let name = String::from_utf8_lossy(&field[..11])
                .trim_end_matches('\0')
                .to_ascii_uppercase();
            match name.as_str() {
                "TILE" => tile = Some((offset, len)),
                "CLASS_MAX" => class = Some((offset, len)),
                "VERSION" => version = Some((offset, len)),
                _ => {}
            }
            offset += len;
            at += 32;
        }
        let (Some(tile), Some(class), Some(version)) = (tile, class, version) else {
            return Err(bad("expected TILE, CLASS_MAX and VERSION fields"));
        };
        if offset != record_len {
            return Err(bad("the fields do not add up to the record length"));
        }
        if bytes.len() < header_len + records * record_len {
            return Err(bad("the file is shorter than its header says"));
        }
        Ok(Self {
            bytes,
            records,
            header_len,
            record_len,
            tile,
            class,
            version,
        })
    }

    /// The tile, class and version of record `index`.
    fn record(&self, index: usize) -> Result<(&'a str, i64, &'a str), IngestError> {
        let start = self.header_len + index * self.record_len;
        let record = &self.bytes[start..start + self.record_len];
        let bad = |reason: &str| layout(format!("record {}: {reason}", index + 1));
        if record[0] == b'*' {
            return Err(bad("is marked deleted"));
        }
        let text = |(offset, len): (usize, usize)| {
            std::str::from_utf8(&record[offset..offset + len])
                .map(str::trim)
                .map_err(|_| bad("is not UTF-8"))
        };
        let class = text(self.class)?
            .parse()
            .map_err(|_| bad("CLASS_MAX is not a number"))?;
        Ok((text(self.tile)?, class, text(self.version)?))
    }
}

/// The records of a shapefile of polygons, read in order.
struct Shp<R> {
    reader: R,
    name: String,
    index: u64,
}

impl<R: Read> Shp<R> {
    fn new(mut reader: R, name: &str) -> Result<Self, IngestError> {
        let mut header = [0; 100];
        reader
            .read_exact(&mut header)
            .map_err(|error| layout(format!("{name}: {error}")))?;
        let code = i32::from_be_bytes([header[0], header[1], header[2], header[3]]);
        let version = i32::from_le_bytes([header[28], header[29], header[30], header[31]]);
        let shape = i32::from_le_bytes([header[32], header[33], header[34], header[35]]);
        // 9994 is a shapefile; 5 is a polygon.
        if code != 9994 || version != 1000 || shape != 5 {
            return Err(layout(format!(
                "{name} is not a version 1000 polygon shapefile"
            )));
        }
        Ok(Self {
            reader,
            name: name.to_owned(),
            index: 0,
        })
    }

    /// The next record, which must be a square aligned to the 1 km grid: its
    /// south-west corner in kilometres. `None` at the end of the file.
    fn next_square(&mut self) -> Result<Option<(i32, i32)>, IngestError> {
        let mut header = [0; 8];
        match self.reader.read(&mut header[..1]) {
            Ok(0) => return Ok(None),
            Ok(_) => {}
            Err(error) => return Err(layout(format!("{}: {error}", self.name))),
        }
        self.index += 1;
        let at = self.index;
        let bad = |reason: &str| layout(format!("{} record {at}: {reason}", self.name));
        self.reader
            .read_exact(&mut header[1..])
            .map_err(|_| bad("is cut short"))?;
        // Content: type, bounding box, one part, five points: 128 bytes.
        let words = i32::from_be_bytes([header[4], header[5], header[6], header[7]]);
        if words != 64 {
            return Err(bad("is not a single five-point ring"));
        }
        let mut content = [0u8; 128];
        self.reader
            .read_exact(&mut content)
            .map_err(|_| bad("is cut short"))?;
        let int = |at: usize| {
            i32::from_le_bytes([
                content[at],
                content[at + 1],
                content[at + 2],
                content[at + 3],
            ])
        };
        let float = |at: usize| {
            let mut b = [0; 8];
            b.copy_from_slice(&content[at..at + 8]);
            f64::from_le_bytes(b)
        };
        if int(0) != 5 || int(36) != 1 || int(40) != 5 || int(44) != 0 {
            return Err(bad("is not a polygon of one ring of five points"));
        }
        // Whole metres, so that the checks below compare integers.
        #[allow(clippy::cast_possible_truncation)]
        let metres = |at: usize| {
            let value = float(at);
            let whole = value.round();
            // BNG is under 1,300 km across; anything else is not a coordinate.
            ((value - whole).abs() < 1e-6 && whole.abs() < 1e7).then_some(whole as i64)
        };
        let corner = |x: usize, y: usize| Some((metres(x)?, metres(y)?));
        let (Some((west, south)), Some((east, north))) = (corner(4, 12), corner(20, 28)) else {
            return Err(bad("has a bounding box off the metre"));
        };
        if west % SQUARE != 0
            || south % SQUARE != 0
            || east - west != SQUARE
            || north - south != SQUARE
        {
            return Err(bad("is not a 1 km square on the grid"));
        }
        // The ring must be the square's four corners, and close.
        let mut points = Vec::with_capacity(5);
        for i in 0..5 {
            let Some(point) = corner(48 + i * 16, 56 + i * 16) else {
                return Err(bad("has a vertex off the metre"));
            };
            points.push(point);
        }
        let corners_only = points
            .iter()
            .all(|&(x, y)| (x == west || x == east) && (y == south || y == north));
        let distinct = points[..4]
            .iter()
            .enumerate()
            .all(|(i, p)| points[..i].iter().all(|q| q != p));
        if !corners_only || !distinct || points[0] != points[4] {
            return Err(bad("is not the outline of its bounding box"));
        }
        let km = |metres: i64| i32::try_from(metres / SQUARE).expect("BNG metres are under 1e7");
        Ok(Some((km(west), km(south))))
    }
}

#[cfg(test)]
mod tests {
    use super::tile_origin;

    #[test]
    fn tiles_name_their_square() {
        // The Bath sample and the corners of the grid's letters.
        assert_eq!(tile_origin("ST7565"), Some((375, 165)));
        assert_eq!(tile_origin("SV0000"), Some((0, 0)));
        assert_eq!(tile_origin("NL5479"), Some((54, 779)));
        assert_eq!(tile_origin("TQ3080"), Some((530, 180)));
        assert_eq!(tile_origin("HP6000"), Some((460, 1200)));
    }

    #[test]
    fn other_names_are_refused() {
        for tile in [
            "", "ST756", "ST75655", "IT7565", "st7565", "ST75x5", "5T7565",
        ] {
            assert_eq!(tile_origin(tile), None, "{tile}");
        }
    }
}
