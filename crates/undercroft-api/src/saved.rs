//! Saved reports: `POST /v1/reports` and `GET /v1/reports/{id}`.
//!
//! A saved report is a snapshot of the report `GET /v1/report` gives, kept in
//! Postgres (`saved_reports`) to share or export, and returned exactly as it
//! was saved, with each card's original `retrieved_at`, `data_as_of` and
//! `cached` and `stale` flags.
//!
//! - **Ids** are `rpt_` and 48 hex digits: 192 bits from the OS CSPRNG, never
//!   sequential and never derived from the postcode or UPRN. Only their
//!   SHA-256 is stored. An id is a capability: whoever holds one, with an API
//!   key, can read the report.
//! - **Keys:** saving and fetching are both under `/v1`, so both need an API
//!   key and count against its rate limit. Fetching takes any live key, not
//!   only the one that saved the report, so a client can share a saved report
//!   with its own users. Reports hold licensed data (attributions required)
//!   and EPC data, which is personal data, so they are never public.
//! - **Expiry** is the earliest of [`SAVED_REPORT_TTL`] after saving and, for
//!   each card whose source's terms limit how long its data may be held, as
//!   long as the cache keeps that data ([`Engine::retention_limit`]: Ofcom 14
//!   days, EPC its 30-day TTL) after it was fetched. The whole snapshot
//!   expires then; no card is held longer than the cache would hold it. See
//!   [`expires_at`].
//! - **Too short to keep:** a report whose snapshot would expire within
//!   [`MIN_SAVED_LIFETIME`] (its restricted data is nearly at its limit) is
//!   not saved: `503 report-expiring`, with `Retry-After` for when that data
//!   will be fetched afresh.
//! - **Who saved it** is recorded (`saved_by`, the API key's row id; `NULL` in
//!   open mode), for per-key quotas and clean-up. It is never returned.
//! - **Per-key cap:** a key may hold at most
//!   [`Config::saved_reports_per_key`](crate::Config::saved_reports_per_key)
//!   unexpired saved reports (`UNDERCROFT_SAVED_REPORTS_PER_KEY`, default
//!   1,000). Past it a save is refused with `429 saved-report-limit` and a
//!   `Retry-After` for when a place frees up. See [`check_quota`].
//! - **Unknown and expired ids** get the same 404, and nothing else.
//! - **Purge:** [`purge_expired`] deletes expired rows. `serve` runs it every
//!   hour ([`spawn_purge_job`]), and a snapshot past its expiry is never
//!   served in the meantime.
//!
//! Ids, postcodes, UPRNs and report bodies are never logged.

use std::{fmt::Write as _, num::NonZeroU32, time::Duration};

use axum::{
    Extension, Json,
    extract::{Path, State, rejection::JsonRejection},
    http::{HeaderValue, StatusCode, header},
    response::{IntoResponse as _, Response},
};
use serde::Serialize;
use serde_json::value::RawValue;
use sha2::{Digest as _, Sha256};
use sqlx::{PgConnection, PgPool};
use time::OffsetDateTime;
use undercroft_core::{PropertyReport, ReportQuery, SourceId};
use utoipa::ToSchema;

use crate::{
    ApiError, AppState, Problem,
    auth::Authenticated,
    reports::{RawReportQuery, reports},
};

/// The longest any saved report is kept. Cards from sources whose terms set a
/// shorter limit make it expire sooner.
pub const SAVED_REPORT_TTL: Duration = Duration::from_hours(30 * 24);

/// The shortest a snapshot may have left when it is saved. A report whose
/// restricted data is closer than this to its limit is not saved.
pub const MIN_SAVED_LIFETIME: Duration = Duration::from_hours(1);

/// Every saved report id starts with this.
const ID_PREFIX: &str = "rpt_";

/// Random bytes in an id: 192 bits.
const ID_BYTES: usize = 24;

