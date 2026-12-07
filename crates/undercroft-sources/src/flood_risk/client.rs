//! The EA OGC API Features requests: a point-bbox query per dataset, paged,
//! with the point-in-polygon test applied to every page.

use std::time::Duration;

use geo::Point;
use undercroft_core::SourceId;
use undercroft_geo::bbox::point_bbox;
use undercroft_upstream::header::{ACCEPT, HeaderValue};
use undercroft_upstream::{
    BuildError, Instant, SourcePolicy, UpstreamClient, UpstreamConfig, UpstreamError, Url,
};

use super::model::{Matched, Page, contained};

/// The Defra Data Services Platform, where all three collections live.
pub const DEFAULT_BASE_URL: &str = "https://environment.data.gov.uk";

/// Half the side of the query box, in metres. The upstream matches by
/// envelope and we test containment ourselves, so the box only has to cover
/// the point; `point_bbox` rounds it outwards to 6 decimal places.
const HALF_SIDE_METRES: f64 = 1.0;

/// Features per page. A point box usually matches 1–15 features, but each
/// can be a national tile of several hundred kilobytes, so pages are kept
/// small enough to stay well under the body limit.
pub(super) const PAGE_SIZE: u64 = 25;

/// The most pages read for one point. Past this the answer is an error rather
/// than a guess from a partial read.
pub(super) const MAX_PAGES: u64 = 4;

/// One of the three collections.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Collection {
    /// The path of its `items` endpoint, from the base URL.
    pub path: &'static str,
    /// The collection id, for cache keys and errors.
    pub id: &'static str,
}

pub(super) const FLOOD_ZONES: Collection = Collection {
    path: "/geoservices/datasets/04532375-a198-476e-985e-0579a0a11b47/ogc/features/v1/collections/Flood_Zones_2_3_Rivers_and_Sea/items",
    id: "Flood_Zones_2_3_Rivers_and_Sea",
};

pub(super) const RIVERS_AND_SEA: Collection = Collection {
    path: "/geoservices/datasets/96ab4342-82c1-4095-87f1-0082e8d84ef1/ogc/features/v1/collections/rofrs_4band/items",
    id: "rofrs_4band",
};

pub(super) const SURFACE_WATER: Collection = Collection {
    path: "/geoservices/datasets/b5aaa28d-6eb9-460e-8d6f-43caa71fbe0e/ogc/features/v1/collections/rofsw/items",
    id: "rofsw",
};

/// The client for one collection. Each has its own [`UpstreamClient`], so
/// its own circuit breaker: a failing collection does not stop the others
/// being asked.
#[derive(Debug, Clone)]
pub(super) struct FloodRiskClient {
    http: UpstreamClient,
    collection: Collection,
    /// The collection's `items` URL.
    url: String,
}

impl FloodRiskClient {
    pub fn new(
        config: &UpstreamConfig,
        base_url: Option<&Url>,
        collection: Collection,
    ) -> Result<Self, BuildError> {
        let policy = SourcePolicy {
            // Point queries answer in 0.2–0.5 s, with bodies up to about
            // 1 MB in dense areas.
            timeout: Duration::from_secs(4),
            ..SourcePolicy::default()
        };
        let base = base_url
            .map_or(DEFAULT_BASE_URL, Url::as_str)
            .trim_end_matches('/');
        Ok(Self {
            http: UpstreamClient::new(SourceId::EaFloodRisk, policy, config)?,
            collection,
            url: format!("{base}{}", collection.path),
        })
    }

    pub fn collection(&self) -> Collection {
        self.collection
    }

    /// The features of the collection that contain `point`, read page by
    /// page.
    pub async fn contained<M: Matched>(
        &self,
        point: Point<f64>,
        deadline: Instant,
    ) -> Result<Vec<M>, UpstreamError> {
        let collection = self.collection;
        let bbox = point_bbox(point, HALF_SIDE_METRES)
            .map_err(UpstreamError::decode)?
            .to_query_value();
        let limit = PAGE_SIZE.to_string();
        let mut matches = Vec::new();
        let mut seen: u64 = 0;
        for _ in 0..MAX_PAGES {
            // The next page starts after the features actually sent, which
            // may be fewer than asked for if the server caps `limit`.
            let start = seen;
            let start_index = start.to_string();
            let page: Page = self
                .http
                .get(&self.url)
                .query(&[
                    ("bbox", bbox.as_str()),
                    ("limit", limit.as_str()),
                    ("startIndex", start_index.as_str()),
                ])
                .header(
                    ACCEPT,
                    HeaderValue::from_static("application/geo+json, application/json;q=0.9"),
                )
                .send(deadline)
                .await?
                .error_for_status()?
                .json()?;
            matches.extend(contained::<M>(&page, point).map_err(UpstreamError::decode)?);
            let returned = page.features.len() as u64;
            seen += returned;
            if !page.has_next(seen) {
                return Ok(matches);
            }
            if returned == 0 {
                return Err(UpstreamError::decode(format!(
                    "{} announced more features but sent an empty page at {start}",
                    collection.id
                )));
            }
        }
        Err(UpstreamError::decode(format!(
            "{} matched more than {seen} features around one point",
            collection.id
        )))
    }
}
