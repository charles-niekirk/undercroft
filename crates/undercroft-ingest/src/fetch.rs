//! Finding, downloading and verifying a dataset's current release.

use std::fmt::Write as _;
use std::fs::File;
use std::io::{BufReader, Read};
use std::path::{Path, PathBuf};

use md5::{Digest, Md5};
use serde::Deserialize;
use undercroft_upstream::Downloader;

use crate::IngestError;

/// Where a dataset's current release is published.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Locator {
    /// A product on the OS Downloads API, which lists each file with its size
    /// and MD5.
    OsDownloads {
        /// The product id, e.g. `OpenUPRN`.
        product: &'static str,
        /// The area, e.g. `GB`.
        area: &'static str,
        /// The format, e.g. `CSV`.
        format: &'static str,
    },
    /// An item on `ArcGIS` Online, where the ONS Open Geography Portal keeps its
    /// files. Its metadata gives the size but no checksum.
    ArcGisItem {
        /// The item id.
        id: &'static str,
    },
    /// A file at a fixed URL, for a publisher with no listing to ask. Nothing
    /// says what it holds or whether it has changed, so it is downloaded
    /// afresh on each day it is asked for, and only `max_size` bounds it.
    Url {
        /// The file's URL.
        url: &'static str,
        /// The local file name, which gets the day's date added.
        file_name: &'static str,
        /// The most bytes to accept; a larger body is abandoned.
        max_size: u64,
    },
}

/// The base URLs of the services releases are found on. Tests point these at
/// a local mock server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Endpoints {
    /// The OS Downloads API.
    pub os_downloads: String,
    /// The `ArcGIS` Online REST API.
    pub arcgis: String,
}

impl Default for Endpoints {
    fn default() -> Self {
        Self {
            os_downloads: "https://api.os.uk/downloads/v1".to_owned(),
            arcgis: "https://www.arcgis.com/sharing/rest".to_owned(),
        }
    }
}

/// A release file to download.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Download {
    /// Where to download it from.
    pub url: String,
    /// The local file name, which differs from one release to the next.
    pub file_name: String,
    /// Its size in bytes, if published.
    pub size: Option<u64>,
    /// Its MD5 as lowercase hex, if published.
    pub md5: Option<String>,
    /// The most bytes to accept when `size` is not published.
    pub max_size: Option<u64>,
}

/// One file in an OS Downloads API product listing.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct OsDownload {
    md5: String,
    size: u64,
    url: String,
    format: String,
    area: String,
    file_name: String,
}

/// The parts of an `ArcGIS` Online item's metadata used here.
#[derive(Debug, Deserialize)]
struct ArcGisItem {
    name: String,
    size: u64,
    /// When the item last changed, in milliseconds since the epoch.
    modified: u64,
}

/// Asks the publisher which file holds the current release.
pub async fn locate(
    http: &Downloader,
    endpoints: &Endpoints,
    locator: Locator,
) -> Result<Download, IngestError> {
    match locator {
        Locator::OsDownloads {
            product,
            area,
            format,
        } => {
            let listing: Vec<OsDownload> = http
                .json(format!(
                    "{}/products/{product}/downloads",
                    endpoints.os_downloads
                ))
                .await?;
            let file = listing
                .into_iter()
                .find(|file| file.area == area && file.format == format)
                .ok_or_else(|| IngestError::Locate {
                    reason: format!("OS Downloads lists no {format} file for {product} in {area}"),
                })?;
            Ok(Download {
                url: file.url,
                file_name: safe_file_name(&file.file_name)?,
                size: Some(file.size),
                md5: Some(file.md5.to_ascii_lowercase()),
                max_size: None,
            })
        }
        Locator::ArcGisItem { id } => {
            let item: ArcGisItem = http
                .json(format!("{}/content/items/{id}?f=json", endpoints.arcgis))
                .await?;
            // The item keeps its name across releases (`ONSUD_LATEST.zip`), so
            // the local name also carries when it last changed.
            let name = safe_file_name(&item.name)?;
            let (stem, extension) = name.rsplit_once('.').unwrap_or((&name, "zip"));
            Ok(Download {
                url: format!("{}/content/items/{id}/data", endpoints.arcgis),
                file_name: format!("{stem}-{}.{extension}", item.modified),
                size: Some(item.size),
                md5: None,
                max_size: None,
            })
        }
        Locator::Url {
            url,
            file_name,
            max_size,
        } => {
            let name = safe_file_name(file_name)?;
            let (stem, extension) = name.rsplit_once('.').unwrap_or((&name, "zip"));
            let today = time::OffsetDateTime::now_utc().date();
            Ok(Download {
                url: url.to_owned(),
                file_name: format!(
                    "{stem}-{:04}{:02}{:02}.{extension}",
                    today.year(),
                    u8::from(today.month()),
                    today.day()
                ),
                size: None,
                md5: None,
                max_size: Some(max_size),
            })
        }
    }
}

