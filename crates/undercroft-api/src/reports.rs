//! `GET /v1/report` and `GET /v1/sources`.
//!
//! A report geocodes the postcode, then runs every registered source through
//! the engine, all within the engine's deadline. The assembled report is kept
//! for as long as the engine says it may be ([`Run::cache_for`]): the shortest
//! TTL among the sources used, and not at all while a card is stale or a
//! source failed in a way the next request may put right.

use std::{iter, sync::Arc, time::Duration};

use axum::{
    Json,
    extract::{Query, State, rejection::QueryRejection},
    response::{IntoResponse as _, Response},
};
use moka::{Expiry, future::Cache};
use serde::{Deserialize, Serialize};
use sqlx::PgPool;
use time::OffsetDateTime;
use undercroft_cache::json_weight;
use undercroft_core::{Postcode, PropertyReport, ReportQuery, SourceInfo};
use undercroft_engine::{Engine, ReportContext, Run};
use undercroft_sources::{epc::Epc, postcodes::Geocoder};
use undercroft_upstream::Instant;
use utoipa::ToSchema;

use crate::{
    ApiError, AppState, Problem,
    addresses::{self, AddressList},
    uprn,
};

/// How many bytes of assembled reports are kept in memory by default, each
/// weighed as its JSON length. A full report is 20–40 KB, so this holds a
/// few thousand of them.
pub const DEFAULT_REPORT_BYTES: u64 = 64 * 1024 * 1024;

/// How often a report stream that has nothing to send sends a comment, by
/// default. A report takes at most the engine's deadline (6 s by default), so
/// this is short enough to be sent at least once while a slow source runs.
pub const DEFAULT_STREAM_KEEP_ALIVE: Duration = Duration::from_secs(3);

/// Builds reports: the geocoder, the engine with its registered sources, and
/// the cache of assembled reports. Cheap to clone.
#[derive(Debug, Clone)]
pub struct Reports {
    engine: Engine,
    geocoder: Geocoder,
    cache: Cache<ReportQuery, Cached>,
    /// The database holding OS Open UPRN and ONSUD, for `?uprn=` and the
    /// address picker.
    uprns: Option<PgPool>,
    /// The deployment's one EPC client, for the address picker.
    epc: Option<Epc>,
    stream_keep_alive: Duration,
}

/// A new report, geocoded and ready for its fan-out.
#[derive(Debug)]
pub(crate) struct Prepared {
    pub(crate) query: ReportQuery,
    pub(crate) ctx: ReportContext,
    /// The report's deadline, which geocoding has already spent part of.
    pub(crate) deadline: Instant,
    /// The UPRN lookup failed, so the report must not be cached.
    pub(crate) lookup_failed: bool,
}

/// An assembled report and how long it may be served again.
#[derive(Debug, Clone)]
struct Cached {
    report: Arc<PropertyReport>,
    ttl: Duration,
    /// When the TTL runs out by the engine's [clock](Engine::clock), which is
    /// what serving decides by. The cache's own expiry, on the system clock,
    /// only frees the memory.
    expires_at: OffsetDateTime,
}

/// Each report is dropped after its own TTL.
struct ReportTtl;

impl Expiry<ReportQuery, Cached> for ReportTtl {
    fn expire_after_create(
        &self,
        _query: &ReportQuery,
        cached: &Cached,
        _created_at: std::time::Instant,
    ) -> Option<Duration> {
        Some(cached.ttl)
    }

    fn expire_after_update(
        &self,
        _query: &ReportQuery,
        cached: &Cached,
        _updated_at: std::time::Instant,
        _current: Option<Duration>,
    ) -> Option<Duration> {
        Some(cached.ttl)
    }
}

impl Reports {
    /// Reports geocoded by `geocoder` and assembled by `engine`, keeping up to
    /// [`DEFAULT_REPORT_BYTES`] of them.
    pub fn new(engine: Engine, geocoder: Geocoder) -> Self {
        Self::with_max_bytes(engine, geocoder, DEFAULT_REPORT_BYTES)
    }

    /// [`new`](Self::new), keeping up to `max_bytes` of assembled reports,
    /// each weighed as its JSON length.
    pub fn with_max_bytes(engine: Engine, geocoder: Geocoder, max_bytes: u64) -> Self {
        Self {
            engine,
            geocoder,
            cache: Cache::builder()
                .name("reports")
                .max_capacity(max_bytes)
                .weigher(|_query: &ReportQuery, cached: &Cached| json_weight(&*cached.report))
                .expire_after(ReportTtl)
                .build(),
            uprns: None,
            epc: None,
            stream_keep_alive: DEFAULT_STREAM_KEEP_ALIVE,
        }
    }

