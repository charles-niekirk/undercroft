//! The staging load and atomic swap, against PostGIS.

use std::time::Duration;

use sqlx::PgPool;
use undercroft_ingest::{
    DatasetMeta, DerivedSpec, IndexSpec, IngestError, Load, Release, RowWriter, TableSpec,
    loaded_dataset,
};

const DATASET: DatasetMeta = DatasetMeta {
    name: "test-points",
    licence: "Test Licence",
};

const TABLE: TableSpec = TableSpec {
    name: "test_points",
    columns: "id bigint NOT NULL, label text",
    copy_columns: "id, label",
    primary_key: Some("id"),
    indexes: &[IndexSpec {
        suffix: "label_idx",
        definition: "(label)",
    }],
    min_row_percent: Some(50),
};

fn rows(
    data: &'static [(&'static str, Option<&'static str>)],
) -> impl FnOnce(&mut RowWriter) -> Result<(), IngestError> + Send + 'static {
    move |out| {
        for (id, label) in data {
            out.field(id).optional(*label).end_row()?;
        }
        Ok(())
    }
}

async fn load(
    pool: &PgPool,
    version: &str,
    data: &'static [(&'static str, Option<&'static str>)],
) -> Result<u64, IngestError> {
    let mut load = Load::begin(pool, &DATASET, &TABLE).await?;
    load.copy(rows(data)).await?;
    load.commit(&release(version), false).await
}

fn release(version: &str) -> Release {
    Release {
        version: version.to_owned(),
        attribution: "Contains test data".to_owned(),
    }
}

async fn labels(pool: &PgPool) -> Vec<(i64, Option<String>)> {
    sqlx::query_as("SELECT id, label FROM test_points ORDER BY id")
        .fetch_all(pool)
        .await
        .unwrap()
}

async fn tables_like(pool: &PgPool, pattern: &str) -> Vec<String> {
    sqlx::query_scalar(
        "SELECT tablename::text FROM pg_tables WHERE schemaname = 'public' AND tablename LIKE $1 \
         ORDER BY 1",
    )
    .bind(pattern)
    .fetch_all(pool)
    .await
    .unwrap()
}

async fn indexes(pool: &PgPool) -> Vec<String> {
    sqlx::query_scalar(
        "SELECT indexname::text FROM pg_indexes WHERE tablename = 'test_points' ORDER BY 1",
    )
    .fetch_all(pool)
    .await
    .unwrap()
}

const V1: &[(&str, Option<&str>)] = &[("1", Some("one")), ("2", Some("two")), ("3", None)];
const V2: &[(&str, Option<&str>)] = &[("10", Some("ten")), ("20", Some("tab\there"))];

#[sqlx::test(migrations = "../../migrations")]
async fn first_load_creates_the_table_and_records_the_dataset(pool: PgPool) {
    let loaded = load(&pool, "v1", V1).await.unwrap();

    assert_eq!(loaded, 3);
    assert_eq!(
        labels(&pool).await,
        vec![(1, Some("one".into())), (2, Some("two".into())), (3, None)]
    );
    let record = loaded_dataset(&pool, "test-points").await.unwrap().unwrap();
    assert_eq!(record.version, "v1");
    assert_eq!(record.licence, "Test Licence");
    assert_eq!(record.attribution, "Contains test data");
    assert_eq!(record.row_count, 3);
    assert_eq!(
        indexes(&pool).await,
        ["test_points_label_idx", "test_points_pkey"]
    );
    assert_eq!(tables_like(&pool, "test_points%").await, ["test_points"]);
}

#[sqlx::test(migrations = "../../migrations")]
async fn reload_swaps_the_new_rows_in(pool: PgPool) {
    load(&pool, "v1", V1).await.unwrap();
    let first = loaded_dataset(&pool, "test-points").await.unwrap().unwrap();

    load(&pool, "v2", V2).await.unwrap();

    assert_eq!(
        labels(&pool).await,
        vec![(10, Some("ten".into())), (20, Some("tab\there".into()))]
    );
    let second = loaded_dataset(&pool, "test-points").await.unwrap().unwrap();
    assert_eq!(second.version, "v2");
    assert_eq!(second.row_count, 2);
    assert!(second.loaded_at > first.loaded_at);
    // The indexes keep their names, and no staging table is left behind.
    assert_eq!(
        indexes(&pool).await,
        ["test_points_label_idx", "test_points_pkey"]
    );
    assert_eq!(tables_like(&pool, "test_points%").await, ["test_points"]);
}

