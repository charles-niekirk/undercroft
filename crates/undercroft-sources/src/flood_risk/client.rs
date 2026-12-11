//! The EA OGC API Features requests: a point-bbox query per dataset, paged,
//! with the point-in-polygon test applied to every page.

use std::collections::HashSet;
use std::time::Duration;

use geo::Point;
use undercroft_core::SourceId;
use undercroft_geo::bbox::point_bbox;
use undercroft_upstream::header::{ACCEPT, HeaderName, HeaderValue};
use undercroft_upstream::{
    BuildError, Instant, SourcePolicy, UpstreamClient, UpstreamConfig, UpstreamError,
    UpstreamResponse, Url,
};

use super::model::{Feature, Matched, Page, contained};

/// The Defra Data Services Platform, where all three collections live.
pub const DEFAULT_BASE_URL: &str = "https://environment.data.gov.uk";

/// Longitude/latitude on WGS84, the OGC API Features default, asked for
/// explicitly for both the query box and the response.
const CRS84: &str = "http://www.opengis.net/def/crs/OGC/1.3/CRS84";

/// The OGC API Features header naming the response's CRS.
const CONTENT_CRS: HeaderName = HeaderName::from_static("content-crs");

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
    /// Where this client's circuit breaker is.
    pub(super) fn breaker_state(&self) -> undercroft_upstream::BreakerState {
        self.http.breaker_state()
    }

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
    ///
    /// Asks for CRS84 explicitly and refuses a response that says it is in
    /// anything else. A feature sent twice (a server that ignores
    /// `startIndex`) is read once, and when the server gives `numberMatched`
    /// the distinct features read must add up to it: a short or repeated read
    /// is an error, never a partial answer.
    pub async fn contained<M: Matched>(
        &self,
        point: Point<f64>,
        deadline: Instant,
    ) -> Result<Vec<M>, UpstreamError> {
        let id = self.collection.id;
        let bbox = point_bbox(point, HALF_SIDE_METRES)
            .map_err(UpstreamError::decode)?
            .to_query_value();
        let limit = PAGE_SIZE.to_string();
        let mut matches = Vec::new();
        let mut ids = HashSet::new();
        // Features sent, duplicates included: where the next page starts.
        let mut sent: u64 = 0;
        // Features read once each.
        let mut distinct: u64 = 0;
        // The count the first page gave, which every later page must repeat.
        let mut announced: Option<u64> = None;
        for _ in 0..MAX_PAGES {
            // The next page starts after the features actually sent, which
            // may be fewer than asked for if the server caps `limit`.
            let start_index = sent.to_string();
            let response = self
                .http
                .get(&self.url)
                .query(&[
                    ("bbox", bbox.as_str()),
                    ("bbox-crs", CRS84),
                    ("crs", CRS84),
                    ("limit", limit.as_str()),
                    ("startIndex", start_index.as_str()),
                ])
                .header(
                    ACCEPT,
                    HeaderValue::from_static("application/geo+json, application/json;q=0.9"),
                )
                .send(deadline)
                .await?
                .error_for_status()?;
            check_crs(&response, id)?;
            let page: Page = response.json()?;
            if let Some(count) = page.number_matched {
                match announced {
                    None => announced = Some(count),
                    Some(first) if first != count => {
                        return Err(UpstreamError::decode(format!(
                            "{id} said it matched {first} features, then {count}"
                        )));
                    }
                    Some(_) => {}
                }
            }
            let new: Vec<&Feature> = page
                .features
                .iter()
                .filter(|feature| feature.key().is_none_or(|key| ids.insert(key)))
                .collect();
            matches
                .extend(contained::<M>(new.iter().copied(), point).map_err(UpstreamError::decode)?);
            sent += page.features.len() as u64;
            distinct += new.len() as u64;
            if !page.has_next(distinct, PAGE_SIZE) {
                if let Some(matched) = announced
                    && matched != distinct
                {
                    return Err(UpstreamError::decode(format!(
                        "{id} said it matched {matched} features but sent {distinct} distinct ones"
                    )));
                }
                return Ok(matches);
            }
            if new.is_empty() {
                return Err(UpstreamError::decode(format!(
                    "{id} announced more features but its page at startIndex {start_index} \
                     had none that were new"
                )));
            }
        }
        Err(UpstreamError::decode(format!(
            "{id} matched more than {distinct} features around one point"
        )))
    }
}

/// A `Content-Crs` header, when the server sends one, must name CRS84.
/// (Recorded fixtures do not keep the header, so its absence is accepted;
/// the features' positions are checked in [`contained`] either way.)
fn check_crs(response: &UpstreamResponse, id: &str) -> Result<(), UpstreamError> {
    let Some(value) = response.headers().get(CONTENT_CRS) else {
        return Ok(());
    };
    let crs = value.to_str().unwrap_or_default().trim();
    let crs = crs.trim_start_matches('<').trim_end_matches('>');
    if crs == CRS84 {
        Ok(())
    } else {
        Err(UpstreamError::decode(format!(
            "{id} answered in {crs:?}, not CRS84"
        )))
    }
}
