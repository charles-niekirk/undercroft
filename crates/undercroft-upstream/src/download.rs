//! Bulk file downloads for `undercroft ingest`.
//!
//! [`UpstreamClient`](crate::UpstreamClient) buffers each response in memory and
//! works to a per-request deadline, which suits small API calls during a report.
//! Bulk datasets are hundreds of megabytes, so [`Downloader`] streams them to
//! disk instead. It sends the same [`USER_AGENT`] and has no overall deadline,
//! only connect and read timeouts, so a slow but live transfer still finishes.

use std::path::{Path, PathBuf};
use std::time::Duration;

use reqwest::{IntoUrl, StatusCode};
use serde::de::DeserializeOwned;
use tokio::fs::{self, File};
use tokio::io::AsyncWriteExt;

use crate::USER_AGENT;
use crate::client::install_crypto_provider;

/// How long to wait for a connection.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(30);

/// How long a single read may stall before the download is abandoned.
const READ_TIMEOUT: Duration = Duration::from_secs(120);

/// The most a metadata (JSON) response may be, in bytes.
const MAX_JSON_BYTES: usize = 1 << 20;

/// A download or metadata request that failed.
#[derive(Debug, thiserror::Error)]
pub enum DownloadError {
    /// The HTTP client could not be built, e.g. the TLS setup failed.
    #[error("could not build the download client")]
    Build(#[source] reqwest::Error),

    /// The request could not be sent, or the body could not be read in full.
    #[error("could not download {url}")]
    Transport {
        /// The URL requested.
        url: String,
        /// What went wrong.
        #[source]
        error: reqwest::Error,
    },

    /// The server answered with an error status.
    #[error("{url} answered HTTP {status}")]
    Status {
        /// The URL requested.
        url: String,
        /// The status the server sent.
        status: StatusCode,
    },

    /// A metadata response was not the JSON expected, or was too large.
    #[error("could not decode the response from {url}")]
    Decode {
        /// The URL requested.
        url: String,
        /// What went wrong.
        #[source]
        error: Box<dyn std::error::Error + Send + Sync>,
    },

    /// The file could not be written.
    #[error("could not write {}", path.display())]
    Io {
        /// The file being written.
        path: PathBuf,
        /// What went wrong.
        #[source]
        error: std::io::Error,
    },
}

/// Streams bulk files to disk and fetches the small JSON documents that
/// describe them.
#[derive(Debug, Clone)]
pub struct Downloader {
    http: reqwest::Client,
}

impl Downloader {
    /// Builds a downloader that sends the Undercroft [`USER_AGENT`].
    pub fn new() -> Result<Self, DownloadError> {
        install_crypto_provider();
        let http = reqwest::Client::builder()
            .user_agent(USER_AGENT)
            .connect_timeout(CONNECT_TIMEOUT)
            .read_timeout(READ_TIMEOUT)
            .build()
            .map_err(DownloadError::Build)?;
        Ok(Self { http })
    }

    /// Fetches `url` and decodes its JSON body, of at most 1 MiB.
    pub async fn json<T: DeserializeOwned>(&self, url: impl IntoUrl) -> Result<T, DownloadError> {
        let mut response = self.get(url).await?;
        let url = response.url().to_string();
        let mut body = Vec::new();
        while let Some(chunk) = response
            .chunk()
            .await
            .map_err(|error| transport(&url, error))?
        {
            body.extend_from_slice(&chunk);
            if body.len() > MAX_JSON_BYTES {
                return Err(DownloadError::Decode {
                    url,
                    error: format!("the response is larger than {MAX_JSON_BYTES} bytes").into(),
                });
            }
        }
        serde_json::from_slice(&body).map_err(|error| DownloadError::Decode {
            url,
            error: error.into(),
        })
    }