#[sqlx::test(migrations = "../../migrations")]
async fn reloading_the_same_rows_is_idempotent(pool: PgPool) {
    load(&pool, "v1", V1).await.unwrap();
    let before = labels(&pool).await;

    load(&pool, "v1", V1).await.unwrap();

    assert_eq!(labels(&pool).await, before);
    let record = loaded_dataset(&pool, "test-points").await.unwrap().unwrap();
    assert_eq!((record.version.as_str(), record.row_count), ("v1", 3));
    assert_eq!(tables_like(&pool, "test_points%").await, ["test_points"]);
}

async fn assert_v1_untouched(pool: &PgPool) {
    assert_eq!(labels(pool).await.len(), 3);
    let record = loaded_dataset(pool, "test-points").await.unwrap().unwrap();
    assert_eq!((record.version.as_str(), record.row_count), ("v1", 3));
    assert_eq!(
        indexes(pool).await,
        ["test_points_label_idx", "test_points_pkey"]
    );
    assert_eq!(tables_like(pool, "test_points%").await, ["test_points"]);
}

#[sqlx::test(migrations = "../../migrations")]
async fn a_writer_error_leaves_the_live_table_in_place(pool: PgPool) {
    load(&pool, "v1", V1).await.unwrap();

    let mut load = Load::begin(&pool, &DATASET, &TABLE).await.unwrap();
    let error = load
        .copy(|out| {
            out.field("10").field("ten").end_row()?;
            Err(IngestError::Row {
                file: "test.csv".into(),
                line: 3,
                reason: "bad row".into(),
            })
        })
        .await
        .unwrap_err();
    drop(load);

    assert!(
        matches!(error, IngestError::Row { line: 3, .. }),
        "{error:?}"
    );
    assert_v1_untouched(&pool).await;
}

#[sqlx::test(migrations = "../../migrations")]
async fn a_row_postgres_rejects_leaves_the_live_table_in_place(pool: PgPool) {
    load(&pool, "v1", V1).await.unwrap();

    let error = load(&pool, "v2", &[("10", Some("ten")), ("not a number", None)])
        .await
        .unwrap_err();

    assert!(matches!(error, IngestError::Database(_)), "{error:?}");
    assert_v1_untouched(&pool).await;
}

#[sqlx::test(migrations = "../../migrations")]
async fn a_duplicate_key_leaves_the_live_table_in_place(pool: PgPool) {
    load(&pool, "v1", V1).await.unwrap();

    let error = load(&pool, "v2", &[("10", Some("a")), ("10", Some("b"))])
        .await
        .unwrap_err();

    assert!(matches!(error, IngestError::Database(_)), "{error:?}");
    assert_v1_untouched(&pool).await;
}

#[sqlx::test(migrations = "../../migrations")]
async fn a_failed_first_load_leaves_nothing_behind(pool: PgPool) {
    let error = load(&pool, "v1", &[("x", None)]).await.unwrap_err();

    assert!(matches!(error, IngestError::Database(_)), "{error:?}");
    assert_eq!(
        tables_like(&pool, "test_points%").await,
        Vec::<String>::new()
    );
    assert!(
        loaded_dataset(&pool, "test-points")
            .await
            .unwrap()
            .is_none()
    );
}

#[sqlx::test(migrations = "../../migrations")]
async fn live_version_reads_datasets(pool: PgPool) {
    let mut fresh = Load::begin(&pool, &DATASET, &TABLE).await.unwrap();
    assert_eq!(fresh.live_version().await.unwrap(), None);
    drop(fresh);

    load(&pool, "v1", V1).await.unwrap();

    let mut again = Load::begin(&pool, &DATASET, &TABLE).await.unwrap();
    assert_eq!(again.live_version().await.unwrap().as_deref(), Some("v1"));
}

