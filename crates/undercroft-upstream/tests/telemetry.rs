//! What the upstream client tells tracing and the metrics recorder about a call.
//!
//! The span and the metrics may carry the source id and the host, nothing that
//! identifies a property: the request's path and query hold postcodes, UPRNs and
//! coordinates, and EPC data is personal data.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use metrics_util::debugging::{DebugValue, DebuggingRecorder};
use tracing::field::{Field, Visit};
use tracing::span::{Attributes, Id, Record};
use tracing_subscriber::layer::{Context, SubscriberExt as _};
use tracing_subscriber::{Layer, Registry};
use undercroft_core::SourceId;
use undercroft_upstream::{
    Instant, RateLimit, RetryPolicy, SourcePolicy, UpstreamClient, UpstreamConfig,
};
use wiremock::matchers::method;
use wiremock::{Mock, MockServer, ResponseTemplate};

/// Things that must never reach a span or a metric label.
const SECRETS: &[&str] = &[
    "SW1A1AA",
    "SW1A 1AA",
    "100023336956",
    "51.5014",
    "-0.1419",
    "s3cret-token",
    "postcode",
    "uprn",
    "/lookup",
    "?",
];

#[derive(Default)]
struct Captured(Mutex<BTreeMap<u64, (String, Fields)>>);

struct Capture(Arc<Captured>);

struct Visitor<'a>(&'a mut Fields);

impl Visit for Visitor<'_> {
    fn record_str(&mut self, field: &Field, value: &str) {
        self.0.insert(field.name().to_owned(), value.to_owned());
    }

    fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
        self.0.insert(field.name().to_owned(), format!("{value:?}"));
    }
}

impl<S: tracing::Subscriber> Layer<S> for Capture {
    fn on_new_span(&self, attrs: &Attributes<'_>, id: &Id, _: Context<'_, S>) {
        let mut fields = BTreeMap::new();
        attrs.record(&mut Visitor(&mut fields));
        self.0
            .0
            .lock()
            .unwrap()
            .insert(id.into_u64(), (attrs.metadata().name().to_owned(), fields));
    }

    fn on_record(&self, id: &Id, values: &Record<'_>, _: Context<'_, S>) {
        if let Some((_, fields)) = self.0.0.lock().unwrap().get_mut(&id.into_u64()) {
            values.record(&mut Visitor(fields));
        }
    }
}

fn client(policy: SourcePolicy) -> UpstreamClient {
    UpstreamClient::new(SourceId::Epc, policy, &UpstreamConfig::default()).unwrap()
}

fn policy() -> SourcePolicy {
    SourcePolicy {
        connect_timeout: Duration::from_millis(500),
        timeout: Duration::from_millis(500),
        retry: RetryPolicy::NONE,
        ..SourcePolicy::default()
    }
}

type Fields = BTreeMap<String, String>;
type Spans = Vec<(String, Fields)>;
type Metrics = Vec<(String, Fields, DebugValue)>;

/// Runs `body` on a current-thread runtime with a span-capturing subscriber and a
/// metrics recorder installed for this thread, and returns what they saw.
fn observe<F: Future<Output = ()>>(body: F) -> (Spans, Metrics) {
    let captured = Arc::new(Captured::default());
    let subscriber = Registry::default().with(Capture(Arc::clone(&captured)));
    let recorder = DebuggingRecorder::new();
    let snapshotter = recorder.snapshotter();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    tracing::subscriber::with_default(subscriber, || {
        metrics::with_local_recorder(&recorder, || runtime.block_on(body));
    });
    let spans = captured.0.lock().unwrap().values().cloned().collect();
    let metrics = snapshotter
        .snapshot()
        .into_vec()
        .into_iter()
        .map(|(key, _, _, value)| {
            let labels = key
                .key()
                .labels()
                .map(|l| (l.key().to_owned(), l.value().to_owned()))
                .collect();
            (key.key().name().to_owned(), labels, value)
        })
        .collect();
    (spans, metrics)
}

/// One call to a mock server whose URL carries a postcode, a UPRN, coordinates
/// and a token in its path and query.
async fn call(status: u16, policy: SourcePolicy) {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(status))
        .mount(&server)
        .await;
    let _ = client(policy)
        .get(format!("{}/lookup/SW1A1AA", server.uri()))
        .query(&[
            ("postcode", "SW1A 1AA"),
            ("uprn", "100023336956"),
            ("lat", "51.5014"),
            ("lon", "-0.1419"),
            ("token", "s3cret-token"),
        ])
        .send(Instant::now() + Duration::from_secs(5))
        .await;
}

