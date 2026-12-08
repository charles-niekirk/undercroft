//! The EA flood-monitoring requests.

use std::time::Duration;

use geo::{Geometry, MultiPolygon, Point};
use serde::Deserialize;
use serde_json::Value;
use time::OffsetDateTime;
use undercroft_core::SourceId;
use undercroft_geo::convert;
use undercroft_upstream::{
    BuildError, Instant, SourcePolicy, UpstreamClient, UpstreamConfig, UpstreamError, Url,
};

use super::model::{Area, Areas, Boundary, Floods, List, RawArea, RawWarning, Warning};

/// The public service. The beta is served over HTTPS only; the `@id` and
/// `polygon` links in its responses say `http://` and 301 to `https://`, so
/// boundary URLs are built from the notation instead of followed.
pub const DEFAULT_BASE_URL: &str = "https://environment.data.gov.uk/flood-monitoring";

/// How far from the point to look for active warnings, in km.
pub const WARNINGS_RADIUS_KM: u32 = 5;
/// How far from the point to look for warning areas, in km.
pub const AREAS_RADIUS_KM: u32 = 2;

#[derive(Debug, Clone)]
pub(super) struct EaClient {
    http: UpstreamClient,
    /// Without a trailing slash.
    base: String,
}

impl EaClient {
    /// Where this client's circuit breaker is.
    pub(super) fn breaker_state(&self) -> undercroft_upstream::BreakerState {
        self.http.breaker_state()
    }

    pub fn new(config: &UpstreamConfig, base_url: Option<&Url>) -> Result<Self, BuildError> {
        let policy = SourcePolicy {
            // No limit is published. A report is two list requests, then up
            // to a few boundaries, so keep a small share of the connections.
            max_concurrency: 6,
            // One attempt may take 3 s, and the default policy retries a failed
            // `GET` twice; the caller's deadline still wins over all of it.
            timeout: Duration::from_secs(3),
            ..SourcePolicy::default()
        };
        Ok(Self {
            http: UpstreamClient::new(SourceId::EaFloodWarnings, policy, config)?,
            base: base_url
                .map_or(DEFAULT_BASE_URL, Url::as_str)
                .trim_end_matches('/')
                .to_owned(),
        })
    }

    /// `GET /id/floods?lat&long&dist=5`: the warnings and alerts, in force or
    /// recently withdrawn, whose area is within 5 km of `centre`.
    pub async fn floods(
        &self,
        centre: Point<f64>,
        deadline: Instant,
    ) -> Result<Floods, UpstreamError> {
        let list: List<RawWarning> = self
            .list("floods", centre, WARNINGS_RADIUS_KM, deadline)
            .await?;
        let warnings = list
            .items
            .into_iter()
            .map(Warning::try_from)
            .collect::<Result<Vec<_>, _>>()?;
        Ok(Floods {
            fetched_at: OffsetDateTime::now_utc(),
            warnings,
        })
    }

    /// `GET /id/floodAreas?lat&long&dist=2`: the warning and alert areas
    /// within 2 km of `centre`. An area that contains the point is always in
    /// the list, because `dist` reaches the area's boundary, not its centre.
    pub async fn areas(
        &self,
        centre: Point<f64>,
        deadline: Instant,
    ) -> Result<Areas, UpstreamError> {
        let list: List<RawArea> = self
            .list("floodAreas", centre, AREAS_RADIUS_KM, deadline)
            .await?;
        let areas = list
            .items
            .into_iter()
            .map(Area::try_from)
            .collect::<Result<Vec<_>, _>>()?;
        Ok(Areas { areas })
    }

    /// `GET /id/floodAreas/{notation}/polygon`: the area's boundary.
    pub async fn boundary(
        &self,
        notation: &str,
        deadline: Instant,
    ) -> Result<Boundary, UpstreamError> {
        let url = format!("{}/id/floodAreas/{notation}/polygon", self.base);
        let response = self
            .http
            .get(url)
            .send(deadline)
            .await?
            .error_for_status()?;
        boundary(&response.json::<FeatureCollection>()?)
    }

