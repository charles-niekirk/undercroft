//! The cache with its Postgres tier, against PostGIS (`DATABASE_URL`).

mod common;

use std::{sync::Arc, time::Duration};

use common::{Counter, DAY, Payload, assert_fetch_error};
use serde_json::{Value, json};
use sqlx::PgPool;
use time::{Date, OffsetDateTime, macros::date};
use tokio::sync::Barrier;
use undercroft_cache::{Cache, Fetched};
use undercroft_core::{Freshness, SourceId};

const SOURCE: SourceId = SourceId::PlanningData;

fn cache(pool: &PgPool) -> Cache {
    Cache::builder().postgres(pool.clone()).build()
}

type Row = (
    Value,
    OffsetDateTime,
    OffsetDateTime,
    OffsetDateTime,
    Option<Date>,
);

async fn row(pool: &PgPool, source: SourceId, key: &str) -> Option<Row> {
    sqlx::query_as(
        "SELECT payload, fetched_at, expires_at, stale_until, data_as_of
         FROM cache_entries WHERE source = $1 AND key = $2",
    )
    .bind(source.as_str())
    .bind(key)
    .fetch_optional(pool)
    .await
    .unwrap()
}

async fn insert(
    pool: &PgPool,
    source: SourceId,
    key: &str,
    payload: Value,
    fetched_at: OffsetDateTime,
    expires_at: OffsetDateTime,
    stale_until: OffsetDateTime,
) {
    sqlx::query(
        "INSERT INTO cache_entries (source, key, payload, fetched_at, expires_at, stale_until)
         VALUES ($1, $2, $3, $4, $5, $6)",
    )
    .bind(source.as_str())
    .bind(key)
    .bind(payload)
    .bind(fetched_at)
    .bind(expires_at)
    .bind(stale_until)
    .execute(pool)
    .await
    .unwrap();
}

#[sqlx::test(migrations = "../../migrations")]
async fn fetch_is_written_to_l2(pool: PgPool) {
    let cache = cache(&pool);

    let live = cache
        .get_or_fetch(SOURCE, "k", DAY, || async {
            Ok::<_, common::Boom>(
                Fetched::new(Payload { n: 1 }).with_data_as_of(date!(2026 - 11 - 01)),
            )
        })
        .await
        .unwrap();

    let (payload, fetched_at, expires_at, stale_until, data_as_of) =
        row(&pool, SOURCE, "k").await.unwrap();
    assert_eq!(payload, json!({ "n": 1 }));
    assert_eq!(fetched_at, live.retrieved_at);
    assert_eq!(expires_at - fetched_at, time::Duration::days(1));
    assert_eq!(stale_until - expires_at, time::Duration::days(7));
    assert_eq!(data_as_of, Some(date!(2026 - 11 - 01)));
}

#[sqlx::test(migrations = "../../migrations")]
async fn another_instance_is_served_from_l2(pool: PgPool) {
    let fetches = Counter::default();

    let live = cache(&pool)
        .get_or_fetch(SOURCE, "k", DAY, fetches.ok(1))
        .await
        .unwrap();
    let cached = cache(&pool)
        .get_or_fetch(SOURCE, "k", DAY, fetches.ok(2))
        .await
        .unwrap();

    assert_eq!(fetches.get(), 1);
    assert_eq!(cached.freshness, Freshness::Cached);
    assert_eq!(cached.value, Payload { n: 1 });
    assert_eq!(cached.retrieved_at, live.retrieved_at);
}

#[sqlx::test(migrations = "../../migrations")]
async fn failed_fetch_serves_expired_l2_entry_as_stale(pool: PgPool) {
    let fetches = Counter::default();

    let live = cache(&pool)
        .get_or_fetch(SOURCE, "k", Duration::ZERO, fetches.ok(1))
        .await
        .unwrap();
    // A fresh instance has nothing in L1, so the stale entry comes from L2.
    let stale = cache(&pool)
        .get_or_fetch(SOURCE, "k", DAY, fetches.fail())
        .await
        .unwrap();

    assert_eq!(fetches.get(), 2);
    assert_eq!(stale.freshness, Freshness::Stale);
    assert_eq!(stale.value, Payload { n: 1 });
    assert_eq!(stale.retrieved_at, live.retrieved_at);
}

