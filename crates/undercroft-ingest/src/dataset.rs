//! The datasets `undercroft ingest` knows how to load.

use std::fs::{self, File, OpenOptions, TryLockError};
use std::path::{Path, PathBuf};

use sqlx::PgPool;

use undercroft_upstream::Downloader;

use crate::archive::Archive;
use crate::fetch::{Endpoints, Locator, fetch, locate};
use crate::{
    DatasetMeta, DerivedSpec, IngestError, Load, Release, RowWriter, TableSpec, deprivation, onsud,
    os_open_uprn, police, radon,
};

/// A bulk dataset: where its table goes and how to read its releases.
pub trait Dataset: Send + Sync + 'static {
    /// Its name, licence and attribution.
    fn meta(&self) -> &'static DatasetMeta;

    /// The table it loads into.
    fn table(&self) -> &'static TableSpec;

    /// Where its current release is published.
    fn locator(&self) -> Locator;

    /// Checks that `archive` is laid out as expected (its files and headers)
    /// and says which release it holds.
    fn inspect(&self, archive: &mut Archive) -> Result<Release, IngestError>;

    /// Writes every row of `archive`, in the order of the table's
    /// [`TableSpec::copy_columns`]. Fails on the first row it can't use.
    fn write_rows(&self, archive: &mut Archive, out: &mut RowWriter) -> Result<(), IngestError>;

    /// Tables computed from the dataset's table in the same load, and
    /// swapped in with it. None by default.
    fn derived(&self) -> &'static [DerivedSpec] {
        &[]
    }
}

/// Every dataset, in the order to load them.
pub fn datasets() -> &'static [&'static dyn Dataset] {
    static DATASETS: &[&dyn Dataset] = &[
        &os_open_uprn::OsOpenUprn,
        &onsud::Onsud,
        &radon::Radon,
        &police::PoliceArchive,
        &deprivation::Imd,
        &deprivation::Wimd,
    ];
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

/// How [`ingest`] runs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Options {
    /// Downloads go in `<data_dir>/<dataset>/`, and stay there so that a rerun
    /// can reuse them.
    pub data_dir: PathBuf,
    /// Where releases are published.
    pub endpoints: Endpoints,
    /// Reload even if `datasets` already records the release.
    pub force: bool,
}

/// The lock file in each dataset's download directory.
const LOCK_FILE: &str = ".ingest.lock";

/// Finds `dataset`'s current release, downloads and verifies it (or reuses an
/// earlier download that still verifies), then loads it with
/// [`load_archive`].
///
/// Runs for the same dataset take turns: each holds a lock on
/// `<data_dir>/<dataset>/.ingest.lock` from before the download to the end, so
/// they never write the same file at once. After a success, older downloads
/// of the dataset are deleted.
pub async fn ingest(
    pool: &PgPool,
    http: &Downloader,
    dataset: &'static dyn Dataset,
    options: &Options,
) -> Result<Outcome, IngestError> {
    let dir = options.data_dir.join(dataset.meta().name);
    let _lock = lock_dir(&dir).await?;
    let download = locate(http, &options.endpoints, dataset.locator()).await?;
    let archive = fetch(http, &dir, &download).await?;
    let outcome = load_archive(pool, dataset, &archive, options.force).await?;
    prune(&dir, &archive).await;
    Ok(outcome)
}

/// Creates `dir` and takes an exclusive lock on its lock file, waiting for
/// any other holder. The lock is released when the returned file is dropped,
/// including when the process dies.
async fn lock_dir(dir: &Path) -> Result<File, IngestError> {
    let dir = dir.to_path_buf();
    blocking(move || {
        let path = dir.join(LOCK_FILE);
        let io = |error| IngestError::Io {
            path: path.clone(),
            error,
        };
        fs::create_dir_all(&dir).map_err(io)?;
        let file = OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(&path)
            .map_err(io)?;
        match file.try_lock() {
            Ok(()) => {}
            Err(TryLockError::WouldBlock) => {
                tracing::info!(path = %path.display(), "waiting for another ingest of this dataset");
                file.lock().map_err(io)?;
            }
            Err(TryLockError::Error(error)) => return Err(io(error)),
        }
        Ok(file)
    })
    .await
}

