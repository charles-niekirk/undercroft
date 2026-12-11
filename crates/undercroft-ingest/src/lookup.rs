//! Lookups against the loaded datasets.

use sqlx::PgPool;
use undercroft_core::{Bng, Coordinates, Postcode, Uprn, Wgs84};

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

fn coordinates(latitude: f64, longitude: f64, easting: f64, northing: f64) -> Coordinates {
    Coordinates {
        wgs84: Wgs84 {
            latitude,
            longitude,
        },
        bng: Some(Bng { easting, northing }),
    }
}

fn db_uprn(uprn: Uprn) -> i64 {
    // A UPRN has at most 12 digits, well inside i64.
    i64::try_from(uprn.get()).expect("a UPRN fits in i64")
}

fn db_to_uprn(uprn: i64) -> Result<Uprn, LookupError> {
    u64::try_from(uprn)
        .ok()
        .and_then(|value| Uprn::new(value).ok())
        .ok_or_else(|| {
            LookupError::Database(sqlx::Error::Decode(format!("bad UPRN {uprn}").into()))
        })
}

/// The point OS Open UPRN gives for `uprn`, if it lists it.
pub async fn uprn_point(pool: &PgPool, uprn: Uprn) -> Result<Option<UprnPoint>, LookupError> {
    let row: Option<(f64, f64, f64, f64)> = sqlx::query_as(
        "SELECT ST_Y(geog::geometry), ST_X(geog::geometry), ST_X(geom), ST_Y(geom) \
         FROM os_open_uprn WHERE uprn = $1",
    )
    .bind(db_uprn(uprn))
    .fetch_optional(pool)
    .await?;
    Ok(
        row.map(|(latitude, longitude, easting, northing)| UprnPoint {
            uprn,
            coordinates: coordinates(latitude, longitude, easting, northing),
        }),
    )
}

/// A UPRN that ONSUD places in a postcode.
#[derive(Debug, Clone, PartialEq)]
pub struct PostcodeUprn {
    /// The UPRN.
    pub uprn: Uprn,
    /// Its LSOA21 (or, in Scotland, its 2022 data zone), as ONSUD gives it.
    /// A postcode can straddle LSOAs, so this is per UPRN.
    pub lsoa21: Option<String>,
    /// Its point from OS Open UPRN, if OS Open UPRN lists it.
    pub coordinates: Option<Coordinates>,
}

type PostcodeRow = (
    i64,
    Option<String>,
    Option<f64>,
    Option<f64>,
    Option<f64>,
    Option<f64>,
);

/// Every UPRN ONSUD places in `postcode`, in UPRN order, with its point from
/// OS Open UPRN. Needs both datasets loaded.
///
/// ONSUD has no address text, so these are buildings to pick on a map.
pub async fn postcode_uprns(
    pool: &PgPool,
    postcode: &Postcode,
) -> Result<Vec<PostcodeUprn>, LookupError> {
    let rows: Vec<PostcodeRow> = sqlx::query_as(
        "SELECT o.uprn, o.lsoa21, \
                ST_Y(p.geog::geometry), ST_X(p.geog::geometry), ST_X(p.geom), ST_Y(p.geom) \
         FROM onsud o LEFT JOIN os_open_uprn p ON p.uprn = o.uprn \
         WHERE o.postcode = $1 \
         ORDER BY o.uprn",
    )
    .bind(postcode.as_str())
    .fetch_all(pool)
    .await?;

    rows.into_iter()
        .map(|(uprn, lsoa21, latitude, longitude, easting, northing)| {
            Ok(PostcodeUprn {
                uprn: db_to_uprn(uprn)?,
                lsoa21,
                coordinates: match (latitude, longitude, easting, northing) {
                    (Some(lat), Some(lon), Some(e), Some(n)) => Some(coordinates(lat, lon, e, n)),
                    _ => None,
                },
            })
        })
        .collect()
}

/// One square of the radon atlas.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RadonSquare {
    /// The square's south-west corner, in kilometres east of the grid's origin.
    pub easting_km: i32,
    /// The same, in kilometres north.
    pub northing_km: i32,
    /// The highest radon class within the square, 1 to 6.
    pub class_max: i16,
}

/// The atlas squares whose south-west corners lie in the given ranges of
/// kilometres (both ends included), in grid order. A square the atlas does
/// not have is simply absent.
pub async fn radon_squares(
    pool: &PgPool,
    easting_km: std::ops::RangeInclusive<i32>,
    northing_km: std::ops::RangeInclusive<i32>,
) -> Result<Vec<RadonSquare>, LookupError> {
    let rows: Vec<(i32, i32, i16)> = sqlx::query_as(
        "SELECT easting_km, northing_km, class_max FROM radon_grid \
         WHERE easting_km BETWEEN $1 AND $2 AND northing_km BETWEEN $3 AND $4 \
         ORDER BY easting_km, northing_km",
    )
    .bind(*easting_km.start())
    .bind(*easting_km.end())
    .bind(*northing_km.start())
    .bind(*northing_km.end())
    .fetch_all(pool)
    .await?;
    Ok(rows
        .into_iter()
        .map(|(easting_km, northing_km, class_max)| RadonSquare {
            easting_km,
            northing_km,
            class_max,
        })
        .collect())
}
