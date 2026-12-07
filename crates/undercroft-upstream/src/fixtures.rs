//! Record/replay of upstream HTTP exchanges as JSON fixtures.
//!
//! A fixture is keyed by the request's method, its normalised URL and a hash of
//! its body. Normalising drops the fragment, sorts the query string and replaces
//! secret values with `REDACTED`, so a fixture recorded with one API key replays
//! with another (or none, as in CI). Secrets are redacted before anything is
//! written.

use std::collections::BTreeMap;
use std::error::Error as StdError;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::{fs, io};

use bytes::Bytes;
use reqwest::header::{self, HeaderMap, HeaderName, HeaderValue};
use reqwest::{StatusCode, Url};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use time::OffsetDateTime;
use undercroft_core::SourceId;

use crate::UpstreamError;
use crate::client::UpstreamResponse;

/// What replaces a secret in a fixture and in its key.
pub const REDACTED: &str = "REDACTED";

/// The environment variable that sets the [`FixtureMode`].
pub const FIXTURES_ENV: &str = "UNDERCROFT_FIXTURES";

/// Whether requests go to the network, and whether they are recorded.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum FixtureMode {
    /// Live requests, nothing recorded. The production setting.
    #[default]
    Off,
    /// Live requests, each response written to a fixture. Run by hand only.
    Record,
    /// No network: every response comes from a fixture, and a request without
    /// one fails with [`UpstreamError::FixtureMiss`].
    Replay,
}

/// `UNDERCROFT_FIXTURES` was not `off`, `record` or `replay`.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{FIXTURES_ENV} must be off, record or replay, not {0:?}")]
pub struct InvalidFixtureMode(String);

impl FromStr for FixtureMode {
    type Err = InvalidFixtureMode;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "" | "off" => Ok(Self::Off),
            "record" => Ok(Self::Record),
            "replay" => Ok(Self::Replay),
            _ => Err(InvalidFixtureMode(s.to_owned())),
        }
    }
}

/// Settings shared by every [`UpstreamClient`](crate::UpstreamClient).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpstreamConfig {
    /// Live, record or replay.
    pub fixtures: FixtureMode,
    /// Where fixtures live; each source gets a directory under it. Defaults to
    /// the repository's `fixtures/`.
    pub fixtures_dir: PathBuf,
}

impl Default for UpstreamConfig {
    fn default() -> Self {
        Self {
            fixtures: FixtureMode::Off,
            fixtures_dir: Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures"),
        }
    }
}

impl UpstreamConfig {
    /// Reads the fixture mode from `UNDERCROFT_FIXTURES` (unset means `off`).
    pub fn from_env() -> Result<Self, InvalidFixtureMode> {
        let fixtures = std::env::var(FIXTURES_ENV).unwrap_or_default().parse()?;
        Ok(Self {
            fixtures,
            ..Self::default()
        })
    }
}

/// The fixture directory of one source, e.g. `fixtures/police_uk/`.
#[derive(Debug, Clone)]
pub(crate) struct FixtureStore {
    dir: PathBuf,
}

impl FixtureStore {
    pub(crate) fn new(config: &UpstreamConfig, source: SourceId) -> Self {
        Self {
            dir: config
                .fixtures_dir
                .join(source.as_str().to_ascii_lowercase()),
        }
    }

    /// Notes what to record before the request is sent (and consumed).
    pub(crate) fn prepare(&self, request: &reqwest::Request) -> Recording {
        let key = FixtureKey::of(request);
        Recording {
            path: self.dir.join(&key.file_name),
            request: RecordedRequest {
                method: request.method().to_string(),
                url: key.url.clone(),
                headers: redacted_headers(request.headers()),
            },
            key: key.key,
        }
    }

    /// The recorded response for `request`.
    pub(crate) fn replay(
        &self,
        request: &reqwest::Request,
    ) -> Result<UpstreamResponse, UpstreamError> {
        let key = FixtureKey::of(request);
        let path = self.dir.join(&key.file_name);
        let json = match fs::read(&path) {
            Ok(json) => json,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                tracing::error!(key = %key.key, path = %path.display(), "no fixture for request");
                return Err(UpstreamError::FixtureMiss { key: key.key, path });
            }
            Err(error) => return Err(fixture_error(path, error)),
        };
        let fixture: Fixture =
            serde_json::from_slice(&json).map_err(|e| fixture_error(&path, e))?;
        if fixture.key != key.key {
            let message = format!(
                "recorded for `{}`, not `{}`; re-record it",
                fixture.key, key.key
            );
            return Err(fixture_error(path, message));
        }
        fixture
            .response
            .into_response(request.url().clone())
            .map_err(|e| fixture_error(path, e))
    }
}

