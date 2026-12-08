//! `cargo xtask fixtures`: recording the contract scenarios.
//!
//! A scenario is a few postcodes. Recording runs the real report pipeline (the
//! geocoder, then every registered source through the engine) with the
//! upstream transport in `record` mode, so the fixtures hold exactly the
//! requests a report makes, keyed as `replay` will look them up. They land in
//! `fixtures/scenarios/<scenario>/<source>/`.
//!
//! Then each fixture is [trimmed](crate::trim) to what the reports read, and
//! the scenario is replayed from disk: the replayed cards must match the
//! recorded ones, or recording fails.

use std::{
    fs,
    path::{Path, PathBuf},
    time::Duration,
};

use anyhow::{Context as _, bail, ensure};
use serde_json::Value;
use undercroft_cache::Cache;
use undercroft_core::{CatchCard, ReportQuery};
use undercroft_engine::Engine;
use undercroft_sources::{SourcesConfig, postcodes::Geocoder, register};
use undercroft_upstream::{FixtureMode, Instant, UpstreamConfig};

use crate::trim;

/// A contract scenario: what it covers, and the postcodes recorded for it.
pub struct Scenario {
    pub name: &'static str,
    pub about: &'static str,
    pub postcodes: &'static [&'static str],
}

/// The scenarios of roadmap 2.7. Scenario 5 (the police failing) replays
/// `constraint-dense` with the police mocked, so it records nothing of its
/// own; scenario 4 arrives with 3.3.
pub const SCENARIOS: &[Scenario] = &[
    Scenario {
        name: "constraint-dense",
        about: "Bath and Westminster: conservation areas, listed buildings, WKT to GeoJSON",
        postcodes: &["BA1 1LN", "SW1P 3PA"],
    },
    Scenario {
        name: "devolved",
        about: "Cardiff, Edinburgh and Belfast: England-only sources out of jurisdiction",
        postcodes: &["CF10 3RB", "EH1 1RE", "BT1 5GS"],
    },
    Scenario {
        name: "high-flood-risk",
        about: "Tewkesbury: Flood Zone 3 and NaFRA2 risk bands",
        postcodes: &["GL20 5SL"],
    },
];

/// Long enough for a cold report at the police's pace (13 requests at 3 a
/// second) with dense months' slow answers; recording is never in a hurry.
const RECORD_DEADLINE: Duration = Duration::from_secs(60);

pub fn list() {
    for scenario in SCENARIOS {
        println!(
            "{:<18} {}\n{:<18} {}",
            scenario.name,
            scenario.about,
            "",
            scenario.postcodes.join(", ")
        );
    }
}

pub fn record_all() -> anyhow::Result<()> {
    for scenario in SCENARIOS {
        record(scenario.name)?;
    }
    Ok(())
}

pub fn record(name: &str) -> anyhow::Result<()> {
    let Some(scenario) = SCENARIOS.iter().find(|s| s.name == name) else {
        let names: Vec<_> = SCENARIOS.iter().map(|s| s.name).collect();
        bail!("no scenario `{name}`; expected one of {}", names.join(", "));
    };
    let dir = scenarios_dir().join(scenario.name);
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;

    if dir.exists() {
        fs::remove_dir_all(&dir).with_context(|| format!("removing {}", dir.display()))?;
    }
    println!("recording `{}` into {}", scenario.name, dir.display());
    let recorded = runtime.block_on(run(scenario, &dir, FixtureMode::Record))?;

    let (files, bytes) = trim_dir(&dir)?;
    println!("trimmed {files} fixtures to {} KiB", bytes / 1024);

    let replayed = runtime.block_on(run(scenario, &dir, FixtureMode::Replay))?;
    for ((postcode, recorded), replayed) in scenario.postcodes.iter().zip(&recorded).zip(&replayed)
    {
        println!("{postcode}");
        for card in recorded {
            println!("  {}", describe(card));
        }
        let (recorded, replayed) = (comparable(recorded), comparable(replayed));
        ensure!(
            recorded == replayed,
            "{postcode}: the trimmed fixtures replay as other cards\nrecorded {recorded:#}\nreplayed {replayed:#}"
        );
    }
    Ok(())
}

/// `fixtures/scenarios/`.
fn scenarios_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../fixtures/scenarios")
}

