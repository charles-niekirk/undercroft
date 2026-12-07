//! Database migrations, embedded from the workspace `migrations/` directory.

use sqlx::{migrate::Migrator, postgres::PgPoolOptions};

/// Every migration in `migrations/`, embedded at compile time.
pub(crate) static MIGRATOR: Migrator = sqlx::migrate!("../../migrations");

/// Connects to `database_url` and applies any pending migrations.
pub(crate) async fn migrate(database_url: &str) -> anyhow::Result<()> {
    let pool = PgPoolOptions::new()
        .max_connections(1)
        .connect(database_url)
        .await?;
    MIGRATOR.run(&pool).await?;
    pool.close().await;
    tracing::info!(count = MIGRATOR.iter().count(), "migrations up to date");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::MIGRATOR;

    #[test]
    fn first_migration_enables_postgis() {
        let first = MIGRATOR.iter().next().expect("at least one migration");

        assert_eq!(first.description, "enable postgis");
        assert!(
            first
                .sql
                .as_str()
                .contains("CREATE EXTENSION IF NOT EXISTS postgis")
        );
    }

    #[test]
    fn migration_versions_are_unique_and_ascending() {
        let versions: Vec<i64> = MIGRATOR.iter().map(|m| m.version).collect();

        assert!(versions.windows(2).all(|pair| pair[0] < pair[1]));
    }
}