#[sqlx::test(migrations = "../../migrations")]
async fn a_caller_that_stops_waiting_is_served_the_stale_l2_entry(pool: PgPool) {
    let live = cache(&pool)
        .get_or_fetch(SOURCE, "k", Duration::ZERO, Counter::default().ok(1))
        .await
        .unwrap();

    // A fresh instance: its flight finds the stale row in L2, then hangs on
    // the upstream; the caller gives up and is served that row.
    let until = tokio::time::Instant::now() + Duration::from_millis(500);
    let stale = cache(&pool)
        .get_or_fetch_until(SOURCE, "k", DAY, until, || async {
            tokio::time::sleep(Duration::from_secs(5)).await;
            Ok::<_, common::Boom>(Fetched::new(Payload { n: 2 }))
        })
        .await
        .unwrap();

    assert_eq!(stale.freshness, Freshness::Stale);
    assert_eq!(stale.value, Payload { n: 1 });
    assert_eq!(stale.retrieved_at, live.retrieved_at);
}

#[sqlx::test(migrations = "../../migrations")]
async fn a_caller_past_its_deadline_is_served_from_l2_without_fetching(pool: PgPool) {
    let fetches = Counter::default();
    let live = cache(&pool)
        .get_or_fetch(SOURCE, "k", DAY, fetches.ok(1))
        .await
        .unwrap();

    // A fresh instance has nothing in L1 or in flight.
    let held = cache(&pool)
        .get_or_fetch_until(SOURCE, "k", DAY, tokio::time::Instant::now(), fetches.ok(2))
        .await
        .unwrap();

    assert_eq!(fetches.get(), 1);
    assert_eq!(held.freshness, Freshness::Cached);
    assert_eq!(held.value, Payload { n: 1 });
    assert_eq!(held.retrieved_at, live.retrieved_at);
}

#[sqlx::test(migrations = "../../migrations")]
async fn refetch_replaces_the_l2_entry(pool: PgPool) {
    let fetches = Counter::default();

    cache(&pool)
        .get_or_fetch(SOURCE, "k", Duration::ZERO, fetches.ok(1))
        .await
        .unwrap();
    cache(&pool)
        .get_or_fetch(SOURCE, "k", DAY, fetches.ok(2))
        .await
        .unwrap();

    let (payload, ..) = row(&pool, SOURCE, "k").await.unwrap();
    assert_eq!(payload, json!({ "n": 2 }));
}

#[sqlx::test(migrations = "../../migrations")]
async fn ofcom_rows_never_outlive_30_days(pool: PgPool) {
    cache(&pool)
        .get_or_fetch(
            SourceId::OfcomBroadband,
            "BA11LN",
            365 * DAY,
            Counter::default().ok(1),
        )
        .await
        .unwrap();

    let (_, fetched_at, expires_at, stale_until, _) =
        row(&pool, SourceId::OfcomBroadband, "BA11LN")
            .await
            .unwrap();
    assert_eq!(expires_at - fetched_at, time::Duration::days(30));
    assert_eq!(stale_until, expires_at);
}

#[sqlx::test(migrations = "../../migrations")]
async fn ceiling_applies_to_rows_written_before_it(pool: PgPool) {
    // As if written before the ceiling existed: fetched 31 days ago and
    // nominally fresh for another year.
    let now = OffsetDateTime::now_utc();
    insert(
        &pool,
        SourceId::OfcomBroadband,
        "BA11LN",
        json!({ "n": 1 }),
        now - time::Duration::days(31),
        now + time::Duration::days(365),
        now + time::Duration::days(365),
    )
    .await;
    let fetches = Counter::default();

    let result = cache(&pool)
        .get_or_fetch(SourceId::OfcomBroadband, "BA11LN", DAY, fetches.fail())
        .await;
    assert_fetch_error(&result);

    let live = cache(&pool)
        .get_or_fetch(SourceId::OfcomBroadband, "BA11LN", DAY, fetches.ok(2))
        .await
        .unwrap();
    assert_eq!(live.freshness, Freshness::Live);
    assert_eq!(live.value, Payload { n: 2 });
}

#[sqlx::test(migrations = "../../migrations")]
async fn concurrent_calls_share_one_fetch_and_one_l2_lookup(pool: PgPool) {
    const CALLERS: usize = 32;
    let cache = cache(&pool);
    let fetches = Counter::default();
    let barrier = Arc::new(Barrier::new(CALLERS));

    let tasks: Vec<_> = (0..CALLERS)
        .map(|_| {
            let (cache, fetches, barrier) = (cache.clone(), fetches.clone(), Arc::clone(&barrier));
            tokio::spawn(async move {
                barrier.wait().await;
                let ok = fetches.ok(5);
                cache
                    .get_or_fetch(SOURCE, "k", DAY, move || async move {
                        tokio::time::sleep(Duration::from_millis(200)).await;
                        ok().await
                    })
                    .await
            })
        })
        .collect();

    for task in tasks {
        assert_eq!(task.await.unwrap().unwrap().value, Payload { n: 5 });
    }
    assert_eq!(fetches.get(), 1);
}

