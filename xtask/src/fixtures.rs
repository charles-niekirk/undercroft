//! `cargo xtask fixtures`: recording the contract scenarios.
//!
//! A scenario is a few postcodes. Recording runs the real report pipeline (the
//! geocoder, then every registered source through the engine) with the
//! upstream transport in `record` mode, so the fixtures hold exactly the
//! requests a report makes, keyed as `replay` will look them up. They land in
//! `fixtures/scenarios/<scenario>/<source>/`.
//!
//! Recording happens in a staging directory, and is refused, leaving the
//! scenario as it was, if any upstream answered 429 or 5xx, or any card came
//! out `UNAVAILABLE` (other than out of jurisdiction) or partial: a snapshot
//! must not freeze an upstream's bad moment. Then each fixture is
//! [trimmed](crate::trim) to what the reports read, and the scenario is
//! replayed from disk: the replayed cards must match the recorded ones.
//!
//! data.police.uk has answered 429 at our 3 requests a second after about 45
//! requests in a row, so recording [pauses](POLICE_PAUSE) before each
//! postcode after the first.

use std::{
    fs,
    path::{Path, PathBuf},
    time::Duration,
};

use anyhow::{Context as _, bail, ensure};
use serde_json::Value;
use undercroft_core::{CatchCard, UnavailableReason};
use undercroft_sources::{
    SourcesConfig,
    broadband::BROADBAND_CARD,
    epc::{CERTIFICATE_CARD, EpcToken},
    radon::RADON,
};
use undercroft_upstream::{FixtureMode, UpstreamConfig};

use crate::{pipeline::Pipeline, trim};

/// A contract scenario: what it covers, and the postcodes recorded for it.
pub struct Scenario {
    pub name: &'static str,
    pub about: &'static str,
    pub postcodes: &'static [&'static str],
    /// Reports for a made-up UPRN in a postcode, pinned at the postcode's
    /// centre (see [`Pipeline::report_at`]). Recording them asks the EPC
    /// register about the UPRN, so it needs `UNDERCROFT_EPC_TOKEN`. Use
    /// UPRNs no property has, and add them to the EPC fixtures' allow-list.
    pub uprns: &'static [(&'static str, u64)],
}

/// One report a scenario records.
#[derive(Debug, Clone, Copy)]
struct Query {
    postcode: &'static str,
    pinned: Option<u64>,
}

impl std::fmt::Display for Query {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self.pinned {
            Some(uprn) => write!(f, "{} UPRN {uprn}", self.postcode),
            None => f.write_str(self.postcode),
        }
    }
}

impl Scenario {
    fn queries(&self) -> Vec<Query> {
        let plain = self.postcodes.iter().map(|&postcode| Query {
            postcode,
            pinned: None,
        });
        let pinned = self.uprns.iter().map(|&(postcode, uprn)| Query {
            postcode,
            pinned: Some(uprn),
        });
        plain.chain(pinned).collect()
    }
}

/// The scenarios of roadmap 2.7 and 3.3. Scenario 5 (the police failing)
/// replays `constraint-dense` with the police mocked, so it records nothing
/// of its own.
pub const SCENARIOS: &[Scenario] = &[
    Scenario {
        name: "constraint-dense",
        about: "Bath and Westminster: conservation areas, listed buildings, WKT to GeoJSON",
        postcodes: &["BA1 1LN", "SW1P 3PA"],
        uprns: &[],
    },
    Scenario {
        name: "devolved",
        about: "Cardiff, Edinburgh and Belfast: England-only sources out of jurisdiction",
        postcodes: &["CF10 3RB", "EH1 1RE", "BT1 5GS"],
        uprns: &[],
    },
    Scenario {
        name: "high-flood-risk",
        about: "Tewkesbury: Flood Zone 3 and NaFRA2 risk bands",
        postcodes: &["GL20 5SL"],
        uprns: &[],
    },
    Scenario {
        name: "epc-fallback",
        about: "Derby: no UPRN, or a UPRN with no certificate; EPC alone has no property match",
        postcodes: &["DE22 1HN"],
        uprns: &[("DE22 1HN", EPC_FALLBACK_UPRN)],
    },
];

/// The made-up UPRN of `epc-fallback`, which the register has no
/// certificate for (as for a property never assessed, or opted out).
pub const EPC_FALLBACK_UPRN: u64 = 999_000_000_001;

