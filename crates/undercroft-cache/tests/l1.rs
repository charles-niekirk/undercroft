//! The cache with its in-process tier only: freshness, single flight and
//! stale-if-error.

mod common;

use std::{sync::Arc, time::Duration};

use common::{Boom, Counter, DAY, Payload, assert_fetch_error};
use time::macros::{date, datetime};
use tokio::sync::{Barrier, Notify};
use undercroft_cache::{Cache, CacheError, Clock, Fetched};
use undercroft_core::{Freshness, SourceId};

const SOURCE: SourceId = SourceId::PlanningData;

#[tokio::test]
async fn second_call_is_served_from_cache() {
    let cache = Cache::builder().build();
    let fetches = Counter::default();
    let fetch = {
        let fetches = fetches.clone();
        move || {
            let ok = fetches.ok(1)();
            async move { ok.await.map(|f| f.with_data_as_of(date!(2026 - 11 - 01))) }
        }
    };

    let first = cache.get_or_fetch(SOURCE, "k", DAY, fetch).await.unwrap();
    let second = cache
        .get_or_fetch(SOURCE, "k", DAY, fetches.ok(2))
        .await
        .unwrap();

    assert_eq!(fetches.get(), 1);
    assert_eq!(first.freshness, Freshness::Live);
    assert_eq!(second.freshness, Freshness::Cached);
    assert_eq!(second.value, Payload { n: 1 });
    assert_eq!(second.retrieved_at, first.retrieved_at);
    assert_eq!(second.data_as_of, Some(date!(2026 - 11 - 01)));
}

#[tokio::test]
async fn entries_are_timed_by_the_cache_clock() {
    let clock = Clock::manual(datetime!(2026-12-08 12:00 UTC));
    let cache = Cache::builder().clock(clock.clone()).build();
    let fetches = Counter::default();
    let ttl = Duration::from_mins(15);

    let first = cache
        .get_or_fetch(SOURCE, "k", ttl, fetches.ok(1))
        .await
        .unwrap();
    clock.advance(Duration::from_secs(15 * 60 - 1));
    let within = cache
        .get_or_fetch(SOURCE, "k", ttl, fetches.ok(2))
        .await
        .unwrap();
    clock.advance(Duration::from_secs(1));
    let after = cache
        .get_or_fetch(SOURCE, "k", ttl, fetches.ok(3))
        .await
        .unwrap();

    assert_eq!(first.retrieved_at, datetime!(2026-12-08 12:00 UTC));
    assert_eq!(within.freshness, Freshness::Cached);
    assert_eq!(within.value, Payload { n: 1 });
    assert_eq!(after.freshness, Freshness::Live);
    assert_eq!(after.value, Payload { n: 3 });
    assert_eq!(after.retrieved_at, datetime!(2026-12-08 12:15 UTC));
    assert_eq!(fetches.get(), 2);
}