fn fixture_error(
    path: impl Into<PathBuf>,
    error: impl Into<Box<dyn StdError + Send + Sync>>,
) -> UpstreamError {
    UpstreamError::Fixture {
        path: path.into(),
        error: error.into(),
    }
}

/// A request in record mode, waiting for its response.
#[derive(Debug)]
pub(crate) struct Recording {
    key: String,
    path: PathBuf,
    request: RecordedRequest,
}

impl Recording {
    /// Writes the fixture. Any status is recorded, so error paths can be
    /// replayed too.
    pub(crate) fn write(self, response: &UpstreamResponse) -> Result<(), UpstreamError> {
        let path = self.path;
        let fixture = Fixture {
            key: self.key,
            recorded_at: OffsetDateTime::now_utc(),
            request: self.request,
            response: RecordedResponse::from_response(response)
                .map_err(|e| fixture_error(&path, e))?,
        };
        let mut json = serde_json::to_vec_pretty(&fixture).map_err(|e| fixture_error(&path, e))?;
        json.push(b'\n');
        write_atomically(&path, &json).map_err(|e| fixture_error(&path, e))?;
        tracing::info!(key = %fixture.key, path = %path.display(), "recorded fixture");
        Ok(())
    }
}

fn write_atomically(path: &Path, contents: &[u8]) -> io::Result<()> {
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)?;
    }
    let partial = path.with_extension("json.partial");
    fs::write(&partial, contents)?;
    fs::rename(&partial, path)
}

/// A request's identity for fixture lookup.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct FixtureKey {
    /// `METHOD normalised-url [sha256:body-hash]`, as shown on a miss.
    pub(crate) key: String,
    /// The normalised, redacted URL.
    pub(crate) url: String,
    /// `<method>-<host-and-path>-<key-hash>.json`.
    pub(crate) file_name: String,
}

impl FixtureKey {
    pub(crate) fn of(request: &reqwest::Request) -> Self {
        let url = normalise_url(request.url());
        let mut key = format!("{} {url}", request.method());
        if let Some(body) = request.body().and_then(reqwest::Body::as_bytes)
            && !body.is_empty()
        {
            key.push_str(" sha256:");
            key.push_str(&sha256_hex(body));
        }
        let file_name = format!(
            "{}-{}-{}.json",
            request.method().as_str().to_ascii_lowercase(),
            slug(&url),
            &sha256_hex(key.as_bytes())[..12],
        );
        Self {
            key,
            url: url.into(),
            file_name,
        }
    }
}

/// Drops the fragment and credentials, redacts secret query values and sorts
/// the query string.
fn normalise_url(url: &Url) -> Url {
    let mut url = url.clone();
    url.set_fragment(None);
    // Setting credentials fails only for URLs that cannot have them.
    let _ = url.set_username("");
    let _ = url.set_password(None);
    let mut pairs: Vec<(String, String)> = url
        .query_pairs()
        .map(|(name, value)| {
            let value = if is_secret(&name) {
                REDACTED.to_owned()
            } else {
                value.into_owned()
            };
            (name.into_owned(), value)
        })
        .collect();
    pairs.sort();
    if pairs.is_empty() {
        url.set_query(None);
    } else {
        url.query_pairs_mut().clear().extend_pairs(pairs);
    }
    url
}

/// Whether a header or query parameter name carries a secret, e.g.
/// `Authorization`, `Ocp-Apim-Subscription-Key`, `api_key` or `access_token`.
fn is_secret(name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    matches!(
        name.as_str(),
        "authorization" | "proxy-authorization" | "cookie" | "auth" | "sig" | "signature"
    ) || ["key", "token", "secret", "password"]
        .iter()
        .any(|suffix| name.ends_with(suffix))
}

