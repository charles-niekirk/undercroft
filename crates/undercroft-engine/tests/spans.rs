//! Span nesting through the real stack: engine fan-out, cache flight, upstream
//! client. A trace only hangs together if every layer passes its span on.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use time::OffsetDateTime;
use tracing_subscriber::layer::{Context, SubscriberExt as _};
use tracing_subscriber::registry::LookupSpan;
use tracing_subscriber::{Layer, Registry};
use undercroft_cache::{Cache, Fetched};
use undercroft_core::{
    Attribution, CatchCard, Category, Coordinates, Country, MatchType, OGL_V3, Precision,
    Provenance, Rating, ReportQuery, SourceId, SourceRef, Wgs84,
};
use undercroft_engine::{
    Engine, Fetcher, ReportContext, Requirements, Retrieval, Source, SourceError, StandIn, coverage,
};
use undercroft_upstream::{BreakerState, SourcePolicy, UpstreamClient, UpstreamConfig};
use wiremock::matchers::method;
use wiremock::{Mock, MockServer, ResponseTemplate};

/// `(span name, parent span name)`.
type Edge = (String, Option<String>);

/// Records every span's name and its parent's.
#[derive(Clone, Default)]
struct Parents(Arc<Mutex<Vec<Edge>>>);

impl<S: tracing::Subscriber + for<'a> LookupSpan<'a>> Layer<S> for Parents {
    fn on_new_span(
        &self,
        attrs: &tracing::span::Attributes<'_>,
        id: &tracing::span::Id,
        ctx: Context<'_, S>,
    ) {
        let span = ctx.span(id).expect("a new span exists");
        let parent = span.parent().map(|p| p.name().to_owned());
        self.0
            .lock()
            .unwrap()
            .push((attrs.metadata().name().to_owned(), parent));
    }
}

/// A source that reads one URL through the cache and the real upstream client.
struct Web {
    client: UpstreamClient,
    url: String,
}

fn source_ref() -> SourceRef {
    SourceRef::new(SourceId::Epc, "web", "https://example.org/", OGL_V3)
}

impl Source for Web {
    type Payload = String;

    fn id(&self) -> SourceId {
        SourceId::Epc
    }
    fn jurisdictions(&self) -> &'static [Country] {
        coverage::UNITED_KINGDOM
    }
    fn requires(&self) -> Requirements {
        Requirements::coordinates()
    }
    fn ttl(&self) -> Duration {
        Duration::from_secs(60)
    }
    fn timeout(&self) -> Duration {
        Duration::from_secs(5)
    }
    fn breakers(&self) -> Vec<BreakerState> {
        vec![self.client.breaker_state()]
    }
    fn stand_in(&self) -> StandIn {
        StandIn::new(
            "epc.main".parse().unwrap(),
            Category::Neighbourhood,
            "Web",
            source_ref(),
        )
    }
    fn attributions(&self) -> Vec<Attribution> {
        Vec::new()
    }

    async fn fetch(&self, _ctx: &ReportContext, fx: &Fetcher) -> Result<String, SourceError> {
        let (client, url) = (self.client.clone(), self.url.clone());
        fx.cached("key", move |deadline| async move {
            let response = client.get(url).send(deadline).await?;
            Ok(Fetched::new(response.status().to_string()))
        })
        .await
    }

    fn classify(
        &self,
        _ctx: &ReportContext,
        _payload: String,
        _retrieval: &Retrieval,
    ) -> Vec<CatchCard> {
        let provenance = Provenance::new(
            source_ref(),
            MatchType::ContainedInPolygon,
            OffsetDateTime::UNIX_EPOCH,
        );
        vec![CatchCard::rated(
            "epc.main".parse().unwrap(),
            Category::Neighbourhood,
            Rating::Clear,
            provenance,
            "Web",
            "A finding.",
        )]
    }
}

#[tokio::test]
async fn an_upstream_call_made_through_the_cache_nests_under_its_source() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(200))
        .mount(&server)
        .await;
    let client = UpstreamClient::new(
        SourceId::Epc,
        SourcePolicy::default(),
        &UpstreamConfig::default(),
    )
    .unwrap();
    let engine = Engine::builder(Cache::builder().build())
        .source(Web {
            client,
            url: server.uri(),
        })
        .build()
        .unwrap();
    let parents = Parents::default();
    let _guard = tracing::subscriber::set_default(Registry::default().with(parents.clone()));
    let ctx = ReportContext::new(
        ReportQuery {
            postcode: "BA1 1LN".parse().unwrap(),
            uprn: None,
        },
        Precision::PostcodeCentroidOnly,
        Coordinates {
            wgs84: Wgs84 {
                latitude: 51.38,
                longitude: -2.36,
            },
            bng: None,
        },
        Country::England,
    );

    let report = engine.report(ctx).await;

    assert_eq!(report.cards.len(), 1);
    let spans = parents.0.lock().unwrap().clone();
    assert_eq!(
        spans,
        [
            ("source.run".to_owned(), None),
            ("upstream.request".to_owned(), Some("source.run".to_owned())),
        ]
    );
}
