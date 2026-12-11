//! The Coal Authority's hosted `ArcGIS` feature services, queried by point.

use std::time::Duration;

use undercroft_core::SourceId;
use undercroft_upstream::{
    BuildError, Instant, RateLimit, SourcePolicy, StatusCode, UpstreamClient, UpstreamConfig,
    UpstreamError,
};

use super::model::{Hit, QueryResponse};

/// The Coal Authority's (now the Mining Remediation Authority's) `ArcGIS`
/// Online organisation, which also serves the layers on its map viewer.
pub const DEFAULT_BASE_URL: &str =
    "https://services-eu1.arcgis.com/Qn4lKcPDVHNivEyr/ArcGIS/rest/services";

/// One layer: the part of the coal mining reporting area with recorded
/// legacy features, or the part without.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Layer {
    /// The feature service's name; the layer is its layer 0.
    pub service: &'static str,
}

pub(super) const HIGH_RISK: Layer = Layer {
    service: "DevelopmentHighRiskArea",
};

pub(super) const LOW_RISK: Layer = Layer {
    service: "DevelopmentLowRiskArea",
};

/// The client for one layer. Each has its own [`UpstreamClient`], so its own
/// circuit breaker.
#[derive(Debug, Clone)]
pub(super) struct CoalClient {
    http: UpstreamClient,
    layer: Layer,
    /// The layer's `query` URL.
    url: String,
}

impl CoalClient {
    pub fn new(config: &UpstreamConfig, base_url: &str, layer: Layer) -> Result<Self, BuildError> {
        let policy = SourcePolicy {
            // Point queries on a hosted layer answer in well under a second.
            timeout: Duration::from_secs(4),
            // No published limit. A report makes two requests, and the cache
            // answers repeats for 30 days.
            rate_limit: Some(RateLimit::per_second(5).with_burst(10)),
            ..SourcePolicy::default()
        };
        Ok(Self {
            http: UpstreamClient::new(SourceId::CoalAuthority, policy, config)?,
            layer,
            url: format!(
                "{}/{}/FeatureServer/0/query",
                base_url.trim_end_matches('/'),
                layer.service
            ),
        })
    }

    pub fn layer(&self) -> Layer {
        self.layer
    }

    /// Where this client's circuit breaker is.
    pub fn breaker_state(&self) -> undercroft_upstream::BreakerState {
        self.http.breaker_state()
    }

    /// The layer's polygons that contain the point, from a point query in
    /// WGS84, or that come within `within_metres` of it. Any answer that is
    /// not a complete one is an error (see [`QueryResponse::hits`]).
    pub async fn containing(
        &self,
        longitude: f64,
        latitude: f64,
        within_metres: Option<u32>,
        deadline: Instant,
    ) -> Result<Vec<Hit>, UpstreamError> {
        let geometry = format!("{longitude:.6},{latitude:.6}");
        let mut request = self.http.get(&self.url);
        if let Some(metres) = within_metres {
            // Matches a polygon anywhere within the distance of the point,
            // not only one that contains it.
            request = request.query(&[
                ("distance", metres.to_string().as_str()),
                ("units", "esriSRUnit_Meter"),
            ]);
        }
        let response = request
            .query(&[
                ("f", "json"),
                ("geometry", geometry.as_str()),
                ("geometryType", "esriGeometryPoint"),
                ("inSR", "4326"),
                ("spatialRel", "esriSpatialRelIntersects"),
                ("outFields", "FEATURE_TY"),
                ("returnGeometry", "false"),
            ])
            .send(deadline)
            .await?;
        if response.status() != StatusCode::OK {
            return Err(UpstreamError::Status {
                status: response.status(),
            });
        }
        response.json::<QueryResponse>()?.hits(self.layer.service)
    }
}
