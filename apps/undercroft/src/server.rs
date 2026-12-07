//! `undercroft serve`: wires configuration, the database pool and the API together.

use std::net::SocketAddr;

use anyhow::{Context as _, bail};
use tokio::net::TcpListener;
use undercroft_api::{AppState, Config};

use crate::db;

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

    let app = undercroft_api::router(AppState::new(pool), &config);
    let listener = TcpListener::bind(listen)
        .await
        .with_context(|| format!("binding {listen}"))?;
    tracing::info!(addr = %listener.local_addr()?, "listening");
    undercroft_api::serve(listener, app).await?;
    tracing::info!("shutdown complete");
    Ok(())
}

#[cfg(test)]
mod tests {
    use undercroft_api::Config;

    use super::serve;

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