fn redacted_headers(headers: &HeaderMap) -> BTreeMap<String, String> {
    headers
        .iter()
        .map(|(name, value)| {
            let value = if is_secret(name.as_str()) || value.is_sensitive() {
                REDACTED.to_owned()
            } else {
                String::from_utf8_lossy(value.as_bytes()).into_owned()
            };
            (name.as_str().to_owned(), value)
        })
        .collect()
}

/// `host-and-path`, lowercased, punctuation collapsed to `-`, at most 60 bytes.
fn slug(url: &Url) -> String {
    let raw = format!("{}{}", url.host_str().unwrap_or_default(), url.path());
    let mut slug = String::with_capacity(raw.len());
    for c in raw.chars() {
        if c.is_ascii_alphanumeric() {
            slug.push(c.to_ascii_lowercase());
        } else if !slug.ends_with('-') {
            slug.push('-');
        }
    }
    let mut slug = slug.trim_matches('-').to_owned();
    slug.truncate(60);
    slug.trim_end_matches('-').to_owned()
}

fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .fold(String::with_capacity(64), |mut hex, byte| {
            let _ = write!(hex, "{byte:02x}");
            hex
        })
}

/// Response headers worth keeping. The rest (dates, cookies, tracing ids) only
/// make fixtures noisy.
const KEPT_RESPONSE_HEADERS: &[HeaderName] = &[
    header::CONTENT_TYPE,
    header::RETRY_AFTER,
    header::LAST_MODIFIED,
    header::ETAG,
    header::LOCATION,
];

/// One recorded exchange, as stored on disk.
#[derive(Debug, Serialize, Deserialize)]
struct Fixture {
    key: String,
    #[serde(with = "time::serde::rfc3339")]
    recorded_at: OffsetDateTime,
    request: RecordedRequest,
    response: RecordedResponse,
}

#[derive(Debug, Serialize, Deserialize)]
struct RecordedRequest {
    method: String,
    url: String,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    headers: BTreeMap<String, String>,
}

#[derive(Debug, Serialize, Deserialize)]
struct RecordedResponse {
    status: u16,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    headers: BTreeMap<String, String>,
    body: RecordedBody,
}

/// JSON bodies are stored as JSON, so fixtures can be read and trimmed by hand.
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum RecordedBody {
    Json(serde_json::Value),
    Text(String),
}

impl RecordedResponse {
    fn from_response(response: &UpstreamResponse) -> Result<Self, String> {
        let headers = KEPT_RESPONSE_HEADERS
            .iter()
            .filter_map(|name| {
                let value = response.headers().get(name)?.to_str().ok()?;
                let value = if *name == header::LOCATION {
                    // A redirect target can carry secrets in its query string.
                    // It is resolved against the response URL and normalised
                    // like a request URL; one that doesn't parse is dropped.
                    normalise_url(&response.url().join(value).ok()?).into()
                } else {
                    value.to_owned()
                };
                Some((name.as_str().to_owned(), value))
            })
            .collect();
        let is_json = response
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .is_some_and(|v| v.contains("json"));
        let body = match serde_json::from_slice(response.body()) {
            Ok(json) if is_json => RecordedBody::Json(json),
            _ => match std::str::from_utf8(response.body()) {
                Ok(text) => RecordedBody::Text(text.to_owned()),
                Err(_) => {
                    return Err("the response body is not UTF-8, which fixtures cannot hold".into());
                }
            },
        };
        Ok(Self {
            status: response.status().as_u16(),
            headers,
            body,
        })
    }

    fn into_response(self, url: Url) -> Result<UpstreamResponse, String> {
        let status = StatusCode::from_u16(self.status).map_err(|e| e.to_string())?;
        let mut headers = HeaderMap::new();
        for (name, value) in self.headers {
            let name = HeaderName::from_bytes(name.as_bytes()).map_err(|e| e.to_string())?;
            let value = HeaderValue::from_str(&value).map_err(|e| e.to_string())?;
            headers.insert(name, value);
        }
        let body = match self.body {
            RecordedBody::Json(json) => Bytes::from(json.to_string()),
            RecordedBody::Text(text) => Bytes::from(text),
        };
        Ok(UpstreamResponse::new(status, headers, url, body))
    }
}

#[cfg(test)]
mod tests {
    use reqwest::Method;

    use super::*;

    fn request(method: Method, url: &str, body: Option<&'static str>) -> reqwest::Request {
        let mut request = reqwest::Request::new(method, url.parse().unwrap());
        *request.body_mut() = body.map(reqwest::Body::from);
        request
    }