#[sqlx::test(migrations = "../../migrations")]
async fn l2_failure_falls_back_to_l1(pool: PgPool) {
    let cache = cache(&pool);
    pool.close().await;
    let fetches = Counter::default();

    let live = cache
        .get_or_fetch(SOURCE, "k", DAY, fetches.ok(1))
        .await
        .unwrap();
    let cached = cache
        .get_or_fetch(SOURCE, "k", DAY, fetches.ok(2))
        .await
        .unwrap();

    assert_eq!(live.freshness, Freshness::Live);
    assert_eq!(cached.freshness, Freshness::Cached);
    assert_eq!(fetches.get(), 1);
}

async fn keys(pool: &PgPool) -> Vec<String> {
    sqlx::query_scalar("SELECT key FROM cache_entries ORDER BY key")
        .fetch_all(pool)
        .await
        .unwrap()
}

/// Inserts one row of each kind: fresh, stale, dead, and over the Ofcom ceiling.
async fn insert_purge_fixtures(pool: &PgPool) {
    let now = OffsetDateTime::now_utc();
    let days = time::Duration::days;
    let payload = || json!({ "n": 1 });
    insert(
        pool,
        SOURCE,
        "fresh",
        payload(),
        now,
        now + days(1),
        now + days(8),
    )
    .await;
    insert(
        pool,
        SOURCE,
        "stale",
        payload(),
        now - days(2),
        now - days(1),
        now + days(6),
    )
    .await;
    insert(
        pool,
        SOURCE,
        "dead",
        payload(),
        now - days(9),
        now - days(8),
        now - days(1),
    )
    .await;
    insert(
        pool,
        SourceId::OfcomBroadband,
        "over-ceiling",
        payload(),
        now - days(31),
        now + days(365),
        now + days(365),
    )
    .await;
}

#[sqlx::test(migrations = "../../migrations")]
async fn purge_deletes_only_unservable_rows(pool: PgPool) {
    insert_purge_fixtures(&pool).await;

    let deleted = cache(&pool).purge_expired().await.unwrap();

    assert_eq!(deleted, 2);
    assert_eq!(keys(&pool).await, ["fresh", "stale"]);
}

#[sqlx::test(migrations = "../../migrations")]
async fn purge_job_runs_on_start(pool: PgPool) {
    insert_purge_fixtures(&pool).await;

    let job = cache(&pool).spawn_purge_job(Duration::from_hours(1));
    tokio::time::timeout(Duration::from_secs(10), async {
        while keys(&pool).await.len() != 2 {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the purge job did not run");
    job.abort();

    assert_eq!(keys(&pool).await, ["fresh", "stale"]);
}

/// A pool whose server accepts connections and never answers, like a hung
/// Postgres.
fn hung_pool() -> PgPool {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        let mut held = Vec::new();
        for stream in listener.incoming() {
            held.push(stream);
        }
    });
    sqlx::postgres::PgPoolOptions::new()
        .acquire_timeout(Duration::from_secs(30))
        .connect_lazy(&format!("postgres://u:p@127.0.0.1:{port}/db"))
        .unwrap()
}

#[tokio::test]
async fn hung_l2_degrades_to_l1_within_the_timeout() {
    let cache = Cache::builder()
        .postgres(hung_pool())
        .l2_timeout(Duration::from_millis(100))
        .build();
    let fetches = Counter::default();

    let started = std::time::Instant::now();
    let live = cache
        .get_or_fetch(SOURCE, "k", DAY, fetches.ok(1))
        .await
        .unwrap();
    let cached = cache
        .get_or_fetch(SOURCE, "k", DAY, fetches.ok(2))
        .await
        .unwrap();
    let elapsed = started.elapsed();

    assert_eq!(live.freshness, Freshness::Live);
    assert_eq!(cached.freshness, Freshness::Cached);
    assert_eq!(fetches.get(), 1);
    // One timed-out read and one timed-out write, not a 30 s acquire wait.
    assert!(elapsed < Duration::from_secs(2), "took {elapsed:?}");
}

#[sqlx::test(migrations = "../../migrations")]
async fn purge_queries_are_indexed(pool: PgPool) {
    let indexes: Vec<String> = sqlx::query_scalar(
        "SELECT indexdef FROM pg_indexes WHERE tablename = 'cache_entries' ORDER BY indexname",
    )
    .fetch_all(&pool)
    .await
    .unwrap();

    assert!(
        indexes.iter().any(|def| def.ends_with("(stale_until)")),
        "{indexes:?}"
    );
    assert!(
        indexes
            .iter()
            .any(|def| def.ends_with("(source, fetched_at)")),
        "{indexes:?}"
    );
}
