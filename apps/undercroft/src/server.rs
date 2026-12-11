//! `undercroft serve`: wires configuration, the database pool, the cache, the
//! sources and the API together.

use std::{net::SocketAddr, time::Duration};

use anyhow::{Context as _, bail};
use sqlx::PgPool;
use tokio::net::TcpListener;
use undercroft_api::{AppState, Config, Reports};
use undercroft_cache::Cache;
use undercroft_engine::Engine;
use undercroft_sources::{Database, SourcesConfig, epc::Epc, postcodes::Geocoder};

use crate::db;

/// How often expired rows are deleted from the L2 cache.
const PURGE_EVERY: Duration = Duration::from_hours(1);

/// How long shutdown waits for upstream fetches still in flight to land in
/// the cache, and then for the database pool to close.
const SHUTDOWN_DRAIN: Duration = Duration::from_secs(2);

/// Builds the application from `config`, binds `listen`, and serves until a shutdown signal.
pub(crate) async fn serve(listen: SocketAddr, config: Config) -> anyhow::Result<()> {
    // The pool connects lazily, so a database that is down or unset never blocks startup:
    // `/healthz` keeps answering and `/readyz` reports not ready.
    let pool = config
        .database_url
        .as_deref()
        .map(db::connect_lazy)
        .transpose()
        .context("invalid UNDERCROFT_DATABASE_URL")?;

    if config.migrate_on_start {
        let Some(pool) = &pool else {
            bail!("UNDERCROFT_MIGRATE_ON_START is true but UNDERCROFT_DATABASE_URL is not set");
        };
        db::run_migrations(pool)
            .await
            .context("running migrations on start")?;
    }
    if pool.is_none() {
        tracing::warn!("UNDERCROFT_DATABASE_URL is not set: /readyz will report not ready");
    }
    if !config.require_api_key {
        tracing::warn!("UNDERCROFT_REQUIRE_API_KEY is false: /v1 is open to anyone");
    } else if pool.is_none() {
        tracing::warn!(
            "API keys are required but cannot be checked without a database: /v1 will answer 503"
        );
    }

    let mut sources = SourcesConfig::from_env().context("reading source configuration")?;
    // The sources that read bulk datasets use the same pool.
    sources.database = pool.clone().map(Database::new);
    let cache = cache(pool.clone());
    let mut reports = reports(cache.clone(), &sources)?;
    if let Some(pool) = &pool {
        reports = reports.with_uprn_lookup(pool.clone());
    }
    let state = AppState::new(pool.clone()).with_reports(reports);

    let app = undercroft_api::router(state, &config);
    let listener = TcpListener::bind(listen)
        .await
        .with_context(|| format!("binding {listen}"))?;
    // Only an L2 has anything to purge.
    let purge = pool.is_some().then(|| cache.spawn_purge_job(PURGE_EVERY));
    tracing::info!(addr = %listener.local_addr()?, "listening");
    let served = undercroft_api::serve(listener, app).await;
    if let Some(purge) = purge {
        purge.abort();
    }
    shut_down(&cache, pool).await;
    served?;
    tracing::info!("shutdown complete");
    Ok(())
}

/// Lets upstream fetches still in flight (detached from the requests that
/// started them) land in the cache, then closes the pool, each for at most
/// [`SHUTDOWN_DRAIN`].
async fn shut_down(cache: &Cache, pool: Option<PgPool>) {
    let left = cache.drain(SHUTDOWN_DRAIN).await;
    if left > 0 {
        tracing::warn!(
            flights = left,
            "shutting down with upstream fetches in flight"
        );
    }
    if let Some(pool) = pool
        && tokio::time::timeout(SHUTDOWN_DRAIN, pool.close())
            .await
            .is_err()
    {
        tracing::warn!("the database pool did not close in time");
    }
}

/// The upstream cache: L1 in memory, and L2 in Postgres when there is a database.
fn cache(pool: Option<PgPool>) -> Cache {
    let builder = Cache::builder();
    match pool {
        Some(pool) => builder.postgres(pool),
        None => builder,
    }
    .build()
}

/// The geocoder and every registered source, reading through `cache`.
fn reports(cache: Cache, sources: &SourcesConfig) -> anyhow::Result<Reports> {
    let engine = undercroft_sources::register(Engine::builder(cache.clone()), sources)
        .context("setting up the sources")?
        .build()
        .context("building the report engine")?;
    let geocoder = Geocoder::new(cache, sources).context("setting up the geocoder")?;
    // The same client the EPC source was registered with: one rate limit.
    let epc = Epc::new(sources).context("setting up the EPC client")?;
    tracing::info!(
        sources = engine.sources().len(),
        fixtures = ?sources.upstream.fixtures,
        "report engine ready"
    );
    Ok(Reports::new(engine, geocoder).with_epc(epc))
}

#[cfg(test)]
mod tests {
    use undercroft_api::Config;
    use undercroft_sources::SourcesConfig;

    use super::{cache, reports, serve};

    #[tokio::test]
    async fn every_registered_source_builds_without_a_database() {
        let reports = reports(cache(None), &SourcesConfig::default()).unwrap();

        // postcodes.io, then the fan-out sources.
        assert!(reports.sources().len() > 1);
    }

    #[tokio::test]
    async fn migrate_on_start_without_a_database_url_is_an_error() {
        let config = Config {
            migrate_on_start: true,
            ..Config::default()
        };

        let error = serve("127.0.0.1:0".parse().unwrap(), config)
            .await
            .unwrap_err();

        assert!(
            error.to_string().contains("UNDERCROFT_DATABASE_URL"),
            "{error}"
        );
    }
}
