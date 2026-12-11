//! The per-source HTTP client.

use std::fmt;
use std::sync::{Arc, Once};
use std::time::Duration;

use bytes::{Bytes, BytesMut};
use reqwest::header::{self, HeaderMap, HeaderName, HeaderValue};
use reqwest::{IntoUrl, Method, StatusCode, Url};
use serde::Serialize;
use serde::de::DeserializeOwned;
use tokio::sync::Semaphore;
use tokio::time::{Instant, sleep, timeout_at};
use tracing::Instrument as _;
use undercroft_core::SourceId;

use crate::breaker::{BreakerState, CircuitBreaker};
use crate::deadline;
use crate::fixtures::{FixtureMode, FixtureStore, UpstreamConfig};
use crate::rate::TokenBucket;
use crate::retry::{self, Failed};
use crate::{SourcePolicy, UpstreamError};

/// Metric names. Labels are `source` (a [`SourceId`] wire name) and `outcome`
/// (`ok`, `cancelled`, or [`UpstreamError::metric_outcome`]): nothing
/// request-specific.
mod metric {
    /// Counter: finished calls, by `source` and `outcome`.
    pub(super) const REQUESTS: &str = "undercroft_upstream_requests_total";
    /// Histogram (seconds): whole-call latency, retries included.
    pub(super) const DURATION: &str = "undercroft_upstream_request_duration_seconds";
    /// Counter: retries, by `source`.
    pub(super) const RETRIES: &str = "undercroft_upstream_retries_total";
    /// Histogram (seconds): time spent waiting for a rate-limit token.
    pub(super) const RATE_LIMIT_WAIT: &str = "undercroft_upstream_rate_limit_wait_seconds";
}

/// The User-Agent sent with every upstream request.
pub const USER_AGENT: &str = concat!(
    "undercroft/",
    env!("CARGO_PKG_VERSION"),
    " (+https://github.com/charles-niekirk/undercroft)"
);

/// The HTTP client for one upstream source.
///
/// Build one per source and share it (it is cheap to clone). It applies the
/// source's [`SourcePolicy`] to every request and sends the Undercroft
/// [`USER_AGENT`]. Source modules must use this, never their own `reqwest::Client`.
#[derive(Clone)]
pub struct UpstreamClient {
    inner: Arc<Inner>,
}

struct Inner {
    source: SourceId,
    policy: SourcePolicy,
    http: reqwest::Client,
    bucket: Option<TokenBucket>,
    slots: Semaphore,
    breaker: CircuitBreaker,
    fixtures: Fixtures,
}

enum Fixtures {
    Off,
    Record(FixtureStore),
    Replay(FixtureStore),
}

impl fmt::Debug for UpstreamClient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("UpstreamClient")
            .field("source", &self.inner.source)
            .field("policy", &self.inner.policy)
            .finish_non_exhaustive()
    }
}

/// The client could not be built, e.g. the TLS setup failed.
#[derive(Debug, thiserror::Error)]
#[error("could not build the upstream client for {source}")]
pub struct BuildError {
    source: SourceId,
    #[source]
    error: reqwest::Error,
}

impl UpstreamClient {
    /// Builds the client for `source`. `config` says whether to replay or record
    /// fixtures; production uses [`UpstreamConfig::from_env`] (which is live
    /// unless `UNDERCROFT_FIXTURES` says otherwise).
    pub fn new(
        source: SourceId,
        policy: SourcePolicy,
        config: &UpstreamConfig,
    ) -> Result<Self, BuildError> {
        install_crypto_provider();
        let http = reqwest::Client::builder()
            .user_agent(USER_AGENT)
            .connect_timeout(policy.connect_timeout)
            .build()
            .map_err(|error| BuildError { source, error })?;
        Ok(Self {
            inner: Arc::new(Inner {
                source,
                bucket: policy.rate_limit.as_ref().map(TokenBucket::new),
                slots: Semaphore::new(policy.max_concurrency.max(1)),
                breaker: CircuitBreaker::new(policy.breaker),
                fixtures: match config.fixtures {
                    FixtureMode::Off => Fixtures::Off,
                    FixtureMode::Record => Fixtures::Record(FixtureStore::new(config, source)),
                    FixtureMode::Replay => Fixtures::Replay(FixtureStore::new(config, source)),
                },
                policy,
                http,
            }),
        })
    }