#[sqlx::test(migrations = "../../migrations")]
async fn readers_see_the_old_table_until_commit(pool: PgPool) {
    load(&pool, "v1", V1).await.unwrap();

    let mut load = Load::begin(&pool, &DATASET, &TABLE).await.unwrap();
    load.copy(rows(V2)).await.unwrap();
    // Copied and staged, but not yet swapped in.
    assert_eq!(labels(&pool).await.len(), 3);

    load.commit(&release("v2"), false).await.unwrap();
    assert_eq!(labels(&pool).await.len(), 2);
}

#[sqlx::test(migrations = "../../migrations")]
async fn far_fewer_rows_leave_the_live_table_in_place(pool: PgPool) {
    load(&pool, "v1", V1).await.unwrap();

    // 1 row against 3 live: below the table's 50%.
    let error = load(&pool, "v2", &[("10", Some("ten"))]).await.unwrap_err();

    assert!(
        matches!(
            error,
            IngestError::TooFewRows {
                rows: 1,
                live: 3,
                min: 2
            }
        ),
        "{error:?}"
    );
    assert_v1_untouched(&pool).await;
}

#[sqlx::test(migrations = "../../migrations")]
async fn force_loads_far_fewer_rows(pool: PgPool) {
    load(&pool, "v1", V1).await.unwrap();

    let mut load = Load::begin(&pool, &DATASET, &TABLE).await.unwrap();
    load.copy(rows(&[("10", Some("ten"))])).await.unwrap();
    let loaded = load.commit(&release("v2"), true).await.unwrap();

    assert_eq!(loaded, 1);
    assert_eq!(labels(&pool).await, vec![(10, Some("ten".into()))]);
}

#[sqlx::test(migrations = "../../migrations")]
async fn a_table_without_a_primary_key_loads_and_swaps(pool: PgPool) {
    const NO_KEY: TableSpec = TableSpec {
        primary_key: None,
        ..TABLE
    };
    for (version, data) in [("v1", V1), ("v2", V2)] {
        let mut load = Load::begin(&pool, &DATASET, &NO_KEY).await.unwrap();
        load.copy(rows(data)).await.unwrap();
        load.commit(&release(version), false).await.unwrap();
    }

    assert_eq!(labels(&pool).await.len(), 2);
    assert_eq!(indexes(&pool).await, ["test_points_label_idx"]);
    assert_eq!(tables_like(&pool, "test_points%").await, ["test_points"]);
}

/// Opens a transaction that reads `test_points`, holding a lock the swap
/// must wait for until it ends.
async fn reader(pool: &PgPool) -> sqlx::Transaction<'static, sqlx::Postgres> {
    let mut reader = pool.begin().await.unwrap();
    sqlx::query("SELECT count(*) FROM test_points")
        .execute(&mut *reader)
        .await
        .unwrap();
    reader
}

#[sqlx::test(migrations = "../../migrations")]
async fn a_blocked_swap_gives_up_and_leaves_the_live_table_in_place(pool: PgPool) {
    load(&pool, "v1", V1).await.unwrap();
    let reader = reader(&pool).await;

    let mut load = Load::begin(&pool, &DATASET, &TABLE)
        .await
        .unwrap()
        .swap_lock_timeout(Duration::from_millis(100), 2);
    load.copy(rows(V2)).await.unwrap();
    let error = load.commit(&release("v2"), false).await.unwrap_err();
    reader.rollback().await.unwrap();

    assert!(
        matches!(&error, IngestError::SwapBlocked { table, attempts: 2 } if table == "test_points"),
        "{error:?}"
    );
    assert_v1_untouched(&pool).await;
}

