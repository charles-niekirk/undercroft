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

    /// The body ran past the most the caller allowed, so the download was
    /// abandoned before it could fill the disk.
    #[error("{url} sent more than the expected {limit} bytes")]
    TooLarge {
        /// The URL requested.
        url: String,
        /// The most allowed.
        limit: u64,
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

/// What a `HEAD` request found: see [`Downloader::head`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Head {
    /// The URL after any redirects.
    pub url: String,
    /// The body's size, from `Content-Length`, when the server gave one.
    pub size: Option<u64>,
    /// The headers asked for that were present, as (name, value).
    pub headers: Vec<(String, String)>,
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
    /// Any earlier `.part` file is overwritten, and the `.part` file is removed
    /// if the download fails. With `max_bytes`, a body that runs past it is
    /// abandoned as soon as it does.
    pub async fn to_file(
        &self,
        url: impl IntoUrl,
        dest: &Path,
        max_bytes: Option<u64>,
    ) -> Result<u64, DownloadError> {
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
                written += chunk.len() as u64;
                if let Some(limit) = max_bytes
                    && written > limit
                {
                    return Err(DownloadError::TooLarge {
                        url: url.clone(),
                        limit,
                    });
                }
                file.write_all(&chunk).await.map_err(io(&part))?;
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

    /// Asks for `url`'s headers only, following redirects, and says where it
    /// ended up, how large the body is and what `header_names` hold there.
    ///
    /// For publishers whose "latest" URL redirects to a dated file that
    /// carries its size and checksum in headers (data.police.uk's archive).
    pub async fn head(
        &self,
        url: impl IntoUrl,
        header_names: &[&str],
    ) -> Result<Head, DownloadError> {
        let url = url.into_url().map_err(|error| DownloadError::Transport {
            url: String::new(),
            error,
        })?;
        let response = self
            .http
            .head(url.clone())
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
        let headers = header_names
            .iter()
            .filter_map(|name| {
                let value = response.headers().get(*name)?.to_str().ok()?;
                Some(((*name).to_owned(), value.to_owned()))
            })
            .collect();
        Ok(Head {
            url: response.url().to_string(),
            // `content_length()` is the body's for a GET, so read the header.
            size: response
                .headers()
                .get(reqwest::header::CONTENT_LENGTH)
                .and_then(|value| value.to_str().ok())
                .and_then(|value| value.parse().ok()),
            headers,
        })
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
            .to_file(format!("{}/file.zip", server.uri()), &dest, None)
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
            .to_file(format!("{}/file.zip", server.uri()), &dest, None)
            .await
            .unwrap_err();

        assert!(matches!(error, DownloadError::Status { status, .. } if status == 404));
        assert!(!dest.exists());
        assert!(!part_path(&dest).exists());
    }

    #[tokio::test]
    async fn a_body_past_the_limit_is_abandoned() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .respond_with(ResponseTemplate::new(200).set_body_bytes(vec![1u8; 10_000]))
            .mount(&server)
            .await;
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("file.zip");

        let error = Downloader::new()
            .unwrap()
            .to_file(format!("{}/file.zip", server.uri()), &dest, Some(9_999))
            .await
            .unwrap_err();

        assert!(
            matches!(error, DownloadError::TooLarge { limit: 9_999, .. }),
            "{error:?}"
        );
        assert!(!dest.exists());
        assert!(!part_path(&dest).exists());
    }

    #[tokio::test]
    async fn a_body_at_the_limit_is_kept() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .respond_with(ResponseTemplate::new(200).set_body_bytes(vec![1u8; 10_000]))
            .mount(&server)
            .await;
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("file.zip");

        let written = Downloader::new()
            .unwrap()
            .to_file(format!("{}/file.zip", server.uri()), &dest, Some(10_000))
            .await
            .unwrap();

        assert_eq!(written, 10_000);
    }

    #[tokio::test]
    async fn a_connection_dropped_mid_body_leaves_no_file() {
        // A server that promises 1 MB, sends 64 KB, then hangs up.
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(async move {
            use tokio::io::AsyncReadExt;
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut request = [0u8; 1024];
            let _ = socket.read(&mut request).await;
            socket
                .write_all(b"HTTP/1.1 200 OK\r\ncontent-length: 1000000\r\n\r\n")
                .await
                .unwrap();
            socket.write_all(&vec![2u8; 65_536]).await.unwrap();
            socket.shutdown().await.unwrap();
        });
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("file.zip");

        let error = Downloader::new()
            .unwrap()
            .to_file(format!("http://{address}/file.zip"), &dest, None)
            .await
            .unwrap_err();

        assert!(
            matches!(error, DownloadError::Transport { .. }),
            "{error:?}"
        );
        assert!(!dest.exists());
        assert!(!part_path(&dest).exists());
    }

    #[tokio::test]
    async fn head_follows_redirects_and_reads_size_and_headers() {
        let server = MockServer::start().await;
        Mock::given(method("HEAD"))
            .and(path("/latest.zip"))
            .and(header("user-agent", USER_AGENT))
            .respond_with(
                ResponseTemplate::new(302)
                    .insert_header("location", format!("{}/archive/2026-10.zip", server.uri())),
            )
            .mount(&server)
            .await;
        Mock::given(method("HEAD"))
            .and(path("/archive/2026-10.zip"))
            .respond_with(
                ResponseTemplate::new(200)
                    .insert_header("content-length", "1700000000")
                    .insert_header("x-amz-meta-md5", "a0897895844ccbc873e21309c805371f"),
            )
            .mount(&server)
            .await;

        let head = Downloader::new()
            .unwrap()
            .head(
                format!("{}/latest.zip", server.uri()),
                &["x-amz-meta-md5", "x-absent"],
            )
            .await
            .unwrap();

        assert_eq!(head.url, format!("{}/archive/2026-10.zip", server.uri()));
        assert_eq!(head.size, Some(1_700_000_000));
        assert_eq!(
            head.headers,
            [(
                "x-amz-meta-md5".to_owned(),
                "a0897895844ccbc873e21309c805371f".to_owned()
            )]
        );
    }

    #[tokio::test]
    async fn head_reports_an_error_status() {
        let server = MockServer::start().await;
        Mock::given(method("HEAD"))
            .respond_with(ResponseTemplate::new(404))
            .mount(&server)
            .await;

        let error = Downloader::new()
            .unwrap()
            .head(format!("{}/latest.zip", server.uri()), &[])
            .await
            .unwrap_err();

        assert!(matches!(error, DownloadError::Status { status, .. } if status == 404));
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
