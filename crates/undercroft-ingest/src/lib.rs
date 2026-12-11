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

mod archive;
mod dataset;
mod deprivation;
mod error;
mod fetch;
mod load;
mod lookup;
mod onsud;
mod os_open_uprn;
mod police;
mod radon;

pub use archive::{Archive, CsvFile, Row};
pub use dataset::{Dataset, Options, Outcome, dataset, datasets, ingest, load_archive};
pub use deprivation::{IMD_LSOAS, WIMD_LSOAS};
pub use error::IngestError;
pub use fetch::{Download, Endpoints, Locator, fetch, locate, verify};
pub use load::{
    DatasetMeta, DerivedSpec, IndexSpec, Load, LoadedDataset, Release, RowWriter, TableSpec,
    loaded_dataset,
};
pub use lookup::{
    LookupError, PostcodeUprn, RadonSquare, UprnPoint, postcode_uprns, radon_squares, uprn_point,
};
pub use police::{MIN_AREA_MONTH, MONTHS as POLICE_MONTHS, category as police_category};
pub use radon::{radon_attribution, radon_release_date};
