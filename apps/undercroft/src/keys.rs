//! `undercroft keys create|list|revoke`: manage client API keys.

use std::{num::NonZeroU32, time::Duration};

use anyhow::{Context as _, bail};
use clap::{Args, Subcommand};
use sqlx::{PgPool, postgres::PgPoolOptions};
use time::{OffsetDateTime, format_description::well_known::Rfc3339};
use undercroft_api::keys::{self, KeyRecord, PREFIX, Revoked};

use crate::db;

#[derive(Debug, Subcommand)]
pub(crate) enum KeysCommand {
    /// Create a key and print it. The full key is shown only this once.
    Create {
        /// What the key is for, e.g. the client or person it is issued to.
        #[arg(long)]
        name: String,
        /// The key's own rate limit: requests a minute to /v1, in bursts of up
        /// to that many. Without it the key gets the server's
        /// `UNDERCROFT_API_KEY_RATE_PER_MINUTE`.
        #[arg(long)]
        rate_per_minute: Option<NonZeroU32>,
        #[command(flatten)]
        db: Database,
    },
    /// List every key: public id, name, and when it was created and revoked.
    List {
        #[command(flatten)]
        db: Database,
    },
    /// Revoke a key. Requests with it fail from then on.
    Revoke {
        /// The key's public id: the 12 hex digits after `uc_live_`.
        public_id: String,
        #[command(flatten)]
        db: Database,
    },
}

#[derive(Args)]
pub(crate) struct Database {
    /// Postgres connection URL.
    #[arg(long, env = "UNDERCROFT_DATABASE_URL", hide_env_values = true)]
    database_url: String,
}

/// The URL can carry the database password, so `Debug` leaves it out.
impl std::fmt::Debug for Database {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Database")
            .field("database_url", &"<redacted>")
            .finish()
    }
}

/// Checks the schema has every migration this release needs (the commands
/// need the `api_keys` table), then runs `command`. It never migrates, so it
/// keeps working after a rollback to an older release.
pub(crate) async fn run(command: KeysCommand) -> anyhow::Result<()> {
    let (KeysCommand::Create { db, .. }
    | KeysCommand::List { db }
    | KeysCommand::Revoke { db, .. }) = &command;
    let pool = PgPoolOptions::new()
        .max_connections(1)
        .acquire_timeout(Duration::from_secs(10))
        .connect(&db.database_url)
        .await
        .context("could not connect to the database")?;
    db::check_schema(&pool).await?;
    let result = execute(command, &pool).await;
    pool.close().await;
    result
}

async fn execute(command: KeysCommand, pool: &PgPool) -> anyhow::Result<()> {
    match command {
        KeysCommand::Create {
            name,
            rate_per_minute,
            ..
        } => {
            let (key, record) = keys::create(pool, &name, rate_per_minute).await?;
            eprintln!(
                "Created key {} ({}). Store it now: it is shown only this once, \
                 and only its hash is kept.",
                record.public_id, record.name
            );
            println!("{}", key.expose().as_str());
        }
        KeysCommand::List { .. } => {
            let records = keys::list(pool).await?;
            if records.is_empty() {
                eprintln!("No keys yet. Create one with `undercroft keys create --name <name>`.");
            }
            for record in records {
                println!("{}", row(&record));
            }
        }
        KeysCommand::Revoke { public_id, .. } => {
            let public_id = public_id_of(&public_id)?;
            match keys::revoke(pool, public_id).await? {
                Revoked::Now(record) => eprintln!("Revoked {}", row(&record)),
                Revoked::Already(record) => eprintln!("Already revoked: {}", row(&record)),
                Revoked::NotFound => bail!("no key has the public id `{public_id}`"),
            }
        }
    }
    Ok(())
}

/// Accepts `<id>` or `uc_live_<id>`. A full key is refused, so the secret is
/// not echoed back or kept in an error message.
fn public_id_of(input: &str) -> anyhow::Result<&str> {
    let id = input.strip_prefix(PREFIX).unwrap_or(input);
    let valid = id.len() == 12
        && id
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b));
    if !valid {
        bail!("expected a key's public id: the 12 lowercase hex digits after `{PREFIX}`");
    }
    Ok(id)
}

/// One tab-separated line: public id, name, rate, created, revoked (or `live`).
fn row(record: &KeyRecord) -> String {
    let revoked = record.revoked_at.map_or_else(
        || "live".to_owned(),
        |at| format!("revoked {}", timestamp(at)),
    );
    let rate = record
        .rate_per_minute
        .map_or_else(|| "default rate".to_owned(), |rate| format!("{rate}/min"));
    format!(
        "{}\t{}\t{rate}\tcreated {}\t{revoked}",
        record.public_id,
        record.name,
        timestamp(record.created_at)
    )
}

fn timestamp(at: OffsetDateTime) -> String {
    at.format(&Rfc3339).unwrap_or_else(|_| at.to_string())
}

#[cfg(test)]
mod tests {
    use std::num::NonZeroU32;

    use time::macros::datetime;
    use undercroft_api::keys::KeyRecord;

    use super::{public_id_of, row};

    #[test]
    fn revoke_takes_a_public_id_but_never_a_full_key() {
        assert_eq!(public_id_of("0123456789ab").unwrap(), "0123456789ab");
        assert_eq!(
            public_id_of("uc_live_0123456789ab").unwrap(),
            "0123456789ab"
        );

        let full = format!("uc_live_0123456789ab_{}", "f".repeat(64));
        for input in [full.as_str(), "0123456789AB", "0123456789a", ""] {
            let error = public_id_of(input).unwrap_err().to_string();
            assert!(!error.contains("ffff"), "{error}");
        }
    }

    #[test]
    fn debug_hides_the_database_url() {
        let db = super::Database {
            database_url: "postgres://user:hunter2@db/undercroft".to_owned(),
        };

        assert!(!format!("{db:?}").contains("hunter2"));
    }

    #[test]
    fn rows_show_no_secret_material() {
        let record = KeyRecord {
            public_id: "0123456789ab".to_owned(),
            name: "test client".to_owned(),
            rate_per_minute: None,
            created_at: datetime!(2026-12-11 09:30 UTC),
            revoked_at: None,
        };
        assert_eq!(
            row(&record),
            "0123456789ab\ttest client\tdefault rate\tcreated 2026-12-11T09:30:00Z\tlive"
        );

        let own_rate = KeyRecord {
            rate_per_minute: NonZeroU32::new(120),
            ..record.clone()
        };
        assert!(row(&own_rate).contains("\t120/min\t"));

        let revoked = KeyRecord {
            revoked_at: Some(datetime!(2026-12-12 10:00 UTC)),
            ..record
        };
        assert!(row(&revoked).ends_with("\trevoked 2026-12-12T10:00:00Z"));
    }
}
