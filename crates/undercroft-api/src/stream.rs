//! `GET /v1/report/stream`: a report as Server-Sent Events.
//!
//! The same report as `GET /v1/report`, built by the same engine with the
//! same stand-ins and deadline, and sharing its cache of assembled reports.
//! Each card is sent as a `card` event as soon as its source finishes, and the
//! rest of the report follows in one `summary` event.
//!
//! - **Before the stream:** the query is checked and the postcode geocoded
//!   first, so a postcode that cannot be geocoded is a problem+json error with
//!   its status, as for `/v1/report`, and never a stream.
//! - **Cached:** a report still in the cache is sent at once, in report order.
//! - **New:** the fan-out runs on its own task, inside the request's span, and
//!   caches its report exactly as `/v1/report` would
//!   ([`Reports::keep`]). Its last card is sent before the deadline passes,
//!   `UNAVAILABLE` / `TIMEOUT` for any source still running then.
//! - **Disconnects:** a client that goes away drops the stream, which aborts
//!   the task and so the report's own sources, as a dropped `/v1/report`
//!   does. The upstream fetches they started are cache flights, detached from
//!   every report waiting on them, so other reports sharing a fetch still get
//!   it.

use std::{convert::Infallible, panic::AssertUnwindSafe, pin::Pin};

use axum::{
    extract::{Query, State, rejection::QueryRejection},
    http::{HeaderName, HeaderValue},
    response::{
        IntoResponse as _, Response,
        sse::{Event, KeepAlive, Sse},
    },
};
use futures_util::{FutureExt as _, Stream, stream};
use serde::Serialize;
use time::OffsetDateTime;
use tokio::{sync::mpsc, task::JoinHandle};
use tracing::Instrument as _;
use undercroft_core::{
    Attribution, CardId, CatchCard, Coordinates, Jurisdiction, Precision, PrecisionNote,
    PropertyReport, ReportQuery, Summary,
};
use utoipa::ToSchema;

use crate::{
    ApiError, AppState, Problem,
    reports::{Prepared, RawReportQuery, Reports, report_query, reports},
};

/// The `summary` event: everything in the report but its cards, which came
/// before it as `card` events. With the cards, it is the report
/// `GET /v1/report` returns.
#[derive(Debug, Clone, PartialEq, Serialize, ToSchema)]
pub struct ReportSummary {
    pub query: ReportQuery,
    /// When the report was assembled.
    #[serde(with = "time::serde::rfc3339")]
    pub generated_at: OffsetDateTime,
    pub precision: Precision,
    /// Set when the request named a UPRN but the report fell back to the
    /// postcode's centre, saying why.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub precision_note: Option<PrecisionNote>,
    pub coordinates: Coordinates,
    pub jurisdiction: Jurisdiction,
    /// Card counts by severity, over the cards as the report keeps them.
    pub summary: Summary,
    /// Attributions required by the sources used, de-duplicated.
    pub attributions: Vec<Attribution>,
    /// The report's card ids, in the order `GET /v1/report` lists them:
    /// `RED` first, `UNAVAILABLE` last. Each was sent as a `card` event; where
    /// one id was sent twice, the later card is the report's.
    pub card_ids: Vec<CardId>,
}

impl From<PropertyReport> for ReportSummary {
    fn from(report: PropertyReport) -> Self {
        Self {
            card_ids: report.cards.iter().map(|card| card.id().clone()).collect(),
            query: report.query,
            generated_at: report.generated_at,
            precision: report.precision,
            precision_note: report.precision_note,
            coordinates: report.coordinates,
            jurisdiction: report.jurisdiction,
            summary: report.summary,
            attributions: report.attributions,
        }
    }
}

type Events = Pin<Box<dyn Stream<Item = Result<Event, Infallible>> + Send>>;

fn card_event(card: &CatchCard) -> Option<Event> {
    event("card", card)
}

fn summary_event(report: PropertyReport) -> Option<Event> {
    event("summary", &ReportSummary::from(report))
}

/// The `error` event that ends a stream whose report could not be finished.
fn error_event() -> Event {
    event("error", &ApiError::Internal.problem()).unwrap_or_else(|| Event::default().event("error"))
}

