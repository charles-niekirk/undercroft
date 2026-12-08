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
use undercroft_cache::{Cache, CacheError, Cached, Fetched};
use undercroft_core::{OGL_V3, Postcode, ReportQuery, SourceId, SourceInfo};
use undercroft_engine::{ReportContext, Retrieval, circuit, coverage};
use undercroft_upstream::{Instant, UpstreamError};

use crate::{SourcesConfig, SourcesError};
use client::{Lookup, PostcodesClient};
pub use context::{Territory, is_lsoa21_code};
use model::Record;
pub use model::Terminated;

/// How long a postcode's record is kept. The ONS Postcode Directory changes
/// quarterly, and a postcode's location does not move.
pub const TTL: Duration = Duration::from_hours(30 * 24);

/// How long a lookup may take upstream. It runs as a cache flight shared by
/// every report asking for the postcode, and keeps going after a caller whose
/// own deadline passes, so the record is cached for the next request.
const LOOKUP_TIMEOUT: Duration = Duration::from_secs(5);

/// How long a report waits on a lookup before settling for a stale record,
/// if the cache has one. The geocode shares the report's deadline with every
/// source, so a slow postcodes.io must not use up the sources' time.
pub const STALE_AFTER: Duration = Duration::from_secs(2);

/// Why a postcode could not be geocoded.
///
/// Each variant says how the report handler (2.6) maps it onto problem+json.
/// `to_string()` is the message to show. Every variant but the last three is
/// the postcode's doing; [`is_client_error`](Self::is_client_error) says which.
#[derive(Debug, Clone, thiserror::Error)]
pub enum GeocodeError {
    /// postcodes.io has no such postcode, current or terminated.
    ///
    /// Maps to 404 `postcode-not-found`.
    #[error("the postcode {postcode} was not found; check it for typos")]
    NotFound { postcode: Postcode },
    /// The postcode existed but has been terminated.
    ///
    /// Maps to 404 `postcode-not-found`.
    #[error("the postcode {postcode} was terminated{} and is no longer in use", terminated_when(*.terminated))]
    Terminated {
        postcode: Postcode,
        terminated: Terminated,
    },
    /// The postcode is valid but has no location yet: postcodes.io knows it
    /// without coordinates, as it does for some newly added postcodes. Not
    /// cached, so the next request sees the coordinates once they are added.
    ///
    /// Maps to 404 `postcode-not-found`.
    #[error("the postcode {postcode} is valid but has no location in national data yet")]
    NoLocation { postcode: Postcode },
    /// The postcode is valid but in the Channel Islands or the Isle of Man,
    /// which Undercroft does not cover. It is not an invalid postcode.
    ///
    /// Maps to 422 `unsupported-territory`.
    #[error(
        "the postcode {postcode} is in {territory}, which Undercroft does not support; \
         it covers England, Wales, Scotland and Northern Ireland"
    )]
    Unsupported {
        postcode: Postcode,
        territory: Territory,
    },
    /// The lookup did not finish before the deadline.
    ///
    /// Maps to 504 `timeout`.
    #[error("the postcode lookup did not finish in time")]
    Timeout,
    /// postcodes.io failed (a 5xx, a 429, an open circuit breaker), was
    /// unreachable, or answered with something unusable.
    ///
    /// Maps to 503 `geocoder-unavailable`.
    #[error("the postcode lookup service failed: {0}")]
    Upstream(Arc<UpstreamError>),
    /// The lookup panicked.
    ///
    /// Maps to 503, like [`Upstream`](Self::Upstream).
    #[error("the postcode lookup failed unexpectedly: {0}")]
    Panicked(Arc<str>),
}

impl GeocodeError {
    /// An upstream failure, as a [`Timeout`](Self::Timeout) if the upstream
    /// call ran out of time. (A caller whose own deadline passes first gets
    /// [`Timeout`](Self::Timeout) from the cache instead.)
    fn from_upstream(error: Arc<UpstreamError>) -> Self {
        if matches!(*error, UpstreamError::Timeout) {
            Self::Timeout
        } else {
            Self::Upstream(error)
        }
    }

    /// Whether the postcode itself is at fault (404 or 422), as opposed to
    /// the lookup.
    pub fn is_client_error(&self) -> bool {
        matches!(
            self,
            Self::NotFound { .. }
                | Self::Terminated { .. }
                | Self::NoLocation { .. }
                | Self::Unsupported { .. }
        )
    }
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

/// A negative or failed lookup, as the cache's fetch error. Negative answers
/// are errors here so that they are never cached: a postcode that is
/// introduced later must not stay "not found" for 30 days.
///
/// This also means a stale entry can answer for a postcode that has since
/// been terminated: the cache serves an expired entry (for up to its 7-day
/// stale window) whenever the fetch errs, and a 404 is an error to it. The
/// postcode's location is still right, so that is acceptable.
enum Miss {
    NotFound,
    Terminated(Terminated),
    /// A record that cannot be turned into a context: no coordinates yet, or
    /// nonsense. Not cached, so it cannot be pinned for 30 days; the next
    /// request asks again.
    Unusable(GeocodeError),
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
    ttl: Duration,
    stale_after: Duration,
}

impl Geocoder {
    pub fn new(cache: Cache, config: &SourcesConfig) -> Result<Self, SourcesError> {
        Ok(Self {
            cache,
            client: PostcodesClient::new(&config.upstream, config.postcodes_url.as_ref())?,
            ttl: TTL,
            stale_after: STALE_AFTER,
        })
    }

