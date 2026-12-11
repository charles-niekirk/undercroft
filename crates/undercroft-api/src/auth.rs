//! `Authorization: Bearer <key>` on `/v1`.
//!
//! Each request costs one indexed lookup by the key's public id and, unless
//! the key was verified recently, one Argon2id check. A public id that does
//! not exist is checked against a dummy hash, so unknown, revoked and wrong
//! keys take about as long as each other and get the same 401 body.
//!
//! Behind the key check, [`rate_limit`] gives each key its own token bucket at
//! that key's own rate, keyed by the key's row id, never by IP.
//!
//! Nothing here logs a key or the header that carried it.

use std::{
    num::{NonZero, NonZeroU32},
    sync::{Arc, LazyLock},
    time::Duration,
};

use axum::{
    extract::{Request, State},
    http::{HeaderMap, header},
    middleware::Next,
    response::{IntoResponse as _, Response},
};
use governor::{DefaultDirectRateLimiter, Quota, RateLimiter, clock::Clock as _};
use moka::future::Cache;
use sha2::{Digest as _, Sha256};
use sqlx::PgPool;
use subtle::ConstantTimeEq as _;
use tokio::sync::Semaphore;

use crate::{
    ApiError,
    keys::{self, ApiKey, DUMMY_HASH},
};

/// How long a verified key skips the Argon2id check. Revocation is read from
/// the database on every request, so it still takes effect at once.
const VERIFIED_FOR: Duration = Duration::from_mins(10);
const VERIFIED_CAPACITY: u64 = 10_000;

/// How long a request waits for a turn at Argon2id before it is refused.
const HASH_QUEUE_WAIT: Duration = Duration::from_millis(250);

/// How many keys' buckets are kept. A bucket idle for longer than
/// [`BUCKET_IDLE`] has refilled anyway, so dropping it changes nothing.
const BUCKET_CAPACITY: u64 = 10_000;
const BUCKET_IDLE: Duration = Duration::from_mins(10);

/// The key a request authenticated with, put in its extensions for the rate
/// limiter. Holds the row id and the key's own rate, never the secret.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct Authenticated {
    pub(crate) key_id: i64,
    /// `None` means the server's default rate.
    pub(crate) rate_per_minute: Option<NonZeroU32>,
}

/// Checks bearer keys against the `api_keys` table.
#[derive(Debug, Clone)]
pub(crate) struct Authenticator {
    db: Option<PgPool>,
    /// Row id → SHA-256 of the secret that last passed the Argon2id check.
    /// Filled only after a successful check, so it cannot be flooded.
    verified: Cache<i64, [u8; 32]>,
    /// Bounds concurrent Argon2id checks (19 MiB each) to half the CPUs, so
    /// junk keys can never take every core.
    hashing: Arc<Semaphore>,
}

impl Authenticator {
    pub(crate) fn new(db: Option<PgPool>) -> Self {
        // Pay for the dummy hash now, not on the first unknown key.
        LazyLock::force(&DUMMY_HASH);
        let cpus = std::thread::available_parallelism().map_or(2, NonZero::get);
        Self::with_hashing_permits(db, (cpus / 2).max(1))
    }

    fn with_hashing_permits(db: Option<PgPool>, permits: usize) -> Self {
        Self {
            db,
            verified: Cache::builder()
                .max_capacity(VERIFIED_CAPACITY)
                .time_to_live(VERIFIED_FOR)
                .build(),
            hashing: Arc::new(Semaphore::new(permits)),
        }
    }

