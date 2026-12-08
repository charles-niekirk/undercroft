//! The datasets `undercroft ingest` knows how to load.

use std::path::{Path, PathBuf};

use sqlx::PgPool;

use crate::archive::Archive;
use crate::{DatasetMeta, IngestError, Load, Release, RowWriter, TableSpec, onsud, os_open_uprn};

/// A bulk dataset: where its table goes and how to read its releases.
pub trait Dataset: Send + Sync + 'static {
    /// Its name, licence and attribution.
    fn meta(&self) -> &'static DatasetMeta;

    /// The table it loads into.
    fn table(&self) -> &'static TableSpec;

    /// Checks that `archive` is laid out as expected (its files and headers)
    /// and says which release it holds.
    fn inspect(&self, archive: &mut Archive) -> Result<Release, IngestError>;

    /// Writes every row of `archive`, in the order of the table's
    /// [`TableSpec::copy_columns`]. Fails on the first row it can't use.
    fn write_rows(&self, archive: &mut Archive, out: &mut RowWriter) -> Result<(), IngestError>;
}

/// Every dataset, in the order to load them.
pub fn datasets() -> &'static [&'static dyn Dataset] {
    static DATASETS: &[&dyn Dataset] = &[&os_open_uprn::OsOpenUprn, &onsud::Onsud];
    DATASETS
}

/// The dataset called `name`, e.g. `os-open-uprn`.
pub fn dataset(name: &str) -> Option<&'static dyn Dataset> {
    datasets()
        .iter()
        .copied()
        .find(|dataset| dataset.meta().name == name)
}

/// What [`load_archive`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    /// The release was loaded and swapped in.
    Loaded {
        /// The release.
        version: String,
        /// Rows in the new table.
        rows: u64,
    },
    /// The release was already live, so nothing changed.
    AlreadyLoaded {
        /// The release.
        version: String,
    },
}

/// Loads the release in `archive` into `dataset`'s table and swaps it in.
///
/// If `datasets` already records this release, nothing is loaded unless
/// `force` is set, so reruns are cheap and idempotent.
pub async fn load_archive(
    pool: &PgPool,
    dataset: &'static dyn Dataset,
    archive: &Path,
    force: bool,
) -> Result<Outcome, IngestError> {
    let path = archive.to_path_buf();
    let release = blocking(move || dataset.inspect(&mut Archive::open(&path)?)).await?;
    let name = dataset.meta().name;

    let mut load = Load::begin(pool, dataset.meta(), dataset.table()).await?;
    if !force && load.live_version().await?.as_ref() == Some(&release.version) {
        tracing::info!(dataset = name, version = release.version, "already loaded");
        return Ok(Outcome::AlreadyLoaded {
            version: release.version,
        });
    }

    tracing::info!(dataset = name, version = release.version, "loading");
    let path: PathBuf = archive.to_path_buf();
    load.copy(move |out| dataset.write_rows(&mut Archive::open(&path)?, out))
        .await?;
    let rows = load.commit(&release).await?;
    Ok(Outcome::Loaded {
        version: release.version,
        rows,
    })
}

async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> Result<T, IngestError> + Send + 'static,
) -> Result<T, IngestError> {
    tokio::task::spawn_blocking(work)
        .await
        .unwrap_or(Err(IngestError::Panicked))
}