    /// The source this client is for.
    pub fn source(&self) -> SourceId {
        self.inner.source
    }

    /// The policy this client applies.
    pub fn policy(&self) -> &SourcePolicy {
        &self.inner.policy
    }

    /// Where the source's circuit breaker is, for health checks and metrics.
    pub fn breaker_state(&self) -> BreakerState {
        self.inner.breaker.state()
    }

    /// Starts a `GET` request.
    pub fn get(&self, url: impl IntoUrl) -> UpstreamRequest {
        self.request(Method::GET, url)
    }

    /// Starts a `POST` request. `POST`s are never retried.
    pub fn post(&self, url: impl IntoUrl) -> UpstreamRequest {
        self.request(Method::POST, url)
    }

    /// Starts a request with any method.
    pub fn request(&self, method: Method, url: impl IntoUrl) -> UpstreamRequest {
        UpstreamRequest {
            client: self.clone(),
            builder: self.inner.http.request(method, url),
        }
    }

    /// Sends the request, retrying within the policy's budget and the deadline,
    /// inside one `upstream.request` span and with its metrics recorded.
    ///
    /// The span and the metrics carry the source id and the host, never the
    /// path or query string: those hold postcodes, UPRNs and coordinates.
    async fn execute(
        &self,
        request: reqwest::Request,
        deadline: Instant,
    ) -> Result<UpstreamResponse, UpstreamError> {
        let source = self.inner.source.as_str();
        let span = tracing::info_span!(
            "upstream.request",
            otel.kind = "client",
            source,
            host = request.url().host_str().unwrap_or_default(),
            http.request.method = request.method().as_str(),
            http.response.status_code = tracing::field::Empty,
            outcome = tracing::field::Empty,
        );
        let mut finish = Finish {
            source,
            span: span.clone(),
            started: Instant::now(),
            done: false,
        };
        let result = self
            .send_with_retries(request, deadline)
            .instrument(span)
            .await;
        match &result {
            Ok(response) => finish.record("ok", Some(response.status)),
            Err(error) => {
                let status = match error {
                    UpstreamError::Status { status } => Some(*status),
                    _ => None,
                };
                finish.record(error.metric_outcome(), status);
            }
        }
        result
    }

    async fn send_with_retries(
        &self,
        request: reqwest::Request,
        deadline: Instant,
    ) -> Result<UpstreamResponse, UpstreamError> {
        let policy = &self.inner.policy.retry;
        let max_retries = if retry::is_idempotent(request.method()) {
            policy.max_retries
        } else {
            0
        };
        let mut rng = fastrand::Rng::new();
        let mut request = request;
        let mut retries = 0;
        let mut previous: Option<UpstreamError> = None;
        loop {
            // Requests with in-memory bodies always clone; if one ever doesn't,
            // it simply isn't retried.
            let spare = if retries < max_retries {
                request.try_clone()
            } else {
                None
            };
            let failed = match self.attempt(request, deadline).await {
                Ok(response) => return Ok(response),
                Err(failed) => failed,
            };
            // A retry that the caller's deadline cut short says nothing new:
            // report the failure that led to it, not a generic timeout.
            if let Some(previous) = previous.take()
                && matches!(failed.error, UpstreamError::Timeout)
                && Instant::now() >= deadline
            {
                return Err(previous);
            }
            let Some(spare) = spare.filter(|_| failed.retryable) else {
                return Err(failed.error);
            };
            let wait = match failed.error {
                UpstreamError::RateLimited {
                    retry_after: Some(retry_after),
                } => retry_after,
                _ => retry::backoff(policy, retries, &mut rng),
            };
            if !deadline::ends_before(wait, deadline) {
                return Err(failed.error);
            }
            tracing::debug!(
                source = %self.inner.source,
                retry = retries + 1,
                wait_ms = wait.as_millis(),
                error = %failed.error,
                "retrying upstream request",
            );
            metrics::counter!(metric::RETRIES, "source" => self.inner.source.as_str()).increment(1);
            sleep(wait).await;
            retries += 1;
            request = spare;
            previous = Some(failed.error);
        }
    }