    /// Lists the EPC register's addresses in the address picker, with `epc`,
    /// which must be the deployment's one client (`Epc::new` on the same
    /// config the sources were registered with), so they share its rate
    /// limit.
    #[must_use]
    pub fn with_epc(mut self, epc: Epc) -> Self {
        self.epc = Some(epc);
        self
    }

    /// Reads OS Open UPRN and ONSUD (loaded by `undercroft ingest`) from
    /// `pool`, so a report for a UPRN in its postcode is at building
    /// precision. Without it, every `?uprn=` report is at the postcode's
    /// centre, with a note.
    #[must_use]
    pub fn with_uprn_lookup(mut self, pool: PgPool) -> Self {
        self.uprns = Some(pool);
        self
    }

    /// The report for `query`: a cached one if it is still good, else a new
    /// one, ready within the engine's deadline from now.
    ///
    /// A cached report keeps its `generated_at` and each card's
    /// `retrieved_at`, but every card fetched live for it is served as
    /// `cached`.
    pub async fn report(&self, query: ReportQuery) -> Result<Arc<PropertyReport>, ApiError> {
        if let Some(report) = self.cached(&query).await {
            return Ok(report);
        }
        let Prepared {
            query,
            ctx,
            deadline,
            lookup_failed,
        } = self.prepare(query).await?;
        let run = self.engine.run_until(ctx, deadline).await;
        Ok(Arc::new(self.keep(query, lookup_failed, run).await))
    }

    /// The cached report for `query`, if it is still good.
    pub(crate) async fn cached(&self, query: &ReportQuery) -> Option<Arc<PropertyReport>> {
        let cached = self.cache.get(query).await?;
        if self.engine.clock().now() < cached.expires_at {
            return Some(cached.report);
        }
        self.cache.invalidate(query).await;
        None
    }

    /// Everything a new report for `query` needs before its fan-out: the
    /// geocode and, with a UPRN, its lookup, all within the engine's
    /// deadline from now. A postcode that cannot be geocoded fails here.
    pub(crate) async fn prepare(&self, query: ReportQuery) -> Result<Prepared, ApiError> {
        let deadline = Instant::now() + self.engine.deadline();
        let ctx = self.geocoder.geocode(query.clone(), deadline).await?;
        let (ctx, lookup_failed) = uprn::resolve(self.uprns.as_ref(), ctx, deadline).await;
        Ok(Prepared {
            query,
            ctx,
            deadline,
            lookup_failed,
        })
    }

    /// Caches `run`'s report for `query` for as long as the engine says it
    /// may be served again, and returns it. Nothing is kept when the UPRN
    /// lookup failed ([`Prepared::lookup_failed`]).
    pub(crate) async fn keep(
        &self,
        query: ReportQuery,
        lookup_failed: bool,
        run: Run,
    ) -> PropertyReport {
        let Run { report, cache_for } = run;
        // A UPRN lookup that failed may work next time: keep nothing.
        let cache_for = cache_for.filter(|_| !lookup_failed);
        if let Some(ttl) = cache_for.filter(|ttl| !ttl.is_zero()) {
            // Kept as it will be served again: what was live now is cached.
            let cached = Cached {
                report: Arc::new(report.clone().served_from_cache()),
                ttl,
                expires_at: self.engine.clock().now() + ttl,
            };
            self.cache.insert(query, cached).await;
        }
        report
    }

    /// The engine that builds reports.
    pub(crate) fn engine(&self) -> &Engine {
        &self.engine
    }

    /// How often a report stream with nothing to send sends a comment.
    pub(crate) fn stream_keep_alive(&self) -> Duration {
        self.stream_keep_alive
    }

    /// Sends a comment on a report stream that has sent nothing for
    /// `interval`, so proxies keep the connection open. Default
    /// [`DEFAULT_STREAM_KEEP_ALIVE`].
    #[must_use]
    pub fn with_stream_keep_alive(mut self, interval: Duration) -> Self {
        self.stream_keep_alive = interval;
        self
    }

