//! postcodes.io: geocoding a postcode into a [`ReportContext`].
//!
//! Geocoding is not a fan-out [`Source`](undercroft_engine::Source). It runs
//! before the fan-out, and its result decides which sources apply. It is
//! still an upstream call, so it goes through the shared client (timeouts,
//! retries, circuit breaker, fixtures) and the cache (30 days).
//!
//! The report handler (2.6) parses the postcode, calls
//! [`Geocoder::geocode`] and hands the context to the engine.

mod client;
mod context;
mod model;

use std::sync::Arc;
use std::time::Duration;

use time::OffsetDateTime;
use undercroft_cache::{Cache, CacheError, Fetched};
use undercroft_core::{Postcode, ReportQuery, SourceId};
use undercroft_engine::{DEFAULT_GRACE, ReportContext};
use undercroft_upstream::{Instant, UpstreamError};

use crate::{SourcesConfig, SourcesError};
use client::{Lookup, PostcodesClient};
pub use context::Territory;
use model::Record;
pub use model::Terminated;

/// How long a postcode's record is kept. The ONS Postcode Directory changes
/// quarterly, and a postcode's location does not move.
pub const TTL: Duration = Duration::from_hours(30 * 24);

/// Why a postcode could not be geocoded.
///
/// The report handler maps these onto problem+json: [`NotFound`] and
/// [`Terminated`] to `404 postcode-not-found`, [`Unsupported`] to
/// `422 invalid-postcode`, [`Timeout`] to 504 and the rest to a gateway or
/// internal error. `to_string()` is the message to show.
///
/// [`NotFound`]: Self::NotFound
/// [`Terminated`]: Self::Terminated
/// [`Unsupported`]: Self::Unsupported
/// [`Timeout`]: Self::Timeout
#[derive(Debug, Clone, thiserror::Error)]
pub enum GeocodeError {
    /// postcodes.io has no such postcode, current or terminated.
    #[error("the postcode {postcode} was not found; check it for typos")]
    NotFound { postcode: Postcode },
    /// The postcode existed but has been terminated.
    #[error("the postcode {postcode} was terminated{} and is no longer in use", terminated_when(*.terminated))]
    Terminated {
        postcode: Postcode,
        terminated: Terminated,
    },
    /// The postcode is in the Channel Islands or the Isle of Man.
    #[error(
        "the postcode {postcode} is in {territory}, which Undercroft does not support; \
         it covers England, Wales, Scotland and Northern Ireland"
    )]
    Unsupported {
        postcode: Postcode,
        territory: Territory,
    },
    /// postcodes.io failed, was unreachable, or answered with something unusable.
    #[error("the postcode lookup service failed: {0}")]
    Upstream(Arc<UpstreamError>),
    /// The lookup did not finish before the deadline.
    #[error("the postcode lookup did not finish in time")]
    Timeout,
    /// The lookup panicked.
    #[error("the postcode lookup failed unexpectedly: {0}")]
    Panicked(Arc<str>),
}

fn terminated_when(terminated: Terminated) -> String {
    const MONTHS: [&str; 12] = [
        "January",
        "February",
        "March",
        "April",
        "May",
        "June",
        "July",
        "August",
        "September",
        "October",
        "November",
        "December",
    ];
    match (terminated.year_terminated, terminated.month_terminated) {
        (Some(year), Some(month @ 1..=12)) => {
            format!(" in {} {year}", MONTHS[usize::from(month) - 1])
        }
        (Some(year), _) => format!(" in {year}"),
        _ => String::new(),
    }
}

impl GeocodeError {
    /// Whether the postcode itself is at fault, as opposed to the lookup.
    pub fn is_client_error(&self) -> bool {
        matches!(
            self,
            Self::NotFound { .. } | Self::Terminated { .. } | Self::Unsupported { .. }
        )
    }
}

/// A negative or failed lookup, as the cache's fetch error. Negative answers
/// are errors here so that they are never cached: a postcode that is
/// introduced later must not stay "not found" for 30 days.
enum Miss {
    NotFound,
    Terminated(Terminated),
    Upstream(Arc<UpstreamError>),
}

impl From<UpstreamError> for Miss {
    fn from(error: UpstreamError) -> Self {
        Self::Upstream(Arc::new(error))
    }
}

/// Turns postcodes into [`ReportContext`]s. Cheap to clone.
#[derive(Debug, Clone)]
pub struct Geocoder {
    cache: Cache,
    client: PostcodesClient,
}

impl Geocoder {
    pub fn new(cache: Cache, config: &SourcesConfig) -> Result<Self, SourcesError> {
        Ok(Self {
            cache,
            client: PostcodesClient::new(&config.upstream, config.postcodes_url.as_ref())?,
        })
    }

    /// The context for `query`: its postcode's centroid, country, district
    /// and LSOA, at `POSTCODE_CENTROID_ONLY` precision and with no UPRN. (A
    /// UPRN in the query stays in `query.uprn`; resolving it to a building is
    /// 3.3's job.)
    ///
    /// Everything, waiting on a lookup another report started included, ends
    /// by `deadline`. The upstream call gets the engine's grace period less,
    /// so the cache can still serve a stale record when it times out.
    pub async fn geocode(
        &self,
        query: ReportQuery,
        deadline: Instant,
    ) -> Result<ReportContext, GeocodeError> {
        let postcode = query.postcode.clone();
        if let Some(territory) = Territory::of_postcode(&postcode) {
            return Err(GeocodeError::Unsupported {
                postcode,
                territory,
            });
        }

        let client = self.client.clone();
        let lookup_postcode = postcode.clone();
        let upstream_deadline = deadline
            .checked_sub(DEFAULT_GRACE)
            .unwrap_or_else(Instant::now);
        let key = format!("postcode/{postcode}");
        let fetch = self
            .cache
            .get_or_fetch(SourceId::PostcodesIo, &key, TTL, move || async move {
                match client.lookup(&lookup_postcode, upstream_deadline).await? {
                    Lookup::Found(record) => Ok(Fetched::new(record)),
                    Lookup::Terminated(terminated) => Err(Miss::Terminated(terminated)),
                    Lookup::NotFound => Err(Miss::NotFound),
                }
            });
        let cached = tokio::time::timeout_at(deadline, fetch)
            .await
            .map_err(|_| GeocodeError::Timeout)?
            .map_err(|error| match error {
                CacheError::Fetch(miss) => match &*miss {
                    Miss::NotFound => GeocodeError::NotFound {
                        postcode: postcode.clone(),
                    },
                    Miss::Terminated(terminated) => GeocodeError::Terminated {
                        postcode: postcode.clone(),
                        terminated: *terminated,
                    },
                    Miss::Upstream(error) => GeocodeError::Upstream(Arc::clone(error)),
                },
                CacheError::Panicked(message) => GeocodeError::Panicked(message),
            })?;
        let record: Record = cached.value;

        context::context(query, &record, OffsetDateTime::now_utc().year())
    }
}
