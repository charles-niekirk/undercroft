//! Loading one table: `COPY` into a staging table, index it, swap it in.
//!
//! A [`Load`] runs in a single transaction that holds an advisory lock for the
//! table, so two loads of the same table take turns. The staging table is
//! created, filled and indexed inside that transaction, and the swap
//! (drop the live table, rename the staging one) and the `datasets` row are
//! written at the very end. Until [`Load::commit`] returns, readers keep seeing
//! the old table; if anything fails, or the process dies, the transaction rolls
//! back and leaves no trace.

use std::mem;
use std::time::{Duration, Instant};

use sqlx::{AssertSqlSafe, PgPool, Postgres, Transaction};
use time::OffsetDateTime;
use tokio::sync::mpsc;

use crate::IngestError;

/// A bulk dataset's name and licence.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DatasetMeta {
    /// The dataset's name, as given to `undercroft ingest`, e.g. `os-open-uprn`.
    pub name: &'static str,
    /// The licence it is published under.
    pub licence: &'static str,
}

/// One release of a dataset, as read from its archive.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Release {
    /// The release, e.g. `2026-10`.
    pub version: String,
    /// The attribution its licence requires, with the release's year.
    pub attribution: String,
}

/// The shape of a dataset's table.
///
/// Every name here is interpolated into SQL, so it must come from code, never
/// from input.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TableSpec {
    /// The live table's name, e.g. `os_open_uprn`.
    pub name: &'static str,
    /// The column definitions, as in `CREATE TABLE`.
    pub columns: &'static str,
    /// The columns each row supplies, in order, as in `COPY ... (columns)`.
    pub copy_columns: &'static str,
    /// The primary key's columns, if rows have a unique key.
    pub primary_key: Option<&'static str>,
    /// Secondary indexes, built after the data is in.
    pub indexes: &'static [IndexSpec],
    /// Refuse to swap in a release with fewer rows than this percentage of
    /// the live one's (`90` for 90%), unless forced. It stops a truncated or
    /// partial release from silently replacing a complete one.
    pub min_row_percent: Option<u8>,
}

/// A secondary index on a dataset's table.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IndexSpec {
    /// The index is named `<table>_<suffix>`.
    pub suffix: &'static str,
    /// What follows `ON <table>` in `CREATE INDEX`, e.g. `(postcode)`.
    pub definition: &'static str,
}

impl TableSpec {
    fn staging(&self) -> String {
        format!("{}_staging", self.name)
    }
}

/// A table computed from a dataset's own table in the same load, such as
/// aggregates of it. It is built from the staging tables after they are
/// indexed, and swapped in with them, so readers never see one table from
/// one release and its aggregates from another.
///
/// Every name and statement here is interpolated into SQL, so it must come
/// from code, never from input.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DerivedSpec {
    /// The live table's name.
    pub name: &'static str,
    /// The query whose result is the table, as in `CREATE TABLE … AS`. Write
    /// `{name}` for the dataset's table or an earlier derived table: it is
    /// replaced with the staging copy being loaded.
    pub select: &'static str,
    /// The primary key's columns, if rows have a unique key.
    pub primary_key: Option<&'static str>,
    /// Secondary indexes.
    pub indexes: &'static [IndexSpec],
}

/// A row of `datasets`: the release of a dataset that is live now.
#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
pub struct LoadedDataset {
    /// The dataset's name, e.g. `os-open-uprn`.
    pub name: String,
    /// The release, e.g. `2026-10`.
    pub version: String,
    /// The licence it is published under.
    pub licence: String,
    /// The attribution its licence requires.
    pub attribution: String,
    /// When the load committed.
    pub loaded_at: OffsetDateTime,
    /// How many rows the table holds.
    pub row_count: i64,
}

/// Reads the `datasets` row for `name`, if it has been loaded.
pub async fn loaded_dataset(
    pool: &PgPool,
    name: &str,
) -> Result<Option<LoadedDataset>, sqlx::Error> {
    sqlx::query_as(
        "SELECT name, version, licence, attribution, loaded_at, row_count \
         FROM datasets WHERE name = $1",
    )
    .bind(name)
    .fetch_optional(pool)
    .await
}

/// Memory for building the indexes, for this transaction only.
const MAINTENANCE_WORK_MEM: &str = "256MB";

