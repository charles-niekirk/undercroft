//! The staging load and atomic swap, against PostGIS.

use sqlx::PgPool;
use undercroft_ingest::{
    DatasetMeta, IndexSpec, IngestError, Load, Release, RowWriter, TableSpec, loaded_dataset,
};

const DATASET: DatasetMeta = DatasetMeta {
    name: "test-points",
    licence: "Test Licence",
};

const TABLE: TableSpec = TableSpec {
    name: "test_points",
    columns: "id bigint NOT NULL, label text",
    copy_columns: "id, label",
    primary_key: "id",
    indexes: &[IndexSpec {
        suffix: "label_idx",
        definition: "(label)",
    }],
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
    load.commit(&release(version)).await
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

    load.commit(&release("v2")).await.unwrap();
    assert_eq!(labels(&pool).await.len(), 2);
}
