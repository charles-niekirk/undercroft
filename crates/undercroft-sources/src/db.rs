//! Reads of the bulk datasets `undercroft ingest` loads into PostGIS.

use sqlx::PgPool;
use time::{Date, OffsetDateTime};
use undercroft_core::Freshness;
use undercroft_engine::{Fetcher, Retrieval, SourceError};
use undercroft_upstream::UpstreamError;

/// A database read, cut off at the fetcher's deadline. A failed read is an
/// upstream error like any other: the engine shows the source `UNAVAILABLE`.
pub(crate) async fn within<T>(
    fx: &Fetcher,
    read: impl Future<Output = Result<T, sqlx::Error>>,
) -> Result<T, SourceError> {
    match tokio::time::timeout_at(fx.deadline(), read).await {
        Ok(Ok(value)) => Ok(value),
        Ok(Err(error)) => Err(UpstreamError::decode(error).into()),
        Err(_) => Err(UpstreamError::Timeout.into()),
    }
}

/// The `datasets` row of a loaded dataset: its release and when it was
/// loaded.
pub(crate) async fn release(
    pool: &PgPool,
    name: &str,
) -> Result<Option<(String, OffsetDateTime)>, sqlx::Error> {
    sqlx::query_as("SELECT version, loaded_at FROM datasets WHERE name = $1")
        .bind(name)
        .fetch_optional(pool)
        .await
}

/// How data read from a loaded dataset was retrieved: when it was loaded,
/// dated `data_as_of`.
pub(crate) fn retrieval(loaded_at: OffsetDateTime, data_as_of: Date) -> Retrieval {
    Retrieval {
        retrieved_at: loaded_at,
        freshness: Freshness::Cached,
        data_as_of: Some(data_as_of),
    }
}
