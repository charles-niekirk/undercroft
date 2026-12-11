//! Reading CSV files out of a downloaded zip archive, without unpacking it,
//! or out of a release published as a single plain CSV file.

use std::borrow::Cow;
use std::fs::File;
use std::io::{BufReader, Read};
use std::path::{Path, PathBuf};

use csv::ByteRecord;
use zip::ZipArchive;
use zip::read::ZipFile;

use crate::IngestError;

/// A downloaded release: a zip archive of CSV files, or one plain CSV file.
pub struct Archive {
    path: PathBuf,
    /// `None` for a plain CSV file, which is the archive's only file and is
    /// named by its file name.
    zip: Option<ZipArchive<BufReader<File>>>,
}

impl Archive {
    /// Opens the archive at `path` and reads its central directory. A file
    /// whose name ends in `.csv` is opened as a one-file archive instead.
    pub fn open(path: &Path) -> Result<Self, IngestError> {
        let file = File::open(path).map_err(|error| IngestError::Io {
            path: path.to_path_buf(),
            error,
        })?;
        if is_plain_csv(path) {
            return Ok(Self {
                path: path.to_path_buf(),
                zip: None,
            });
        }
        let zip = ZipArchive::new(BufReader::new(file)).map_err(|error| IngestError::Archive {
            path: path.to_path_buf(),
            error,
        })?;
        Ok(Self {
            path: path.to_path_buf(),
            zip: Some(zip),
        })
    }

    /// The plain file's name, for an archive that is one plain CSV file.
    fn plain_name(&self) -> String {
        self.path
            .file_name()
            .map_or_else(String::new, |name| name.to_string_lossy().into_owned())
    }

    /// Where the archive is on disk.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// The names of the files in the archive, in archive order.
    pub fn file_names(&self) -> Result<Vec<String>, IngestError> {
        let Some(zip) = &self.zip else {
            return Ok(vec![self.plain_name()]);
        };
        zip.file_names()
            .map(|name| name.map(Cow::into_owned))
            .collect::<Result<_, _>>()
            .map_err(|error| IngestError::Archive {
                path: self.path.clone(),
                error,
            })
    }

    /// Opens the file `name` for reading its bytes, for the formats that are
    /// not CSV.
    pub fn entry(&mut self, name: &str) -> Result<ZipFile<'_, BufReader<File>>, IngestError> {
        let path = self.path.clone();
        let Some(zip) = &mut self.zip else {
            return Err(IngestError::Layout {
                file: path.display().to_string(),
                reason: format!("no file `{name}` in a plain CSV release"),
            });
        };
        zip.by_name(name)
            .map_err(|error| IngestError::Archive { path, error })
    }

    /// Opens the CSV file `name` and reads its header row.
    pub fn csv(&mut self, name: &str) -> Result<CsvFile<'_>, IngestError> {
        let path = self.path.clone();
        let plain_name = self.plain_name();
        let entry: Box<dyn Read + '_> = if let Some(zip) = &mut self.zip {
            Box::new(
                zip.by_name(name)
                    .map_err(|error| IngestError::Archive { path, error })?,
            )
        } else {
            if name != plain_name {
                return Err(IngestError::Layout {
                    file: path.display().to_string(),
                    reason: format!("no file `{name}` in a plain CSV release"),
                });
            }
            Box::new(BufReader::new(
                File::open(&path).map_err(|error| IngestError::Io { path, error })?,
            ))
        };
        let mut reader = csv::ReaderBuilder::new()
            .has_headers(true)
            .from_reader(entry);
        let headers = reader
            .headers()
            .map_err(|error| IngestError::Csv {
                file: name.to_owned(),
                error,
            })?
            .iter()
            .enumerate()
            // Both datasets start with a UTF-8 byte order mark. The csv crate
            // strips it today; make sure.
            .map(|(i, header)| {
                if i == 0 {
                    header.trim_start_matches('\u{feff}')
                } else {
                    header
                }
                .to_owned()
            })
            .collect();
        Ok(CsvFile {
            name: name.to_owned(),
            reader,
            headers,
        })
    }
}

/// A CSV file inside an [`Archive`], past its header row.
pub struct CsvFile<'a> {
    name: String,
    reader: csv::Reader<Box<dyn Read + 'a>>,
    headers: Vec<String>,
}

impl CsvFile<'_> {
    /// The file's name inside the archive.
    pub fn name(&self) -> &str {
        &self.name
    }

    /// The header row.
    pub fn headers(&self) -> &[String] {
        &self.headers
    }

    /// The index of the column headed `name`, ignoring case.
    pub fn column(&self, name: &str) -> Result<usize, IngestError> {
        self.headers
            .iter()
            .position(|header| header.eq_ignore_ascii_case(name))
            .ok_or_else(|| IngestError::Layout {
                file: self.name.clone(),
                reason: format!("no `{name}` column in {:?}", self.headers),
            })
    }

    /// Calls `each` with every row, stopping at the first error. Returns the
    /// number of rows read.
    pub fn for_each_row(
        mut self,
        mut each: impl FnMut(Row<'_>) -> Result<(), IngestError>,
    ) -> Result<u64, IngestError> {
        let mut record = ByteRecord::new();
        let mut rows = 0;
        loop {
            match self.reader.read_byte_record(&mut record) {
                Ok(true) => {}
                Ok(false) => return Ok(rows),
                Err(error) => {
                    return Err(IngestError::Csv {
                        file: self.name,
                        error,
                    });
                }
            }
            rows += 1;
            each(Row {
                file: &self.name,
                // The header is line 1. Counted here because the csv crate's
                // own line numbers drift on CRLF files, which both datasets are.
                line: rows + 1,
                record: &record,
            })?;
        }
    }
}

/// One row of a [`CsvFile`].
#[derive(Clone, Copy)]
pub struct Row<'r> {
    file: &'r str,
    line: u64,
    record: &'r ByteRecord,
}

impl<'r> Row<'r> {
    /// The field at `index`, as UTF-8.
    pub fn get(&self, index: usize) -> Result<&'r str, IngestError> {
        let field = self
            .record
            .get(index)
            .ok_or_else(|| self.error(format!("no field {}", index + 1)))?;
        std::str::from_utf8(field)
            .map_err(|_| self.error(format!("field {} is not UTF-8", index + 1)))
    }

    /// The number of fields.
    pub fn len(&self) -> usize {
        self.record.len()
    }

    /// Whether the row has no fields.
    pub fn is_empty(&self) -> bool {
        self.record.is_empty()
    }

    /// An error about this row.
    pub fn error(&self, reason: impl Into<String>) -> IngestError {
        IngestError::Row {
            file: self.file.to_owned(),
            line: self.line,
            reason: reason.into(),
        }
    }
}

/// Whether `path` names a plain CSV file rather than a zip archive.
fn is_plain_csv(path: &Path) -> bool {
    path.extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("csv"))
}
