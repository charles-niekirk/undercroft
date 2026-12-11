//! Finding, downloading, verifying and loading a release, against a mock
//! publisher serving the samples.

mod common;

use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use md5::{Digest, Md5};
use serde_json::json;
use sqlx::PgPool;
use undercroft_ingest::{
    Endpoints, IngestError, Options, Outcome, dataset, ingest, loaded_dataset,
};
use undercroft_upstream::{DownloadError, Downloader};
use wiremock::matchers::{method, path, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

const ONSUD_ITEM: &str = "9beb2361978146f8ac85da18d21ee266";

fn sample_zip(dataset: &str, dir: &Path) -> Vec<u8> {
    let archive = dir.join(format!("{dataset}-sample.zip"));
    common::zip_sample(dataset, &archive);
    std::fs::read(archive).unwrap()
}

fn md5_hex(bytes: &[u8]) -> String {
    Md5::digest(bytes).iter().fold(String::new(), |mut hex, b| {
        write!(hex, "{b:02x}").unwrap();
        hex
    })
}

fn options(server: &MockServer, data_dir: &Path) -> Options {
    Options {
        data_dir: data_dir.to_path_buf(),
        endpoints: Endpoints {
            os_downloads: server.uri(),
            arcgis: server.uri(),
            ..Endpoints::default()
        },
        force: false,
    }
}

/// Serves an OS Downloads listing for the sample, with `md5`, and the file
/// itself, which may be downloaded at most `downloads` times.
async fn os_publisher(server: &MockServer, zip: &[u8], md5: &str, downloads: u64) {
    // The shape of the real listing (fixtures/ingest/api/os-downloads-openuprn.json).
    let listing = json!([
        {
            "md5": md5,
            "size": zip.len(),
            "url": format!("{}/products/OpenUPRN/downloads?area=GB&format=CSV&redirect", server.uri()),
            "format": "CSV",
            "area": "GB",
            "fileName": "osopenuprn_202610_csv.zip"
        },
        {
            "md5": "6e62dd134764a76126e0ca49fc3b20a1",
            "size": 2_187_581_978_u64,
            "url": format!("{}/products/OpenUPRN/downloads?area=GB&format=GeoPackage&redirect", server.uri()),
            "format": "GeoPackage",
            "area": "GB",
            "fileName": "osopenuprn_202610_gpkg.zip"
        }
    ]);
    Mock::given(method("GET"))
        .and(path("/products/OpenUPRN/downloads"))
        .and(query_param("format", "CSV"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(zip.to_vec()))
        .up_to_n_times(downloads)
        .expect(..=downloads)
        .mount(server)
        .await;
    Mock::given(method("GET"))
        .and(path("/products/OpenUPRN/downloads"))
        .respond_with(ResponseTemplate::new(200).set_body_json(listing))
        .mount(server)
        .await;
}

async fn run(pool: &PgPool, name: &str, options: &Options) -> Result<Outcome, IngestError> {
    ingest(
        pool,
        &Downloader::new().unwrap(),
        dataset(name).unwrap(),
        options,
    )
    .await
}

/// The files in the dataset's download directory, but its lock file.
fn downloaded(data_dir: &Path, dataset: &str) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(data_dir.join(dataset)) else {
        return vec![];
    };
    let mut files: Vec<PathBuf> = entries
        .map(|e| e.unwrap().path())
        .filter(|path| !path.ends_with(".ingest.lock"))
        .collect();
    files.sort();
    files
}

#[sqlx::test(migrations = "../../migrations")]
async fn downloads_verifies_and_loads_then_reuses_the_download(pool: PgPool) {
    let dir = tempfile::tempdir().unwrap();
    let zip = sample_zip("os-open-uprn", dir.path());
    let server = MockServer::start().await;
    os_publisher(&server, &zip, &md5_hex(&zip), 1).await;
    let data_dir = dir.path().join("data");
    let options = options(&server, &data_dir);

    let first = run(&pool, "os-open-uprn", &options).await.unwrap();
    let second = run(&pool, "os-open-uprn", &options).await.unwrap();

    assert_eq!(
        first,
        Outcome::Loaded {
            version: "2026-10".into(),
            rows: 1_081
        }
    );
    assert_eq!(
        second,
        Outcome::AlreadyLoaded {
            version: "2026-10".into()
        }
    );
    assert_eq!(
        downloaded(&data_dir, "os-open-uprn"),
        [data_dir.join("os-open-uprn/osopenuprn_202610_csv.zip")]
    );
    // The mock allows one download, so the second run reused the file.
}

#[sqlx::test(migrations = "../../migrations")]
async fn a_checksum_mismatch_deletes_the_download_and_loads_nothing(pool: PgPool) {
    let dir = tempfile::tempdir().unwrap();
    let zip = sample_zip("os-open-uprn", dir.path());
    let server = MockServer::start().await;
    os_publisher(&server, &zip, "00000000000000000000000000000000", 1).await;
    let data_dir = dir.path().join("data");

    let error = run(&pool, "os-open-uprn", &options(&server, &data_dir))
        .await
        .unwrap_err();

    assert!(
        matches!(&error, IngestError::Verify { reason, .. } if reason.contains("MD5")),
        "{error:?}"
    );
    assert_eq!(downloaded(&data_dir, "os-open-uprn"), Vec::<PathBuf>::new());
    assert!(
        loaded_dataset(&pool, "os-open-uprn")
            .await
            .unwrap()
            .is_none()
    );
}

#[sqlx::test(migrations = "../../migrations")]
async fn a_corrupt_earlier_download_is_replaced(pool: PgPool) {
    let dir = tempfile::tempdir().unwrap();
    let zip = sample_zip("os-open-uprn", dir.path());
    let server = MockServer::start().await;
    os_publisher(&server, &zip, &md5_hex(&zip), 1).await;
    let data_dir = dir.path().join("data");
    let stale = data_dir.join("os-open-uprn/osopenuprn_202610_csv.zip");
    std::fs::create_dir_all(stale.parent().unwrap()).unwrap();
    std::fs::write(&stale, b"half a file").unwrap();

    let outcome = run(&pool, "os-open-uprn", &options(&server, &data_dir))
        .await
        .unwrap();

    assert!(matches!(outcome, Outcome::Loaded { rows: 1_081, .. }));
    assert_eq!(std::fs::read(&stale).unwrap(), zip);
}

#[sqlx::test(migrations = "../../migrations")]
async fn an_unreachable_publisher_changes_nothing(pool: PgPool) {
    let dir = tempfile::tempdir().unwrap();
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(503))
        .mount(&server)
        .await;

    let error = run(&pool, "os-open-uprn", &options(&server, dir.path()))
        .await
        .unwrap_err();

    assert!(matches!(error, IngestError::Download(_)), "{error:?}");
    assert!(
        loaded_dataset(&pool, "os-open-uprn")
            .await
            .unwrap()
            .is_none()
    );
}

