//! The indices of deprivation: IMD 2025 (England) from File 7, and WIMD 2025
//! (Wales) from its ranks spreadsheet.
//!
//! WIMD's sample is the real release (242 KB). File 7 is 9.9 MB, so its
//! sample is the real header and five real rows, and each test fills the
//! other 33,750 LSOAs with made-up rows holding the ranks the real ones do
//! not, so the release is whole: every LSOA, every rank once.

mod common;

use std::collections::BTreeSet;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use common::fixture_dir;
use sqlx::PgPool;
use undercroft_ingest::{
    IMD_LSOAS, IngestError, Outcome, WIMD_LSOAS, dataset, load_archive, loaded_dataset,
};

const IMD_FILE: &str = "File_7_IoD2025_All_Ranks_Scores_Deciles_Population_Denominators.csv";

/// File 7 with the sample's real rows and made-up rows for the rest.
/// `edit` may change the rows (as lines, header first) before writing.
fn imd_file(dir: &Path, edit: impl FnOnce(&mut Vec<String>)) -> PathBuf {
    let sample = std::fs::read_to_string(fixture_dir("imd").join(IMD_FILE)).unwrap();
    let mut lines: Vec<String> = sample.lines().map(str::to_owned).collect();
    let mut header = csv::Reader::from_reader(sample.as_bytes());
    let headers: Vec<String> = header
        .headers()
        .unwrap()
        .iter()
        .map(str::to_owned)
        .collect();
    let real: Vec<Vec<String>> = csv::Reader::from_reader(sample.as_bytes())
        .records()
        .map(|r| r.unwrap().iter().map(str::to_owned).collect())
        .collect();

    // For each rank column, the ranks no real row has, in order.
    let mut free: Vec<(usize, Vec<u32>)> = headers
        .iter()
        .enumerate()
        .filter(|(_, h)| h.contains(" Rank (where 1 is most deprived)"))
        .map(|(i, _)| {
            let taken: BTreeSet<u32> = real.iter().map(|r| r[i].parse().unwrap()).collect();
            (
                i,
                (1..=IMD_LSOAS)
                    .filter(|r| !taken.contains(r))
                    .rev()
                    .collect(),
            )
        })
        .collect();
    for n in 0..(IMD_LSOAS as usize - real.len()) {
        let mut row = String::new();
        for (i, h) in headers.iter().enumerate() {
            if i > 0 {
                row.push(',');
            }
            if let Some((_, ranks)) = free.iter_mut().find(|(c, _)| *c == i) {
                write!(row, "{}", ranks.pop().unwrap()).unwrap();
            } else if i == 0 {
                write!(row, "E019{n:05}").unwrap();
            } else if h.contains("Decile") {
                row.push('5');
            } else if h.contains("name") {
                row.push_str("Made-up");
            } else if h.contains("code") {
                row.push_str("E06999999");
            } else {
                row.push_str("1.5");
            }
        }
        lines.push(row);
    }
    edit(&mut lines);
    let path = dir.join(IMD_FILE);
    std::fs::write(&path, lines.join("\r\n") + "\r\n").unwrap();
    path
}

async fn load(pool: &PgPool, name: &str, file: &Path) -> Result<Outcome, IngestError> {
    load_archive(pool, dataset(name).unwrap(), file, false).await
}

