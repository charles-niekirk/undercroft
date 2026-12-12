//! Helpers shared by the report integration tests: building the reports
//! service as `serve` does, calling it, and reading what it answers.

#![allow(dead_code)] // Each test binary uses a different subset.

use std::time::Duration;

use axum::{
    Router,
    body::{Body, to_bytes},
    http::{Request, Response},
};
use serde_json::{Value, json};
use sqlx::PgPool;
use time::OffsetDateTime;
use tower::ServiceExt as _;
use undercroft_api::{AppState, Config, Reports, router};
use undercroft_cache::Cache;
use undercroft_engine::Engine;
use undercroft_ingest::{IngestError, Load, Release, RowWriter};
use undercroft_sources::{Database, SourcesConfig, epc::Epc, postcodes::Geocoder, register};

/// How a test's reports differ from production's.
#[derive(Default)]
pub struct Setup {
    /// The cache, e.g. with a source's TTL capped or a manual clock.
    pub cache: Option<Cache>,
    /// The report deadline, in place of the engine's 6 s.
    pub deadline: Option<Duration>,
    /// How long postcodes are kept, in place of 30 days.
    pub postcode_ttl: Option<Duration>,
    /// The database holding OS Open UPRN and ONSUD, as `serve` passes it.
    pub uprns: Option<PgPool>,
}

/// Every registered source and postcodes.io, as `serve` builds them from
/// `config`.
pub fn reports_from(config: &SourcesConfig, setup: Setup) -> Reports {
    // The sources that read bulk datasets (radon) use the database that
    // resolves UPRNs, as `serve` does with its one pool.
    let mut config = config.clone();
    if config.database.is_none() {
        config.database = setup.uprns.clone().map(Database::new);
    }
    let config = &config;
    let cache = setup.cache.unwrap_or_else(|| Cache::builder().build());
    let mut builder = Engine::builder(cache.clone());
    if let Some(deadline) = setup.deadline {
        builder = builder.deadline(deadline);
    }
    let engine = register(builder, config).unwrap().build().unwrap();
    let mut geocoder = Geocoder::new(cache, config).unwrap();
    if let Some(ttl) = setup.postcode_ttl {
        geocoder = geocoder.with_ttl(ttl);
    }
    let reports = Reports::new(engine, geocoder).with_epc(Epc::new(config).unwrap());
    match setup.uprns {
        Some(pool) => reports.with_uprn_lookup(pool),
        None => reports,
    }
}

/// A UPRN as OS Open UPRN and ONSUD list it, for [`load_uprns`].
#[derive(Debug, Clone)]
pub struct UprnRow {
    pub uprn: u64,
    /// ONSUD's postcode; `None` leaves it out of ONSUD altogether.
    pub postcode: Option<&'static str>,
    pub lsoa21: &'static str,
    /// OS Open UPRN's point (latitude, longitude, easting, northing); `None`
    /// leaves it out of OS Open UPRN.
    pub point: Option<(&'static str, &'static str, &'static str, &'static str)>,
}

/// Loads `rows` into OS Open UPRN and ONSUD with the real loaders' tables
/// and `datasets` rows, as `undercroft ingest` would.
pub async fn load_uprns(pool: &PgPool, rows: &[UprnRow]) {
    let os: Vec<_> = rows
        .iter()
        .filter_map(|row| row.point.map(|point| (row.uprn, point)))
        .collect();
    load(
        pool,
        "os-open-uprn",
        "Contains OS data © Crown copyright and database right 2026",
        move |out| {
            for (uprn, (lat, lon, e, n)) in &os {
                out.field(&uprn.to_string())
                    .field(&format!("SRID=27700;POINT({e} {n})"))
                    .field(&format!("SRID=4326;POINT({lon} {lat})"))
                    .end_row()?;
            }
            Ok(())
        },
    )
    .await;
    let onsud: Vec<_> = rows
        .iter()
        .filter_map(|row| {
            row.postcode
                .map(|postcode| (row.uprn, postcode, row.lsoa21))
        })
        .collect();
    load(
        pool,
        "onsud",
        "Contains OS data © Crown copyright and database right 2026; Source: Office for National Statistics licensed under the Open Government Licence v.3.0",
        move |out| {
            for (uprn, postcode, lsoa21) in &onsud {
                out.field(&uprn.to_string())
                    .field(postcode)
                    .field(lsoa21)
                    .end_row()?;
            }
            Ok(())
        },
    )
    .await;
}

/// Loads the radon atlas's `squares` (south-west corner in km, class) as
/// `undercroft ingest radon` would.
pub async fn load_radon(pool: &PgPool, squares: &[(i32, i32, i16)]) {
    let squares = squares.to_vec();
    load(
        pool,
        "radon",
        "Contains British Geological Survey materials © UKRI 2022",
        move |out| {
            for (easting, northing, class) in &squares {
                out.field(&easting.to_string())
                    .field(&northing.to_string())
                    .field(&class.to_string())
                    .field(&format!("T{easting}x{northing}"))
                    .end_row()?;
            }
            Ok(())
        },
    )
    .await;
}