    #[test]
    fn parses_fixture_modes() {
        assert_eq!("".parse(), Ok(FixtureMode::Off));
        assert_eq!("off".parse(), Ok(FixtureMode::Off));
        assert_eq!("Record".parse(), Ok(FixtureMode::Record));
        assert_eq!(" replay ".parse(), Ok(FixtureMode::Replay));
        assert!("playback".parse::<FixtureMode>().is_err());
    }

    #[test]
    fn the_key_sorts_the_query_and_drops_the_fragment() {
        let a = FixtureKey::of(&request(
            Method::GET,
            "https://API.example.com/x?b=2&a=1#top",
            None,
        ));
        let b = FixtureKey::of(&request(
            Method::GET,
            "https://api.example.com/x?a=1&b=2",
            None,
        ));
        assert_eq!(a, b);
        assert_eq!(a.key, "GET https://api.example.com/x?a=1&b=2");
    }

    #[test]
    fn the_key_redacts_secrets_so_any_key_replays() {
        let a = FixtureKey::of(&request(
            Method::GET,
            "https://user:pw@example.com/x?api_key=one&access_token=a&apikey=z&q=hello",
            None,
        ));
        let b = FixtureKey::of(&request(
            Method::GET,
            "https://example.com/x?api_key=two&access_token=b&apikey=y&q=hello",
            None,
        ));
        assert_eq!(a, b);
        assert_eq!(
            a.key,
            "GET https://example.com/x?access_token=REDACTED&api_key=REDACTED&apikey=REDACTED&q=hello"
        );
    }

    #[test]
    fn the_key_keeps_names_that_only_contain_a_secret_word() {
        let key = FixtureKey::of(&request(
            Method::GET,
            "https://example.com/?keyword=flood",
            None,
        ));
        assert!(key.key.ends_with("?keyword=flood"), "{}", key.key);
    }

    #[test]
    fn the_key_hashes_the_body() {
        let a = FixtureKey::of(&request(
            Method::POST,
            "https://example.com/sparql",
            Some("q=1"),
        ));
        let b = FixtureKey::of(&request(
            Method::POST,
            "https://example.com/sparql",
            Some("q=2"),
        ));
        let none = FixtureKey::of(&request(Method::POST, "https://example.com/sparql", None));
        assert_ne!(a.key, b.key);
        assert_ne!(a.file_name, b.file_name);
        assert!(a.key.starts_with("POST https://example.com/sparql sha256:"));
        assert_eq!(none.key, "POST https://example.com/sparql");
    }

    #[test]
    fn the_file_name_is_readable_and_bounded() {
        let key = FixtureKey::of(&request(
            Method::GET,
            "https://api.postcodes.io/postcodes/BA1%201LN",
            None,
        ));
        assert!(
            key.file_name
                .starts_with("get-api-postcodes-io-postcodes-ba1-201ln-"),
            "{}",
            key.file_name
        );
        let long = format!("https://example.com/{}", "a".repeat(500));
        let key = FixtureKey::of(&request(Method::GET, &long, None));
        assert!(key.file_name.len() < 100, "{}", key.file_name);
    }

    #[test]
    fn secret_names() {
        for name in [
            "authorization",
            "Proxy-Authorization",
            "cookie",
            "ocp-apim-subscription-key",
            "x-api-key",
            "api_key",
            "apikey",
            "access_token",
            "client_secret",
            "password",
        ] {
            assert!(is_secret(name), "{name}");
        }
        for name in ["accept", "keyword", "dataset", "postcode", "limit"] {
            assert!(!is_secret(name), "{name}");
        }
    }

    #[test]
    fn sensitive_header_values_are_redacted() {
        let mut headers = HeaderMap::new();
        headers.insert(header::ACCEPT, HeaderValue::from_static("application/json"));
        headers.insert(
            header::AUTHORIZATION,
            HeaderValue::from_static("Bearer abc"),
        );
        let mut custom = HeaderValue::from_static("s3cret");
        custom.set_sensitive(true);
        headers.insert("x-custom", custom);

        let redacted = redacted_headers(&headers);

        assert_eq!(redacted["accept"], "application/json");
        assert_eq!(redacted["authorization"], REDACTED);
        assert_eq!(redacted["x-custom"], REDACTED);
    }
}
