//! What the cache tells the metrics recorder: lookups by tier and result, fetches,
//! and coalesced callers. Labels are the source, tier and result; the cache key
//! holds postcodes and UPRNs, so it must never appear.

mod common;

use std::collections::BTreeMap;

use common::{Counter, DAY};
use metrics_util::debugging::{DebugValue, DebuggingRecorder};
use undercroft_cache::Cache;
use undercroft_core::SourceId;

const SOURCE: SourceId = SourceId::Epc;
const KEY: &str = "postcode=SW1A1AA&uprn=100023336956";

type Series = BTreeMap<(String, Vec<(String, String)>), u64>;

/// Runs `body` with a recorder installed and returns every counter it bumped.
fn counters(body: impl Future<Output = ()>) -> Series {
    let recorder = DebuggingRecorder::new();
    let snapshotter = recorder.snapshotter();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    metrics::with_local_recorder(&recorder, || runtime.block_on(body));
    snapshotter
        .snapshot()
        .into_vec()
        .into_iter()
        .filter_map(|(key, _, _, value)| {
            let DebugValue::Counter(n) = value else {
                return None;
            };
            let mut labels: Vec<_> = key
                .key()
                .labels()
                .map(|l| (l.key().to_owned(), l.value().to_owned()))
                .collect();
            labels.sort();
            Some(((key.key().name().to_owned(), labels), n))
        })
        .collect()
}

fn count(series: &Series, name: &str, labels: &[(&str, &str)]) -> u64 {
    let mut want: Vec<_> = labels
        .iter()
        .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
        .collect();
    want.sort();
    series.get(&(name.to_owned(), want)).copied().unwrap_or(0)
}

#[test]
fn a_miss_then_a_hit() {
    let series = counters(async {
        let cache = Cache::builder().build();
        let fetches = Counter::default();
        cache
            .get_or_fetch(SOURCE, KEY, DAY, fetches.ok(1))
            .await
            .unwrap();
        cache
            .get_or_fetch(SOURCE, KEY, DAY, fetches.ok(2))
            .await
            .unwrap();
    });

    let lookup = |tier, result| {
        count(
            &series,
            "undercroft_cache_lookups_total",
            &[("source", "EPC"), ("tier", tier), ("result", result)],
        )
    };
    assert_eq!(lookup("l1", "miss"), 1);
    assert_eq!(lookup("l1", "hit"), 1);
    // No database, so no L2 lookups at all.
    assert_eq!(lookup("l2", "miss"), 0);
    assert_eq!(
        count(
            &series,
            "undercroft_cache_fetches_total",
            &[("source", "EPC"), ("result", "ok")]
        ),
        1
    );
}

#[test]
fn a_failed_fetch_over_an_expired_entry_is_a_stale_serve() {
    let series = counters(async {
        let cache = Cache::builder().build();
        let fetches = Counter::default();
        cache
            .get_or_fetch(SOURCE, KEY, std::time::Duration::ZERO, fetches.ok(1))
            .await
            .unwrap();
        cache
            .get_or_fetch(SOURCE, KEY, DAY, fetches.fail())
            .await
            .unwrap();
        cache
            .get_or_fetch(SOURCE, "other", DAY, fetches.fail())
            .await
            .unwrap_err();
    });

    assert_eq!(
        count(
            &series,
            "undercroft_cache_lookups_total",
            &[("source", "EPC"), ("tier", "l1"), ("result", "stale")]
        ),
        1
    );
    let fetch = |result| {
        count(
            &series,
            "undercroft_cache_fetches_total",
            &[("source", "EPC"), ("result", result)],
        )
    };
    assert_eq!((fetch("ok"), fetch("stale"), fetch("error")), (1, 1, 1));
}

#[test]
fn labels_are_bounded_and_never_carry_the_key() {
    let series = counters(async {
        let cache = Cache::builder().build();
        let fetches = Counter::default();
        let (a, b) = tokio::join!(
            cache.get_or_fetch(SOURCE, KEY, DAY, fetches.ok(1)),
            cache.get_or_fetch(SOURCE, KEY, DAY, fetches.ok(2)),
        );
        a.unwrap();
        b.unwrap();
    });

    assert_eq!(
        count(
            &series,
            "undercroft_cache_coalesced_total",
            &[("source", "EPC")]
        ),
        1
    );
    for (name, labels) in series.keys() {
        assert!(name.starts_with("undercroft_cache_"), "{name}");
        for (key, value) in labels {
            assert!(
                matches!(key.as_str(), "source" | "tier" | "result"),
                "{name}: {key}"
            );
            assert!(
                matches!(
                    value.as_str(),
                    "EPC" | "l1" | "l2" | "hit" | "stale" | "miss" | "ok" | "error"
                ),
                "{name}: {key}={value}"
            );
        }
    }
}

fn snapshot(recorder: &DebuggingRecorder) -> Series {
    recorder
        .snapshotter()
        .snapshot()
        .into_vec()
        .into_iter()
        .filter_map(|(key, _, _, value)| {
            let DebugValue::Counter(n) = value else {
                return None;
            };
            let mut labels: Vec<_> = key
                .key()
                .labels()
                .map(|l| (l.key().to_owned(), l.value().to_owned()))
                .collect();
            labels.sort();
            Some(((key.key().name().to_owned(), labels), n))
        })
        .collect()
}

#[sqlx::test(migrations = "../../migrations")]
async fn an_l2_read_that_fails_is_an_error_not_a_miss(pool: sqlx::PgPool) {
    let recorder = DebuggingRecorder::new();
    let _guard = metrics::set_default_local_recorder(&recorder);
    let fetches = Counter::default();
    let l2 = |series: &Series, result| {
        count(
            series,
            "undercroft_cache_lookups_total",
            &[("source", "EPC"), ("tier", "l2"), ("result", result)],
        )
    };

    // A working database that has no row: a miss.
    let cache = Cache::builder().postgres(pool.clone()).build();
    cache
        .get_or_fetch(SOURCE, "a", DAY, fetches.ok(1))
        .await
        .unwrap();
    let series = snapshot(&recorder);
    assert_eq!((l2(&series, "miss"), l2(&series, "error")), (1, 0));

    // A database that is down: an error, so an outage shows. (A snapshot
    // reads the counters and resets them, so these are the new counts.)
    pool.close().await;
    cache
        .get_or_fetch(SOURCE, "b", DAY, fetches.ok(2))
        .await
        .unwrap();
    let series = snapshot(&recorder);
    assert_eq!((l2(&series, "miss"), l2(&series, "error")), (0, 1));
}