/// The pause before recording each postcode after the first, so that the
/// police are asked for at most one report's months (13 requests) at a time.
const POLICE_PAUSE: Duration = Duration::from_secs(20);

pub fn list() {
    for scenario in SCENARIOS {
        println!(
            "{:<18} {}\n{:<18} {}",
            scenario.name,
            scenario.about,
            "",
            scenario
                .queries()
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join(", ")
        );
    }
}

pub fn record_all() -> anyhow::Result<()> {
    for (i, scenario) in SCENARIOS.iter().enumerate() {
        if i > 0 {
            std::thread::sleep(POLICE_PAUSE);
        }
        record(scenario.name)?;
    }
    Ok(())
}

pub fn record(name: &str) -> anyhow::Result<()> {
    let Some(scenario) = SCENARIOS.iter().find(|s| s.name == name) else {
        let names: Vec<_> = SCENARIOS.iter().map(|s| s.name).collect();
        bail!("no scenario `{name}`; expected one of {}", names.join(", "));
    };
    let token = SourcesConfig::from_env()?.epc_token;
    ensure!(
        scenario.uprns.is_empty() || token.is_some(),
        "`{}` asks the EPC register about a UPRN: set UNDERCROFT_EPC_TOKEN",
        scenario.name
    );
    let dir = scenarios_dir().join(scenario.name);
    let staging = scenarios_dir().join(format!("{}.recording", scenario.name));
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;

    if staging.exists() {
        fs::remove_dir_all(&staging)?;
    }
    println!("recording `{}` into {}", scenario.name, staging.display());
    let result = runtime
        .block_on(run(scenario, &staging, FixtureMode::Record, token.clone()))
        .and_then(|recorded| check(&staging, scenario, &recorded, &runtime, token));
    if let Err(err) = result {
        fs::remove_dir_all(&staging)?;
        return Err(err.context(format!(
            "`{}` was not saved; {} is unchanged",
            scenario.name,
            dir.display()
        )));
    }
    if dir.exists() {
        fs::remove_dir_all(&dir).with_context(|| format!("removing {}", dir.display()))?;
    }
    fs::rename(&staging, &dir)?;
    println!("saved {}", dir.display());
    Ok(())
}

/// Refuses a recording an upstream was failing for, then trims it and
/// replays it.
fn check(
    staging: &Path,
    scenario: &Scenario,
    recorded: &[Recorded],
    runtime: &tokio::runtime::Runtime,
    token: Option<EpcToken>,
) -> anyhow::Result<()> {
    for (postcode, report) in scenario.queries().iter().zip(recorded) {
        println!("{postcode}");
        for card in &report.cards {
            println!("  {}", describe(card));
        }
        let failed: Vec<String> = report
            .cards
            .iter()
            .filter(|card| {
                card.unavailable_reason()
                    .is_some_and(|reason| !expected(card, reason))
            })
            .map(describe)
            .collect();
        ensure!(
            failed.is_empty(),
            "{postcode}: cards failed: {}",
            failed.join(", ")
        );
        ensure!(
            report.complete,
            "{postcode}: the report is incomplete or stale (a source marked it so); record again"
        );
    }
    let refused = refused_fixtures(staging)?;
    ensure!(
        refused.is_empty(),
        "upstreams were failing; record again later:\n{}",
        refused.join("\n")
    );

    let (files, bytes) = trim_dir(staging)?;
    println!("trimmed {files} fixtures to {} KiB", bytes / 1024);

    let replayed = runtime.block_on(run(scenario, staging, FixtureMode::Replay, token))?;
    for ((postcode, recorded), replayed) in scenario.queries().iter().zip(recorded).zip(&replayed) {
        let (recorded, replayed) = (comparable(&recorded.cards), comparable(&replayed.cards));
        ensure!(
            recorded == replayed,
            "{postcode}: the trimmed fixtures replay as other cards\nrecorded {recorded:#}\nreplayed {replayed:#}"
        );
    }
    Ok(())
}

