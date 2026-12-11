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
    Ok(undercroft_ingest::loaded_dataset(pool, name)
        .await?
        .map(|loaded| (loaded.version, loaded.loaded_at)))
}

/// How data read from a loaded dataset was retrieved: read now, from a
/// stored copy, of the release dated `data_as_of`.
///
/// Not stamped with the load time: the report's TTL runs from
/// `retrieved_at`, so a release loaded more than a TTL ago (IMD is loaded
/// once) would leave every report uncached for good. The release's own date
/// is `data_as_of`, and the load time is in the `datasets` table.
pub(crate) fn retrieval(fx: &Fetcher, data_as_of: Date) -> Retrieval {
    Retrieval {
        retrieved_at: fx.now(),
        freshness: Freshness::Cached,
        data_as_of: Some(data_as_of),
    }
}