    /// Sends one attempt, bounded by the policy's timeout and the deadline, once
    /// the circuit breaker, the concurrency limit and then the rate limit allow
    /// it.
    async fn attempt(
        &self,
        request: reqwest::Request,
        deadline: Instant,
    ) -> Result<UpstreamResponse, Failed> {
        let recording = match &self.inner.fixtures {
            Fixtures::Off => None,
            Fixtures::Record(store) => Some(store.prepare(&request)),
            // Replay skips the network and every limit: it is deterministic.
            Fixtures::Replay(store) => {
                return store
                    .replay(&request)
                    .map_err(Failed::permanent)?
                    .check_upstream_status();
            }
        };
        let permit = self
            .inner
            .breaker
            .try_acquire()
            .ok_or(Failed::permanent(UpstreamError::CircuitOpen))?;
        // The slot first, then the token: a token taken while queueing for a
        // slot would be spent on a request that may never be sent, and
        // queued requests holding tokens would all fire at once when slots
        // free up.
        let _slot = timeout_at(deadline, self.inner.slots.acquire())
            .await
            .map_err(|_| Failed::permanent(UpstreamError::Timeout))?
            .expect("the semaphore is never closed");
        if let Some(bucket) = &self.inner.bucket {
            let waiting = Instant::now();
            let token = bucket.acquire(deadline).await;
            metrics::histogram!(
                metric::RATE_LIMIT_WAIT,
                "source" => self.inner.source.as_str(),
            )
            .record(waiting.elapsed().as_secs_f64());
            token.map_err(Failed::permanent)?;
        }

        let started = Instant::now();
        let policy_deadline = deadline::after(self.inner.policy.timeout);
        let attempt_deadline = deadline.min(policy_deadline);
        let max_body_bytes = self.inner.policy.max_body_bytes;
        let result = timeout_at(attempt_deadline, async {
            let mut response = self.inner.http.execute(request).await?;
            let status = response.status();
            let headers = response.headers().clone();
            let url = response.url().clone();
            let mut body = BytesMut::new();
            while let Some(chunk) = response.chunk().await? {
                if body.len().saturating_add(chunk.len()) > max_body_bytes {
                    return Err(ReadError::TooLarge);
                }
                body.extend_from_slice(&chunk);
            }
            Ok(UpstreamResponse {
                status,
                headers,
                url,
                body: body.freeze(),
            })
        })
        .await;
        let response = match result {
            Ok(Ok(response)) => response,
            Err(_elapsed) => {
                // The source's own timeout says it is slow. So does the caller's
                // deadline, if the attempt had a fair window before it came.
                let policy = &self.inner.policy;
                let fair_window = policy.breaker.fair_window.min(policy.timeout / 2);
                if policy_deadline <= deadline || started.elapsed() >= fair_window {
                    permit.failure();
                }
                return Err(Failed::transient(UpstreamError::Timeout));
            }
            Ok(Err(ReadError::TooLarge)) => {
                // The upstream answered; this says nothing about its health.
                return Err(Failed::permanent(UpstreamError::BodyTooLarge {
                    limit: max_body_bytes,
                }));
            }
            Ok(Err(ReadError::Http(error))) => {
                permit.failure();
                let error = if error.is_timeout() {
                    UpstreamError::Timeout
                } else {
                    UpstreamError::Transport(error)
                };
                return Err(Failed::transient(error));
            }
        };
        if let Some(recording) = recording {
            recording.write(&response).map_err(Failed::permanent)?;
        }
        if response.status.is_server_error() {
            permit.failure();
        } else if response.status != StatusCode::TOO_MANY_REQUESTS {
            permit.success();
        }
        response.check_upstream_status()
    }
}