/// A saved report, as `POST /v1/reports` and `GET /v1/reports/{id}` return it.
#[derive(Debug, Serialize, ToSchema)]
pub struct SavedReport {
    /// The saved report's id, `rpt_` and 48 hex digits. It is the only way to
    /// fetch the report again: keep it secret from anyone who should not.
    #[schema(example = "rpt_0f1e2d3c4b5a69788796a5b4c3d2e1f00f1e2d3c4b5a6978")]
    pub id: String,
    /// When the report was saved.
    #[serde(with = "time::serde::rfc3339")]
    pub saved_at: OffsetDateTime,
    /// When it expires: it is gone from then on. At most 30 days after it was
    /// saved, and sooner when a card's data may not be held that long.
    #[serde(with = "time::serde::rfc3339")]
    pub expires_at: OffsetDateTime,
    /// The report exactly as it was when saved.
    #[schema(value_type = PropertyReport)]
    pub report: Box<RawValue>,
}

/// A new saved report id.
fn new_id() -> Result<String, ApiError> {
    let mut bytes = [0_u8; ID_BYTES];
    getrandom::fill(&mut bytes).map_err(|error| {
        tracing::error!(%error, "the OS random number generator failed");
        ApiError::Internal
    })?;
    let mut id = String::with_capacity(ID_PREFIX.len() + 2 * ID_BYTES);
    id.push_str(ID_PREFIX);
    for byte in bytes {
        let _ = write!(id, "{byte:02x}");
    }
    Ok(id)
}

/// The stored form of `id`: its SHA-256. `None` for anything that is not a
/// well-formed id, which no saved report can have.
fn id_hash(id: &str) -> Option<[u8; 32]> {
    let hex = id.strip_prefix(ID_PREFIX)?;
    let well_formed = hex.len() == 2 * ID_BYTES
        && hex
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b));
    well_formed.then(|| Sha256::digest(id.as_bytes()).into())
}

/// When a report saved at `saved_at` must expire: [`SAVED_REPORT_TTL`] after
/// saving, or sooner if a card's source limits how long its data may be held
/// (`limit`, [`Engine::retention_limit`](undercroft_engine::Engine::retention_limit)
/// in `serve`). Such a limit runs from when the card's data was fetched (its
/// `retrieved_at`), or from `saved_at` for a card without data
/// (`UNAVAILABLE`). Rounded down to the second.
pub fn expires_at(
    report: &PropertyReport,
    saved_at: OffsetDateTime,
    limit: impl Fn(SourceId) -> Option<Duration>,
) -> OffsetDateTime {
    let mut expires = saved_at + SAVED_REPORT_TTL;
    for card in &report.cards {
        if let Some(limit) = limit(card.source().id) {
            let fetched = card
                .provenance()
                .map_or(saved_at, |provenance| provenance.retrieved_at.min(saved_at));
            expires = expires.min(fetched + limit);
        }
    }
    expires.replace_nanosecond(0).unwrap_or(expires)
}

/// Refuses a snapshot that would have less than [`MIN_SAVED_LIFETIME`] to
/// live: its restricted data is nearly at its limit, and will be fetched
/// afresh once the limit has passed, which `Retry-After` gives.
fn check_lifetime(saved_at: OffsetDateTime, expires_at: OffsetDateTime) -> Result<(), ApiError> {
    let left = expires_at - saved_at;
    if left >= MIN_SAVED_LIFETIME {
        return Ok(());
    }
    let wait = left.whole_seconds().max(0).unsigned_abs() + 1;
    Err(ApiError::ReportExpiring {
        retry_after_secs: wait,
    })
}