fn event(name: &str, data: &impl Serialize) -> Option<Event> {
    Event::default()
        .event(name)
        .json_data(data)
        .inspect_err(|error| tracing::error!(%error, event = name, "an event could not be written"))
        .ok()
}

/// A cached report's events, all at once.
fn cached(report: &PropertyReport) -> Events {
    let events: Vec<_> = report
        .cards
        .iter()
        .filter_map(card_event)
        .chain(summary_event(report.clone()))
        .map(Ok)
        .collect();
    Box::pin(stream::iter(events))
}

/// Aborts the report's task when the stream is dropped.
struct AbortOnDrop(JoinHandle<()>);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// A new report's events, as its sources finish.
fn live(reports: Reports, prepared: Prepared) -> Events {
    let (tx, rx) = mpsc::unbounded_channel();
    let Prepared {
        query,
        ctx,
        deadline,
        lookup_failed,
    } = prepared;
    // In the request's span, so the sources' spans nest under it.
    let task = tokio::spawn(
        async move {
            let cards = tx.clone();
            let built = AssertUnwindSafe(async {
                let run = reports
                    .engine()
                    .run_streaming(ctx, deadline, &mut |card| {
                        if let Some(event) = card_event(card) {
                            // A closed stream means the client went away;
                            // this task is about to be aborted.
                            let _ = cards.send(event);
                        }
                    })
                    .await;
                reports.keep(query, lookup_failed, run).await
            })
            .catch_unwind()
            .await;
            let event = if let Ok(report) = built {
                summary_event(report)
            } else {
                tracing::error!("a streamed report panicked");
                None
            };
            // Without a summary, say so: the report failed.
            let _ = tx.send(event.unwrap_or_else(error_event));
        }
        .in_current_span(),
    );
    Box::pin(stream::unfold(
        (rx, AbortOnDrop(task)),
        |(mut rx, task)| async move {
            let event = rx.recv().await?;
            Some((Ok(event), (rx, task)))
        },
    ))
}

/// The Catch Cards for a property, as Server-Sent Events.
///
/// The same report as `GET /v1/report`: the same sources, the same deadline,
/// and the same cache. Each card is sent as an event named `card`, whose data
/// is a `CatchCard`, as soon as its source has finished. A source that does
/// not cover the property, or is still running at the deadline, has its
/// `UNAVAILABLE` card sent after the others. Last comes one event named
/// `summary`, whose data is a `ReportSummary`, and the stream ends.
///
/// Cards with the same `id` replace one another: the last one sent is the
/// report's. Comment lines keep the connection open while sources run. A
/// cached report is sent at once.
///
/// Errors before the stream starts (a bad query, a postcode that cannot be
/// geocoded) are problem+json responses with the status `GET /v1/report`
/// gives. If the report fails after the stream has started, which should
/// not happen, an `error` event (data: `Problem`) ends it in place of the
/// summary: a stream that ends without a `summary` is a failed report. A
/// client that disconnects cancels its report.
#[utoipa::path(
    get,
    path = "/report/stream",
    tag = "reports",
    params(ReportQuery),
    responses(
        (
            status = 200,
            description = "The report as an event stream: one `card` event (data: `CatchCard`) \
                per card, then one `summary` event (data: `ReportSummary`), or an `error` event \
                (data: `Problem`) if the report failed",
            body = String,
            content_type = "text/event-stream",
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
            description = "The postcode lookup did not finish in time (`timeout`)",
            body = Problem,
            content_type = "application/problem+json",
        ),
    ),
)]
pub(crate) async fn report_stream(
    State(state): State<AppState>,
    query: Result<Query<RawReportQuery>, QueryRejection>,
) -> Result<Response, ApiError> {
    let query = report_query(query)?;
    let reports = reports(&state)?.clone();
    let events = if let Some(report) = reports.cached(&query).await {
        cached(&report)
    } else {
        let prepared = reports.prepare(query).await?;
        live(reports.clone(), prepared)
    };
    let mut response = Sse::new(events)
        .keep_alive(KeepAlive::new().interval(reports.stream_keep_alive()))
        .into_response();
    // Tells nginx-style proxies to pass events on as they come.
    response.headers_mut().insert(
        HeaderName::from_static("x-accel-buffering"),
        HeaderValue::from_static("no"),
    );
    Ok(response)
}
