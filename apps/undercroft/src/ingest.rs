//! `undercroft ingest <dataset>`: load a bulk open dataset into PostGIS.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use anyhow::Context;
use clap::builder::PossibleValuesParser;
use sqlx::postgres::PgPoolOptions;
use undercroft_ingest::{Endpoints, Options, Outcome};
use undercroft_upstream::Downloader;

use crate::db;

/// The datasets `ingest` accepts, for clap.
pub(crate) fn dataset_names() -> PossibleValuesParser {
    PossibleValuesParser::new(undercroft_ingest::datasets().iter().map(|d| d.meta().name))
}

/// Checks the schema has every migration this release needs (the load needs
/// the `datasets` table), then downloads, verifies and loads `name`'s current
/// release. It never migrates: `undercroft migrate` does.
pub(crate) async fn run(
    name: &str,
    database_url: &str,
    data_dir: PathBuf,
    force: bool,
) -> anyhow::Result<()> {
    let dataset =
        undercroft_ingest::dataset(name).with_context(|| format!("unknown dataset `{name}`"))?;
    let pool = PgPoolOptions::new()
        .max_connections(2)
        .acquire_timeout(Duration::from_secs(10))
        .connect(database_url)
        .await
        .context("could not connect to the database")?;
    db::check_schema(&pool).await?;

    let started = Instant::now();
    let options = Options {
        data_dir,
        endpoints: Endpoints::default(),
        force,
    };
    let outcome = undercroft_ingest::ingest(&pool, &Downloader::new()?, dataset, &options)
        .await
        .with_context(|| format!("could not load {name}"))?;
    match outcome {
        Outcome::Loaded { version, rows } => tracing::info!(
            dataset = name,
            version,
            rows,
            secs = started.elapsed().as_secs(),
            "loaded"
        ),
        Outcome::AlreadyLoaded { version } => tracing::info!(
            dataset = name,
            version,
            "this release is already loaded; pass --force to load it again"
        ),
    }
    pool.close().await;
    Ok(())
}