/// Refuses a save by the key with row id `key_id` when it already holds
/// `limit` saved reports that have not expired by `now`. `Retry-After` is when
/// enough of them will have expired for one more to fit.
///
/// Run in the save's transaction: it locks the key's `api_keys` row first, so
/// two saves by one key at once are counted one after the other and cannot
/// both take the last place. Saves by other keys are not held up.
async fn check_quota(
    tx: &mut PgConnection,
    key_id: i64,
    limit: NonZeroU32,
    now: OffsetDateTime,
) -> Result<(), ApiError> {
    sqlx::query("SELECT 1 FROM api_keys WHERE id = $1 FOR UPDATE")
        .bind(key_id)
        .execute(&mut *tx)
        .await
        .map_err(|error| database_failed(&error))?;
    let live: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM saved_reports WHERE saved_by = $1 AND expires_at > $2",
    )
    .bind(key_id)
    .bind(now)
    .fetch_one(&mut *tx)
    .await
    .map_err(|error| database_failed(&error))?;
    let over = live - i64::from(limit.get());
    if over < 0 {
        return Ok(());
    }
    // A place frees up once `over + 1` of them have expired (more than one
    // when the cap was lowered after they were saved).
    let frees_at: Option<OffsetDateTime> = sqlx::query_scalar(
        "SELECT expires_at FROM saved_reports WHERE saved_by = $1 AND expires_at > $2 \
         ORDER BY expires_at OFFSET $3 LIMIT 1",
    )
    .bind(key_id)
    .bind(now)
    .bind(over)
    .fetch_optional(&mut *tx)
    .await
    .map_err(|error| database_failed(&error))?;
    let wait = frees_at.map_or(1, |at| {
        let left = at - now;
        let secs = left.whole_seconds() + i64::from(left.subsec_nanoseconds() > 0);
        secs.max(1).unsigned_abs()
    });
    Err(ApiError::SavedReportLimit {
        limit: limit.get(),
        retry_after_secs: wait,
    })
}

fn database(state: &AppState) -> Result<&PgPool, ApiError> {
    state
        .db
        .as_ref()
        .ok_or_else(|| ApiError::NotReady("saved reports need a database".to_owned()))
}

/// A database failure, logged without the query's values.
fn database_failed(error: &sqlx::Error) -> ApiError {
    tracing::error!(%error, "saved reports: the database failed");
    match error {
        sqlx::Error::PoolTimedOut | sqlx::Error::PoolClosed | sqlx::Error::Io(_) => {
            ApiError::NotReady(
                "saved reports are unavailable: the database is not reachable".into(),
            )
        }
        _ => ApiError::Internal,
    }
}

/// `saved` as JSON, `status`, not to be stored by any cache: it expires.
fn respond(status: StatusCode, saved: &SavedReport) -> Response {
    let mut response = (status, Json(saved)).into_response();
    response.headers_mut().insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, no-store"),
    );
    response
}