#[sqlx::test(migrations = "../../migrations")]
async fn loads_every_english_lsoa_with_its_ranks_and_deciles(pool: PgPool) {
    let dir = tempfile::tempdir().unwrap();
    let file = imd_file(dir.path(), |_| {});

    let outcome = load(&pool, "imd", &file).await.unwrap();

    assert_eq!(
        outcome,
        Outcome::Loaded {
            version: "2025-11".into(),
            rows: u64::from(IMD_LSOAS),
        }
    );
    let record = loaded_dataset(&pool, "imd").await.unwrap().unwrap();
    assert!(
        record
            .attribution
            .contains("English Indices of Deprivation 2025"),
        "{}",
        record.attribution
    );
    // Tewkesbury 002D (GL20 5SL), as File 7 has it.
    let row: (String, String, f32, i32, i16, i32, i16, i32, i16) = sqlx::query_as(
        "SELECT lsoa_name, district, score, rank, decile, income_rank, income_decile, \
                crime_rank, crime_decile FROM imd WHERE lsoa21 = 'E01022459'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(row.0, "Tewkesbury 002D");
    assert_eq!(row.1, "Tewkesbury");
    assert!((row.2 - 25.81).abs() < 0.001);
    assert_eq!((row.3, row.4), (10_594, 4));
    assert_eq!((row.5, row.6), (15_977, 5));
    assert!(row.7 > 0 && (1..=10).contains(&row.8));
}

#[sqlx::test(migrations = "../../migrations")]
async fn a_release_short_of_an_lsoa_is_refused(pool: PgPool) {
    let dir = tempfile::tempdir().unwrap();
    let file = imd_file(dir.path(), |lines| {
        lines.pop();
    });

    let error = load(&pool, "imd", &file).await.unwrap_err();

    assert!(
        matches!(&error, IngestError::Layout { reason, .. } if reason.contains("33754 LSOAs")),
        "{error:?}"
    );
}

#[sqlx::test(migrations = "../../migrations")]
async fn a_rank_given_twice_is_refused(pool: PgPool) {
    let dir = tempfile::tempdir().unwrap();
    let file = imd_file(dir.path(), |lines| {
        // The last made-up row takes Tewkesbury 002D's overall rank.
        let last = lines.pop().unwrap();
        let mut fields: Vec<&str> = last.split(',').collect();
        fields[5] = "10594";
        lines.push(fields.join(","));
    });

    let error = load(&pool, "imd", &file).await.unwrap_err();

    assert!(
        matches!(&error, IngestError::Row { reason, .. } if reason.contains("10594 appears twice")),
        "{error:?}"
    );
}

#[sqlx::test(migrations = "../../migrations")]
async fn a_welsh_lsoa_in_the_english_index_is_refused(pool: PgPool) {
    let dir = tempfile::tempdir().unwrap();
    let file = imd_file(dir.path(), |lines| {
        lines[1] = lines[1].replacen("E01000001", "W01000001", 1);
    });

    let error = load(&pool, "imd", &file).await.unwrap_err();

    assert!(
        matches!(&error, IngestError::Row { line: 2, reason, .. } if reason.contains("English")),
        "{error:?}"
    );
}

#[sqlx::test(migrations = "../../migrations")]
async fn loads_every_welsh_lsoa_from_the_real_spreadsheet(pool: PgPool) {
    let file = fixture_dir("wimd").join("wimd-2025-index-and-domain-ranks-by-small-area.ods");

    let outcome = load(&pool, "wimd", &file).await.unwrap();

    assert_eq!(
        outcome,
        Outcome::Loaded {
            version: "2025-11".into(),
            rows: u64::from(WIMD_LSOAS),
        }
    );
    // Amlwch Port, the first row of both sheets.
    let row: (String, String, i32, i16, i32, i32, i32) = sqlx::query_as(
        "SELECT lsoa_name, district, rank, decile, income_rank, community_safety_rank, \
                environment_rank FROM wimd WHERE lsoa21 = 'W01000003'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        row,
        (
            "Amlwch Port".into(),
            "Isle of Anglesey".into(),
            570,
            3,
            407,
            582,
            820
        )
    );
    let deciles: Vec<(i16, i64)> =
        sqlx::query_as("SELECT decile, count(*) FROM wimd GROUP BY 1 ORDER BY 1")
            .fetch_all(&pool)
            .await
            .unwrap();
    assert_eq!(deciles.len(), 10);
    assert!(
        deciles.iter().all(|(_, n)| (190..=193).contains(n)),
        "{deciles:?}"
    );
    let record = loaded_dataset(&pool, "wimd").await.unwrap().unwrap();
    assert!(record.attribution.contains("Welsh Government"));
}
