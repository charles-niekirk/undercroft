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
        /// The 1-based line number, counting the header.
        line: u64,
        /// What is wrong with it.
        reason: String,
    },

    /// The row writer stopped because the `COPY` it fed was abandoned.
    #[error("the COPY was abandoned before every row was written")]
    CopyAbandoned,

    /// The row writer panicked.
    #[error("the row writer panicked")]
    WriterPanicked,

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