/// Saves a report to share or export.
///
/// Builds the report for `postcode` (and `uprn`) as `GET /v1/report` does,
/// cached report included, and saves it as it is. The response holds the
/// saved report's `id`: fetch it again with `GET /v1/reports/{id}` until
/// `expires_at`, using any API key.
///
/// A saved report expires 30 days after it is saved at most, and sooner when
/// a card's data may not be held that long under its source's terms: Ofcom's
/// broadband data 14 days, and EPC data 30 days, from when each was fetched.
/// A report whose snapshot would have less than an hour left is not saved
/// (`report-expiring`): retry after `Retry-After`, when that data is fetched
/// afresh.
///
/// Each API key may hold a limited number of unexpired saved reports (1,000
/// unless the server sets another). A save past it is refused
/// (`saved-report-limit`): retry after `Retry-After`, when enough of the
/// key's saved reports have expired.
#[utoipa::path(
    post,
    path = "/reports",
    tag = "reports",
    request_body(content = ReportQuery, description = "The property to report on, as for \
        `GET /v1/report`"),
    responses(
        (
            status = 201,
            description = "The report, saved",
            body = SavedReport,
            headers(("Location" = String, description = "The saved report's address")),
        ),
        (
            status = 400,
            description = "The body is not a JSON object with a `postcode` (`invalid-body`)",
            body = Problem,
            content_type = "application/problem+json",
        ),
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
            status = 429,
            description = "This API key holds as many unexpired saved reports as it may \
                (`saved-report-limit`): retry after `Retry-After`, when enough have expired",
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
            description = "The postcode lookup service is down (`geocoder-unavailable`), \
                reports or the database are not available (`not-ready`), or the report holds \
                data that may be kept for less than an hour more (`report-expiring`, with \
                `Retry-After`)",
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
pub(crate) async fn save(
    State(state): State<AppState>,
    key: Option<Extension<Authenticated>>,
    body: Result<Json<RawReportQuery>, JsonRejection>,
) -> Result<Response, ApiError> {
    let Json(raw) = body.map_err(|rejection| {
        ApiError::InvalidBody(format!(
            "send a JSON object such as {{\"postcode\": \"BA1 1LN\"}}: {}",
            rejection.body_text()
        ))
    })?;
    let query = ReportQuery::try_from(raw)?;
    let reports = reports(&state)?;
    let pool = database(&state)?;

    let report = reports.report(query).await?;
    let engine = reports.engine();
    let saved_at = engine
        .clock()
        .now()
        .replace_nanosecond(0)
        .unwrap_or(engine.clock().now());
    let expires_at = expires_at(&report, saved_at, |source| engine.retention_limit(source));
    check_lifetime(saved_at, expires_at)?;
    let json = serde_json::to_string(report.as_ref()).map_err(|error| {
        tracing::error!(%error, "a report could not be written as JSON");
        ApiError::Internal
    })?;
    let id = new_id()?;
    let hash = id_hash(&id).expect("a new id is well formed");
    let saved_by = key.map(|Extension(key)| key.key_id);
    let mut tx = pool
        .begin()
        .await
        .map_err(|error| database_failed(&error))?;
    if let (Some(key_id), Some(limit)) = (saved_by, state.saved_reports_per_key) {
        check_quota(&mut tx, key_id, limit, saved_at).await?;
    }
    sqlx::query(
        "INSERT INTO saved_reports (id_hash, report, saved_at, expires_at, saved_by) \
         VALUES ($1, $2::json, $3, $4, $5)",
    )
    .bind(hash.as_slice())
    .bind(&json)
    .bind(saved_at)
    .bind(expires_at)
    .bind(saved_by)
    .execute(&mut *tx)
    .await
    .map_err(|error| database_failed(&error))?;
    tx.commit().await.map_err(|error| database_failed(&error))?;

    let location = format!("/v1/reports/{id}");
    let report = RawValue::from_string(json).map_err(|_| ApiError::Internal)?;
    let mut response = respond(
        StatusCode::CREATED,
        &SavedReport {
            id,
            saved_at,
            expires_at,
            report,
        },
    );
    if let Ok(location) = HeaderValue::from_str(&location) {
        response.headers_mut().insert(header::LOCATION, location);
    }
    Ok(response)
}

/// A saved report, exactly as it was saved.
///
/// Any live API key can fetch any saved report: the id is what grants access,
/// so share it only with whoever should see the report. An id that was never
/// issued and one whose report has expired get the same 404.
#[utoipa::path(
    get,
    path = "/reports/{id}",
    tag = "reports",
    params(("id" = String, Path, description = "The saved report's id, from `POST /v1/reports`")),
    responses(
        (status = 200, description = "The saved report", body = SavedReport),
        (
            status = 404,
            description = "No saved report has this id, or it has expired \
                (`saved-report-not-found`)",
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
            description = "Reports or the database are not available (`not-ready`)",
            body = Problem,
            content_type = "application/problem+json",
        ),
    ),
)]
pub(crate) async fn fetch(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Response, ApiError> {
    let now = reports(&state)?.engine().clock().now();
    let pool = database(&state)?;
    let Some(hash) = id_hash(&id) else {
        return Err(ApiError::SavedReportNotFound);
    };
    let row: Option<(String, OffsetDateTime, OffsetDateTime)> = sqlx::query_as(
        "SELECT report::text, saved_at, expires_at FROM saved_reports \
         WHERE id_hash = $1 AND expires_at > $2",
    )
    .bind(hash.as_slice())
    .bind(now)
    .fetch_optional(pool)
    .await
    .map_err(|error| database_failed(&error))?;
    let Some((json, saved_at, expires_at)) = row else {
        return Err(ApiError::SavedReportNotFound);
    };
    let report = RawValue::from_string(json).map_err(|error| {
        tracing::error!(%error, "a saved report is not valid JSON");
        ApiError::Internal
    })?;
    Ok(respond(
        StatusCode::OK,
        &SavedReport {
            id,
            saved_at,
            expires_at,
            report,
        },
    ))
}

/// Deletes every saved report that expired by `now`. Returns how many.
pub async fn purge_expired(pool: &PgPool, now: OffsetDateTime) -> Result<u64, sqlx::Error> {
    let deleted = sqlx::query("DELETE FROM saved_reports WHERE expires_at <= $1")
        .bind(now)
        .execute(pool)
        .await?;
    Ok(deleted.rows_affected())
}

/// Spawns a task that calls [`purge_expired`] now and then every `every`,
/// logging how many it deleted. Abort the handle to stop it.
///
/// Must be called within a Tokio runtime.
pub fn spawn_purge_job(pool: PgPool, every: Duration) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut ticks = tokio::time::interval(every);
        ticks.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            ticks.tick().await;
            match purge_expired(&pool, OffsetDateTime::now_utc()).await {
                Ok(deleted) => tracing::debug!(deleted, "purged expired saved reports"),
                Err(error) => tracing::warn!(%error, "saved report purge failed"),
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use time::macros::datetime;
    use undercroft_core::{
        CardId, Category, Coordinates, Country, Jurisdiction, MatchType, OGL_V3, Precision,
        Provenance, Rating, SourceRef, Summary, UnavailableReason, Wgs84,
    };

    use super::*;

    const DAY: Duration = Duration::from_hours(24);
    const SAVED: OffsetDateTime = datetime!(2026-12-12 09:00:00.75 UTC);

    fn card(source: SourceId, retrieved_at: Option<OffsetDateTime>) -> undercroft_core::CatchCard {
        let id: CardId = format!("{}.card", source.as_str().to_lowercase().replace('_', "-"))
            .parse()
            .unwrap();
        let source = SourceRef::new(source, "dataset", "https://example.org/", OGL_V3);
        match retrieved_at {
            Some(at) => undercroft_core::CatchCard::rated(
                id,
                Category::Connectivity,
                Rating::Info,
                Provenance::new(source, MatchType::PostcodeMatch, at),
                "Card",
                "A card.",
            ),
            None => undercroft_core::CatchCard::unavailable(
                id,
                Category::Connectivity,
                UnavailableReason::UpstreamError,
                source,
                "Card",
                "A card.",
            ),
        }
    }

    fn report(cards: Vec<undercroft_core::CatchCard>) -> PropertyReport {
        PropertyReport {
            query: ReportQuery {
                postcode: "ZZ1 1ZZ".parse().unwrap(),
                uprn: None,
            },
            generated_at: SAVED,
            precision: Precision::PostcodeCentroidOnly,
            precision_note: None,
            coordinates: Coordinates {
                wgs84: Wgs84 {
                    latitude: 51.5,
                    longitude: -1.5,
                },
                bng: None,
            },
            jurisdiction: Jurisdiction {
                country: Country::England,
                unsupported_sources: Vec::new(),
                banner_message: None,
            },
            summary: Summary::from_cards(&cards),
            cards,
            attributions: Vec::new(),
        }
    }

    /// The limits `serve` runs with: as long as the cache keeps each
    /// limited source's data, at the TTL it is registered with.
    fn limit(source: SourceId) -> Option<Duration> {
        let cache = undercroft_cache::Cache::builder().build();
        cache.ceiling(source)?;
        let ttl = match source {
            SourceId::OfcomBroadband => undercroft_sources::broadband::TTL,
            SourceId::Epc => undercroft_sources::epc::TTL,
            other => panic!("no limit expected for {other}"),
        };
        Some(cache.retention(source, ttl))
    }

    #[test]
    fn ids_are_long_random_and_never_repeat() {
        let ids: Vec<String> = (0..1_000).map(|_| new_id().unwrap()).collect();
        let mut unique = ids.clone();
        unique.sort();
        unique.dedup();
        assert_eq!(unique.len(), ids.len());
        for id in &ids {
            assert_eq!(id.len(), 4 + 48, "{id}");
            assert!(id_hash(id).is_some(), "{id}");
        }
    }

    #[test]
    fn only_well_formed_ids_are_looked_up() {
        let id = new_id().unwrap();
        assert_eq!(id_hash(&id), Some(Sha256::digest(id.as_bytes()).into()));
        for bad in [
            "",
            "rpt_",
            &id[4..],
            &id[..id.len() - 1],
            &format!("{id}0"),
            &id.to_uppercase(),
            &id.replace("rpt_", "key_"),
            "rpt_../../etc/passwd",
        ] {
            assert_eq!(id_hash(bad), None, "{bad}");
        }
    }

    #[test]
    fn without_restricted_data_a_report_is_kept_30_days() {
        let report = report(vec![card(SourceId::PoliceUk, Some(SAVED - 20 * DAY))]);

        assert_eq!(
            expires_at(&report, SAVED, limit),
            datetime!(2027-01-11 09:00 UTC)
        );
    }

    #[test]
    fn ofcom_data_expires_14_days_and_epc_data_30_days_after_it_was_fetched() {
        let ofcom = card(SourceId::OfcomBroadband, Some(SAVED - 3 * DAY));
        let epc = card(SourceId::Epc, Some(SAVED - 10 * DAY));

        let only_ofcom = report(vec![ofcom.clone()]);
        assert_eq!(
            expires_at(&only_ofcom, SAVED, limit),
            datetime!(2026-12-23 09:00 UTC),
            "11 days on: 14 days after it was fetched"
        );
        let only_epc = report(vec![epc.clone()]);
        assert_eq!(
            expires_at(&only_epc, SAVED, limit),
            datetime!(2027-01-01 09:00 UTC),
            "20 days on: 30 days after it was fetched"
        );
        // The strictest card wins.
        let all = report(vec![ofcom, epc, card(SourceId::PoliceUk, Some(SAVED))]);
        assert_eq!(
            expires_at(&all, SAVED, limit),
            datetime!(2026-12-23 09:00 UTC)
        );
    }

    #[test]
    fn a_snapshot_with_under_an_hour_left_is_refused_with_a_retry() {
        let saved = datetime!(2026-12-12 09:00 UTC);
        let hour = MIN_SAVED_LIFETIME;

        assert!(check_lifetime(saved, saved + hour).is_ok());
        for (left, retry) in [
            (Duration::from_secs(3_599), 3_600),
            (Duration::from_millis(500), 1),
            (Duration::ZERO, 1),
        ] {
            assert!(
                matches!(
                    check_lifetime(saved, saved + left),
                    Err(ApiError::ReportExpiring { retry_after_secs }) if retry_after_secs == retry
                ),
                "{left:?}"
            );
        }
        // Already past (a clock that went back): retry at once.
        assert!(matches!(
            check_lifetime(saved, saved - Duration::from_secs(5)),
            Err(ApiError::ReportExpiring {
                retry_after_secs: 1
            })
        ));
    }

    #[test]
    fn a_restricted_card_without_data_counts_from_saving() {
        let report = report(vec![card(SourceId::Epc, None)]);

        assert_eq!(
            expires_at(&report, SAVED, |_| Some(5 * DAY)),
            datetime!(2026-12-17 09:00 UTC)
        );
    }

    #[test]
    fn the_epc_limit_is_its_ttl_and_ofcoms_is_what_the_cache_keeps() {
        // EPC data is personal data: retention equals its TTL.
        assert_eq!(limit(SourceId::Epc), Some(undercroft_sources::epc::TTL));
        // Ofcom: 7 days fresh and 7 stale, well inside "one month".
        assert_eq!(limit(SourceId::OfcomBroadband), Some(14 * DAY));
    }
}