/// How long each swap attempt waits for readers to let go of the live table.
pub const SWAP_LOCK_TIMEOUT: Duration = Duration::from_secs(5);

/// How many times the swap is tried before the load gives up.
pub const SWAP_ATTEMPTS: u32 = 3;

/// The pause between swap attempts.
const SWAP_RETRY_PAUSE: Duration = Duration::from_millis(500);

/// One load of one table, from [`Load::begin`] to [`Load::commit`].
///
/// Dropping it before `commit` rolls everything back.
pub struct Load<'a> {
    tx: Transaction<'static, Postgres>,
    dataset: &'a DatasetMeta,
    table: &'a TableSpec,
    rows: Option<u64>,
    derived: &'a [DerivedSpec],
    swap_lock_timeout: Duration,
    swap_attempts: u32,
}

impl<'a> Load<'a> {
    /// Starts a load, waiting for any other load of the same table to finish.
    pub async fn begin(
        pool: &PgPool,
        dataset: &'a DatasetMeta,
        table: &'a TableSpec,
    ) -> Result<Self, IngestError> {
        let mut tx = pool.begin().await?;
        sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 0))")
            .bind(format!("undercroft-ingest:{}", table.name))
            .execute(&mut *tx)
            .await?;
        Ok(Self {
            tx,
            dataset,
            table,
            rows: None,
            derived: &[],
            swap_lock_timeout: SWAP_LOCK_TIMEOUT,
            swap_attempts: SWAP_ATTEMPTS,
        })
    }

    /// Also builds and swaps in `derived`, in order, after the table itself is
    /// indexed. See [`DerivedSpec`].
    #[must_use]
    pub fn with_derived(mut self, derived: &'a [DerivedSpec]) -> Self {
        self.derived = derived;
        self
    }

    /// Changes how long each swap attempt waits for the live table's lock,
    /// and how many attempts are made. The defaults are [`SWAP_LOCK_TIMEOUT`]
    /// and [`SWAP_ATTEMPTS`].
    #[must_use]
    pub fn swap_lock_timeout(mut self, timeout: Duration, attempts: u32) -> Self {
        self.swap_lock_timeout = timeout;
        self.swap_attempts = attempts.max(1);
        self
    }

    /// The row count `datasets` records for the live table.
    async fn live_rows(&mut self) -> Result<Option<i64>, IngestError> {
        Ok(
            sqlx::query_scalar("SELECT row_count FROM datasets WHERE name = $1")
                .bind(self.dataset.name)
                .fetch_optional(&mut *self.tx)
                .await?,
        )
    }

    /// The version `datasets` records as live, read under the load's lock.
    pub async fn live_version(&mut self) -> Result<Option<String>, IngestError> {
        Ok(
            sqlx::query_scalar("SELECT version FROM datasets WHERE name = $1")
                .bind(self.dataset.name)
                .fetch_optional(&mut *self.tx)
                .await?,
        )
    }

    /// Creates the staging table and streams every row `write` produces into it
    /// with `COPY`. `write` runs on a blocking thread, so it may read files and
    /// do CPU-heavy parsing. Returns the number of rows loaded.
    ///
    /// On error the load can't be committed; drop it.
    pub async fn copy<F>(&mut self, write: F) -> Result<u64, IngestError>
    where
        F: FnOnce(&mut RowWriter) -> Result<(), IngestError> + Send + 'static,
    {
        let started = Instant::now();
        let staging = self.table.staging();
        execute(&mut self.tx, format!("DROP TABLE IF EXISTS {staging}")).await?;
        execute(
            &mut self.tx,
            format!("CREATE TABLE {staging} ({})", self.table.columns),
        )
        .await?;

        // FREEZE writes the rows already frozen, which is allowed because the
        // table was created in this transaction. It saves a later rewrite of
        // every page by VACUUM.
        let mut copy = self
            .tx
            .copy_in_raw(&format!(
                "COPY {staging} ({}) FROM STDIN WITH (FREEZE)",
                self.table.copy_columns
            ))
            .await?;

        let (sender, mut receiver) = mpsc::channel::<Vec<u8>>(8);
        let writer = tokio::task::spawn_blocking(move || {
            let mut rows = RowWriter::new(sender);
            write(&mut rows)?;
            rows.finish()
        });

        let mut sent = Ok(());
        while let Some(chunk) = receiver.recv().await {
            if let Err(error) = copy.send(chunk).await {
                sent = Err(error);
                break;
            }
        }
        // Unblocks the writer if the send loop stopped early.
        drop(receiver);
        let written = writer.await.unwrap_or(Err(IngestError::Panicked));

        let rows = match (sent, written) {
            (Err(error), _) => {
                let _ = copy.abort("the connection failed").await;
                return Err(error.into());
            }
            (Ok(()), Err(error)) => {
                let _ = copy.abort(error.to_string()).await;
                return Err(error);
            }
            (Ok(()), Ok(written)) => {
                let copied = copy.finish().await?;
                debug_assert_eq!(copied, written);
                copied
            }
        };
        tracing::info!(
            table = self.table.name,
            rows,
            secs = started.elapsed().as_secs(),
            "copied rows into staging"
        );
        self.rows = Some(rows);
        Ok(rows)
    }

    /// Indexes the staging table, swaps it in for the live one, records
    /// `release` in `datasets` and commits. Returns the number of rows loaded.
    ///
    /// Unless `force` is set, a release with fewer rows than the table's
    /// [`TableSpec::min_row_percent`] allows is refused. The swap waits for
    /// readers of the live table for a bounded time (see
    /// [`Load::swap_lock_timeout`]); if they don't let go, the load fails and
    /// the live table stays.
    pub async fn commit(mut self, release: &Release, force: bool) -> Result<u64, IngestError> {
        let rows = self.rows.ok_or(IngestError::CopyAbandoned)?;
        let name = self.table.name;
        let staging = self.table.staging();

        if let Some(percent) = self.table.min_row_percent
            && !force
            && let Some(live) = self.live_rows().await?
        {
            let live = u64::try_from(live).unwrap_or(0);
            let min = (live * u64::from(percent)).div_ceil(100);
            if rows < min {
                return Err(IngestError::TooFewRows { rows, live, min });
            }
        }

        let started = Instant::now();
        let mut statements = vec![format!(
            "SET LOCAL maintenance_work_mem = '{MAINTENANCE_WORK_MEM}'"
        )];
        if let Some(key) = self.table.primary_key {
            statements.push(format!(
                "ALTER TABLE {staging} ADD CONSTRAINT {staging}_pkey PRIMARY KEY ({key})"
            ));
        }
        for index in self.table.indexes {
            statements.push(format!(
                "CREATE INDEX {staging}_{} ON {staging} {}",
                index.suffix, index.definition
            ));
        }
        statements.push(format!("ANALYZE {staging}"));
        for statement in statements {
            execute(&mut self.tx, statement).await?;
        }
        tracing::info!(
            table = name,
            secs = started.elapsed().as_secs(),
            "indexed staging"
        );
        self.build_derived().await?;

        self.swap().await?;

        sqlx::query(
            "INSERT INTO datasets (name, version, licence, attribution, loaded_at, row_count) \
             VALUES ($1, $2, $3, $4, clock_timestamp(), $5) \
             ON CONFLICT (name) DO UPDATE SET \
                 version = EXCLUDED.version, \
                 licence = EXCLUDED.licence, \
                 attribution = EXCLUDED.attribution, \
                 loaded_at = EXCLUDED.loaded_at, \
                 row_count = EXCLUDED.row_count",
        )
        .bind(self.dataset.name)
        .bind(&release.version)
        .bind(self.dataset.licence)
        .bind(&release.attribution)
        .bind(i64::try_from(rows).unwrap_or(i64::MAX))
        .execute(&mut *self.tx)
        .await?;

        self.tx.commit().await?;
        tracing::info!(table = name, version = release.version, rows, "swapped in");
        Ok(rows)
    }

    /// Builds each derived table's staging copy from the staging tables.
    async fn build_derived(&mut self) -> Result<(), IngestError> {
        let mut names = vec![self.table.name];
        for derived in self.derived {
            let started = Instant::now();
            names.push(derived.name);
            let staging = format!("{}_staging", derived.name);
            let mut select = derived.select.to_owned();
            for name in &names {
                select = select.replace(&format!("{{{name}}}"), &format!("{name}_staging"));
            }
            let mut statements = vec![
                format!("DROP TABLE IF EXISTS {staging}"),
                format!("CREATE TABLE {staging} AS {select}"),
            ];
            if let Some(key) = derived.primary_key {
                statements.push(format!(
                    "ALTER TABLE {staging} ADD CONSTRAINT {staging}_pkey PRIMARY KEY ({key})"
                ));
            }
            for index in derived.indexes {
                statements.push(format!(
                    "CREATE INDEX {staging}_{} ON {staging} {}",
                    index.suffix, index.definition
                ));
            }
            statements.push(format!("ANALYZE {staging}"));
            for statement in statements {
                execute(&mut self.tx, statement).await?;
            }
            tracing::info!(
                table = derived.name,
                secs = started.elapsed().as_secs(),
                "built derived table"
            );
        }
        Ok(())
    }

    /// Drops the live table and renames the staging one into its place.
    ///
    /// `DROP` needs an exclusive lock, so it waits for readers of the live
    /// table, and new readers queue behind it. A reader left idle in a
    /// transaction would block everyone indefinitely, so each attempt gives up
    /// after the lock timeout, rolls back to a savepoint (keeping the staged
    /// table) and lets the queue drain before trying again.
    async fn swap(&mut self) -> Result<(), IngestError> {
        let name = self.table.name;
        let staging = self.table.staging();
        let mut statements = vec![
            format!("DROP TABLE IF EXISTS {name}"),
            format!("ALTER TABLE {staging} RENAME TO {name}"),
        ];
        if self.table.primary_key.is_some() {
            // Renaming the constraint renames its index too.
            statements.push(format!(
                "ALTER TABLE {name} RENAME CONSTRAINT {staging}_pkey TO {name}_pkey"
            ));
        }
        for index in self.table.indexes {
            statements.push(format!(
                "ALTER INDEX {staging}_{suffix} RENAME TO {name}_{suffix}",
                suffix = index.suffix
            ));
        }
        for derived in self.derived {
            let (live, staging) = (derived.name, format!("{}_staging", derived.name));
            statements.push(format!("DROP TABLE IF EXISTS {live}"));
            statements.push(format!("ALTER TABLE {staging} RENAME TO {live}"));
            if derived.primary_key.is_some() {
                statements.push(format!(
                    "ALTER TABLE {live} RENAME CONSTRAINT {staging}_pkey TO {live}_pkey"
                ));
            }
            for index in derived.indexes {
                statements.push(format!(
                    "ALTER INDEX {staging}_{suffix} RENAME TO {live}_{suffix}",
                    suffix = index.suffix
                ));
            }
        }

        let timeout_ms = self.swap_lock_timeout.as_millis();
        execute(
            &mut self.tx,
            format!("SET LOCAL lock_timeout = '{timeout_ms}ms'"),
        )
        .await?;
        for attempt in 1..=self.swap_attempts {
            execute(&mut self.tx, "SAVEPOINT swap".to_owned()).await?;
            let mut result = Ok(());
            for statement in &statements {
                result = execute(&mut self.tx, statement.clone()).await;
                if result.is_err() {
                    break;
                }
            }
            match result {
                Ok(()) => {
                    execute(&mut self.tx, "RELEASE SAVEPOINT swap".to_owned()).await?;
                    return Ok(());
                }
                Err(error) if is_lock_timeout(&error) => {
                    execute(&mut self.tx, "ROLLBACK TO SAVEPOINT swap".to_owned()).await?;
                    tracing::warn!(
                        table = name,
                        attempt,
                        attempts = self.swap_attempts,
                        "readers held the live table past the lock timeout"
                    );
                    if attempt < self.swap_attempts {
                        tokio::time::sleep(SWAP_RETRY_PAUSE).await;
                    }
                }
                Err(error) => return Err(error.into()),
            }
        }
        Err(IngestError::SwapBlocked {
            table: name.to_owned(),
            attempts: self.swap_attempts,
        })
    }
}

