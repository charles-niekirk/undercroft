//! Shared state handed to every handler.

use sqlx::PgPool;

use crate::Reports;

/// Application state. Cheap to clone: it holds handles, not data.
#[derive(Debug, Clone, Default)]
pub struct AppState {
    pub(crate) db: Option<PgPool>,
    pub(crate) reports: Option<Reports>,
}

impl AppState {
    /// Builds the state. `db` is `None` when no database URL is configured, in which
    /// case `/readyz` reports not ready but the server still runs.
    ///
    /// The pool should connect lazily: a database that is down at startup must not
    /// stop the server, it must only fail `/readyz`.
    ///
    /// Without [`with_reports`](Self::with_reports), `/v1/report` and
    /// `/v1/sources` answer 503 `not-ready`.
    #[must_use]
    pub fn new(db: Option<PgPool>) -> Self {
        Self { db, reports: None }
    }

    /// Serves `/v1/report` and `/v1/sources` from `reports`.
    #[must_use]
    pub fn with_reports(mut self, reports: Reports) -> Self {
        self.reports = Some(reports);
        self
    }
}