    /// The live key `headers` carry, or why there is none.
    ///
    /// Missing, malformed, unknown, wrong and revoked keys are all
    /// [`ApiError::Unauthorized`]. A database that is missing or failing is
    /// [`ApiError::NotReady`]: the request is refused, never let through.
    pub(crate) async fn authenticate(
        &self,
        headers: &HeaderMap,
    ) -> Result<Authenticated, ApiError> {
        let key = bearer(headers)
            .and_then(ApiKey::parse)
            .ok_or(ApiError::Unauthorized)?;
        let Some(db) = &self.db else {
            return Err(ApiError::NotReady(
                "API keys cannot be checked: no database is configured".to_owned(),
            ));
        };
        let stored = keys::find(db, key.public_id()).await.map_err(|error| {
            tracing::error!(%error, "API key lookup failed");
            ApiError::NotReady("API keys cannot be checked right now; try again shortly".to_owned())
        })?;

        let digest: [u8; 32] = Sha256::digest(key.secret()).into();
        let recently_verified = match &stored {
            Some(stored) => self
                .verified
                .get(&stored.id)
                .await
                .is_some_and(|known| bool::from(known.ct_eq(&digest))),
            None => false,
        };
        let matches = recently_verified
            || self
                .verify(key, stored.as_ref().map(|s| s.secret_hash.clone()))
                .await?;

        match stored {
            Some(stored) if matches && !stored.revoked => {
                if !recently_verified {
                    self.verified.insert(stored.id, digest).await;
                }
                Ok(Authenticated {
                    key_id: stored.id,
                    rate_per_minute: stored.rate_per_minute(),
                })
            }
            Some(stored) => {
                self.verified.invalidate(&stored.id).await;
                Err(ApiError::Unauthorized)
            }
            None => Err(ApiError::Unauthorized),
        }
    }

    /// One Argon2id check of `key` against `hash`, or against the dummy hash
    /// when there is none, off the async runtime and within the CPU bound.
    ///
    /// Waits at most [`HASH_QUEUE_WAIT`] for a turn, then gives up with
    /// [`ApiError::Overloaded`] rather than queueing behind a flood. Keys
    /// verified recently never get here.
    async fn verify(&self, key: ApiKey, hash: Option<String>) -> Result<bool, ApiError> {
        let _permit = tokio::time::timeout(HASH_QUEUE_WAIT, self.hashing.acquire())
            .await
            .map_err(|_| ApiError::Overloaded)?
            .map_err(|_| ApiError::Internal)?;
        tokio::task::spawn_blocking(move || {
            let hash = hash.as_deref().unwrap_or(&DUMMY_HASH);
            keys::verify_secret(key.secret(), hash)
        })
        .await
        .map_err(|error| {
            tracing::error!(%error, "API key check panicked");
            ApiError::Internal
        })
    }
}

/// The token of an `Authorization: Bearer <token>` header. The scheme is
/// case-insensitive (RFC 9110).
fn bearer(headers: &HeaderMap) -> Option<&str> {
    let value = headers.get(header::AUTHORIZATION)?.to_str().ok()?;
    let (scheme, token) = value.split_once(' ')?;
    scheme.eq_ignore_ascii_case("bearer").then(|| token.trim())
}

/// Middleware: lets a request with a live key through, with [`Authenticated`]
/// in its extensions, and answers anything else with a problem.
pub(crate) async fn require_api_key(
    State(auth): State<Authenticator>,
    mut request: Request,
    next: Next,
) -> Response {
    match auth.authenticate(request.headers()).await {
        Ok(key) => {
            request.extensions_mut().insert(key);
            next.run(request).await
        }
        Err(error) => error.into_response(),
    }
}

/// A token bucket per API key, at the key's own `rate_per_minute` or else the
/// server default: that many requests a minute, in bursts of up to that many.
#[derive(Debug, Clone)]
pub(crate) struct RateLimits {
    default: NonZeroU32,
    /// (row id, rate) → bucket. Keyed by the rate too, so a key whose rate
    /// changes starts a bucket at its new rate. Only authenticated keys get a
    /// bucket, so a flood of bad keys cannot fill it.
    buckets: Cache<(i64, NonZeroU32), Arc<DefaultDirectRateLimiter>>,
}

impl RateLimits {
    pub(crate) fn new(default: NonZeroU32) -> Self {
        Self {
            default,
            buckets: Cache::builder()
                .max_capacity(BUCKET_CAPACITY)
                .time_to_idle(BUCKET_IDLE)
                .build(),
        }
    }

