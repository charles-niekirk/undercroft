//! Why a load failed.

use std::path::PathBuf;

/// A load that did not complete. Whatever the cause, the live table and its
/// `datasets` row are left as they were.
#[derive(Debug, thiserror::Error)]
pub enum IngestError {
    /// A database statement failed, including a `COPY` that rejected a row.
    #[error("database error")]
    Database(#[from] sqlx::Error),

    /// A row in the source file could not be loaded.
    #[error("{file}, line {line}: {reason}")]
    Row {
        /// The file inside the archive.
        file: String,
        /// The line number, counting the header as line 1.
        line: u64,
        /// What is wrong with it.
        reason: String,
    },

    /// The archive is not a readable zip file, or lacks a file it should have.
    #[error("could not read the archive {}", path.display())]
    Archive {
        /// The archive.
        path: PathBuf,
        /// What went wrong.
        #[source]
        error: zip::result::ZipError,
    },

    /// A CSV file in the archive could not be read, e.g. a malformed row or a
    /// corrupt compressed stream.
    #[error("could not read {file}")]
    Csv {
        /// The file inside the archive.
        file: String,
        /// What went wrong.
        #[source]
        error: csv::Error,
    },

    /// The archive is not laid out as the dataset expects: a missing file, an
    /// unexpected header, or files from more than one release.
    #[error("unexpected archive layout in {file}: {reason}")]
    Layout {
        /// The file inside the archive, or the archive itself.
        file: String,
        /// What is wrong.
        reason: String,
    },

    /// The row writer stopped because the `COPY` it fed was abandoned.
    #[error("the COPY was abandoned before every row was written")]
    CopyAbandoned,

    /// A thread reading the archive panicked.
    #[error("a thread reading the archive panicked")]
    Panicked,

    /// A local file could not be read or written.
    #[error("could not access {}", path.display())]
    Io {
        /// The file.
        path: PathBuf,
        /// What went wrong.
        #[source]
        error: std::io::Error,
    },
}
