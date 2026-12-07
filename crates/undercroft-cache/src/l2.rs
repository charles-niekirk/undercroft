//! The Postgres tier: the `cache_entries` table.

use serde_json::Value;
use sqlx::PgPool;
use time::{Date, OffsetDateTime};

use std::time::Duration;

use undercroft_core::SourceId;

use crate::{
    cache::{Entry, Key},
    policy::{self, Timing},
};

/// A `cache_entries` row: payload, fetched, expires, stale until, data as of.
type Row = (
    Value,
    OffsetDateTime,
    OffsetDateTime,
    OffsetDateTime,
    Option<Date>,
);

/// The entry for `key`, unless it is missing or past its stale window.
pub(crate) async fn get(
    pool: &PgPool,
    key: &Key,
    now: OffsetDateTime,
) -> Result<Option<Entry>, sqlx::Error> {
    let row: Option<Row> = sqlx::query_as(
        "SELECT payload, fetched_at, expires_at, stale_until, data_as_of
         FROM cache_entries
         WHERE source = $1 AND key = $2 AND stale_until > $3",
    )
    .bind(key.source.as_str())
    .bind(&key.key)
    .bind(now)
    .fetch_optional(pool)
    .await?;

    Ok(row.map(
        |(payload, fetched_at, expires_at, stale_until, data_as_of)| Entry {
            payload,
            timing: Timing {
                fetched_at,
                expires_at,
                stale_until,
            },
            data_as_of,
        },
    ))
}

/// Stores `entry` for `key`, unless another instance has stored a newer one.
pub(crate) async fn put(pool: &PgPool, key: &Key, entry: &Entry) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO cache_entries
             (source, key, payload, fetched_at, expires_at, stale_until, data_as_of)
         VALUES ($1, $2, $3, $4, $5, $6, $7)
         ON CONFLICT (source, key) DO UPDATE SET
             payload = EXCLUDED.payload,
             fetched_at = EXCLUDED.fetched_at,
             expires_at = EXCLUDED.expires_at,
             stale_until = EXCLUDED.stale_until,
             data_as_of = EXCLUDED.data_as_of
         WHERE cache_entries.fetched_at <= EXCLUDED.fetched_at",
    )
    .bind(key.source.as_str())
    .bind(&key.key)
    .bind(&entry.payload)
    .bind(entry.timing.fetched_at)
    .bind(entry.timing.expires_at)
    .bind(entry.timing.stale_until)
    .bind(entry.data_as_of)
    .execute(pool)
    .await?;
    Ok(())
}

/// Deletes every row that can no longer be served: past its stale window, or
/// older than its source's ceiling. Returns how many rows were deleted.
pub(crate) async fn purge(
    pool: &PgPool,
    now: OffsetDateTime,
    ceilings: impl Iterator<Item = (SourceId, Duration)>,
) -> Result<u64, sqlx::Error> {
    let mut deleted = sqlx::query("DELETE FROM cache_entries WHERE stale_until <= $1")
        .bind(now)
        .execute(pool)
        .await?
        .rows_affected();
    // Rows written before a ceiling was lowered may still claim a later
    // `stale_until`.
    for (source, max_ttl) in ceilings {
        deleted += sqlx::query("DELETE FROM cache_entries WHERE source = $1 AND fetched_at <= $2")
            .bind(source.as_str())
            .bind(policy::sub(now, max_ttl))
            .execute(pool)
            .await?
            .rows_affected();
    }
    Ok(deleted)
}