/// 55P03: `lock_not_available`, which `lock_timeout` raises.
fn is_lock_timeout(error: &sqlx::Error) -> bool {
    error
        .as_database_error()
        .is_some_and(|db| db.code().as_deref() == Some("55P03"))
}

/// Runs a statement built from a [`TableSpec`], whose names all come from code.
async fn execute(
    tx: &mut Transaction<'static, Postgres>,
    statement: String,
) -> Result<(), sqlx::Error> {
    sqlx::query(AssertSqlSafe(statement))
        .execute(&mut **tx)
        .await?;
    Ok(())
}

/// Bytes of `COPY` text gathered before they are sent to Postgres.
const CHUNK_BYTES: usize = 1 << 20;

/// Log progress every this many rows.
const PROGRESS_ROWS: u64 = 5_000_000;

/// Writes rows in `COPY` text format for [`Load::copy`].
///
/// Write each row's fields in the order of [`TableSpec::copy_columns`], then
/// call [`RowWriter::end_row`].
pub struct RowWriter {
    buf: Vec<u8>,
    sender: mpsc::Sender<Vec<u8>>,
    rows: u64,
    row_started: bool,
}

impl RowWriter {
    fn new(sender: mpsc::Sender<Vec<u8>>) -> Self {
        Self {
            buf: Vec::with_capacity(CHUNK_BYTES),
            sender,
            rows: 0,
            row_started: false,
        }
    }

