//! Database migrations, embedded from the workspace `migrations/` directory.

use std::time::Duration;

use sqlx::{PgPool, migrate::Migrator, postgres::PgPoolOptions};

/// Every migration in `migrations/`, embedded at compile time.
pub(crate) static MIGRATOR: Migrator = sqlx::migrate!("../../migrations");

/// Opens a pool that connects on first use, so startup never waits on the database.
pub(crate) fn connect_lazy(database_url: &str) -> Result<PgPool, sqlx::Error> {
    PgPoolOptions::new()
        .max_connections(10)
        .acquire_timeout(Duration::from_secs(3))
        .connect_lazy(database_url)
}

/// Applies any pending migrations. sqlx holds a Postgres advisory lock while it runs,
/// so concurrent callers take turns rather than corrupting each other.
pub(crate) async fn run_migrations(pool: &PgPool) -> anyhow::Result<()> {
    MIGRATOR.run(pool).await?;
    tracing::info!(count = MIGRATOR.iter().count(), "migrations up to date");
    Ok(())
}

/// Connects to `database_url` and applies any pending migrations.
pub(crate) async fn migrate(database_url: &str) -> anyhow::Result<()> {
    let pool = PgPoolOptions::new()
        .max_connections(1)
        .connect(database_url)
        .await?;
    run_migrations(&pool).await?;
    pool.close().await;
    Ok(())
}

#[cfg(test)]
mod tests {
    use sqlx::PgPool;

    use super::{MIGRATOR, run_migrations};

    #[sqlx::test(migrations = false)]
    async fn run_migrations_is_idempotent(pool: PgPool) {
        run_migrations(&pool).await.unwrap();
        run_migrations(&pool).await.unwrap();

        let applied: i64 = sqlx::query_scalar("SELECT count(*) FROM _sqlx_migrations")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(applied, i64::try_from(MIGRATOR.iter().count()).unwrap());
    }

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