/// Deletes every file in `dir` but `keep` and the lock file: earlier
/// releases, and partial downloads. Failures are logged, not fatal.
async fn prune(dir: &Path, keep: &Path) {
    let (dir, keep) = (dir.to_path_buf(), keep.to_path_buf());
    let _ = blocking(move || {
        let Ok(entries) = fs::read_dir(&dir) else {
            return Ok(());
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let is_file = entry.file_type().is_ok_and(|kind| kind.is_file());
            if !is_file || path == keep || entry.file_name() == LOCK_FILE {
                continue;
            }
            match fs::remove_file(&path) {
                Ok(()) => tracing::info!(path = %path.display(), "deleted an older download"),
                Err(error) => {
                    tracing::warn!(path = %path.display(), %error, "could not delete an older download");
                }
            }
        }
        Ok(())
    })
    .await;
}

/// Loads the release in `archive` into `dataset`'s table and swaps it in.
///
/// If `datasets` already records this release, nothing is loaded unless
/// `force` is set, so reruns are cheap and idempotent. `force` also allows a
/// release older than the live one, and one with far fewer rows (see
/// [`TableSpec::min_row_percent`]).
pub async fn load_archive(
    pool: &PgPool,
    dataset: &'static dyn Dataset,
    archive: &Path,
    force: bool,
) -> Result<Outcome, IngestError> {
    let path = archive.to_path_buf();
    let release = blocking(move || dataset.inspect(&mut Archive::open(&path)?)).await?;
    let name = dataset.meta().name;

    let mut load = Load::begin(pool, dataset.meta(), dataset.table())
        .await?
        .with_derived(dataset.derived());
    if !force && let Some(live) = load.live_version().await? {
        if live == release.version {
            tracing::info!(dataset = name, version = release.version, "already loaded");
            return Ok(Outcome::AlreadyLoaded {
                version: release.version,
            });
        }
        if is_older(&release.version, &live) {
            return Err(IngestError::OlderRelease {
                version: release.version,
                live,
            });
        }
    }

    tracing::info!(dataset = name, version = release.version, "loading");
    let path: PathBuf = archive.to_path_buf();
    load.copy(move |out| dataset.write_rows(&mut Archive::open(&path)?, out))
        .await?;
    let rows = load.commit(&release, force).await?;
    Ok(Outcome::Loaded {
        version: release.version,
        rows,
    })
}

/// Whether release `version` comes before `live`. Versions start `YYYY-MM`,
/// optionally followed by ` (epoch <n>)` as ONSUD's are.
fn is_older(version: &str, live: &str) -> bool {
    fn key(version: &str) -> (&str, u64) {
        let (month, rest) = version.split_at(version.len().min(7));
        let epoch = rest
            .trim()
            .strip_prefix("(epoch ")
            .and_then(|e| e.strip_suffix(')'))
            .and_then(|e| e.parse().ok())
            .unwrap_or(0);
        (month, epoch)
    }
    key(version) < key(live)
}

async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> Result<T, IngestError> + Send + 'static,
) -> Result<T, IngestError> {
    tokio::task::spawn_blocking(work)
        .await
        .unwrap_or(Err(IngestError::Panicked))
}

#[cfg(test)]
mod tests {
    use super::is_older;

    #[test]
    fn orders_releases_by_month_then_epoch() {
        assert!(is_older("2026-09", "2026-10"));
        assert!(is_older("2025-12", "2026-01"));
        assert!(!is_older("2026-10", "2026-10"));
        assert!(!is_older("2026-11", "2026-10"));
        assert!(is_older("2026-09 (epoch 99)", "2026-09 (epoch 128)"));
        assert!(is_older("2026-09 (epoch 128)", "2026-11 (epoch 129)"));
        assert!(!is_older("2026-11 (epoch 129)", "2026-09 (epoch 128)"));
    }
}
