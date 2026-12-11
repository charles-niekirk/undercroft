//! The contract scenarios of roadmap 2.7: whole reports for real places,
//! replayed from the upstream responses recorded in `fixtures/scenarios/`
//! (its README says how to record them again), with each report snapshotted
//! in full. Nothing here touches the network.

mod common;

use std::{
    fs,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use axum::http::StatusCode;
use common::{Setup, UprnRow, body, card, get, load_uprns, reports_from, stable};
use geo::Point;
use serde_json::{Value, json};
use sqlx::PgPool;
use time::macros::datetime;
use undercroft_api::Reports;
use undercroft_cache::{Cache, Clock};
use undercroft_engine::DEFAULT_DEADLINE;
use undercroft_geo::{convert::from_geojson, measure::contains_point};
use undercroft_sources::{Overrides, SourcesConfig, epc::EpcToken};
use undercroft_upstream::{FixtureMode, RateLimit, UpstreamConfig, Url};
use wiremock::{
    Mock, MockServer, ResponseTemplate,
    matchers::{method, path, path_regex, query_param},
};

fn scenario_dir(scenario: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../fixtures/scenarios")
        .join(scenario)
}

/// Every source, replaying `scenario`'s fixtures, as a deployment with
/// every key (fixtures carry no token, so any will do).
fn replaying(scenario: &str) -> SourcesConfig {
    SourcesConfig {
        upstream: UpstreamConfig {
            fixtures: FixtureMode::Replay,
            fixtures_dir: scenario_dir(scenario),
        },
        epc_token: Some(EpcToken::new("scenario-token").unwrap()),
        ..SourcesConfig::default()
    }
}

fn reports(scenario: &str) -> Reports {
    reports_from(&replaying(scenario), Setup::default())
}

async fn report(reports: &Reports, postcode: &str) -> Value {
    let uri = format!("/v1/report?postcode={}", postcode.replace(' ', "%20"));
    let response = get(reports, &uri).await;
    assert_eq!(response.status(), StatusCode::OK, "{postcode}");
    body(response).await
}

fn severity(report: &Value, id: &str) -> String {
    card(report, id)["severity"].as_str().unwrap().to_owned()
}

/// The report's point, as the cards were matched at.
fn point(report: &Value) -> Point<f64> {
    let wgs84 = &report["coordinates"]["wgs84"];
    Point::new(
        wgs84["longitude"].as_f64().unwrap(),
        wgs84["latitude"].as_f64().unwrap(),
    )
}

/// A card matched inside an area: it says so, and its geometry is GeoJSON
/// (converted from planning.data's WKT, or the EA's own) that contains the
/// report's point.
fn assert_contained(report: &Value, id: &str) {
    let card = card(report, id);
    assert_eq!(
        card["provenance"]["match_type"], "CONTAINED_IN_POLYGON",
        "{card:#}"
    );
    let geometry = &card["geometry"];
    assert!(
        matches!(
            geometry["type"].as_str(),
            Some("Polygon" | "MultiPolygon" | "GeometryCollection")
        ),
        "{id} has no GeoJSON area: {geometry:#}"
    );
    let area = from_geojson(geometry).unwrap();
    assert!(contains_point(&area, point(report)), "{id}");
}

/// No card failed: each is rated, out of jurisdiction, or (EPC, in a
/// report without a UPRN) has no property to match, or is not configured:
/// broadband, which no scenario records (its rows are per-UPRN data), and
/// radon and deprivation, which read a database no scenario has.
fn assert_nothing_failed(report: &Value) {
    let unsupported = |source: &str| {
        report["jurisdiction"]["unsupported_sources"]
            .as_array()
            .unwrap()
            .iter()
            .any(|s| s == source)
    };
    for card in report["cards"].as_array().unwrap() {
        if card["severity"] == "UNAVAILABLE" {
            let expected = if card["id"] == "broadband.coverage"
                // The opt-in sources are off unless a deployment turns them on.
                || card["id"] == "development.applications"
                || (card["id"] == "ground.radon" && !unsupported("RADON"))
                || (card["id"] == "deprivation.index" && !unsupported("DEPRIVATION"))
            {
                "NOT_CONFIGURED"
            } else if card["id"] == "epc.certificate" && !unsupported("EPC") {
                "NO_PROPERTY_MATCH"
            } else {
                "OUT_OF_JURISDICTION"
            };
            assert_eq!(card["unavailable_reason"], expected, "{card:#}");
        } else if card["id"] == "crime.street" {
            // Not a recording made while the police refused some months.
            assert_eq!(
                card["details"]["by_month"].as_array().unwrap().len(),
                12,
                "{card:#}"
            );
            assert!(card["details"].get("months_missing").is_none(), "{card:#}");
        }
    }
}

// --- 1. constraint-dense English postcodes -----------------------------------------

#[tokio::test]
async fn bath_ba1_is_in_a_conservation_area_by_a_listed_building() {
    let report = report(&reports("constraint-dense"), "BA1 1LN").await;

    assert_nothing_failed(&report);
    assert_eq!(severity(&report, "planning.conservation-area"), "AMBER");
    assert_contained(&report, "planning.conservation-area");
    assert_eq!(severity(&report, "planning.world-heritage-site"), "AMBER");
    assert_contained(&report, "planning.world-heritage-site");

    let listed = card(&report, "planning.listed-building");
    assert_eq!(listed["severity"], "RED");
    assert_eq!(listed["provenance"]["match_type"], "PROXIMITY_METRES");
    let metres = listed["provenance"]["distance_metres"].as_f64().unwrap();
    assert!(metres < 50.0, "{listed:#}");

    insta::assert_json_snapshot!(stable(report));
}

#[tokio::test]
async fn westminster_sw1_is_in_a_listed_building_in_a_conservation_area() {
    let report = report(&reports("constraint-dense"), "SW1P 3PA").await;

    assert_nothing_failed(&report);
    assert_eq!(severity(&report, "planning.conservation-area"), "AMBER");
    assert_contained(&report, "planning.conservation-area");
    assert_eq!(severity(&report, "planning.listed-building"), "RED");
    assert_contained(&report, "planning.listed-building");
    assert_eq!(severity(&report, "planning.world-heritage-site"), "AMBER");

    let brownfield = card(&report, "planning.brownfield-land");
    assert_eq!(brownfield["provenance"]["match_type"], "PROXIMITY_METRES");
    let metres = brownfield["provenance"]["distance_metres"]
        .as_f64()
        .unwrap();
    assert!(metres <= 250.0, "{brownfield:#}");

    insta::assert_json_snapshot!(stable(report));
}

// --- 2. devolved nations ---------------------------------------------------------

/// The England-only sources were skipped, never asked: recording them made no
/// requests to their upstreams at all.
fn assert_only_recorded(scenario: &str, sources: &[&str]) {
    let mut recorded: Vec<String> = fs::read_dir(scenario_dir(scenario))
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    recorded.sort();
    assert_eq!(recorded, sources);
}

fn assert_out_of_jurisdiction(report: &Value, ids: &[&str]) {
    for id in ids {
        let card = card(report, id);
        assert_eq!(card["severity"], "UNAVAILABLE", "{card:#}");
        assert_eq!(
            card["unavailable_reason"], "OUT_OF_JURISDICTION",
            "{card:#}"
        );
    }
}

#[tokio::test]
async fn devolved_nations_asked_only_the_sources_that_cover_them() {
    // HM Land Registry for Cardiff only: Price Paid covers England and Wales.
    // The Coal Authority covers Great Britain, so Cardiff and Edinburgh ask it.
    // NRW answers for Cardiff only and SEPA for Edinburgh only.
    assert_only_recorded(
        "devolved",
        &[
            "coal_authority",
            "hmlr_price_paid",
            "nrw_flood",
            "police_uk",
            "postcodes_io",
            "sepa_flood",
        ],
    );
}

#[tokio::test]
async fn cardiff_cf10_has_crime_and_the_welsh_banner() {
    let report = report(&reports("devolved"), "CF10 3RB").await;

    assert_nothing_failed(&report);
    assert_eq!(
        report["jurisdiction"],
        json!({
            "country": "WALES",
            "unsupported_sources": ["PLANNING_DATA", "EA_FLOOD_WARNINGS", "EA_FLOOD_RISK", "EA_ENVIRONMENT", "DEFRA_NOISE", "SEPA_FLOOD"],
            "banner_message": "Coverage in Wales is partial. Several national datasets used \
                here cover England only, so their checks are marked out of jurisdiction. \
                Flood risk comes from Natural Resources Wales's flood risk map, which has no \
                status for planning. Check planning constraints with the local council, and \
                planning flood zones with Natural Resources Wales.",
        })
    );
    assert_out_of_jurisdiction(
        &report,
        &[
            "planning.constraints",
            "flood.live",
            "flood.zone",
            "environment.landfill",
            "environment.noise",
        ],
    );
    assert_eq!(severity(&report, "crime.street"), "INFO");
    // NRW answers for Wales under the shared flood ids, and its answer takes
    // the place of the Environment Agency's out-of-jurisdiction stand-in.
    assert_eq!(severity(&report, "flood.rivers-sea"), "CLEAR");
    assert_eq!(severity(&report, "flood.surface-water"), "CLEAR");
    // EPC covers Wales; without a UPRN it has no property to match.
    assert_eq!(
        card(&report, "epc.certificate")["unavailable_reason"],
        "NO_PROPERTY_MATCH"
    );
    // Price Paid covers Wales; this postcode has no recorded sale.
    assert_eq!(severity(&report, "price-paid.sales"), "CLEAR");

    insta::assert_json_snapshot!(stable(report));
}

#[tokio::test]
async fn edinburgh_eh1_has_no_crime_and_the_scottish_banner() {
    let report = report(&reports("devolved"), "EH1 1RE").await;

    assert_nothing_failed(&report);
    assert_eq!(
        report["jurisdiction"],
        json!({
            "country": "SCOTLAND",
            "unsupported_sources":
                ["PLANNING_DATA", "EA_FLOOD_WARNINGS", "EA_FLOOD_RISK", "POLICE_UK", "EPC",
                 "HMLR_PRICE_PAID", "DEPRIVATION", "EA_ENVIRONMENT", "DEFRA_NOISE", "NRW_FLOOD"],
            "banner_message": "Coverage in Scotland is limited. Many national datasets used \
                here cover England, or England and Wales, only, so their checks are marked \
                out of jurisdiction. Flood risk comes from SEPA's flood maps. Check planning \
                constraints with the local council, and the energy certificate on the \
                Scottish EPC register.",
        })
    );
    // Police Scotland publishes no street-level crime: out of jurisdiction,
    // never "no crime".
    assert_out_of_jurisdiction(
        &report,
        &[
            "planning.constraints",
            "flood.live",
            "flood.zone",
            "environment.landfill",
            "environment.noise",
            "crime.street",
            "epc.certificate",
            "price-paid.sales",
            "deprivation.index",
        ],
    );
    // Only the Coal Authority and SEPA ran here, so only they and the geocode
    // are attributed.
    assert_eq!(report["attributions"].as_array().unwrap().len(), 3);
    assert_eq!(severity(&report, "ground.coal-mining"), "CLEAR");
    assert_eq!(severity(&report, "flood.rivers-sea"), "CLEAR");
    assert_eq!(severity(&report, "flood.surface-water"), "CLEAR");

    insta::assert_json_snapshot!(stable(report));
}

#[tokio::test]
async fn belfast_bt1_has_crime_and_the_northern_irish_banner() {
    let report = report(&reports("devolved"), "BT1 5GS").await;

    assert_nothing_failed(&report);
    assert_eq!(
        report["jurisdiction"],
        json!({
            "country": "NORTHERN_IRELAND",
            "unsupported_sources":
                ["PLANNING_DATA", "EA_FLOOD_WARNINGS", "EA_FLOOD_RISK", "EPC", "HMLR_PRICE_PAID",
                 "COAL_AUTHORITY", "RADON", "DEPRIVATION", "EA_ENVIRONMENT", "DEFRA_NOISE",
                 "NRW_FLOOD", "SEPA_FLOOD"],
            "banner_message": "Coverage in Northern Ireland is limited. Most national \
                datasets used here cover Great Britain only, so their checks are marked out \
                of jurisdiction. Check planning constraints with the local council and flood \
                risk with DfI Rivers.",
        })
    );
    assert_out_of_jurisdiction(
        &report,
        &[
            "planning.constraints",
            "flood.live",
            "flood.zone",
            "environment.landfill",
            "environment.noise",
            "epc.certificate",
            "price-paid.sales",
            "ground.coal-mining",
            "deprivation.index",
        ],
    );
    assert_eq!(severity(&report, "crime.street"), "INFO");

    insta::assert_json_snapshot!(stable(report));
}

// --- 3. high flood risk -------------------------------------------------------------

#[tokio::test]
async fn tewkesbury_gl20_is_in_flood_zone_3_at_high_risk() {
    let report = report(&reports("high-flood-risk"), "GL20 5SL").await;

    assert_nothing_failed(&report);
    let zone = card(&report, "flood.zone");
    assert_eq!(zone["severity"], "RED");
    assert_eq!(zone["details"]["flood_zone"], "FZ3");
    assert_eq!(zone["provenance"]["match_type"], "CONTAINED_IN_POLYGON");
    // NaFRA2 risk bands.
    let rivers = card(&report, "flood.rivers-sea");
    assert_eq!(rivers["severity"], "RED");
    assert_eq!(rivers["details"]["risk_band"], "High");
    let surface = card(&report, "flood.surface-water");
    assert_eq!(surface["severity"], "AMBER");
    assert_eq!(surface["details"]["risk_band"], "Medium");
    // Inside a warning area, with nothing in force when recorded.
    assert_eq!(severity(&report, "flood.live"), "INFO");
    assert_contained(&report, "flood.live");

    insta::assert_json_snapshot!(stable(report));
}

#[tokio::test]
async fn tewkesbury_gl20_live_floods_are_kept_for_15_minutes() {
    let clock = Clock::manual(datetime!(2026-12-08 12:00 UTC));
    let reports = reports_from(
        &replaying("high-flood-risk"),
        Setup {
            cache: Some(Cache::builder().clock(clock.clone()).build()),
            ..Setup::default()
        },
    );
    let provenance = |report: &Value, id: &str| card(report, id)["provenance"].clone();

    let first = report(&reports, "GL20 5SL").await;
    assert_eq!(first["generated_at"], "2026-12-08T12:00:00Z");

    clock.advance(Duration::from_secs(15 * 60 - 1));
    let within = report(&reports, "GL20 5SL").await;
    assert_eq!(
        within["generated_at"], first["generated_at"],
        "served again"
    );
    assert_eq!(provenance(&within, "flood.live")["cached"], true);

    clock.advance(Duration::from_secs(1));
    let after = report(&reports, "GL20 5SL").await;
    assert_eq!(
        after["generated_at"], "2026-12-08T12:15:00Z",
        "assembled again"
    );
    // The live warnings were fetched again; the flood maps, kept 30 days,
    // came from the cache.
    let live = provenance(&after, "flood.live");
    assert_eq!(live["cached"], false);
    assert_eq!(live["retrieved_at"], "2026-12-08T12:15:00Z");
    let zone = provenance(&after, "flood.zone");
    assert_eq!(zone["cached"], true);
    assert_eq!(zone["retrieved_at"], "2026-12-08T12:00:00Z");
}

// --- 4. EPC fallback (3.3) --------------------------------------------------------------

/// `epc-fallback`'s made-up UPRN (xtask `EPC_FALLBACK_UPRN`), recorded pinned
/// at DE22 1HN's centre: the register has no certificate for it.
const NO_CERTIFICATE: u64 = 999_000_000_001;
/// A made-up UPRN in neither UPRN dataset.
const UNKNOWN_UPRN: u64 = 999_000_000_002;

/// DE22 1HN's reports, with OS Open UPRN and ONSUD in `pool` holding
/// [`NO_CERTIFICATE`] at the postcode's centre, as it was recorded.
async fn derby(pool: &PgPool) -> Reports {
    load_uprns(
        pool,
        &[UprnRow {
            uprn: NO_CERTIFICATE,
            postcode: Some("DE22 1HN"),
            lsoa21: "E01013527",
            // postcodes.io's centre for DE22 1HN, as recorded.
            point: Some(("52.933096", "-1.490001", "434377.00", "337419.00")),
        }],
    )
    .await;
    reports_from(
        &replaying("epc-fallback"),
        Setup {
            uprns: Some(pool.clone()),
            ..Setup::default()
        },
    )
}

/// Each card's id, severity and reason, which a fallback must leave alone.
fn outcomes(report: &Value) -> Vec<(String, String, Option<String>)> {
    report["cards"]
        .as_array()
        .unwrap()
        .iter()
        .map(|card| {
            (
                card["id"].as_str().unwrap().to_owned(),
                card["severity"].as_str().unwrap().to_owned(),
                card["unavailable_reason"].as_str().map(str::to_owned),
            )
        })
        .collect()
}

#[sqlx::test(migrations = "../../migrations")]
async fn derby_de22_without_a_uprn_has_no_epc_property_match(pool: PgPool) {
    let reports = derby(&pool).await;
    let report = report(&reports, "DE22 1HN").await;

    assert_nothing_failed(&report);
    assert_eq!(report["precision"], "POSTCODE_CENTROID_ONLY");
    let epc = card(&report, "epc.certificate");
    assert_eq!(epc["unavailable_reason"], "NO_PROPERTY_MATCH", "{epc:#}");

    insta::assert_json_snapshot!(stable(report));
}

#[sqlx::test(migrations = "../../migrations")]
async fn derby_de22_a_uprn_with_no_certificate_leaves_every_other_card(pool: PgPool) {
    let reports = derby(&pool).await;
    let plain = report(&reports, "DE22 1HN").await;
    let uri = format!("/v1/report?postcode=DE22%201HN&uprn={NO_CERTIFICATE}");
    let response = get(&reports, &uri).await;
    assert_eq!(response.status(), StatusCode::OK);
    let report = body(response).await;

    assert_nothing_failed(&report);
    // At the building (pinned at the postcode's centre, so every point-based
    // source made the recorded requests).
    assert_eq!(report["precision"], "BUILDING_UPRN");
    assert!(report.get("precision_note").is_none());
    // The register was asked, and has no certificate: no property match,
    // never CLEAR.
    let epc = card(&report, "epc.certificate");
    assert_eq!(epc["severity"], "UNAVAILABLE", "{epc:#}");
    assert_eq!(epc["unavailable_reason"], "NO_PROPERTY_MATCH", "{epc:#}");
    // Every other source is unaffected.
    assert_eq!(outcomes(&report), outcomes(&plain));
    // Only the wording moves from the postcode's centre to the property.
    assert!(plain["cards"].to_string().contains("postcode's centre"));
    assert!(!report["cards"].to_string().contains("postcode's centre"));
    let attributions = report["attributions"].to_string();
    assert!(
        attributions.contains("Office for National Statistics"),
        "{attributions}"
    );

    insta::assert_json_snapshot!(stable(report));
}

#[sqlx::test(migrations = "../../migrations")]
async fn derby_de22_an_unknown_uprn_falls_back_to_the_postcode(pool: PgPool) {
    let reports = derby(&pool).await;
    let plain = report(&reports, "DE22 1HN").await;
    let uri = format!("/v1/report?postcode=DE22%201HN&uprn={UNKNOWN_UPRN}");
    let report = body(get(&reports, &uri).await).await;

    assert_eq!(report["precision"], "POSTCODE_CENTROID_ONLY");
    assert_eq!(report["precision_note"]["reason"], "UPRN_NOT_FOUND");
    assert_eq!(report["coordinates"], plain["coordinates"]);
    assert_eq!(outcomes(&report), outcomes(&plain));
    assert_eq!(
        card(&report, "epc.certificate")["unavailable_reason"],
        "NO_PROPERTY_MATCH"
    );
}

// --- 5. the police failing ------------------------------------------------------------

/// What the report may take past the engine's deadline. The deadline is
/// set when the request arrives and bounds geocoding and every source
/// (cancelled sources included); after it the handler only assembles and
/// serialises the report, which takes milliseconds. The rest is room for a
/// loaded CI runner.
const AFTER_DEADLINE: Duration = Duration::from_millis(250);

/// The newest month the Bath fixtures have, and an older one.
const LATEST: &str = "2026-09";
const OLDER: &str = "2026-03";

/// Bath with every source replayed but the police, which are on a mock
/// server that answers what was recorded unless a test mounts a failure first.
async fn bath_with_police_on(server: &MockServer) -> Reports {
    let dir = scenario_dir("constraint-dense").join("police_uk");
    for entry in fs::read_dir(dir).unwrap() {
        let fixture: Value =
            serde_json::from_slice(&fs::read(entry.unwrap().path()).unwrap()).unwrap();
        let url = Url::parse(fixture["request"]["url"].as_str().unwrap()).unwrap();
        let mut mock = Mock::given(method("GET")).and(path(url.path()));
        for (name, value) in url.query_pairs() {
            mock = mock.and(query_param(name, value));
        }
        let response = &fixture["response"];
        mock.respond_with(
            ResponseTemplate::new(u16::try_from(response["status"].as_u64().unwrap()).unwrap())
                .set_body_raw(response["body"]["json"].to_string(), "application/json"),
        )
        .with_priority(10)
        .mount(server)
        .await;
    }
    let config = SourcesConfig {
        overrides: Overrides {
            police_url: Some(Url::parse(&server.uri()).unwrap()),
            // The mock answers at once; pacing would only slow the test.
            police_rate_limit: Some(RateLimit::per_second(1_000)),
            ..Overrides::default()
        },
        ..replaying("constraint-dense")
    };
    reports_from(&config, Setup::default())
}

/// Every police request, or every one for `month`, gets `response`.
async fn police_fail(server: &MockServer, month: Option<&str>, response: ResponseTemplate) {
    let mock = Mock::given(path_regex("^/api/"));
    let mock = match month {
        Some(month) => mock.and(query_param("date", month)),
        None => mock,
    };
    mock.respond_with(response)
        .with_priority(1)
        .mount(server)
        .await;
}

/// Asks for Bath, and checks the report came by the deadline with every
/// card but crime rated as recorded. Returns the crime card.
async fn bath_crime(reports: &Reports) -> Value {
    let started = Instant::now();
    let report = report(reports, "BA1 1LN").await;
    let took = started.elapsed();
    assert!(took < DEFAULT_DEADLINE + AFTER_DEADLINE, "{took:?}");

    let replayed = self::report(&self::reports("constraint-dense"), "BA1 1LN").await;
    for card in report["cards"].as_array().unwrap() {
        if card["id"] != "crime.street" {
            // EPC has no property to match; no scenario records Ofcom or
            // has a database for radon or deprivation.
            if ![
                "epc.certificate",
                "broadband.coverage",
                "ground.radon",
                "deprivation.index",
                // Off unless a deployment opts in.
                "development.applications",
            ]
            .contains(&card["id"].as_str().unwrap())
            {
                assert_ne!(card["severity"], "UNAVAILABLE", "{card:#}");
            }
            assert_eq!(
                card["severity"],
                severity(&replayed, card["id"].as_str().unwrap())
            );
        }
    }
    card(&report, "crime.street").clone()
}

#[tokio::test]
async fn the_police_answering_503_makes_only_crime_unavailable() {
    let server = MockServer::start().await;
    police_fail(&server, None, ResponseTemplate::new(503)).await;

    let crime = bath_crime(&bath_with_police_on(&server).await).await;

    assert_eq!(crime["severity"], "UNAVAILABLE", "{crime:#}");
    assert_eq!(crime["unavailable_reason"], "UPSTREAM_ERROR");
}

#[tokio::test]
async fn one_month_answering_503_makes_crime_unavailable_not_partial() {
    // A 503 is also the API's answer to a month over 10,000 crimes: a total
    // without that month would look like a full one, so there is none.
    let server = MockServer::start().await;
    police_fail(&server, Some(OLDER), ResponseTemplate::new(503)).await;

    let crime = bath_crime(&bath_with_police_on(&server).await).await;

    assert_eq!(crime["severity"], "UNAVAILABLE", "{crime:#}");
    assert_eq!(crime["unavailable_reason"], "UPSTREAM_ERROR");
}

#[tokio::test]
async fn the_police_timing_out_makes_only_crime_unavailable() {
    let server = MockServer::start().await;
    let hang = ResponseTemplate::new(200).set_delay(Duration::from_secs(60));
    police_fail(&server, None, hang).await;

    let crime = bath_crime(&bath_with_police_on(&server).await).await;

    assert_eq!(crime["severity"], "UNAVAILABLE", "{crime:#}");
    assert_eq!(crime["unavailable_reason"], "TIMEOUT");
}

#[tokio::test]
async fn the_latest_month_timing_out_makes_crime_unavailable() {
    // The card is dated by the latest month: without it there is no card.
    let server = MockServer::start().await;
    let hang = ResponseTemplate::new(200).set_delay(Duration::from_secs(60));
    police_fail(&server, Some(LATEST), hang).await;

    let crime = bath_crime(&bath_with_police_on(&server).await).await;

    assert_eq!(crime["severity"], "UNAVAILABLE", "{crime:#}");
    assert_eq!(crime["unavailable_reason"], "TIMEOUT");
}

#[tokio::test]
async fn an_older_month_timing_out_leaves_crime_partial() {
    let server = MockServer::start().await;
    let hang = ResponseTemplate::new(200).set_delay(Duration::from_secs(60));
    police_fail(&server, Some(OLDER), hang).await;

    let crime = bath_crime(&bath_with_police_on(&server).await).await;

    assert_eq!(crime["severity"], "INFO", "{crime:#}");
    let period = &crime["details"]["period"];
    assert_eq!(period["months_covered"], 11, "{crime:#}");
    assert_eq!(period["months_missing"], json!([OLDER]));
    assert!(
        crime["summary"]
            .as_str()
            .unwrap()
            .contains("11 of the 12 months"),
        "{crime:#}"
    );
}