/// Each postcode's cards, from reports run with the transport in `mode`
/// against the fixtures in `dir`.
async fn run(
    scenario: &Scenario,
    dir: &Path,
    mode: FixtureMode,
) -> anyhow::Result<Vec<Vec<CatchCard>>> {
    let config = SourcesConfig {
        upstream: UpstreamConfig {
            fixtures: mode,
            fixtures_dir: dir.to_owned(),
        },
        ..SourcesConfig::default()
    };
    let cache = Cache::builder().build();
    let engine = register(
        Engine::builder(cache.clone()).deadline(RECORD_DEADLINE),
        &config,
    )?
    .build()?;
    let geocoder = Geocoder::new(cache.clone(), &config)?;

    // Fetches that outlive a report still land, and are recorded. A second
    // report is then assembled from the cache, so recording only ends once
    // every request a complete report makes has its fixture.
    let passes = if mode == FixtureMode::Record { 2 } else { 1 };
    let mut reports = Vec::new();
    for postcode in scenario.postcodes {
        let query = ReportQuery {
            postcode: postcode
                .parse()
                .with_context(|| format!("postcode {postcode}"))?,
            uprn: None,
        };
        let mut cards = Vec::new();
        for _ in 0..passes {
            let deadline = Instant::now() + RECORD_DEADLINE;
            let ctx = geocoder
                .geocode(query.clone(), deadline)
                .await
                .with_context(|| format!("geocoding {postcode}"))?;
            let run = engine.run_until(ctx, deadline).await;
            cache.drain(RECORD_DEADLINE).await;
            cards = run.report.cards;
        }
        reports.push(cards);
    }
    Ok(reports)
}

/// `id SEVERITY [REASON]`.
fn describe(card: &CatchCard) -> String {
    let json = serde_json::to_value(card).unwrap_or_default();
    let text = |field: &str| json[field].as_str().unwrap_or_default().to_owned();
    let mut line = format!("{} {}", text("id"), text("severity"));
    if let Some(reason) = json["unavailable_reason"].as_str() {
        line.push(' ');
        line.push_str(reason);
    }
    line
}

/// The cards as JSON, without what replaying may change: when and whether
/// from cache each was fetched, and what trimming cuts (the areas' shapes
/// and the crime card's counts).
fn comparable(cards: &[CatchCard]) -> Value {
    let mut cards = serde_json::to_value(cards).unwrap_or_default();
    for card in cards.as_array_mut().into_iter().flatten() {
        // Cards show the areas they matched, which trimming clips.
        if let Some(fields) = card.as_object_mut() {
            fields.remove("geometry");
        }
        if let Some(provenance) = card["provenance"].as_object_mut() {
            provenance.remove("cached");
            provenance.remove("stale");
        }
        strip_times(card);
        if card["id"] == "crime.street"
            && let Some(fields) = card.as_object_mut()
        {
            fields
                .retain(|key, _| matches!(key.as_str(), "id" | "severity" | "unavailable_reason"));
        }
    }
    cards
}

/// Removes every time a fetch was made, wherever it is.
fn strip_times(value: &mut Value) {
    match value {
        Value::Object(fields) => {
            fields.retain(|key, _| !matches!(key.as_str(), "retrieved_at" | "warnings_as_of"));
            fields.values_mut().for_each(strip_times);
        }
        Value::Array(items) => items.iter_mut().for_each(strip_times),
        _ => {}
    }
}

/// Trims every fixture under `dir`, clipping areas around the scenario's
/// postcodes; returns how many there are and their total size.
fn trim_dir(dir: &Path) -> anyhow::Result<(usize, usize)> {
    let mut fixtures = Vec::new();
    for source in fs::read_dir(dir)? {
        for file in fs::read_dir(source?.path())? {
            let path = file?.path();
            let text = fs::read_to_string(&path)?;
            let fixture: Value =
                serde_json::from_str(&text).with_context(|| path.display().to_string())?;
            fixtures.push((path, fixture));
        }
    }
    let points: Vec<_> = fixtures
        .iter()
        .filter_map(|(_, fixture)| trim::postcode_point(fixture))
        .collect();
    ensure!(
        !points.is_empty(),
        "no postcode was recorded in {}",
        dir.display()
    );
    let boxes = trim::Boxes::around(&points);

    let mut bytes = 0;
    for (path, fixture) in &mut fixtures {
        trim::trim(fixture, &boxes);
        let json = trim::to_pretty(fixture);
        fs::write(&*path, &json)?;
        bytes += json.len();
    }
    Ok((fixtures.len(), bytes))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scenario_names_are_unique() {
        let mut names: Vec<_> = SCENARIOS.iter().map(|s| s.name).collect();
        names.sort_unstable();
        names.dedup();
        assert_eq!(names.len(), SCENARIOS.len());
    }
}