    /// Adds a text field to the current row, escaped for `COPY`.
    pub fn field(&mut self, value: &str) -> &mut Self {
        self.separate();
        for &byte in value.as_bytes() {
            match byte {
                b'\\' => self.buf.extend_from_slice(b"\\\\"),
                b'\t' => self.buf.extend_from_slice(b"\\t"),
                b'\n' => self.buf.extend_from_slice(b"\\n"),
                b'\r' => self.buf.extend_from_slice(b"\\r"),
                other => self.buf.push(other),
            }
        }
        self
    }

    /// Adds a NULL field to the current row.
    pub fn null(&mut self) -> &mut Self {
        self.separate();
        self.buf.extend_from_slice(b"\\N");
        self
    }

    /// Adds `value`, or NULL for `None`.
    pub fn optional(&mut self, value: Option<&str>) -> &mut Self {
        match value {
            Some(value) => self.field(value),
            None => self.null(),
        }
    }

    /// Ends the current row.
    pub fn end_row(&mut self) -> Result<(), IngestError> {
        self.buf.push(b'\n');
        self.row_started = false;
        self.rows += 1;
        if self.rows.is_multiple_of(PROGRESS_ROWS) {
            tracing::info!(rows = self.rows, "rows read");
        }
        if self.buf.len() >= CHUNK_BYTES {
            self.flush()?;
        }
        Ok(())
    }