/// Records how a call ended, once: on the way out, or as `cancelled` if the
/// caller dropped the future first (the cache abandoning a flight, a request
/// timeout), so such calls are not missing from the metrics.
struct Finish {
    source: &'static str,
    span: tracing::Span,
    started: Instant,
    done: bool,
}

impl Finish {
    fn record(&mut self, outcome: &'static str, status: Option<StatusCode>) {
        self.done = true;
        if let Some(status) = status {
            self.span
                .record("http.response.status_code", status.as_u16());
        }
        self.span.record("outcome", outcome);
        metrics::counter!(metric::REQUESTS, "source" => self.source, "outcome" => outcome)
            .increment(1);
        metrics::histogram!(metric::DURATION, "source" => self.source, "outcome" => outcome)
            .record(self.started.elapsed().as_secs_f64());
    }
}

impl Drop for Finish {
    fn drop(&mut self) {
        if !self.done {
            self.record("cancelled", None);
        }
    }
}

/// Why reading a response failed.
enum ReadError {
    Http(reqwest::Error),
    TooLarge,
}

impl From<reqwest::Error> for ReadError {
    fn from(error: reqwest::Error) -> Self {
        Self::Http(error)
    }
}

/// Makes `ring` the process-wide rustls provider, shared with sqlx. If another
/// provider is already installed, that one is kept.
///
/// rustls deprecates its `ring` provider because it lacks post-quantum key
/// exchange, but its replacement, `aws-lc-rs`, builds C code under the OpenSSL
/// licence, which `cargo deny` rejects.
pub fn install_crypto_provider() {
    static INSTALL: Once = Once::new();
    INSTALL.call_once(|| {
        #[allow(deprecated)]
        let provider = rustls::crypto::ring::default_provider();
        let _ = provider.install_default();
    });
}

/// A request being built. Finish it with [`UpstreamRequest::send`].
#[must_use = "a request does nothing until it is sent"]
pub struct UpstreamRequest {
    client: UpstreamClient,
    builder: reqwest::RequestBuilder,
}

impl fmt::Debug for UpstreamRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("UpstreamRequest")
            .field("source", &self.client.inner.source)
            .finish_non_exhaustive()
    }
}

impl UpstreamRequest {
    /// Appends query-string parameters.
    pub fn query<T: Serialize + ?Sized>(self, query: &T) -> Self {
        self.map(|b| b.query(query))
    }

    /// Adds a header. Mark secret values with [`HeaderValue::set_sensitive`].
    pub fn header(self, name: HeaderName, value: HeaderValue) -> Self {
        self.map(|b| b.header(name, value))
    }

    /// Adds an `Authorization: Bearer` header.
    pub fn bearer_auth(self, token: impl fmt::Display) -> Self {
        self.map(|b| b.bearer_auth(token))
    }

    /// Sets the request body. Bodies are held in memory, so the request can be
    /// retried and its fixture key hashed.
    pub fn body(self, body: impl Into<Bytes>) -> Self {
        self.map(|b| b.body(body.into()))
    }

    /// Sends the request. No attempt, retry or wait runs past `deadline`.
    ///
    /// The error is the last failure that says something about the upstream.
    /// If a retry is cut short by `deadline`, that is the failure that led to
    /// the retry: a fast 503 followed by a retry still running at the
    /// deadline is [`UpstreamError::Status`] (an `UPSTREAM_ERROR` card), not
    /// [`UpstreamError::Timeout`]. Only a first attempt that runs out of
    /// time, or a retry that times out on its own, is a `Timeout`.
    pub async fn send(self, deadline: Instant) -> Result<UpstreamResponse, UpstreamError> {
        let request = self
            .builder
            .build()
            .map_err(UpstreamError::InvalidRequest)?;
        self.client.execute(request, deadline).await
    }

    fn map(self, f: impl FnOnce(reqwest::RequestBuilder) -> reqwest::RequestBuilder) -> Self {
        Self {
            client: self.client,
            builder: f(self.builder),
        }
    }
}