    /// The buildings in `postcode`, to choose one from: see
    /// [`addresses`](crate::addresses).
    pub async fn addresses(&self, postcode: Postcode) -> Result<AddressList, ApiError> {
        let deadline = Instant::now() + self.engine.deadline();
        let ctx = self
            .geocoder
            .geocode(addresses::query(postcode.clone()), deadline)
            .await?;
        let (epc, uprns) = tokio::join!(
            addresses::epc_listing(
                &self.engine,
                self.epc.as_ref(),
                ctx.country,
                &postcode,
                deadline
            ),
            addresses::uprn_listing(self.uprns.as_ref(), ctx.country, &postcode),
        );
        Ok(addresses::list(
            ctx.query.postcode,
            ctx.country,
            ctx.coordinates,
            ctx.attributions,
            &epc,
            &uprns,
        ))
    }

    /// Every upstream source: postcodes.io first, then the engine's sources
    /// in registration order.
    pub fn sources(&self) -> Vec<SourceInfo> {
        iter::once(self.geocoder.source_info())
            .chain(self.engine.sources())
            .collect()
    }
}

/// The query string as sent, parsed by hand so that every mistake in it is a
/// problem+json error rather than axum's plain-text rejection.
#[derive(Debug, Deserialize)]
pub(crate) struct RawReportQuery {
    postcode: Option<String>,
    uprn: Option<String>,
}

/// How much of a rejected value a problem's detail repeats.
const ECHO_LIMIT: usize = 24;

pub(crate) fn echo(value: &str) -> String {
    let value = value.trim();
    match value.char_indices().nth(ECHO_LIMIT) {
        Some((end, _)) => format!("{}…", &value[..end]),
        None => value.to_owned(),
    }
}

impl TryFrom<RawReportQuery> for ReportQuery {
    type Error = ApiError;

    fn try_from(raw: RawReportQuery) -> Result<Self, ApiError> {
        let present = |value: Option<String>| value.filter(|v| !v.trim().is_empty());

        let Some(postcode) = present(raw.postcode) else {
            return Err(ApiError::InvalidPostcode(
                "a `postcode` is required, e.g. `BA1 1LN`".to_owned(),
            ));
        };
        let postcode = postcode.parse().map_err(|_| {
            ApiError::InvalidPostcode(format!("`{}` is not a valid UK postcode", echo(&postcode)))
        })?;
        let uprn = present(raw.uprn)
            .map(|uprn| {
                uprn.trim().parse().map_err(|_| {
                    ApiError::InvalidUprn(format!(
                        "`{}` is not a valid UPRN (expected 1 to 12 digits, not all zero)",
                        echo(&uprn)
                    ))
                })
            })
            .transpose()?;
        Ok(Self { postcode, uprn })
    }
}

/// The report query in a request's query string.
pub(crate) fn report_query(
    query: Result<Query<RawReportQuery>, QueryRejection>,
) -> Result<ReportQuery, ApiError> {
    let Query(raw) = query.map_err(|rejection| {
        ApiError::InvalidPostcode(format!(
            "the query string could not be read: {}",
            rejection.body_text()
        ))
    })?;
    ReportQuery::try_from(raw)
}

pub(crate) fn reports(state: &AppState) -> Result<&Reports, ApiError> {
    state
        .reports
        .as_ref()
        .ok_or_else(|| ApiError::NotReady("reports are not configured".to_owned()))
}