async fn load<F>(pool: &PgPool, name: &str, attribution: &str, write: F)
where
    F: FnOnce(&mut RowWriter) -> Result<(), IngestError> + Send + 'static,
{
    let dataset = undercroft_ingest::dataset(name).unwrap();
    let mut load = Load::begin(pool, dataset.meta(), dataset.table())
        .await
        .unwrap();
    load.copy(write).await.unwrap();
    let release = Release {
        version: "test".to_owned(),
        attribution: attribution.to_owned(),
    };
    load.commit(&release, true).await.unwrap();
}

pub fn app(reports: &Reports) -> Router {
    router(
        AppState::new(None).with_reports(reports.clone()),
        // Open mode: the report tests are not about API keys.
        &Config {
            require_api_key: false,
            ..Config::default()
        },
    )
}

pub async fn get(reports: &Reports, uri: &str) -> Response<Body> {
    app(reports)
        .oneshot(Request::get(uri).body(Body::empty()).unwrap())
        .await
        .unwrap()
}

pub async fn body(response: Response<Body>) -> Value {
    let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    serde_json::from_slice(&bytes).unwrap()
}

pub fn card<'a>(report: &'a Value, id: &str) -> &'a Value {
    report["cards"]
        .as_array()
        .unwrap()
        .iter()
        .find(|card| card["id"] == id)
        .unwrap_or_else(|| panic!("no {id} card in {report:#}"))
}

/// The report with what changes from run to run replaced: when it was
/// generated and retrieved (or the warnings fetched), and the current year in
/// the attributions.
pub fn stable(mut report: Value) -> Value {
    fn walk(value: &mut Value) {
        match value {
            Value::Object(fields) => {
                for (key, field) in fields.iter_mut() {
                    match key.as_str() {
                        "generated_at" | "retrieved_at" | "warnings_as_of" => {
                            *field = json!("[timestamp]");
                        }
                        _ => walk(field),
                    }
                }
            }
            Value::Array(items) => items.iter_mut().for_each(walk),
            _ => {}
        }
    }
    walk(&mut report);
    let year = OffsetDateTime::now_utc().year().to_string();
    for attribution in report["attributions"].as_array_mut().unwrap() {
        if let Some(Value::String(text)) = attribution.get_mut("text") {
            *text = text.replace(&year, "[year]");
        }
    }
    report
}

/// A Server-Sent Events body, read to its end.
#[derive(Debug, Default)]
pub struct Events {
    /// Each event's name and its data as JSON, in order.
    pub events: Vec<(String, Value)>,
    /// How many comment lines (keep-alives) came with them.
    pub comments: usize,
}

impl Events {
    pub async fn read(response: Response<Body>) -> Self {
        let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
        let text = String::from_utf8(bytes.to_vec()).unwrap();
        let mut events = Self::default();
        for block in text.split("\n\n").filter(|block| !block.is_empty()) {
            let (mut name, mut data) = (None, None);
            for line in block.lines() {
                if line.starts_with(':') {
                    events.comments += 1;
                } else if let Some(value) = line.strip_prefix("event: ") {
                    name = Some(value.to_owned());
                } else if let Some(value) = line.strip_prefix("data: ") {
                    data = Some(serde_json::from_str(value).unwrap());
                } else {
                    panic!("unexpected line in an event stream: {line}");
                }
            }
            if let (Some(name), Some(data)) = (name, data) {
                events.events.push((name, data));
            }
        }
        events
    }

    /// The `card` events' data, in the order sent.
    pub fn cards(&self) -> Vec<&Value> {
        self.named("card")
    }

    /// The one `summary` event's data, which must come last.
    pub fn summary(&self) -> &Value {
        let (name, data) = self.events.last().expect("no events");
        assert_eq!(name, "summary", "the last event is the summary");
        assert_eq!(self.named("summary").len(), 1, "one summary");
        data
    }

    fn named(&self, wanted: &str) -> Vec<&Value> {
        self.events
            .iter()
            .filter(|(name, _)| name == wanted)
            .map(|(_, data)| data)
            .collect()
    }

    /// The report the events add up to, as `GET /v1/report` would give it:
    /// the summary's fields with, for each of its `card_ids`, the last card
    /// sent with that id.
    pub fn report(&self) -> Value {
        let mut report = self.summary().clone();
        let fields = report.as_object_mut().unwrap();
        let ids = fields.remove("card_ids").unwrap();
        let cards: Vec<Value> = ids
            .as_array()
            .unwrap()
            .iter()
            .map(|id| {
                (*self
                    .cards()
                    .iter()
                    .rev()
                    .find(|card| card["id"] == *id)
                    .unwrap_or_else(|| panic!("no card event for {id}")))
                .clone()
            })
            .collect();
        fields.insert("cards".to_owned(), Value::Array(cards));
        report
    }
}