/// Rejects a published file name that could escape the data directory.
fn safe_file_name(name: &str) -> Result<String, IngestError> {
    let ok = !name.is_empty()
        && !name.starts_with('.')
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'));
    if ok {
        Ok(name.to_owned())
    } else {
        Err(IngestError::Locate {
            reason: format!("unexpected file name {name:?}"),
        })
    }
}

/// Downloads `download` into `dir`, unless a copy that verifies is already
/// there, and returns its path.
///
/// A download that fails verification is deleted.
pub async fn fetch(
    http: &Downloader,
    dir: &Path,
    download: &Download,
) -> Result<PathBuf, IngestError> {
    let io = |path: &Path| {
        let path = path.to_path_buf();
        move |error| IngestError::Io { path, error }
    };
    tokio::fs::create_dir_all(dir).await.map_err(io(dir))?;
    let path = dir.join(&download.file_name);

    if tokio::fs::try_exists(&path).await.map_err(io(&path))? {
        if verify(&path, download).await.is_ok() {
            tracing::info!(path = %path.display(), "using the earlier download");
            return Ok(path);
        }
        tracing::warn!(path = %path.display(), "an earlier download failed verification; downloading again");
    }

    tracing::info!(url = download.url, size = download.size, path = %path.display(), "downloading");
    let started = std::time::Instant::now();
    // A body larger than the publisher said is wrong; stop before it can
    // fill the disk.
    http.to_file(
        download.url.as_str(),
        &path,
        download.size.or(download.max_size),
    )
    .await?;
    tracing::info!(secs = started.elapsed().as_secs(), "downloaded");

    if let Err(error) = verify(&path, download).await {
        let _ = tokio::fs::remove_file(&path).await;
        return Err(error);
    }
    Ok(path)
}

/// Checks the file at `path` against the published size and MD5.
pub async fn verify(path: &Path, download: &Download) -> Result<(), IngestError> {
    let failed = |reason: String| IngestError::Verify {
        path: path.to_path_buf(),
        reason,
    };
    let size = tokio::fs::metadata(path)
        .await
        .map_err(|error| IngestError::Io {
            path: path.to_path_buf(),
            error,
        })?
        .len();
    if let Some(expected) = download.size
        && size != expected
    {
        return Err(failed(format!("{size} bytes, expected {expected}")));
    }
    if let Some(expected) = &download.md5 {
        let owned = path.to_path_buf();
        let actual = tokio::task::spawn_blocking(move || md5_hex(&owned))
            .await
            .unwrap_or(Err(IngestError::Panicked))?;
        if actual != *expected {
            return Err(failed(format!("MD5 {actual}, expected {expected}")));
        }
    }
    Ok(())
}

fn md5_hex(path: &Path) -> Result<String, IngestError> {
    let io = |error| IngestError::Io {
        path: path.to_path_buf(),
        error,
    };
    let mut file = BufReader::new(File::open(path).map_err(io)?);
    let mut hasher = Md5::new();
    let mut buf = vec![0; 1 << 20];
    loop {
        let read = file.read(&mut buf).map_err(io)?;
        if read == 0 {
            break;
        }
        hasher.update(&buf[..read]);
    }
    Ok(hasher
        .finalize()
        .iter()
        .fold(String::with_capacity(32), |mut hex, byte| {
            write!(hex, "{byte:02x}").expect("writing to a String");
            hex
        }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture(name: &str) -> String {
        std::fs::read_to_string(
            Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../fixtures/ingest/api")
                .join(name),
        )
        .unwrap()
    }

    #[test]
    fn decodes_the_real_os_downloads_listing() {
        let listing: Vec<OsDownload> =
            serde_json::from_str(&fixture("os-downloads-openuprn.json")).unwrap();

        let csv = listing.iter().find(|file| file.format == "CSV").unwrap();
        assert_eq!(csv.file_name, "osopenuprn_202610_csv.zip");
        assert_eq!(csv.size, 619_869_247);
        assert_eq!(csv.md5, "3a03b33581161dfd619fc3f8fe52d4ec");
        assert_eq!(csv.area, "GB");
    }

    #[test]
    fn decodes_the_real_arcgis_item() {
        let item: ArcGisItem =
            serde_json::from_str(&fixture("arcgis-item-onsud-latest.json")).unwrap();

        assert_eq!(item.name, "ONSUD_LATEST.zip");
        assert_eq!(item.size, 1_197_089_029);
        assert_eq!(item.modified, 1_795_163_261_000);
    }

    #[test]
    fn file_names_stay_inside_the_data_directory() {
        for good in ["osopenuprn_202610_csv.zip", "ONSUD_LATEST.zip"] {
            assert!(safe_file_name(good).is_ok(), "{good}");
        }
        for bad in ["", "../x.zip", "a/b.zip", ".hidden", "a b.zip", "C:\\x.zip"] {
            assert!(safe_file_name(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn md5_matches_a_known_digest() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("f");
        std::fs::write(&path, b"The quick brown fox jumps over the lazy dog").unwrap();

        assert_eq!(md5_hex(&path).unwrap(), "9e107d9d372bb6826bd81d3542a419d6");
    }
}
