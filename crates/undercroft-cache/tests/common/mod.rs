//! Helpers shared by the cache integration tests.

#![allow(dead_code)] // Each test binary uses a different subset.

use std::{
    fmt,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use serde::{Deserialize, Serialize};
use undercroft_cache::{CacheError, Fetched};

pub const DAY: Duration = Duration::from_hours(24);

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Payload {
    pub n: u32,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Boom;

impl fmt::Display for Boom {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("upstream exploded")
    }
}

impl std::error::Error for Boom {}

/// Counts fetches.
#[derive(Debug, Clone, Default)]
pub struct Counter(Arc<AtomicUsize>);

impl Counter {
    pub fn get(&self) -> usize {
        self.0.load(Ordering::SeqCst)
    }

    /// A fetch that counts itself and returns `Payload { n }`.
    pub fn ok(
        &self,
        n: u32,
    ) -> impl FnOnce() -> std::future::Ready<Result<Fetched<Payload>, Boom>> + Send + 'static {
        let count = Arc::clone(&self.0);
        move || {
            count.fetch_add(1, Ordering::SeqCst);
            std::future::ready(Ok(Fetched::new(Payload { n })))
        }
    }

    /// A fetch that counts itself and fails.
    pub fn fail(
        &self,
    ) -> impl FnOnce() -> std::future::Ready<Result<Fetched<Payload>, Boom>> + Send + 'static {
        let count = Arc::clone(&self.0);
        move || {
            count.fetch_add(1, Ordering::SeqCst);
            std::future::ready(Err(Boom))
        }
    }
}

/// Asserts that a result is an upstream fetch error.
pub fn assert_fetch_error<T: fmt::Debug>(result: &Result<T, CacheError<Boom>>) {
    match result {
        Err(CacheError::Fetch(err)) => assert_eq!(**err, Boom),
        other => panic!("expected a fetch error, got {other:?}"),
    }
}