/// A complete upstream response, body included.
///
/// A 429 or 5xx never gets here: those become [`UpstreamError`]s. Any other
/// status, including a 404, is returned so the source can decide what it means.
#[derive(Debug, Clone)]
pub struct UpstreamResponse {
    status: StatusCode,
    headers: HeaderMap,
    url: Url,
    body: Bytes,
}

impl UpstreamResponse {
    pub(crate) fn new(status: StatusCode, headers: HeaderMap, url: Url, body: Bytes) -> Self {
        Self {
            status,
            headers,
            url,
            body,
        }
    }

    /// The HTTP status.
    pub fn status(&self) -> StatusCode {
        self.status
    }

    /// The response headers.
    pub fn headers(&self) -> &HeaderMap {
        &self.headers
    }

    /// The URL that answered, after any redirects.
    pub fn url(&self) -> &Url {
        &self.url
    }

    /// The raw body.
    pub fn body(&self) -> &Bytes {
        &self.body
    }

    /// The body as UTF-8 text.
    pub fn text(&self) -> Result<&str, UpstreamError> {
        std::str::from_utf8(&self.body).map_err(UpstreamError::decode)
    }

    /// Decodes the body as JSON.
    pub fn json<T: DeserializeOwned>(&self) -> Result<T, UpstreamError> {
        serde_json::from_slice(&self.body).map_err(UpstreamError::decode)
    }

    /// Turns a 4xx into [`UpstreamError::Status`], for sources where any client
    /// error means the upstream is unusable.
    pub fn error_for_status(self) -> Result<Self, UpstreamError> {
        if self.status.is_client_error() {
            Err(UpstreamError::Status {
                status: self.status,
            })
        } else {
            Ok(self)
        }
    }

    /// Turns the statuses that mean "the upstream is unwell or pushing back"
    /// into errors, and says which are worth retrying.
    fn check_upstream_status(self) -> Result<Self, Failed> {
        if self.status == StatusCode::TOO_MANY_REQUESTS {
            Err(Failed::transient(UpstreamError::RateLimited {
                retry_after: retry_after(&self.headers),
            }))
        } else if self.status.is_server_error() {
            let error = UpstreamError::Status {
                status: self.status,
            };
            Err(if retry::is_transient_status(self.status) {
                Failed::transient(error)
            } else {
                Failed::permanent(error)
            })
        } else {
            Ok(self)
        }
    }
}

/// The longest `Retry-After` we believe. Any deadline is far shorter, so a
/// longer hint means the same thing: don't retry this request.
const MAX_RETRY_AFTER: Duration = Duration::from_hours(1);

/// Reads a `Retry-After` given in seconds, capped at [`MAX_RETRY_AFTER`].
/// HTTP-date values are ignored.
fn retry_after(headers: &HeaderMap) -> Option<Duration> {
    let value = headers.get(header::RETRY_AFTER)?.to_str().ok()?;
    let secs: u64 = value.trim().parse().ok()?;
    Some(Duration::from_secs(secs).min(MAX_RETRY_AFTER))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn user_agent_names_the_project() {
        assert!(USER_AGENT.starts_with("undercroft/0."));
        assert!(USER_AGENT.ends_with("(+https://github.com/charles-niekirk/undercroft)"));
    }

    #[test]
    fn retry_after_reads_seconds_only() {
        let mut headers = HeaderMap::new();
        assert_eq!(retry_after(&headers), None);
        headers.insert(header::RETRY_AFTER, HeaderValue::from_static("7"));
        assert_eq!(retry_after(&headers), Some(Duration::from_secs(7)));
        headers.insert(
            header::RETRY_AFTER,
            HeaderValue::from_static("Wed, 21 Oct 2015 07:28:00 GMT"),
        );
        assert_eq!(retry_after(&headers), None);
        headers.insert(
            header::RETRY_AFTER,
            HeaderValue::from_static("18446744073709551615"),
        );
        assert_eq!(retry_after(&headers), Some(MAX_RETRY_AFTER));
    }
}