    /// Streams `url` to `dest` and returns the number of bytes written.
    ///
    /// The body goes to `dest` with `.part` appended and is renamed into place
    /// only once it has arrived in full, so `dest` never holds a partial file.
    /// Any earlier `.part` file is overwritten.
    pub async fn to_file(&self, url: impl IntoUrl, dest: &Path) -> Result<u64, DownloadError> {
        let mut response = self.get(url).await?;
        let url = response.url().to_string();
        let part = part_path(dest);
        let io = |path: &Path| {
            let path = path.to_path_buf();
            move |error| DownloadError::Io { path, error }
        };

        let mut file = File::create(&part).await.map_err(io(&part))?;
        let mut written = 0u64;
        let result = async {
            while let Some(chunk) = response
                .chunk()
                .await
                .map_err(|error| transport(&url, error))?
            {
                file.write_all(&chunk).await.map_err(io(&part))?;
                written += chunk.len() as u64;
            }
            file.sync_all().await.map_err(io(&part))
        }
        .await;
        drop(file);

        if let Err(error) = result {
            let _ = fs::remove_file(&part).await;
            return Err(error);
        }
        fs::rename(&part, dest).await.map_err(io(dest))?;
        Ok(written)
    }

    async fn get(&self, url: impl IntoUrl) -> Result<reqwest::Response, DownloadError> {
        let url = url.into_url().map_err(|error| DownloadError::Transport {
            url: String::new(),
            error,
        })?;
        let response = self
            .http
            .get(url.clone())
            .send()
            .await
            .map_err(|error| transport(url.as_str(), error))?;
        let status = response.status();
        if !status.is_success() {
            return Err(DownloadError::Status {
                url: response.url().to_string(),
                status,
            });
        }
        Ok(response)
    }
}

fn transport(url: &str, error: reqwest::Error) -> DownloadError {
    DownloadError::Transport {
        url: url.to_owned(),
        error,
    }
}

fn part_path(dest: &Path) -> PathBuf {
    let mut name = dest.as_os_str().to_owned();
    name.push(".part");
    PathBuf::from(name)
}

#[cfg(test)]
mod tests {
    use serde::Deserialize;
    use wiremock::matchers::{header, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    use super::*;

    #[derive(Debug, Deserialize, PartialEq)]
    struct Meta {
        size: u64,
    }

    #[tokio::test]
    async fn streams_the_body_to_the_destination() {
        let server = MockServer::start().await;
        let body = vec![7u8; 300_000];
        Mock::given(method("GET"))
            .and(path("/file.zip"))
            .and(header("user-agent", USER_AGENT))
            .respond_with(ResponseTemplate::new(200).set_body_bytes(body.clone()))
            .mount(&server)
            .await;
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("file.zip");

        let written = Downloader::new()
            .unwrap()
            .to_file(format!("{}/file.zip", server.uri()), &dest)
            .await
            .unwrap();

        assert_eq!(written, 300_000);
        assert_eq!(std::fs::read(&dest).unwrap(), body);
        assert!(!part_path(&dest).exists());
    }

    #[tokio::test]
    async fn an_error_status_leaves_no_file() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .respond_with(ResponseTemplate::new(404))
            .mount(&server)
            .await;
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("file.zip");

        let error = Downloader::new()
            .unwrap()
            .to_file(format!("{}/file.zip", server.uri()), &dest)
            .await
            .unwrap_err();

        assert!(matches!(error, DownloadError::Status { status, .. } if status == 404));
        assert!(!dest.exists());
        assert!(!part_path(&dest).exists());
    }

    #[tokio::test]
    async fn decodes_json_metadata() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/meta"))
            .respond_with(ResponseTemplate::new(200).set_body_string(r#"{"size": 42}"#))
            .mount(&server)
            .await;

        let meta: Meta = Downloader::new()
            .unwrap()
            .json(format!("{}/meta", server.uri()))
            .await
            .unwrap();

        assert_eq!(meta, Meta { size: 42 });
    }

    #[tokio::test]
    async fn rejects_oversized_json() {
        let server = MockServer::start().await;
        let big = format!(r#"{{"size": 1, "pad": "{}"}}"#, "x".repeat(MAX_JSON_BYTES));
        Mock::given(method("GET"))
            .respond_with(ResponseTemplate::new(200).set_body_string(big))
            .mount(&server)
            .await;

        let error = Downloader::new()
            .unwrap()
            .json::<Meta>(format!("{}/meta", server.uri()))
            .await
            .unwrap_err();

        assert!(matches!(error, DownloadError::Decode { .. }));
    }
}
