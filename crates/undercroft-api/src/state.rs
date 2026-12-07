//! Shared state handed to every handler.

use sqlx::PgPool;

/// Application state. Cheap to clone: it holds handles, not data.
#[derive(Debug, Clone, Default)]
pub struct AppState {
    pub(crate) db: Option<PgPool>,
}

impl AppState {
    /// Builds the state. `db` is `None` when no database URL is configured, in which
    /// case `/readyz` reports not ready but the server still runs.
    ///
    /// The pool should connect lazily: a database that is down at startup must not
    /// stop the server, it must only fail `/readyz`.
    #[must_use]
    pub fn new(db: Option<PgPool>) -> Self {
        Self { db }
    }
}