/// Serves `ArcGIS` item metadata claiming `size`, and the sample ONSUD zip.
async fn arcgis_publisher(server: &MockServer, zip: &[u8], size: usize) {
    // The shape of the real item (fixtures/ingest/api/arcgis-item-onsud-latest.json).
    let item = json!({
        "id": ONSUD_ITEM,
        "owner": "ONSGeography_data",
        "modified": 1_795_163_261_000_u64,
        "name": "ONSUD_LATEST.zip",
        "title": "ONSUD_LATEST",
        "type": "CSV Collection",
        "size": size
    });
    Mock::given(method("GET"))
        .and(path(format!("/content/items/{ONSUD_ITEM}")))
        .and(query_param("f", "json"))
        .respond_with(ResponseTemplate::new(200).set_body_json(item))
        .mount(server)
        .await;
    Mock::given(method("GET"))
        .and(path(format!("/content/items/{ONSUD_ITEM}/data")))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(zip.to_vec()))
        .mount(server)
        .await;
}

#[sqlx::test(migrations = "../../migrations")]
async fn loads_onsud_from_its_arcgis_item(pool: PgPool) {
    let dir = tempfile::tempdir().unwrap();
    let zip = sample_zip("onsud", dir.path());
    let server = MockServer::start().await;
    arcgis_publisher(&server, &zip, zip.len()).await;
    let data_dir = dir.path().join("data");

    let outcome = run(&pool, "onsud", &options(&server, &data_dir))
        .await
        .unwrap();

    assert_eq!(
        outcome,
        Outcome::Loaded {
            version: "2026-09 (epoch 128)".into(),
            rows: 1_081
        }
    );
    // Named for when the item changed, since every release is ONSUD_LATEST.zip.
    assert_eq!(
        downloaded(&data_dir, "onsud"),
        [data_dir.join("onsud/ONSUD_LATEST-1795163261000.zip")]
    );
}

