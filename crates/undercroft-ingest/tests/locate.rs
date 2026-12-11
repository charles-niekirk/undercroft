//! Finding releases published at a fixed URL, or behind a "latest" redirect,
//! and reading a release that is one plain CSV file.

use undercroft_ingest::{Archive, Endpoints, IngestError, Locator, locate};
use undercroft_upstream::Downloader;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn endpoints(from: &str, server: &MockServer) -> Endpoints {
    Endpoints {
        rewrites: vec![(from.to_owned(), server.uri())],
        ..Endpoints::default()
    }
}

#[tokio::test]
async fn a_fixed_file_is_found_at_its_rewritten_url_with_its_pinned_checks() {
    let server = MockServer::start().await;
    let locator = Locator::File {
        url: "https://assets.example.gov.uk/media/abc/File_7.csv",
        file_name: "File_7.csv",
        size: Some(42),
        md5: Some("0123456789ABCDEF0123456789ABCDEF"),
    };

    let download = locate(
        &Downloader::new().unwrap(),
        &endpoints("https://assets.example.gov.uk", &server),
        locator,
    )
    .await
    .unwrap();

    assert_eq!(
        download.url,
        format!("{}/media/abc/File_7.csv", server.uri())
    );
    assert_eq!(download.file_name, "File_7.csv");
    assert_eq!(download.size, Some(42));
    assert_eq!(
        download.md5.as_deref(),
        Some("0123456789abcdef0123456789abcdef")
    );
}

/// data.police.uk's `latest.zip` redirects to the month's file on S3, which
/// carries its MD5 in `x-amz-meta-md5`.
async fn police_publisher(server: &MockServer, md5: Option<&str>) {
    Mock::given(method("HEAD"))
        .and(path("/data/archive/latest.zip"))
        .respond_with(
            ResponseTemplate::new(302)
                .insert_header("location", format!("{}/archive/2026-10.zip", server.uri())),
        )
        .mount(server)
        .await;
    let mut file = ResponseTemplate::new(200).insert_header("content-length", "1700000000");
    if let Some(md5) = md5 {
        file = file.insert_header("x-amz-meta-md5", md5);
    }
    Mock::given(method("HEAD"))
        .and(path("/archive/2026-10.zip"))
        .respond_with(file)
        .mount(server)
        .await;
}

const LATEST: Locator = Locator::Latest {
    url: "https://data.police.uk/data/archive/latest.zip",
    md5_header: Some("x-amz-meta-md5"),
};

#[tokio::test]
async fn the_latest_release_is_the_file_redirected_to() {
    let server = MockServer::start().await;
    police_publisher(&server, Some("A0897895844CCBC873E21309C805371F")).await;

    let download = locate(
        &Downloader::new().unwrap(),
        &endpoints("https://data.police.uk", &server),
        LATEST,
    )
    .await
    .unwrap();

    assert_eq!(
        download.url,
        format!("{}/archive/2026-10.zip", server.uri())
    );
    assert_eq!(download.file_name, "2026-10.zip");
    assert_eq!(download.size, Some(1_700_000_000));
    assert_eq!(
        download.md5.as_deref(),
        Some("a0897895844ccbc873e21309c805371f")
    );
}

#[tokio::test]
async fn a_latest_release_without_its_checksum_is_refused() {
    let server = MockServer::start().await;
    police_publisher(&server, None).await;

    let error = locate(
        &Downloader::new().unwrap(),
        &endpoints("https://data.police.uk", &server),
        LATEST,
    )
    .await
    .unwrap_err();

    assert!(
        matches!(&error, IngestError::Locate { reason } if reason.contains("x-amz-meta-md5")),
        "{error:?}"
    );
}

#[test]
fn a_plain_csv_file_is_a_one_file_archive() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("File_7.csv");
    std::fs::write(&file, "\u{feff}code,name\r\nE01000001,\"City, 001A\"\r\n").unwrap();

    let mut archive = Archive::open(&file).unwrap();

    assert_eq!(archive.file_names().unwrap(), ["File_7.csv"]);
    let csv = archive.csv("File_7.csv").unwrap();
    assert_eq!(csv.headers(), ["code", "name"]);
    let mut names = Vec::new();
    csv.for_each_row(|row| {
        names.push(row.get(1)?.to_owned());
        Ok(())
    })
    .unwrap();
    assert_eq!(names, ["City, 001A"]);
    assert!(matches!(
        archive.csv("other.csv"),
        Err(IngestError::Layout { .. })
    ));
}
