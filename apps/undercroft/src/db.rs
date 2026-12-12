//! Database migrations, embedded from the workspace `migrations/` directory.

use std::time::Duration;

use anyhow::{Context as _, bail};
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

/// Checks that every migration this binary has is applied, without applying
/// any. For the commands that use the schema but must not change it (`keys`,
/// `ingest`): migrating is a deliberate step of its own (`undercroft migrate`).
///
/// Migrations the binary does not know, applied by a newer release, are fine:
/// they only add to the schema, so an older binary still finds what it needs.
/// That keeps `keys revoke` and the scheduled ingest working after a rollback.
pub(crate) async fn check_schema(pool: &PgPool) -> anyhow::Result<()> {
    let applied: Vec<i64> =
        match sqlx::query_scalar("SELECT version FROM _sqlx_migrations WHERE success")
            .fetch_all(pool)
            .await
        {
            Ok(applied) => applied,
            // 42P01: no `_sqlx_migrations` table, so nothing was ever migrated.
            Err(sqlx::Error::Database(error)) if error.code().as_deref() == Some("42P01") => {
                Vec::new()
            }
            Err(error) => return Err(error).context("could not read the applied migrations"),
        };
    let pending: Vec<String> = MIGRATOR
        .iter()
        .filter(|migration| migration.migration_type.is_up_migration())
        .filter(|migration| !applied.contains(&migration.version))
        .map(|migration| format!("{} {}", migration.version, migration.description))
        .collect();
    if !pending.is_empty() {
        bail!(
            "the database lacks {} migration(s) this release needs ({}); run `undercroft migrate` first",
            pending.len(),
            pending.join(", ")
        );
    }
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

    use super::{MIGRATOR, check_schema, run_migrations};

    #[sqlx::test(migrations = false)]
    async fn the_schema_check_wants_every_migration_but_applies_none(pool: PgPool) {
        // Never migrated: refused, and nothing is created.
        let error = check_schema(&pool).await.unwrap_err().to_string();
        assert!(error.contains("undercroft migrate"), "{error}");
        let tables: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM pg_tables WHERE tablename = '_sqlx_migrations'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(tables, 0);

        run_migrations(&pool).await.unwrap();
        check_schema(&pool).await.unwrap();

        // A migration from a newer release, as after a rollback: still fine.
        sqlx::query(
            "INSERT INTO _sqlx_migrations (version, description, success, checksum, execution_time) \
             VALUES (99991231000000, 'from a newer release', true, '\\x00', 0)",
        )
        .execute(&pool)
        .await
        .unwrap();
        check_schema(&pool).await.unwrap();

        // One of this release's own missing, or failed: refused, by name.
        let last = MIGRATOR.iter().last().unwrap();
        sqlx::query("UPDATE _sqlx_migrations SET success = false WHERE version = $1")
            .bind(last.version)
            .execute(&pool)
            .await
            .unwrap();
        let error = check_schema(&pool).await.unwrap_err().to_string();
        assert!(error.contains(&last.version.to_string()), "{error}");
        assert!(error.contains("undercroft migrate"), "{error}");
    }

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