#[sqlx::test(migrations = "../../migrations")]
async fn a_swap_retries_until_readers_let_go(pool: PgPool) {
    load(&pool, "v1", V1).await.unwrap();
    let reader = reader(&pool).await;
    let release_reader = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(300)).await;
        reader.rollback().await.unwrap();
    });

    let mut load = Load::begin(&pool, &DATASET, &TABLE)
        .await
        .unwrap()
        .swap_lock_timeout(Duration::from_millis(100), 5);
    load.copy(rows(V2)).await.unwrap();
    let loaded = load.commit(&release("v2"), false).await.unwrap();
    release_reader.await.unwrap();

    assert_eq!(loaded, 2);
    assert_eq!(labels(&pool).await.len(), 2);
}

/// Labelled rows per label, then the labels that have more than one row,
/// built from the first.
const DERIVED: &[DerivedSpec] = &[
    DerivedSpec {
        name: "test_label_counts",
        select: "SELECT label, count(*)::int AS n FROM {test_points} \
                 WHERE label IS NOT NULL GROUP BY label",
        primary_key: Some("label"),
        indexes: &[IndexSpec {
            suffix: "n_idx",
            definition: "(n)",
        }],
    },
    DerivedSpec {
        name: "test_label_repeats",
        select: "SELECT label FROM {test_label_counts} WHERE n > 1",
        primary_key: None,
        indexes: &[],
    },
];

async fn load_with_derived(
    pool: &PgPool,
    version: &str,
    data: &'static [(&'static str, Option<&'static str>)],
) -> Result<u64, IngestError> {
    let mut load = Load::begin(pool, &DATASET, &TABLE)
        .await?
        .with_derived(DERIVED);
    load.copy(rows(data)).await?;
    load.commit(&release(version), false).await
}

async fn label_counts(pool: &PgPool) -> Vec<(String, i32)> {
    sqlx::query_as("SELECT label, n FROM test_label_counts ORDER BY label")
        .fetch_all(pool)
        .await
        .unwrap()
}

const V3: &[(&str, Option<&str>)] = &[
    ("1", Some("a")),
    ("2", Some("a")),
    ("3", Some("b")),
    ("4", None),
];

#[sqlx::test(migrations = "../../migrations")]
async fn derived_tables_are_built_from_the_staged_rows_and_swapped_in(pool: PgPool) {
    load_with_derived(&pool, "v1", V3).await.unwrap();

    assert_eq!(
        label_counts(&pool).await,
        [("a".to_owned(), 2), ("b".to_owned(), 1)]
    );
    let repeats: Vec<String> = sqlx::query_scalar("SELECT label FROM test_label_repeats")
        .fetch_all(&pool)
        .await
        .unwrap();
    assert_eq!(repeats, ["a"]);
    let indexes: Vec<String> = sqlx::query_scalar(
        "SELECT indexname::text FROM pg_indexes WHERE tablename = 'test_label_counts' ORDER BY 1",
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(
        indexes,
        ["test_label_counts_n_idx", "test_label_counts_pkey"]
    );
    assert_eq!(tables_like(&pool, "%staging").await, Vec::<String>::new());

    // A new release replaces them together.
    load_with_derived(&pool, "v2", V2).await.unwrap();
    assert_eq!(
        label_counts(&pool).await,
        [("tab\there".to_owned(), 1), ("ten".to_owned(), 1)]
    );
}

#[sqlx::test(migrations = "../../migrations")]
async fn a_failing_derived_table_leaves_every_live_table_in_place(pool: PgPool) {
    const BROKEN: &[DerivedSpec] = &[DerivedSpec {
        name: "test_label_counts",
        select: "SELECT label, 1 / 0 AS n FROM {test_points}",
        primary_key: None,
        indexes: &[],
    }];
    load_with_derived(&pool, "v1", V3).await.unwrap();
    let mut load = Load::begin(&pool, &DATASET, &TABLE)
        .await
        .unwrap()
        .with_derived(BROKEN);
    load.copy(rows(V2)).await.unwrap();
    let error = load.commit(&release("v2"), false).await.unwrap_err();

    assert!(matches!(error, IngestError::Database(_)), "{error:?}");
    assert_eq!(
        label_counts(&pool).await,
        [("a".to_owned(), 2), ("b".to_owned(), 1)]
    );
    let record = loaded_dataset(&pool, "test-points").await.unwrap().unwrap();
    assert_eq!(record.version, "v1");
}