#[tokio::test]
async fn keys_are_scoped_by_source() {
    let cache = Cache::builder().build();
    let fetches = Counter::default();

    cache
        .get_or_fetch(SourceId::PlanningData, "k", DAY, fetches.ok(1))
        .await
        .unwrap();
    let other = cache
        .get_or_fetch(SourceId::Planit, "k", DAY, fetches.ok(2))
        .await
        .unwrap();

    assert_eq!(fetches.get(), 2);
    assert_eq!(other.value, Payload { n: 2 });
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn concurrent_calls_share_one_fetch() {
    const CALLERS: usize = 64;
    let cache = Cache::builder().build();
    let fetches = Counter::default();
    let barrier = Arc::new(Barrier::new(CALLERS));

    let tasks: Vec<_> = (0..CALLERS)
        .map(|_| {
            let (cache, fetches, barrier) = (cache.clone(), fetches.clone(), Arc::clone(&barrier));
            tokio::spawn(async move {
                barrier.wait().await;
                let ok = fetches.ok(7);
                cache
                    .get_or_fetch(SOURCE, "k", DAY, move || async move {
                        // Slow enough that every caller arrives while it runs.
                        tokio::time::sleep(Duration::from_millis(200)).await;
                        ok().await
                    })
                    .await
            })
        })
        .collect();

    for task in tasks {
        let cached = task.await.unwrap().unwrap();
        assert_eq!(cached.value, Payload { n: 7 });
        assert_eq!(cached.freshness, Freshness::Live);
    }
    assert_eq!(fetches.get(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn concurrent_callers_share_one_failure() {
    const CALLERS: usize = 16;
    let cache = Cache::builder().build();
    let fetches = Counter::default();
    let barrier = Arc::new(Barrier::new(CALLERS));

    let tasks: Vec<_> = (0..CALLERS)
        .map(|_| {
            let (cache, fetches, barrier) = (cache.clone(), fetches.clone(), Arc::clone(&barrier));
            tokio::spawn(async move {
                barrier.wait().await;
                let fail = fetches.fail();
                cache
                    .get_or_fetch(SOURCE, "k", DAY, move || async move {
                        tokio::time::sleep(Duration::from_millis(200)).await;
                        fail().await
                    })
                    .await
            })
        })
        .collect();

    for task in tasks {
        assert_fetch_error(&task.await.unwrap());
    }
    assert_eq!(fetches.get(), 1);

    // The failure is not cached: the next call fetches again.
    let next = cache.get_or_fetch(SOURCE, "k", DAY, fetches.ok(1)).await;
    assert_eq!(next.unwrap().freshness, Freshness::Live);
    assert_eq!(fetches.get(), 2);
}

#[tokio::test]
async fn expired_entry_is_refetched() {
    let cache = Cache::builder().build();
    let fetches = Counter::default();

    cache
        .get_or_fetch(SOURCE, "k", Duration::ZERO, fetches.ok(1))
        .await
        .unwrap();
    let second = cache
        .get_or_fetch(SOURCE, "k", DAY, fetches.ok(2))
        .await
        .unwrap();

    assert_eq!(fetches.get(), 2);
    assert_eq!(second.freshness, Freshness::Live);
    assert_eq!(second.value, Payload { n: 2 });
}

#[tokio::test]
async fn failed_fetch_serves_expired_entry_as_stale() {
    let cache = Cache::builder().build();
    let fetches = Counter::default();

    let first = cache
        .get_or_fetch(SOURCE, "k", Duration::ZERO, fetches.ok(1))
        .await
        .unwrap();
    let stale = cache
        .get_or_fetch(SOURCE, "k", DAY, fetches.fail())
        .await
        .unwrap();

    assert_eq!(fetches.get(), 2);
    assert_eq!(stale.freshness, Freshness::Stale);
    assert_eq!(stale.value, Payload { n: 1 });
    assert_eq!(stale.retrieved_at, first.retrieved_at);
}

#[tokio::test]
async fn failed_fetch_without_cache_is_an_error() {
    let cache = Cache::builder().build();
    let fetches = Counter::default();

    let result = cache.get_or_fetch(SOURCE, "k", DAY, fetches.fail()).await;

    assert_fetch_error(&result);
    let err = result.unwrap_err();
    assert_eq!(
        std::error::Error::source(&err).map(ToString::to_string),
        Some(Boom.to_string()),
    );
}

#[tokio::test]
async fn nothing_is_served_past_the_stale_window() {
    let cache = Cache::builder().stale_window(Duration::ZERO).build();
    let fetches = Counter::default();

    cache
        .get_or_fetch(SOURCE, "k", Duration::ZERO, fetches.ok(1))
        .await
        .unwrap();
    let result = cache.get_or_fetch(SOURCE, "k", DAY, fetches.fail()).await;

    assert_fetch_error(&result);
}

#[tokio::test]
async fn ttl_is_clamped_to_the_source_ceiling() {
    let cache = Cache::builder()
        .max_ttl(SOURCE, Duration::ZERO)
        .stale_window(DAY)
        .build();
    let fetches = Counter::default();

    // A one-day TTL is clamped to zero, and the ceiling also closes the stale
    // window, so the entry is neither reused nor served stale.
    cache
        .get_or_fetch(SOURCE, "k", DAY, fetches.ok(1))
        .await
        .unwrap();
    let result = cache.get_or_fetch(SOURCE, "k", DAY, fetches.fail()).await;

    assert_eq!(fetches.get(), 2);
    assert_fetch_error(&result);
}

#[tokio::test]
async fn ofcom_ttl_is_capped_at_30_days() {
    let cache = Cache::builder().build();

    assert_eq!(cache.ttl_for(SourceId::OfcomBroadband, 365 * DAY), 30 * DAY);
    assert_eq!(cache.ttl_for(SourceId::OfcomBroadband, DAY), DAY);
    assert_eq!(cache.ttl_for(SourceId::PlanningData, 365 * DAY), 365 * DAY);
}

#[tokio::test]
async fn payload_type_mismatch_is_refetched() {
    let cache = Cache::builder().build();
    let fetches = Counter::default();

    cache
        .get_or_fetch(SOURCE, "k", DAY, fetches.ok(1))
        .await
        .unwrap();
    let other = cache
        .get_or_fetch(SOURCE, "k", DAY, || async {
            Ok::<_, Boom>(Fetched::new(String::from("text")))
        })
        .await
        .unwrap();

    assert_eq!(other.value, "text");
    assert_eq!(other.freshness, Freshness::Live);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cancelling_the_first_caller_does_not_strand_the_others() {
    let cache = Cache::builder().build();
    let fetches = Counter::default();
    let release = Arc::new(Notify::new());

    let call = |cache: Cache| {
        let (ok, release) = (fetches.ok(3), Arc::clone(&release));
        tokio::spawn(async move {
            cache
                .get_or_fetch(SOURCE, "k", DAY, move || async move {
                    release.notified().await;
                    ok().await
                })
                .await
        })
    };
    let leader = call(cache.clone());
    tokio::time::sleep(Duration::from_millis(50)).await;
    let follower = call(cache.clone());
    tokio::time::sleep(Duration::from_millis(50)).await;

    leader.abort();
    assert!(leader.await.unwrap_err().is_cancelled());
    release.notify_one();

    let cached = follower.await.unwrap().unwrap();
    assert_eq!(cached.value, Payload { n: 3 });
    assert_eq!(fetches.get(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_abandoned_fetch_still_finishes_and_is_cached() {
    let cache = Cache::builder().build();
    let fetches = Counter::default();
    let release = Arc::new(Notify::new());

    let caller = tokio::spawn({
        let (cache, ok, release) = (cache.clone(), fetches.ok(4), Arc::clone(&release));
        async move {
            cache
                .get_or_fetch(SOURCE, "k", DAY, move || async move {
                    release.notified().await;
                    ok().await
                })
                .await
        }
    });
    tokio::time::sleep(Duration::from_millis(50)).await;
    caller.abort();
    assert!(caller.await.unwrap_err().is_cancelled());
    release.notify_one();
    tokio::time::sleep(Duration::from_millis(50)).await;

    let next = cache
        .get_or_fetch(SOURCE, "k", DAY, Counter::default().ok(5))
        .await
        .unwrap();
    assert_eq!(
        next.value,
        Payload { n: 4 },
        "the abandoned flight cached its value"
    );
    assert_eq!(next.freshness, Freshness::Cached);
    assert_eq!(fetches.get(), 1);
}

#[tokio::test(start_paused = true)]
async fn a_caller_that_stops_waiting_leaves_the_flight_to_warm_the_cache() {
    let cache = Cache::builder().build();
    let fetches = Counter::default();
    let slow = |n| {
        let ok = fetches.ok(n);
        move || async move {
            tokio::time::sleep(Duration::from_secs(3)).await;
            ok().await
        }
    };

    let until = tokio::time::Instant::now() + Duration::from_secs(1);
    let first = cache
        .get_or_fetch_until(SOURCE, "k", DAY, until, slow(1))
        .await;
    assert!(matches!(first, Err(CacheError::TimedOut)), "{first:?}");
    assert_eq!(tokio::time::Instant::now(), until);

    // A second caller joins the same flight rather than starting another.
    let until = tokio::time::Instant::now() + Duration::from_secs(5);
    let second = cache
        .get_or_fetch_until(SOURCE, "k", DAY, until, slow(2))
        .await
        .unwrap();
    assert_eq!(second.value, Payload { n: 1 });
    assert_eq!(second.freshness, Freshness::Live);
    assert_eq!(fetches.get(), 1);
}

#[tokio::test(start_paused = true)]
async fn a_caller_past_its_deadline_starts_no_flight() {
    let cache = Cache::builder().build();
    let fetches = Counter::default();
    let until = tokio::time::Instant::now();

    let late = cache
        .get_or_fetch_until(SOURCE, "k", DAY, until, fetches.ok(1))
        .await;
    assert!(matches!(late, Err(CacheError::TimedOut)), "{late:?}");
    tokio::time::sleep(Duration::from_secs(60)).await;
    assert_eq!(fetches.get(), 0, "no fetch was started");

    // What the cache holds is still served, stale if need be.
    cache
        .get_or_fetch(SOURCE, "k", Duration::ZERO, fetches.ok(2))
        .await
        .unwrap();
    let held = cache
        .get_or_fetch_until(SOURCE, "k", DAY, tokio::time::Instant::now(), fetches.ok(3))
        .await
        .unwrap();
    assert_eq!(held.value, Payload { n: 2 });
    assert_eq!(held.freshness, Freshness::Stale);
    assert_eq!(fetches.get(), 1);
}

#[tokio::test(start_paused = true)]
async fn a_caller_past_its_deadline_joins_a_flight_in_progress() {
    let cache = Cache::builder().build();
    let fetches = Counter::default();
    let ok = fetches.ok(1);
    let first = {
        let cache = cache.clone();
        tokio::spawn(async move {
            cache
                .get_or_fetch(SOURCE, "k", DAY, move || async move {
                    tokio::time::sleep(Duration::from_secs(1)).await;
                    ok().await
                })
                .await
        })
    };
    tokio::task::yield_now().await;

    // The late caller does not wait for the flight, but it joins it rather
    // than starting a second one.
    let late = cache
        .get_or_fetch_until(SOURCE, "k", DAY, tokio::time::Instant::now(), fetches.ok(2))
        .await;
    assert!(matches!(late, Err(CacheError::TimedOut)), "{late:?}");
    assert_eq!(first.await.unwrap().unwrap().value, Payload { n: 1 });
    assert_eq!(fetches.get(), 1, "the late caller started no second flight");
}

#[tokio::test(start_paused = true)]
async fn a_caller_that_stops_waiting_is_served_the_stale_entry() {
    let cache = Cache::builder().build();
    cache
        .get_or_fetch(SOURCE, "k", Duration::ZERO, Counter::default().ok(1))
        .await
        .unwrap();

    let until = tokio::time::Instant::now() + Duration::from_secs(1);
    let stale = cache
        .get_or_fetch_until(SOURCE, "k", DAY, until, || async {
            tokio::time::sleep(Duration::from_secs(10)).await;
            Ok::<_, Boom>(Fetched::new(Payload { n: 2 }))
        })
        .await
        .unwrap();
    assert_eq!(stale.value, Payload { n: 1 });
    assert_eq!(stale.freshness, Freshness::Stale);

    // The flight finishes on its own, and the next caller gets its value.
    tokio::time::sleep(Duration::from_secs(10)).await;
    let fresh = cache
        .get_or_fetch(SOURCE, "k", DAY, Counter::default().ok(3))
        .await
        .unwrap();
    assert_eq!(fresh.value, Payload { n: 2 });
    assert_eq!(fresh.freshness, Freshness::Cached);
}

#[tokio::test(start_paused = true)]
async fn a_fetch_that_never_ends_is_abandoned_and_frees_its_key() {
    let cache = Cache::builder().max_flight(Duration::from_secs(30)).build();

    let stuck = cache
        .get_or_fetch(SOURCE, "k", DAY, || {
            std::future::pending::<Result<Fetched<Payload>, Boom>>()
        })
        .await;
    assert!(matches!(stuck, Err(CacheError::TimedOut)), "{stuck:?}");

    let fetches = Counter::default();
    let retried = cache
        .get_or_fetch(SOURCE, "k", DAY, fetches.ok(4))
        .await
        .unwrap();
    assert_eq!(retried.value, Payload { n: 4 });
    assert_eq!(fetches.get(), 1);
}

#[test]
fn get_or_fetch_is_send() {
    fn assert_send<T: Send>(_: &T) {}

    let cache = Cache::builder().build();
    let future = cache.get_or_fetch(SOURCE, "k", DAY, Counter::default().ok(1));
    assert_send(&future);
}

#[tokio::test]
async fn purge_without_l2_is_a_no_op() {
    assert_eq!(Cache::builder().build().purge_expired().await.unwrap(), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn panicking_fetch_releases_every_caller_and_the_key() {
    let cache = Cache::builder().build();
    let barrier = Arc::new(Barrier::new(2));

    let callers: Vec<_> = (0..2)
        .map(|_| {
            let (cache, barrier) = (cache.clone(), Arc::clone(&barrier));
            tokio::spawn(async move {
                barrier.wait().await;
                cache
                    .get_or_fetch(SOURCE, "k", DAY, || async {
                        tokio::time::sleep(Duration::from_millis(100)).await;
                        panic!("upstream parser bug");
                        #[allow(unreachable_code)]
                        Ok::<Fetched<Payload>, Boom>(Fetched::new(Payload { n: 0 }))
                    })
                    .await
            })
        })
        .collect();

    for caller in callers {
        let result = tokio::time::timeout(Duration::from_secs(5), caller)
            .await
            .expect("a caller was stranded by the panic")
            .expect("the panic escaped to the caller");
        match result {
            Err(CacheError::Panicked(message)) => assert_eq!(&*message, "upstream parser bug"),
            other => panic!("expected a panicked error, got {other:?}"),
        }
    }

    let fetches = Counter::default();
    let next = tokio::time::timeout(
        Duration::from_secs(5),
        cache.get_or_fetch(SOURCE, "k", DAY, fetches.ok(1)),
    )
    .await
    .expect("the key is still pinned by the panicked flight");
    assert_eq!(next.unwrap().freshness, Freshness::Live);
    assert_eq!(fetches.get(), 1);
}

#[tokio::test]
async fn panicking_fetch_serves_stale() {
    let cache = Cache::builder().build();

    cache
        .get_or_fetch(SOURCE, "k", Duration::ZERO, Counter::default().ok(1))
        .await
        .unwrap();
    let stale = cache
        .get_or_fetch(SOURCE, "k", DAY, || async {
            panic!("boom");
            #[allow(unreachable_code)]
            Ok::<Fetched<Payload>, Boom>(Fetched::new(Payload { n: 0 }))
        })
        .await
        .unwrap();

    assert_eq!(stale.freshness, Freshness::Stale);
    assert_eq!(stale.value, Payload { n: 1 });
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn live_value_that_does_not_round_trip_is_served_but_not_cached() {
    #[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
    struct Reading {
        value: f64,
    }

    let cache = Cache::builder().build();
    let fetches = Counter::default();
    let nan = |fetches: &Counter| {
        let count = fetches.ok(0);
        move || async move {
            tokio::time::sleep(Duration::from_millis(100)).await;
            count().await?;
            // NaN serialises to `null`, which does not decode as `f64`.
            Ok::<_, Boom>(Fetched::new(Reading { value: f64::NAN }))
        }
    };

    // Two callers share the live value, as fetched.
    let (a, b) = tokio::join!(
        cache.get_or_fetch(SOURCE, "k", DAY, nan(&fetches)),
        cache.get_or_fetch(SOURCE, "k", DAY, nan(&fetches)),
    );
    for live in [a.unwrap(), b.unwrap()] {
        assert_eq!(live.freshness, Freshness::Live);
        assert!(live.value.value.is_nan());
    }
    assert_eq!(fetches.get(), 1);

    // Nothing was cached, so the next call fetches again, and succeeds.
    let again = cache
        .get_or_fetch(SOURCE, "k", DAY, nan(&fetches))
        .await
        .unwrap();
    assert_eq!(again.freshness, Freshness::Live);
    assert_eq!(fetches.get(), 2);
}

#[tokio::test(start_paused = true)]
async fn drain_waits_for_flights_to_land_but_no_longer_than_asked() {
    let cache = Cache::builder().build();
    for (key, takes) in [("quick", 100), ("slow", 10_000)] {
        let cache = cache.clone();
        tokio::spawn(async move {
            cache
                .get_or_fetch_until(
                    SOURCE,
                    key,
                    DAY,
                    tokio::time::Instant::now() + Duration::from_millis(1),
                    move || async move {
                        tokio::time::sleep(Duration::from_millis(takes)).await;
                        Ok::<_, std::convert::Infallible>(Fetched::new(Payload { n: 1 }))
                    },
                )
                .await
        });
    }
    tokio::time::sleep(Duration::from_millis(1)).await;
    assert_eq!(cache.flights(), 2);

    let started = tokio::time::Instant::now();
    assert_eq!(cache.drain(Duration::from_secs(1)).await, 1, "the slow one");
    assert_eq!(started.elapsed(), Duration::from_secs(1));

    tokio::time::sleep(Duration::from_secs(10)).await;
    assert_eq!(cache.drain(Duration::from_secs(1)).await, 0);
    assert_eq!(
        started.elapsed(),
        Duration::from_secs(11),
        "returns at once"
    );
}

#[test]
fn a_ceiling_is_what_a_sources_terms_allow_and_only_tightens() {
    let cache = Cache::builder()
        .max_ttl(SourceId::Epc, 365 * DAY)
        .max_ttl(SOURCE, DAY)
        .build();

    assert_eq!(cache.ceiling(SourceId::OfcomBroadband), Some(30 * DAY));
    assert_eq!(cache.ceiling(SourceId::Epc), Some(30 * DAY), "never raised");
    assert_eq!(cache.ceiling(SOURCE), Some(DAY));
    assert_eq!(cache.ceiling(SourceId::PoliceUk), None);
}