#[test]
fn the_span_records_the_source_and_host_and_nothing_about_the_property() {
    let (spans, _) = observe(call(200, policy()));

    let (name, fields) = spans
        .iter()
        .find(|(name, _)| name == "upstream.request")
        .expect("one span per upstream call");
    assert_eq!(name, "upstream.request");
    assert_eq!(fields["source"], "EPC");
    assert_eq!(fields["host"], "127.0.0.1");
    assert_eq!(fields["http.response.status_code"], "200");
    assert_eq!(fields["outcome"], "ok");
    // Only these fields exist, so nothing else can leak in unnoticed.
    let names: Vec<_> = fields.keys().map(String::as_str).collect();
    assert_eq!(
        names,
        [
            "host",
            "http.request.method",
            "http.response.status_code",
            "otel.kind",
            "outcome",
            "source"
        ]
    );
    for (name, value) in fields {
        for secret in SECRETS {
            assert!(
                !value.contains(secret) && !name.contains(secret),
                "span field {name}={value} carries {secret}"
            );
        }
    }
}

#[test]
fn metrics_are_labelled_by_source_and_outcome_only() {
    let (_, metrics) = observe(async {
        call(200, policy()).await;
        call(503, policy()).await;
    });

    let count = |outcome: &str| {
        metrics
            .iter()
            .find_map(|(name, labels, value)| {
                (name == "undercroft_upstream_requests_total"
                    && labels.get("outcome").map(String::as_str) == Some(outcome))
                .then_some(value)
            })
            .map(|value| match value {
                DebugValue::Counter(n) => *n,
                other => panic!("{other:?}"),
            })
    };
    assert_eq!(count("ok"), Some(1));
    assert_eq!(count("status"), Some(1));
    assert!(
        metrics
            .iter()
            .any(|(name, ..)| { name == "undercroft_upstream_request_duration_seconds" })
    );
    for (name, labels, _) in &metrics {
        assert!(name.starts_with("undercroft_upstream_"), "{name}");
        for (key, value) in labels {
            assert!(
                matches!(key.as_str(), "source" | "outcome"),
                "{name}: {key}"
            );
            assert!(value == "EPC" || !value.contains(|c: char| c.is_ascii_digit()));
            for secret in SECRETS {
                assert!(!value.contains(secret), "{name} label {key}={value}");
            }
        }
    }
}

#[test]
fn retries_and_rate_limit_waits_are_counted_per_source() {
    let limited = SourcePolicy {
        rate_limit: Some(RateLimit::per_second(1_000)),
        retry: RetryPolicy {
            max_retries: 1,
            base_backoff: Duration::from_millis(5),
            max_backoff: Duration::from_millis(5),
        },
        ..policy()
    };

    let (_, metrics) = observe(call(503, limited));

    let names: Vec<_> = metrics.iter().map(|(name, ..)| name.as_str()).collect();
    assert!(
        names.contains(&"undercroft_upstream_retries_total"),
        "{names:?}"
    );
    assert!(
        names.contains(&"undercroft_upstream_rate_limit_wait_seconds"),
        "{names:?}"
    );
    for (_, labels, _) in &metrics {
        assert_eq!(labels["source"], "EPC");
    }
}

#[test]
fn a_call_dropped_before_it_finishes_is_counted_as_cancelled() {
    let (spans, metrics) = observe(async {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .respond_with(ResponseTemplate::new(200).set_delay(Duration::from_secs(5)))
            .mount(&server)
            .await;
        let call = client(policy())
            .get(format!("{}/lookup/SW1A1AA", server.uri()))
            .send(Instant::now() + Duration::from_secs(5));
        // The caller gives up: the future is dropped mid-call.
        let _ = tokio::time::timeout(Duration::from_millis(50), call).await;
    });

    let (_, fields) = spans
        .iter()
        .find(|(name, _)| name == "upstream.request")
        .unwrap();
    assert_eq!(fields["outcome"], "cancelled");
    let cancelled = metrics.iter().any(|(name, labels, value)| {
        name == "undercroft_upstream_requests_total"
            && labels.get("outcome").map(String::as_str) == Some("cancelled")
            && matches!(value, DebugValue::Counter(1))
    });
    assert!(cancelled, "{metrics:?}");
    assert!(metrics.iter().any(|(name, labels, _)| {
        name == "undercroft_upstream_request_duration_seconds"
            && labels.get("outcome").map(String::as_str) == Some("cancelled")
    }));
}

#[test]
fn a_5xx_records_its_status_on_the_span() {
    let (spans, _) = observe(call(503, policy()));

    let (_, fields) = spans
        .iter()
        .find(|(name, _)| name == "upstream.request")
        .unwrap();
    assert_eq!(fields["outcome"], "status");
    assert_eq!(fields["http.response.status_code"], "503");
}