/// The Catch Cards for a property.
///
/// Geocodes the postcode, then asks every source that covers its nation, all
/// within the report deadline (6 seconds by default). A source that fails, is
/// slow, or does not cover the property still contributes a card, as
/// `UNAVAILABLE` with its reason, so a report is returned even when some
/// sources are down. Only a postcode that cannot be geocoded fails the request.
///
/// With `uprn`, the report is for that building (precision `BUILDING_UPRN`,
/// its point from OS Open UPRN) when the ONS UPRN Directory places it in the
/// postcode. Otherwise, including for a UPRN listed under another postcode and
/// in Northern Ireland, the report is for the postcode's centre and
/// `precision_note` says why. Pick a UPRN from
/// `GET /v1/postcodes/{postcode}/addresses`.
#[utoipa::path(
    get,
    path = "/report",
    tag = "reports",
    params(ReportQuery),
    responses(
        (status = 200, description = "The report", body = PropertyReport),
        (
            status = 404,
            description = "The postcode is unknown, terminated, or has no location yet \
                (`postcode-not-found`)",
            body = Problem,
            content_type = "application/problem+json",
        ),
        (
            status = 422,
            description = "The postcode or UPRN is invalid (`invalid-postcode`, \
                `invalid-uprn`), or the postcode is in the Channel Islands or the Isle of Man \
                (`unsupported-territory`)",
            body = Problem,
            content_type = "application/problem+json",
        ),
        (
            status = 500,
            description = "An unexpected error (`internal`)",
            body = Problem,
            content_type = "application/problem+json",
        ),
        (
            status = 503,
            description = "The postcode lookup service is down (`geocoder-unavailable`), or \
                reports are not configured (`not-ready`)",
            body = Problem,
            content_type = "application/problem+json",
        ),
        (
            status = 504,
            description = "The postcode lookup did not finish in time, or the request ran past \
                the server's time limit (`timeout`)",
            body = Problem,
            content_type = "application/problem+json",
        ),
    ),
)]
pub(crate) async fn report(
    State(state): State<AppState>,
    query: Result<Query<RawReportQuery>, QueryRejection>,
) -> Result<Response, ApiError> {
    // A bad query is the client's to fix, configured server or not.
    let query = report_query(query)?;
    let report = reports(&state)?.report(query).await?;
    Ok(Json(report.as_ref()).into_response())
}

/// Every upstream source the service uses.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct SourceList {
    /// postcodes.io first, then the report sources in a stable order.
    pub sources: Vec<SourceInfo>,
}

/// The upstream sources behind reports: what each covers, how long its data
/// is cached, its licence and attribution, and its circuit breaker's state.
#[utoipa::path(
    get,
    path = "/sources",
    tag = "reports",
    responses(
        (status = 200, description = "The sources", body = SourceList),
        (
            status = 500,
            description = "An unexpected error (`internal`)",
            body = Problem,
            content_type = "application/problem+json",
        ),
        (
            status = 503,
            description = "Reports are not configured (`not-ready`)",
            body = Problem,
            content_type = "application/problem+json",
        ),
    ),
)]
pub(crate) async fn sources(State(state): State<AppState>) -> Result<Json<SourceList>, ApiError> {
    Ok(Json(SourceList {
        sources: reports(&state)?.sources(),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(postcode: Option<&str>, uprn: Option<&str>) -> Result<ReportQuery, ApiError> {
        ReportQuery::try_from(RawReportQuery {
            postcode: postcode.map(str::to_owned),
            uprn: uprn.map(str::to_owned),
        })
    }

    #[test]
    fn a_postcode_is_normalised_and_a_blank_uprn_ignored() {
        let query = parse(Some(" ba11ln "), Some("")).unwrap();
        assert_eq!(query.postcode.as_str(), "BA1 1LN");
        assert_eq!(query.uprn, None);

        let query = parse(Some("BA1 1LN"), Some("100121112345")).unwrap();
        assert_eq!(query.uprn.unwrap().to_string(), "100121112345");
    }

    #[test]
    fn a_missing_or_invalid_postcode_is_rejected() {
        assert!(matches!(
            parse(None, None),
            Err(ApiError::InvalidPostcode(detail)) if detail.contains("required")
        ));
        assert!(matches!(
            parse(Some("  "), None),
            Err(ApiError::InvalidPostcode(detail)) if detail.contains("required")
        ));
        assert!(matches!(
            parse(Some("NOT A POSTCODE"), None),
            Err(ApiError::InvalidPostcode(detail)) if detail.contains("`NOT A POSTCODE`")
        ));
    }

    #[test]
    fn an_invalid_uprn_is_rejected() {
        assert!(matches!(
            parse(Some("BA1 1LN"), Some("12x")),
            Err(ApiError::InvalidUprn(detail)) if detail.contains("`12x`")
        ));
        assert!(matches!(
            parse(Some("BA1 1LN"), Some("0")),
            Err(ApiError::InvalidUprn(_))
        ));
    }

    #[test]
    fn long_values_are_echoed_truncated() {
        let long = "X".repeat(100);
        let Err(ApiError::InvalidPostcode(detail)) = parse(Some(&long), None) else {
            panic!("expected an invalid postcode");
        };
        assert!(
            detail.contains(&format!("`{}…`", "X".repeat(ECHO_LIMIT))),
            "{detail}"
        );
    }
}