    async fn list<T: serde::de::DeserializeOwned>(
        &self,
        endpoint: &str,
        centre: Point<f64>,
        radius_km: u32,
        deadline: Instant,
    ) -> Result<T, UpstreamError> {
        let response = self
            .http
            .get(format!("{}/id/{endpoint}", self.base))
            .query(&[
                ("lat", format!("{:.6}", centre.y())),
                ("long", format!("{:.6}", centre.x())),
                ("dist", radius_km.to_string()),
            ])
            .send(deadline)
            .await?
            .error_for_status()?;
        response.json()
    }
}

#[derive(Debug, Deserialize)]
struct FeatureCollection {
    features: Vec<Feature>,
}

#[derive(Debug, Deserialize)]
struct Feature {
    geometry: Option<Value>,
}

/// The boundary as one `MultiPolygon`. A body that is not a boundary (no
/// features, a point, a polygon with bad coordinates) is an error, so it is
/// never cached for a week.
fn boundary(collection: &FeatureCollection) -> Result<Boundary, UpstreamError> {
    let mut polygons = Vec::new();
    for feature in &collection.features {
        let value = feature
            .geometry
            .as_ref()
            .ok_or_else(|| UpstreamError::decode("a flood area feature has no geometry"))?;
        match convert::from_geojson(value).map_err(UpstreamError::decode)? {
            Geometry::Polygon(polygon) => polygons.push(polygon),
            Geometry::MultiPolygon(multi) => polygons.extend(multi),
            other => {
                return Err(UpstreamError::decode(format!(
                    "a flood area boundary is a {}, not a polygon",
                    geometry_name(&other)
                )));
            }
        }
    }
    if polygons.is_empty() {
        return Err(UpstreamError::decode("a flood area has no boundary"));
    }
    Ok(Boundary {
        geometry: convert::to_geojson(&Geometry::MultiPolygon(MultiPolygon::new(polygons))),
    })
}

fn geometry_name(geometry: &Geometry<f64>) -> &'static str {
    match geometry {
        Geometry::Point(_) | Geometry::MultiPoint(_) => "point",
        Geometry::Line(_) | Geometry::LineString(_) | Geometry::MultiLineString(_) => "line",
        Geometry::Rect(_) | Geometry::Triangle(_) => "shape",
        Geometry::GeometryCollection(_) => "collection",
        Geometry::Polygon(_) | Geometry::MultiPolygon(_) => "polygon",
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn collection(features: &Value) -> FeatureCollection {
        serde_json::from_value(json!({ "type": "FeatureCollection", "features": features }))
            .unwrap()
    }

    const SQUARE: [[f64; 2]; 5] = [
        [0.0, 50.0],
        [1.0, 50.0],
        [1.0, 51.0],
        [0.0, 51.0],
        [0.0, 50.0],
    ];

    #[test]
    fn a_polygon_becomes_a_multipolygon() {
        let boundary = boundary(&collection(&json!([
            { "type": "Feature", "geometry": { "type": "Polygon", "coordinates": [SQUARE] } }
        ])))
        .unwrap();
        assert_eq!(boundary.geometry["type"], "MultiPolygon");
        assert_eq!(
            boundary.geometry["coordinates"][0][0][1],
            json!([1.0, 50.0])
        );
    }

    #[test]
    fn several_features_are_merged() {
        let boundary = boundary(&collection(&json!([
            { "geometry": { "type": "Polygon", "coordinates": [SQUARE] } },
            { "geometry": { "type": "MultiPolygon", "coordinates": [[SQUARE], [SQUARE]] } }
        ])))
        .unwrap();
        assert_eq!(
            boundary.geometry["coordinates"].as_array().unwrap().len(),
            3
        );
    }

    #[test]
    fn anything_else_is_not_a_boundary() {
        for bad in [
            json!([]),
            json!([{ "geometry": null }]),
            json!([{ "properties": {} }]),
            json!([{ "geometry": { "type": "Point", "coordinates": [0.0, 50.0] } }]),
            json!([{ "geometry": { "type": "Polygon", "coordinates": "nope" } }]),
        ] {
            assert!(boundary_of(&bad).is_err(), "{bad}");
        }
    }

    fn boundary_of(features: &Value) -> Result<Boundary, UpstreamError> {
        boundary(&collection(features))
    }
}
