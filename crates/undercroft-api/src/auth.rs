//! `Authorization: Bearer <key>` on `/v1`.
//!
//! Each request costs one indexed lookup by the key's public id and, unless
//! the key was verified recently, one Argon2id check. A public id that does
//! not exist is checked against a dummy hash, so unknown, revoked and wrong
//! keys take about as long as each other and get the same 401 body.
//!
//! Behind the key check, [`rate_limit`] gives each key its own token bucket,
//! keyed by the key's row id, never by IP.
//!
//! Nothing here logs a key or the header that carried it.

use std::{
    num::{NonZero, NonZeroU32},
    sync::Arc,
    time::Duration,
};

use axum::{
    body::Body,
    extract::{Request, State},
    http::{self, HeaderMap, header},
    middleware::Next,
    response::{IntoResponse as _, Response},
};
use governor::middleware::NoOpMiddleware;
use moka::future::Cache;
use sha2::{Digest as _, Sha256};
use sqlx::PgPool;
use subtle::ConstantTimeEq as _;
use tokio::sync::Semaphore;
use tower_governor::{
    GovernorError, GovernorLayer, governor::GovernorConfigBuilder, key_extractor::KeyExtractor,
};

use crate::{
    ApiError,
    keys::{self, ApiKey, DUMMY_HASH},
};

/// How long a verified key skips the Argon2id check. Revocation is read from
/// the database on every request, so it still takes effect at once.
const VERIFIED_FOR: Duration = Duration::from_mins(10);
const VERIFIED_CAPACITY: u64 = 10_000;

/// The key a request authenticated with, put in its extensions for the rate
/// limiter. Holds the row id only, never the secret.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct Authenticated {
    pub(crate) key_id: i64,
}

/// Checks bearer keys against the `api_keys` table.
#[derive(Debug, Clone)]
pub(crate) struct Authenticator {
    db: Option<PgPool>,
    /// Row id → SHA-256 of the secret that last passed the Argon2id check.
    /// Filled only after a successful check, so it cannot be flooded.
    verified: Cache<i64, [u8; 32]>,
    /// Bounds concurrent Argon2id checks (19 MiB each) to the CPU count.
    hashing: Arc<Semaphore>,
}

impl Authenticator {
    pub(crate) fn new(db: Option<PgPool>) -> Self {
        let cpus = std::thread::available_parallelism().map_or(4, NonZero::get);
        Self {
            db,
            verified: Cache::builder()
                .max_capacity(VERIFIED_CAPACITY)
                .time_to_live(VERIFIED_FOR)
                .build(),
            hashing: Arc::new(Semaphore::new(cpus)),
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
                Ok(Authenticated { key_id: stored.id })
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
    async fn verify(&self, key: ApiKey, hash: Option<String>) -> Result<bool, ApiError> {
        let _permit = self
            .hashing
            .acquire()
            .await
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

/// Rate-limits by the [`Authenticated`] key, so it must sit inside
/// [`require_api_key`].
#[derive(Debug, Clone, Copy)]
pub(crate) struct ByApiKey;

impl KeyExtractor for ByApiKey {
    type Key = i64;

    fn extract<T>(&self, request: &http::Request<T>) -> Result<i64, GovernorError> {
        request
            .extensions()
            .get::<Authenticated>()
            .map(|key| key.key_id)
            .ok_or(GovernorError::UnableToExtractKey)
    }
}

/// A token bucket per API key: `per_minute` requests a minute, in bursts of
/// up to `per_minute`. Over it, a 429 `rate-limited` problem with
/// `Retry-After`. Only authenticated keys get a bucket, so the limiter's
/// memory is bounded by the number of keys.
pub(crate) fn rate_limit(per_minute: NonZeroU32) -> GovernorLayer<ByApiKey, NoOpMiddleware, Body> {
    let config = GovernorConfigBuilder::default()
        .key_extractor(ByApiKey)
        .period(Duration::from_secs(60) / per_minute.get())
        .burst_size(per_minute.get())
        .finish()
        .expect("the period and burst are not zero");
    GovernorLayer::new(config).error_handler(|error| match error {
        // The wait is given in whole seconds, rounded down: add one so a
        // client that honours `Retry-After` is not refused again.
        GovernorError::TooManyRequests { wait_time, .. } => ApiError::RateLimited {
            retry_after_secs: wait_time + 1,
        }
        .into_response(),
        error => {
            tracing::error!(%error, "API key rate limiter failed");
            ApiError::Internal.into_response()
        }
    })
}

#[cfg(test)]
mod tests {
    use axum::http::{HeaderMap, HeaderValue, header};

    use super::{Authenticator, bearer};
    use crate::ApiError;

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