/// Whether a card's `UNAVAILABLE` is what the deployment and query make it,
/// not an upstream's bad moment: out of jurisdiction anywhere, for EPC, no
/// property to match (no UPRN, or no certificate) or no token, and for
/// broadband no key (scenarios never record Ofcom: its rows are per-UPRN
/// data that its terms do not let us keep as a dataset), and for radon no
/// database (the atlas is read from `PostGIS`, which a recording lacks).
fn expected(card: &CatchCard, reason: UnavailableReason) -> bool {
    reason == UnavailableReason::OutOfJurisdiction
        || (*card.id() == CERTIFICATE_CARD
            && matches!(
                reason,
                UnavailableReason::NoPropertyMatch | UnavailableReason::NotConfigured
            ))
        || (*card.id() == BROADBAND_CARD && reason == UnavailableReason::NotConfigured)
        // Radon is read from the database, which a recording does not have.
        || (*card.id() == RADON && reason == UnavailableReason::NotConfigured)
}

/// Fixtures of an upstream failing: a 429 or a 5xx, as `status key`.
fn refused_fixtures(dir: &Path) -> anyhow::Result<Vec<String>> {
    let mut refused = Vec::new();
    for source in fs::read_dir(dir)? {
        for file in fs::read_dir(source?.path())? {
            let path = file?.path();
            let fixture: Value = serde_json::from_slice(&fs::read(&path)?)
                .with_context(|| path.display().to_string())?;
            let status = fixture["response"]["status"].as_u64().unwrap_or_default();
            if status == 429 || status >= 500 {
                refused.push(format!(
                    "{status} {}",
                    fixture["key"].as_str().unwrap_or_default()
                ));
            }
        }
    }
    refused.sort();
    Ok(refused)
}

/// One postcode's recorded report.
struct Recorded {
    cards: Vec<CatchCard>,
    /// Whether the engine would cache it: nothing failed, stale or incomplete.
    complete: bool,
}

/// `fixtures/scenarios/`.
fn scenarios_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../fixtures/scenarios")
}

/// Each query's report, run with the transport in `mode` against the
/// fixtures in `dir`.
async fn run(
    scenario: &Scenario,
    dir: &Path,
    mode: FixtureMode,
    epc_token: Option<EpcToken>,
) -> anyhow::Result<Vec<Recorded>> {
    let config = SourcesConfig {
        upstream: UpstreamConfig {
            fixtures: mode,
            fixtures_dir: dir.to_owned(),
        },
        epc_token,
        ..SourcesConfig::default()
    };
    let pipeline = Pipeline::new(&config)?;

    // Fetches that outlive a report still land, and are recorded. A second
    // report is then assembled from the cache, so recording only ends once
    // every request a complete report makes has its fixture.
    let passes = if mode == FixtureMode::Record { 2 } else { 1 };
    let mut reports = Vec::new();
    for (i, query) in scenario.queries().into_iter().enumerate() {
        // A pinned UPRN's report asks the police what its postcode's did,
        // from the cache.
        if mode == FixtureMode::Record && i > 0 && query.pinned.is_none() {
            tokio::time::sleep(POLICE_PAUSE).await;
        }
        let mut last = None;
        for _ in 0..passes {
            let run = pipeline
                .report_at(query.postcode, query.pinned)
                .await?
                .with_context(|| format!("geocoding {query}"))?;
            last = Some(Recorded {
                complete: run.cache_for.is_some(),
                cards: run.report.cards,
            });
        }
        reports.push(last.expect("at least one pass"));
    }
    Ok(reports)
}

/// `id SEVERITY [REASON]`.
pub fn describe(card: &CatchCard) -> String {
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

    #[test]
    fn pinned_uprns_are_recorded_after_the_postcodes() {
        let scenario = SCENARIOS.iter().find(|s| s.name == "epc-fallback").unwrap();
        let queries: Vec<String> = scenario.queries().iter().map(ToString::to_string).collect();
        assert_eq!(queries, ["DE22 1HN", "DE22 1HN UPRN 999000000001"]);
    }

    #[test]
    fn rate_limits_and_server_errors_are_refused() {
        let dir = std::env::temp_dir().join(format!("xtask-refused-{}", std::process::id()));
        let police = dir.join("police_uk");
        fs::create_dir_all(&police).unwrap();
        for (name, status) in [("a", 200), ("b", 404), ("c", 429), ("d", 503)] {
            let fixture = serde_json::json!({
                "key": format!("GET https://example.test/{name}"),
                "response": { "status": status },
            });
            fs::write(police.join(format!("{name}.json")), fixture.to_string()).unwrap();
        }

        let refused = refused_fixtures(&dir);
        fs::remove_dir_all(&dir).unwrap();

        assert_eq!(
            refused.unwrap(),
            [
                "429 GET https://example.test/c",
                "503 GET https://example.test/d"
            ]
        );
    }
}