    /// Rows ended so far.
    pub fn rows(&self) -> u64 {
        self.rows
    }

    fn separate(&mut self) {
        if self.row_started {
            self.buf.push(b'\t');
        }
        self.row_started = true;
    }

    fn flush(&mut self) -> Result<(), IngestError> {
        if self.buf.is_empty() {
            return Ok(());
        }
        let chunk = mem::replace(&mut self.buf, Vec::with_capacity(CHUNK_BYTES));
        self.sender
            .blocking_send(chunk)
            .map_err(|_| IngestError::CopyAbandoned)
    }

    fn finish(mut self) -> Result<u64, IngestError> {
        self.flush()?;
        Ok(self.rows)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn written(write: impl FnOnce(&mut RowWriter)) -> String {
        let (sender, mut receiver) = mpsc::channel(16);
        let mut rows = RowWriter::new(sender);
        write(&mut rows);
        rows.finish().unwrap();
        let mut out = Vec::new();
        while let Ok(chunk) = receiver.try_recv() {
            out.extend(chunk);
        }
        String::from_utf8(out).unwrap()
    }

    #[test]
    fn separates_fields_with_tabs_and_rows_with_newlines() {
        let text = written(|rows| {
            rows.field("1").field("a").end_row().unwrap();
            rows.field("2").null().end_row().unwrap();
        });

        assert_eq!(text, "1\ta\n2\t\\N\n");
    }

    #[test]
    fn escapes_copy_metacharacters() {
        let text = written(|rows| {
            rows.field("tab\there")
                .field("line\r\nbreak")
                .field(r"back\slash")
                .field(r"\.")
                .end_row()
                .unwrap();
        });

        assert_eq!(text, "tab\\there\tline\\r\\nbreak\tback\\\\slash\t\\\\.\n");
    }

    #[test]
    fn optional_writes_null_for_none() {
        let text = written(|rows| {
            rows.optional(Some("x")).optional(None).end_row().unwrap();
        });

        assert_eq!(text, "x\t\\N\n");
    }
}
