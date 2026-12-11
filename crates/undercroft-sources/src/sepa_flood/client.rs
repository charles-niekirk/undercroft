//! The SEPA `ArcGIS` REST requests: one `query` per layer, asking whether the
//! layer's polygons intersect the point.

use std::time::Duration;

use geo::Point;
use time::Date;
use undercroft_core::SourceId;
use undercroft_upstream::header::{ACCEPT, HeaderValue};
use undercroft_upstream::{
    BuildError, Instant, SourcePolicy, UpstreamClient, UpstreamConfig, UpstreamError, Url,
};

use super::model::Answer;
use crate::devolved_flood::{Band, BandMatch, Layer};

/// SEPA's `ArcGIS` server.
pub const DEFAULT_BASE_URL: &str = "https://map.sepa.org.uk";

const PATH: &str = "/server/rest/services/Open/Flood_Maps/MapServer";

/// One layer of the Flood Maps service: a hazard at one likelihood.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct SepaLayer {
    pub id: u8,
    pub layer: Layer,
    pub band: Band,
}

const fn layer(id: u8, layer: Layer, band: Band) -> SepaLayer {
    SepaLayer { id, layer, band }
}

/// River and coastal flooding, each at three likelihoods. The rivers and sea
/// card reads all six.
pub(super) const RIVERS_AND_SEA: [SepaLayer; 6] = [
    layer(0, Layer::Rivers, Band::High),
    layer(1, Layer::Rivers, Band::Medium),
    layer(2, Layer::Rivers, Band::Low),
    layer(6, Layer::Sea, Band::High),
    layer(7, Layer::Sea, Band::Medium),
    layer(8, Layer::Sea, Band::Low),
];

/// Surface water and small watercourses flooding, at three likelihoods.
pub(super) const SURFACE_WATER: [SepaLayer; 3] = [
    layer(3, Layer::SurfaceWater, Band::High),
    layer(4, Layer::SurfaceWater, Band::Medium),
    layer(5, Layer::SurfaceWater, Band::Low),
];

/// The query client. One for the whole source: every layer is one server, so
/// they share one circuit breaker.
#[derive(Debug, Clone)]
pub(super) struct SepaClient {
    http: UpstreamClient,
    base: String,
}

impl SepaClient {
    pub fn new(config: &UpstreamConfig, base_url: Option<&Url>) -> Result<Self, BuildError> {
        let policy = SourcePolicy {
            // Point queries without geometry answered in 0.1–1.3 s (December
            // 2026).
            timeout: Duration::from_secs(4),
            ..SourcePolicy::default()
        };
        let base = base_url
            .map_or(DEFAULT_BASE_URL, Url::as_str)
            .trim_end_matches('/');
        Ok(Self {
            http: UpstreamClient::new(SourceId::SepaFlood, policy, config)?,
            base: format!("{base}{PATH}"),
        })
    }

    pub fn breaker_state(&self) -> undercroft_upstream::BreakerState {
        self.http.breaker_state()
    }

    /// Whether `layer`'s polygons contain `point`, and the latest issue date
    /// among the polygons that do.
    ///
    /// The point is sent as `x` = longitude, `y` = latitude in WGS84
    /// (`inSR=4326`); latitude first matches nothing, which would read as "no
    /// risk", so the order is pinned by the recorded fixtures and the tests.
    /// The geometry is not asked for: the largest polygons are tens of
    /// megabytes, and `ArcGIS` intersects the point with the real shape.
    pub async fn contained(
        &self,
        layer: SepaLayer,
        point: Point<f64>,
        deadline: Instant,
    ) -> Result<(Vec<BandMatch>, Option<Date>), UpstreamError> {
        let url = format!("{}/{}/query", self.base, layer.id);
        let geometry = format!(
            r#"{{"x":{},"y":{},"spatialReference":{{"wkid":4326}}}}"#,
            point.x(),
            point.y()
        );
        let response = self
            .http
            .get(&url)
            .query(&[
                ("f", "json"),
                ("geometry", geometry.as_str()),
                ("geometryType", "esriGeometryPoint"),
                ("inSR", "4326"),
                ("spatialRel", "esriSpatialRelIntersects"),
                ("outFields", "*"),
                ("returnGeometry", "false"),
            ])
            .header(ACCEPT, HeaderValue::from_static("application/json"))
            .send(deadline)
            .await?
            .error_for_status()?;
        let answer: Answer = response.json()?;
        answer
            .matches(layer.layer, layer.band)
            .map_err(UpstreamError::decode)
    }
}