    /// Takes a token from `key`'s bucket, or says how long until there is one.
    async fn check(&self, key: Authenticated) -> Result<(), ApiError> {
        let rate = key.rate_per_minute.unwrap_or(self.default);
        let bucket = self
            .buckets
            .get_with((key.key_id, rate), async move {
                Arc::new(RateLimiter::direct(Quota::per_minute(rate)))
            })
            .await;
        bucket.check().map_err(|not_until| {
            let wait = not_until.wait_time_from(bucket.clock().now());
            // Whole seconds, rounded up, so a client that waits that long is
            // not refused again.
            ApiError::RateLimited {
                retry_after_secs: (wait.as_secs() + u64::from(wait.subsec_nanos() > 0)).max(1),
            }
        })
    }
}

/// Middleware: spends a token from the [`Authenticated`] key's bucket, or
/// answers 429 `rate-limited` with `Retry-After`. It must sit inside
/// [`require_api_key`], so refused requests spend nothing.
pub(crate) async fn rate_limit(
    State(limits): State<RateLimits>,
    request: Request,
    next: Next,
) -> Response {
    let Some(key) = request.extensions().get::<Authenticated>().copied() else {
        tracing::error!("rate limiter reached without an authenticated key");
        return ApiError::Internal.into_response();
    };
    match limits.check(key).await {
        Ok(()) => next.run(request).await,
        Err(error) => error.into_response(),
    }
}

#[cfg(test)]
mod tests {
    use axum::http::{HeaderMap, HeaderValue, header};

    use std::time::{Duration, Instant};

    use sqlx::PgPool;

    use super::{Authenticator, bearer};
    use crate::{ApiError, keys};

    fn headers(authorization: &str) -> HeaderMap {
        let mut headers = HeaderMap::new();
        headers.insert(
            header::AUTHORIZATION,
            HeaderValue::from_str(authorization).unwrap(),
        );
        headers
    }

    #[test]
    fn reads_bearer_tokens_only() {
        assert_eq!(bearer(&headers("Bearer abc")), Some("abc"));
        assert_eq!(bearer(&headers("bearer  abc ")), Some("abc"));
        assert_eq!(bearer(&headers("Basic abc")), None);
        assert_eq!(bearer(&headers("Bearerabc")), None);
        assert_eq!(bearer(&HeaderMap::new()), None);
    }

    #[sqlx::test(migrations = "../../migrations")]
    async fn when_every_hash_check_is_busy_new_checks_are_refused_not_queued(pool: PgPool) {
        let (key, _) = keys::create(&pool, "test client", None).await.unwrap();
        let auth = Authenticator::with_hashing_permits(Some(pool), 1);
        let good = headers(&format!("Bearer {}", key.expose().as_str()));
        auth.authenticate(&good).await.unwrap();

        // Take the only turn, as a flood of junk keys would.
        let _busy = auth.hashing.clone().acquire_owned().await.unwrap();
        let junk = headers(&format!("Bearer uc_live_000000000000_{}", "0".repeat(64)));
        let started = Instant::now();
        assert!(matches!(
            auth.authenticate(&junk).await,
            Err(ApiError::Overloaded)
        ));
        assert!(started.elapsed() < Duration::from_secs(2));

        // A key verified recently needs no turn.
        assert!(auth.authenticate(&good).await.is_ok());
    }

    #[tokio::test]
    async fn without_a_database_well_formed_keys_are_refused_not_admitted() {
        let auth = Authenticator::new(None);
        let fake = format!("Bearer uc_live_0123456789ab_{}", "0".repeat(64));

        assert!(matches!(
            auth.authenticate(&headers(&fake)).await,
            Err(ApiError::NotReady(_))
        ));
        assert!(matches!(
            auth.authenticate(&HeaderMap::new()).await,
            Err(ApiError::Unauthorized)
        ));
    }
}
