//! Liveness and readiness probes.

use std::time::Duration;

use axum::{Json, extract::State};
use serde::Serialize;
use utoipa::ToSchema;

use crate::{ApiError, AppState, Problem};

/// How long `/readyz` waits for the database before reporting it down.
const DB_PING_TIMEOUT: Duration = Duration::from_secs(2);

/// Body of a successful probe.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct Health {
    /// Always `ok`.
    #[schema(example = "ok")]
    pub status: &'static str,
}

const OK: Health = Health { status: "ok" };

/// Liveness: the process is up and serving. Touches no dependency.
#[utoipa::path(
    get,
    path = "/healthz",
    tag = "ops",
    responses((status = 200, description = "The server is running", body = Health)),
)]
pub(crate) async fn healthz() -> Json<Health> {
    Json(OK)
}

/// Readiness: the server can reach its database.
#[utoipa::path(
    get,
    path = "/readyz",
    tag = "ops",
    responses(
        (status = 200, description = "The database answers", body = Health),
        (
            status = 503,
            description = "The database is not configured or not reachable",
            body = Problem,
            content_type = "application/problem+json",
        ),
    ),
)]
pub(crate) async fn readyz(State(state): State<AppState>) -> Result<Json<Health>, ApiError> {
    let Some(pool) = &state.db else {
        return Err(ApiError::NotReady("no database is configured".to_owned()));
    };
    match tokio::time::timeout(DB_PING_TIMEOUT, sqlx::query("SELECT 1").execute(pool)).await {
        Ok(Ok(_)) => Ok(Json(OK)),
        Ok(Err(error)) => {
            tracing::warn!(%error, "readiness check failed");
            Err(ApiError::NotReady(
                "the database is not reachable".to_owned(),
            ))
        }
        Err(_) => {
            tracing::warn!("readiness check timed out");
            Err(ApiError::NotReady(
                "the database did not answer in time".to_owned(),
            ))
        }
    }
}
