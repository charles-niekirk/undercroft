//! The deprivation source, end to end through the engine, against the indices
//! `undercroft-ingest` loads: WIMD 2025's real spreadsheet, and IMD 2025's
//! File 7 sample (the real header and five real rows, with made-up rows for
//! the other 33,750 LSOAs so that the release is whole).

use std::collections::BTreeSet;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use sqlx::PgPool;
use undercroft_cache::Cache;
use undercroft_core::{
    CatchCard, Coordinates, Country, Freshness, MatchType, Precision, PropertyReport, ReportQuery,
    Severity, UnavailableReason, Wgs84,
};
use undercroft_engine::{Engine, ReportContext};
use undercroft_ingest::{dataset, load_archive};
use undercroft_sources::deprivation::{AREA_CAVEAT, Deprivations, NATIONS_CAVEAT};

const IMD_FILE: &str = "File_7_IoD2025_All_Ranks_Scores_Deciles_Population_Denominators.csv";
const IMD_LSOAS: usize = 33_755;

fn fixtures() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/ingest")
}

/// File 7 with the sample's real rows and made-up rows for the rest: every
/// rank once in every rank column.
fn imd_file(dir: &Path) -> PathBuf {
    let sample = std::fs::read_to_string(fixtures().join("imd").join(IMD_FILE)).unwrap();
    let mut lines: Vec<String> = sample.lines().map(str::to_owned).collect();
    let mut reader = csv::Reader::from_reader(sample.as_bytes());
    let headers: Vec<String> = reader
        .headers()
        .unwrap()
        .iter()
        .map(str::to_owned)
        .collect();
    let real: Vec<Vec<String>> = reader
        .records()
        .map(|r| r.unwrap().iter().map(str::to_owned).collect())
        .collect();
    let mut free: Vec<(usize, Vec<usize>)> = headers
        .iter()
        .enumerate()
        .filter(|(_, h)| h.contains(" Rank (where 1 is most deprived)"))
        .map(|(i, _)| {
            let taken: BTreeSet<usize> = real.iter().map(|r| r[i].parse().unwrap()).collect();
            (
                i,
                (1..=IMD_LSOAS)
                    .filter(|r| !taken.contains(r))
                    .rev()
                    .collect(),
            )
        })
        .collect();
    for n in 0..(IMD_LSOAS - real.len()) {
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
    let path = dir.join(IMD_FILE);
    std::fs::write(&path, lines.join("\r\n") + "\r\n").unwrap();
    path
}

async fn load_imd(pool: &PgPool) {
    let dir = tempfile::tempdir().unwrap();
    load_archive(pool, dataset("imd").unwrap(), &imd_file(dir.path()), false)
        .await
        .unwrap();
}

async fn load_wimd(pool: &PgPool) {
    let path = fixtures()
        .join("wimd")
        .join("wimd-2025-index-and-domain-ranks-by-small-area.ods");
    load_archive(pool, dataset("wimd").unwrap(), &path, false)
        .await
        .unwrap();
}

fn ctx(postcode: &str, country: Country, lsoa21: Option<&str>) -> ReportContext {
    let mut ctx = ReportContext::new(
        ReportQuery {
            postcode: postcode.parse().unwrap(),
            uprn: None,
        },
        Precision::PostcodeCentroidOnly,
        Coordinates {
            wgs84: Wgs84 {
                latitude: 51.4,
                longitude: -2.4,
            },
            bng: None,
        },
        country,
    );
    ctx.lsoa21 = lsoa21.map(str::to_owned);
    ctx
}

async fn report(db: Option<&PgPool>, ctx: ReportContext) -> PropertyReport {
    Engine::builder(Cache::builder().build())
        .source(Deprivations::new(db.cloned()))
        .build()
        .unwrap()
        .report(ctx)
        .await
}

fn card(report: &PropertyReport) -> &CatchCard {
    assert_eq!(report.cards.len(), 1, "{:#?}", report.cards);
    assert_eq!(report.cards[0].id().as_str(), "deprivation.index");
    &report.cards[0]
}

#[sqlx::test(migrations = "../../migrations")]
async fn an_english_lsoa_is_ranked_in_imd_2025(pool: PgPool) {
    load_imd(&pool).await;
    let report = report(
        Some(&pool),
        ctx("BA1 1LN", Country::England, Some("E01014370")),
    )
    .await;

    let card = card(&report);
    assert_eq!(card.severity(), Severity::Info, "{card:#?}");
    assert_eq!(
        card.summary(),
        "The property's neighbourhood, Bath and North East Somerset 007A (E01014370), is in \
         decile 3 of England's 33,755 neighbourhoods on the English Index of Multiple \
         Deprivation 2025, where decile 1 is the most deprived tenth: rank 9,550 of 33,755. Its \
         most deprived domain is living environment (rank 2,843)."
    );
    let details = card.details().unwrap();
    assert_eq!(details["index"], "IMD2025");
    assert_eq!(details["domains"].as_array().unwrap().len(), 7);
    assert_eq!(details["domains"][1]["domain"], "crime");
    assert_eq!(details["domains"][1]["rank"], 3_083);
    assert!(card.caveats().contains(&NATIONS_CAVEAT.to_owned()));
    assert!(card.caveats().contains(&AREA_CAVEAT.to_owned()));

    let provenance = card.provenance().unwrap();
    assert_eq!(provenance.match_type, MatchType::AreaStatistic);
    assert_eq!(provenance.freshness, Freshness::Cached);
    assert_eq!(provenance.data_as_of.unwrap().to_string(), "2025-11-01");
    assert!(
        report
            .attributions
            .iter()
            .any(|a| a.text.contains("English Indices of Deprivation 2025"))
    );
}

#[sqlx::test(migrations = "../../migrations")]
async fn a_welsh_lsoa_is_ranked_in_wimd_2025_among_welsh_ones(pool: PgPool) {
    load_wimd(&pool).await;
    let report = report(
        Some(&pool),
        ctx("CF10 3NP", Country::Wales, Some("W01002019")),
    )
    .await;

    let card = card(&report);
    assert_eq!(card.severity(), Severity::Info, "{card:#?}");
    assert!(
        card.summary().starts_with(
            "The property's neighbourhood, Cathays 12 (W01002019), is in decile 6 of Wales's \
             1,917 neighbourhoods on the Welsh Index of Multiple Deprivation 2025"
        ),
        "{}",
        card.summary()
    );
    assert!(card.summary().contains("rank 1,062 of 1,917"));
    // Physical environment is ranked 1, the most deprived in Wales.
    assert!(
        card.summary()
            .ends_with("Its most deprived domain is physical environment (rank 1).")
    );
    assert_eq!(card.details().unwrap()["index"], "WIMD2025");
}

#[sqlx::test(migrations = "../../migrations")]
async fn an_index_that_is_not_loaded_is_not_configured(pool: PgPool) {
    load_wimd(&pool).await;
    let report = report(
        Some(&pool),
        ctx("BA1 1LN", Country::England, Some("E01014370")),
    )
    .await;
    assert_eq!(
        card(&report).unavailable_reason(),
        Some(UnavailableReason::NotConfigured)
    );
}

#[sqlx::test(migrations = "../../migrations")]
async fn an_lsoa_the_index_lacks_is_no_property_match_never_a_rank(pool: PgPool) {
    load_wimd(&pool).await;
    for lsoa21 in [Some("W01999999"), None] {
        let report = report(Some(&pool), ctx("CF10 3NP", Country::Wales, lsoa21)).await;
        assert_eq!(
            card(&report).unavailable_reason(),
            Some(UnavailableReason::NoPropertyMatch),
            "{lsoa21:?}"
        );
    }
}

#[tokio::test]
async fn without_a_database_it_is_not_configured_and_scotland_is_out_of_jurisdiction() {
    let report = report(None, ctx("BA1 1LN", Country::England, Some("E01014370"))).await;
    assert_eq!(
        card(&report).unavailable_reason(),
        Some(UnavailableReason::NotConfigured)
    );
    let report = report_for_scotland().await;
    assert_eq!(
        card(&report).unavailable_reason(),
        Some(UnavailableReason::OutOfJurisdiction)
    );
}

async fn report_for_scotland() -> PropertyReport {
    report(None, ctx("EH1 1YZ", Country::Scotland, Some("S01008677"))).await
}

/// The report's TTL runs from when the index was read, not loaded: IMD is
/// loaded once, so a TTL from its load would stop every report being cached
/// a month later.
#[sqlx::test(migrations = "../../migrations")]
async fn an_index_loaded_long_ago_still_lets_the_report_be_cached(pool: PgPool) {
    load_wimd(&pool).await;
    sqlx::query("UPDATE datasets SET loaded_at = now() - interval '400 days'")
        .execute(&pool)
        .await
        .unwrap();
    let engine = Engine::builder(Cache::builder().build())
        .source(Deprivations::new(Some(pool.clone())))
        .build()
        .unwrap();
    let run = engine
        .run_until(
            ctx("CF10 3NP", Country::Wales, Some("W01002019")),
            undercroft_upstream::Instant::now() + engine.deadline(),
        )
        .await;
    assert!(run.cache_for.is_some(), "{:#?}", run.report.cards);
    let provenance = card(&run.report).provenance().unwrap().clone();
    let age = time::OffsetDateTime::now_utc() - provenance.retrieved_at;
    assert!(age < time::Duration::minutes(1), "{age}");
    assert_eq!(provenance.data_as_of.unwrap().to_string(), "2025-11-01");
}
