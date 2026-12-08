//! Lookups against the loaded datasets.

use sqlx::PgPool;
use undercroft_core::{Bng, Coordinates, Uprn, Wgs84};

/// A lookup that could not be answered.
#[derive(Debug, thiserror::Error)]
pub enum LookupError {
    /// The dataset's table has not been loaded yet.
    #[error("the {table} table has not been loaded; run `undercroft ingest`")]
    NotLoaded {
        /// The missing table.
        table: String,
    },

    /// The query failed.
    #[error("database error")]
    Database(#[source] sqlx::Error),
}

impl From<sqlx::Error> for LookupError {
    fn from(error: sqlx::Error) -> Self {
        // 42P01: undefined_table.
        if let Some(db) = error.as_database_error()
            && db.code().as_deref() == Some("42P01")
        {
            let table = db
                .message()
                .split('"')
                .nth(1)
                .unwrap_or("dataset")
                .to_owned();
            return Self::NotLoaded { table };
        }
        Self::Database(error)
    }
}

/// A UPRN's point from OS Open UPRN.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct UprnPoint {
    /// The UPRN.
    pub uprn: Uprn,
    /// Its point, in WGS84 and British National Grid, as OS publishes them.
    pub coordinates: Coordinates,
}

type PointRow = (i64, f64, f64, f64, f64);

/// Selects a [`PointRow`] from `os_open_uprn` aliased `p`.
const POINT_COLUMNS: &str =
    "p.uprn, ST_Y(p.geog::geometry), ST_X(p.geog::geometry), ST_X(p.geom), ST_Y(p.geom)";

fn point(
    (uprn, latitude, longitude, easting, northing): PointRow,
) -> Result<UprnPoint, LookupError> {
    let uprn = u64::try_from(uprn)
        .ok()
        .and_then(|value| Uprn::new(value).ok())
        .ok_or_else(|| {
            LookupError::Database(sqlx::Error::Decode(format!("bad UPRN {uprn}").into()))
        })?;
    Ok(UprnPoint {
        uprn,
        coordinates: Coordinates {
            wgs84: Wgs84 {
                latitude,
                longitude,
            },
            bng: Some(Bng { easting, northing }),
        },
    })
}

fn db_uprn(uprn: Uprn) -> i64 {
    // A UPRN has at most 12 digits, well inside i64.
    i64::try_from(uprn.get()).expect("a UPRN fits in i64")
}

/// The point OS Open UPRN gives for `uprn`, if it lists it.
pub async fn uprn_point(pool: &PgPool, uprn: Uprn) -> Result<Option<UprnPoint>, LookupError> {
    let row: Option<PointRow> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT {POINT_COLUMNS} FROM os_open_uprn p WHERE p.uprn = $1"
    )))
    .bind(db_uprn(uprn))
    .fetch_optional(pool)
    .await?;
    row.map(point).transpose()
}