    /// Keeps records for `ttl` instead of [`TTL`] (the cache's own ceilings
    /// still apply). For tests that need records to expire.
    #[must_use]
    pub fn with_ttl(mut self, ttl: Duration) -> Self {
        self.ttl = ttl;
        self
    }

    /// Waits `stale_after` instead of [`STALE_AFTER`] before settling for a
    /// stale record.
    #[must_use]
    pub fn with_stale_after(mut self, stale_after: Duration) -> Self {
        self.stale_after = stale_after;
        self
    }

    /// postcodes.io as `GET /v1/sources` lists it, beside the fan-out sources:
    /// it covers the whole UK, and every report depends on it.
    pub fn source_info(&self) -> SourceInfo {
        SourceInfo {
            id: SourceId::PostcodesIo,
            name: SourceId::PostcodesIo.name().to_owned(),
            coverage: coverage::UNITED_KINGDOM.to_vec(),
            ttl_seconds: self
                .cache
                .ttl_for(SourceId::PostcodesIo, self.ttl)
                .as_secs(),
            licence: OGL_V3.to_owned(),
            url: "https://postcodes.io/".to_owned(),
            attributions: vec![context::attribution(OffsetDateTime::now_utc().year())],
            circuit: circuit(&[self.client.breaker_state()]),
        }
    }

    /// The cached record for `postcode`, or a lookup (shared with any other
    /// report asking for it) waited on until `until`.
    async fn lookup(
        &self,
        key: &str,
        postcode: &Postcode,
        until: Instant,
    ) -> Result<Cached<Record>, CacheError<Miss>> {
        let client = self.client.clone();
        let postcode = postcode.clone();
        self.cache
            .get_or_fetch_until(
                SourceId::PostcodesIo,
                key,
                self.ttl,
                until,
                move || async move {
                    // The lookup is a cache flight that other reports may
                    // join, so it has its own deadline, not this caller's.
                    let upstream_deadline = Instant::now() + LOOKUP_TIMEOUT;
                    // Not found and terminated are returned as fetch errors, so
                    // they are never cached (a postcode introduced later must be
                    // found). The catch: the cache serves a stale entry whenever
                    // a fetch errs, so a postcode found earlier keeps geocoding
                    // for up to the 7-day stale window after it is terminated.
                    // Its location is still right, so that is acceptable for now.
                    match client.lookup(&postcode, upstream_deadline).await? {
                        Lookup::Found(record) => {
                            // A record without a usable point is an error too, so
                            // it is not cached for 30 days; a stale entry from
                            // before still answers in its place.
                            context::check(&postcode, &record).map_err(Miss::Unusable)?;
                            Ok(Fetched::new(record))
                        }
                        Lookup::Terminated(terminated) => Err(Miss::Terminated(terminated)),
                        Lookup::NotFound => Err(Miss::NotFound),
                    }
                },
            )
            .await
    }

    /// The context for `query`: its postcode's centroid, country, district
    /// and LSOA, at `POSTCODE_CENTROID_ONLY` precision and with no UPRN. (A
    /// UPRN in the query stays in `query.uprn`; resolving it to a building is
    /// 3.3's job.)
    ///
    /// A lookup still running after [`STALE_AFTER`] gives way to a stale
    /// record, if the cache has one, so the sources keep most of the report's
    /// time. Without one it is waited on until `deadline`, which ends
    /// everything (waiting on a lookup another report started included). The
    /// lookup itself carries on and caches what it finds for the next request.
    /// The context's [`geocode`](ReportContext::geocode) says how the record
    /// was retrieved.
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

        // Wait on the lookup until `stale_by`, then settle for a stale record
        // if the cache has one, so a slow postcodes.io does not eat the
        // sources' time. With nothing to fall back on, keep waiting on the
        // same lookup until the deadline.
        let key = format!("postcode/{postcode}");
        let stale_by = deadline.min(Instant::now() + self.stale_after);
        let mut looked_up = self.lookup(&key, &postcode, stale_by).await;
        if matches!(looked_up, Err(CacheError::TimedOut)) && stale_by < deadline {
            looked_up = self.lookup(&key, &postcode, deadline).await;
        }
        let cached = looked_up.map_err(|error| match error {
            CacheError::Fetch(miss) => match &*miss {
                Miss::NotFound => GeocodeError::NotFound {
                    postcode: postcode.clone(),
                },
                Miss::Terminated(terminated) => GeocodeError::Terminated {
                    postcode: postcode.clone(),
                    terminated: *terminated,
                },
                Miss::Unusable(error) => error.clone(),
                Miss::Upstream(error) => GeocodeError::from_upstream(Arc::clone(error)),
            },
            CacheError::Panicked(message) => GeocodeError::Panicked(message),
            CacheError::TimedOut => GeocodeError::Timeout,
        })?;
        let geocode = Retrieval {
            retrieved_at: cached.retrieved_at,
            freshness: cached.freshness,
            data_as_of: cached.data_as_of,
        };
        let record: Record = cached.value;

        let mut ctx = context::context(query, &record, OffsetDateTime::now_utc().year())?;
        ctx.geocode = Some(geocode);
        Ok(ctx)
    }
}
