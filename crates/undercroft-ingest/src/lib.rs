//! Undercroft bulk dataset loaders into PostGIS.
//!
//! Some open datasets are only published as bulk files, or are too large or
//! too slow to query live. `undercroft ingest <dataset>` loads them into
//! PostGIS:
//!
//! 1. download the release into the data directory (`/data/`, gitignored),
//! 2. verify it,
//! 3. `COPY` its rows into a staging table,
//! 4. index the staging table and swap it in with an atomic rename, recording
//!    the release in the `datasets` table.
//!
//! See [`Load`] for how the swap stays atomic.

mod error;
mod load;

pub use error::IngestError;
pub use load::{DatasetMeta, IndexSpec, Load, LoadedDataset, RowWriter, TableSpec, loaded_dataset};