#[sqlx::test(migrations = "../../migrations")]
async fn a_size_mismatch_is_rejected(pool: PgPool) {
    let dir = tempfile::tempdir().unwrap();
    let zip = sample_zip("onsud", dir.path());
    let server = MockServer::start().await;
    arcgis_publisher(&server, &zip, zip.len() + 1).await;
    let data_dir = dir.path().join("data");

    let error = run(&pool, "onsud", &options(&server, &data_dir))
        .await
        .unwrap_err();

    assert!(
        matches!(&error, IngestError::Verify { reason, .. } if reason.contains("bytes")),
        "{error:?}"
    );
    assert_eq!(downloaded(&data_dir, "onsud"), Vec::<PathBuf>::new());
}

#[sqlx::test(migrations = "../../migrations")]
async fn a_body_larger_than_listed_is_abandoned(pool: PgPool) {
    let dir = tempfile::tempdir().unwrap();
    let zip = sample_zip("onsud", dir.path());
    let server = MockServer::start().await;
    arcgis_publisher(&server, &zip, zip.len() - 1).await;
    let data_dir = dir.path().join("data");

    let error = run(&pool, "onsud", &options(&server, &data_dir))
        .await
        .unwrap_err();

    assert!(
        matches!(
            &error,
            IngestError::Download(DownloadError::TooLarge { limit, .. }) if *limit == zip.len() as u64 - 1
        ),
        "{error:?}"
    );
    // Nothing is left behind, not even the partial file.
    assert_eq!(downloaded(&data_dir, "onsud"), Vec::<PathBuf>::new());
}

#[sqlx::test(migrations = "../../migrations")]
async fn a_successful_load_deletes_older_downloads(pool: PgPool) {
    let dir = tempfile::tempdir().unwrap();
    let zip = sample_zip("onsud", dir.path());
    let server = MockServer::start().await;
    arcgis_publisher(&server, &zip, zip.len()).await;
    let data_dir = dir.path().join("data");
    let onsud_dir = data_dir.join("onsud");
    std::fs::create_dir_all(&onsud_dir).unwrap();
    for older in [
        "ONSUD_LATEST-1790000000000.zip",
        "ONSUD_LATEST-1795163261000.zip.part",
    ] {
        std::fs::write(onsud_dir.join(older), b"an older release").unwrap();
    }

    run(&pool, "onsud", &options(&server, &data_dir))
        .await
        .unwrap();

    assert_eq!(
        downloaded(&data_dir, "onsud"),
        [onsud_dir.join("ONSUD_LATEST-1795163261000.zip")]
    );
}

#[sqlx::test(migrations = "../../migrations")]
async fn a_failed_load_keeps_older_downloads(pool: PgPool) {
    let dir = tempfile::tempdir().unwrap();
    let zip = sample_zip("os-open-uprn", dir.path());
    let server = MockServer::start().await;
    os_publisher(&server, &zip, "00000000000000000000000000000000", 1).await;
    let data_dir = dir.path().join("data");
    let older = data_dir.join("os-open-uprn/osopenuprn_202609_csv.zip");
    std::fs::create_dir_all(older.parent().unwrap()).unwrap();
    std::fs::write(&older, b"the previous release").unwrap();

    run(&pool, "os-open-uprn", &options(&server, &data_dir))
        .await
        .unwrap_err();

    assert_eq!(downloaded(&data_dir, "os-open-uprn"), [older]);
}

#[sqlx::test(migrations = "../../migrations")]
async fn concurrent_runs_take_turns_and_download_once(pool: PgPool) {
    let dir = tempfile::tempdir().unwrap();
    let zip = sample_zip("os-open-uprn", dir.path());
    let server = MockServer::start().await;
    // The file may be downloaded once: the second run must wait for the
    // first, then find the release loaded.
    os_publisher(&server, &zip, &md5_hex(&zip), 1).await;
    let data_dir = dir.path().join("data");
    let options = options(&server, &data_dir);

    let (first, second) = tokio::join!(
        run(&pool, "os-open-uprn", &options),
        run(&pool, "os-open-uprn", &options)
    );

    let mut outcomes = [first.unwrap(), second.unwrap()];
    outcomes.sort_by_key(|outcome| matches!(outcome, Outcome::AlreadyLoaded { .. }));
    assert_eq!(
        outcomes,
        [
            Outcome::Loaded {
                version: "2026-10".into(),
                rows: 1_081
            },
            Outcome::AlreadyLoaded {
                version: "2026-10".into()
            }
        ]
    );
}
