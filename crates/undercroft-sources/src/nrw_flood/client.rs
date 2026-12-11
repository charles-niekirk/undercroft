//! The `DataMapWales` WFS request: one `GetFeature` per layer, filtered to the
//! point on the server and read back with its geometry.

use std::time::Duration;

use geo::Point;
use time::Date;
use undercroft_core::SourceId;
use undercroft_upstream::header::{ACCEPT, HeaderValue};
use undercroft_upstream::{
    BuildError, Instant, SourcePolicy, UpstreamClient, UpstreamConfig, UpstreamError, Url,
};

use super::model::Answer;
use crate::devolved_flood::{BandMatch, Layer};

/// `DataMapWales` (`GeoServer`).
pub const DEFAULT_BASE_URL: &str = "https://datamap.gov.wales";

const PATH: &str = "/geoserver/ows";

/// Features asked for at one point. A point sits in a handful of polygons at
/// most; the answer must say how many it matched and that must be what it
/// sent, so a cut-off answer is an error, never a smaller one.
pub(super) const PAGE_SIZE: usize = 500;

/// One Flood Risk Assessment Wales layer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct NrwLayer {
    /// The WFS type name, in the `inspire-nrw` workspace.
    pub type_name: &'static str,
    /// The geometry property the filter tests. The layers do not agree on it.
    pub geometry: &'static str,
    pub layer: Layer,
}

pub(super) const RIVERS: NrwLayer = NrwLayer {
    type_name: "inspire-nrw:NRW_FLOOD_RISK_FROM_RIVERS",
    geometry: "geom",
    layer: Layer::Rivers,
};

pub(super) const SEA: NrwLayer = NrwLayer {
    type_name: "inspire-nrw:NRW_FLOOD_RISK_FROM_SEA",
    geometry: "geom",
    layer: Layer::Sea,
};

pub(super) const SURFACE_WATER: NrwLayer = NrwLayer {
    type_name: "inspire-nrw:NRW_FLOOD_RISK_FROM_SURFACE_WATER_SMALL_WATERCOURSES",
    geometry: "fme_geometry",
    layer: Layer::SurfaceWater,
};

/// The WFS client. One for the whole source: all three layers are one server,
/// so they share one circuit breaker.
#[derive(Debug, Clone)]
pub(super) struct NrwClient {
    http: UpstreamClient,
    url: String,
}

impl NrwClient {
    pub fn new(config: &UpstreamConfig, base_url: Option<&Url>) -> Result<Self, BuildError> {
        let policy = SourcePolicy {
            // Point queries answered in 0.2–0.5 s, with 30–60 KB bodies, in
            // Cardiff. NRW cuts its polygons into pieces of at most about
            // 150 KB, so a point in all three layers is well under 1 MB
            // (December 2026, see docs/SOURCES.md).
            timeout: Duration::from_secs(4),
            ..SourcePolicy::default()
        };
        let base = base_url
            .map_or(DEFAULT_BASE_URL, Url::as_str)
            .trim_end_matches('/');
        Ok(Self {
            http: UpstreamClient::new(SourceId::NrwFlood, policy, config)?,
            url: format!("{base}{PATH}"),
        })
    }

    pub fn breaker_state(&self) -> undercroft_upstream::BreakerState {
        self.http.breaker_state()
    }

    /// The polygons of `layer` that contain `point`, and the latest
    /// publication date among them.
    ///
    /// The point goes in as `SRID=4326;POINT(longitude latitude)` and the
    /// geometry comes back as CRS84 (longitude, latitude). Latitude first
    /// matches nothing, which would read as "no risk". The tests pin the
    /// order of the request (the recorded fixtures are keyed on it too),
    /// [`Answer::matches`] refuses a feature that lies somewhere else, and
    /// only the nightly smoke canaries would notice a service that changed
    /// its axis order.
    pub async fn contained(
        &self,
        layer: NrwLayer,
        point: Point<f64>,
        deadline: Instant,
    ) -> Result<(Vec<BandMatch>, Option<Date>), UpstreamError> {
        let filter = format!(
            "INTERSECTS({},SRID=4326;POINT({} {}))",
            layer.geometry,
            point.x(),
            point.y()
        );
        let count = PAGE_SIZE.to_string();
        let response = self
            .http
            .get(&self.url)
            .query(&[
                ("service", "WFS"),
                ("version", "2.0.0"),
                ("request", "GetFeature"),
                ("typeNames", layer.type_name),
                ("outputFormat", "application/json"),
                ("srsName", "CRS:84"),
                ("count", count.as_str()),
                ("cql_filter", filter.as_str()),
            ])
            .header(ACCEPT, HeaderValue::from_static("application/json"))
            .send(deadline)
            .await?
            .error_for_status()?;
        // An XML exception report with a 200 status fails here.
        let answer: Answer = response.json()?;
        answer
            .matches(layer.layer, point, PAGE_SIZE)
            .map_err(UpstreamError::decode)
    }
}
