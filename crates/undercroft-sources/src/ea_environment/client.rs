//! The EA requests: OGC API Features point queries for historic landfill and
//! the coastal erosion map, and a WFS point query for reservoir flood extents.
//!
//! Reservoirs go through WFS because the OGC API has no way to leave out
//! geometry: a point box in Manchester (or even an exact `S_INTERSECTS` filter)
//! returns the whole polygons of every reservoir that could flood there, up to
//! 170 MB and 43 s. WFS's `propertyName` returns the same exact answer in 3 KB.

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

use super::model::{
    Epoch, ErosionZone, Feature, LandfillSite, Page, Read, Reservoir, Scenario, WfsAnswer,
    erosion_zone, reservoir, within,
};

/// The Defra Data Services Platform, where every dataset lives.
pub const DEFAULT_BASE_URL: &str = "https://environment.data.gov.uk";

/// Longitude/latitude on WGS84, asked for explicitly for both the query box
/// and the response.
const CRS84: &str = "http://www.opengis.net/def/crs/OGC/1.3/CRS84";

/// The OGC API Features header naming the response's CRS.
const CONTENT_CRS: HeaderName = HeaderName::from_static("content-crs");

/// The search radius for historic landfill, in metres.
pub const LANDFILL_RADIUS_METRES: f64 = 250.0;

/// Half the side of the point box for the containment queries, in metres.
/// The upstream matches by envelope and containment is tested here, so the
/// box only has to cover the point.
const POINT_HALF_SIDE_METRES: f64 = 1.0;

/// Features per page. Landfill sites and erosion zones are small, and a
/// point or 250 m box matches a handful.
const PAGE_SIZE: u64 = 25;

/// The most pages read for one point. Past this the answer is an error
/// rather than a guess from a partial read.
const MAX_PAGES: u64 = 4;

/// The most reservoirs read for one point. Over 100 reservoirs flooding one
/// place is not credible: it means the filter was ignored.
const MAX_RESERVOIRS: u64 = 100;

/// An OGC API Features collection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Collection {
    /// The dataset's id on the platform.
    pub dataset: &'static str,
    /// The collection id, for cache keys and errors.
    pub id: &'static str,
}

pub(super) const LANDFILL: Collection = Collection {
    dataset: "7a955570-d465-11e4-a37c-f0def148f590",
    id: "Historic_Landfill_Sites",
};

/// The NCERM 2024 dataset, whose 14 collections hold one polygon layer per
/// scenario, epoch and climate allowance.
const NCERM_DATASET: &str = "9fede91f-5acd-4fd2-9bd8-98153fa3c2ff";

/// The collection for a scenario and epoch at present-day sea level (the
/// `0CC` collections).
pub(super) const fn erosion_collection(scenario: Scenario, epoch: Epoch) -> Collection {
    let id = match (scenario, epoch) {
        (Scenario::Plan, Epoch::By2055) => "NCERM_SMP_2055_0CC",
        (Scenario::Plan, Epoch::By2105) => "NCERM_SMP_2105_0CC",
        (Scenario::NoIntervention, Epoch::By2055) => "NCERM_NFI_2055_0CC",
        (Scenario::NoIntervention, Epoch::By2105) => "NCERM_NFI_2105_0CC",
    };
    Collection {
        dataset: NCERM_DATASET,
        id,
    }
}

/// Reservoir Flood Extents, Wet Day (National): the larger of the two
/// extents, for failure while the rivers are already in flood.
const RESERVOIR_DATASET: &str = "d81646cf-37e5-4e71-bbcf-b7d5b9ca3a1c";
pub(super) const RESERVOIR_TYPE: &str = "Reservoir_Flood_Extents_Wet_Day";
/// The WFS cache-key id, which stands in for a collection id.
pub(super) const RESERVOIR_ID: &str = RESERVOIR_TYPE;

/// The client for one upstream service. Each has its own
/// [`UpstreamClient`], so its own circuit breaker.
#[derive(Debug, Clone)]
pub(super) struct EaClient {
    http: UpstreamClient,
    base: String,
}

impl EaClient {
    pub fn new(config: &UpstreamConfig, base_url: Option<&Url>) -> Result<Self, BuildError> {
        let policy = SourcePolicy {
            // Point queries answer in 0.1–2 s.
            timeout: Duration::from_secs(5),
            ..SourcePolicy::default()
        };
        Ok(Self {
            http: UpstreamClient::new(SourceId::EaEnvironment, policy, config)?,
            base: base_url
                .map_or(DEFAULT_BASE_URL, Url::as_str)
                .trim_end_matches('/')
                .to_owned(),
        })
    }

    pub fn breaker_state(&self) -> undercroft_upstream::BreakerState {
        self.http.breaker_state()
    }

    fn items_url(&self, collection: Collection) -> String {
        format!(
            "{}/geoservices/datasets/{}/ogc/features/v1/collections/{}/items",
            self.base, collection.dataset, collection.id
        )
    }

    /// The historic landfill sites within [`LANDFILL_RADIUS_METRES`] of
    /// `point`, nearest first.
    pub async fn landfill(
        &self,
        point: Point<f64>,
        deadline: Instant,
    ) -> Result<Vec<LandfillSite>, UpstreamError> {
        let features = self
            .features(LANDFILL, point, LANDFILL_RADIUS_METRES, deadline)
            .await?;
        let refs: Vec<&Feature> = features.iter().collect();
        let mut sites: Vec<LandfillSite> = within(&refs, point, LANDFILL_RADIUS_METRES)
            .map_err(UpstreamError::decode)?
            .into_iter()
            .map(|n| LandfillSite::read(n.properties, n.distance_metres))
            .collect();
        sites.sort_by(|a, b| a.distance_metres.total_cmp(&b.distance_metres));
        Ok(sites)
    }

    /// The erosion zones of one scenario and epoch that contain `point`.
    pub async fn erosion(
        &self,
        scenario: Scenario,
        epoch: Epoch,
        point: Point<f64>,
        deadline: Instant,
    ) -> Result<Vec<ErosionZone>, UpstreamError> {
        let collection = erosion_collection(scenario, epoch);
        let features = self
            .features(collection, point, POINT_HALF_SIDE_METRES, deadline)
            .await?;
        let refs: Vec<&Feature> = features.iter().collect();
        Ok(within(&refs, point, 0.0)
            .map_err(UpstreamError::decode)?
            .into_iter()
            .map(|n| erosion_zone(n.properties, scenario, epoch))
            .collect())
    }

    /// Every distinct feature whose envelope meets the box of `half_side`
    /// metres around `point`, read page by page.
    ///
    /// Asks for CRS84 explicitly and refuses a response that says it is in
    /// anything else. A feature sent twice (a server that ignores
    /// `startIndex`) is read once, and when the server gives `numberMatched`
    /// the distinct features read must add up to it: a short or repeated read
    /// is an error, never a partial answer. A site on page two that is closer
    /// (or a zone that is worse) than any on page one must never be missed.
    async fn features(
        &self,
        collection: Collection,
        point: Point<f64>,
        half_side: f64,
        deadline: Instant,
    ) -> Result<Vec<Feature>, UpstreamError> {
        let id = collection.id;
        let url = self.items_url(collection);
        let bbox = point_bbox(point, half_side)
            .map_err(UpstreamError::decode)?
            .to_query_value();
        let limit = PAGE_SIZE.to_string();
        let mut read: Vec<Feature> = Vec::new();
        let mut ids = HashSet::new();
        // Features sent, duplicates included: where the next page starts.
        let mut sent: u64 = 0;
        // The count the first page gave, which every later page must repeat.
        let mut announced: Option<u64> = None;
        for _ in 0..MAX_PAGES {
            let start_index = sent.to_string();
            let response = self
                .http
                .get(&url)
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
            sent += page.features.len() as u64;
            let next_link = page.has_next_link();
            let matched = page.number_matched;
            let before = read.len();
            for feature in page.features {
                if feature.key().is_none_or(|key| ids.insert(key)) {
                    read.push(feature);
                }
            }
            let distinct = read.len() as u64;
            let has_next = next_link || matched.is_some_and(|matched| distinct < matched);
            if !has_next {
                if let Some(matched) = announced
                    && matched != distinct
                {
                    return Err(UpstreamError::decode(format!(
                        "{id} said it matched {matched} features but sent {distinct} distinct ones"
                    )));
                }
                return Ok(read);
            }
            if read.len() == before {
                return Err(UpstreamError::decode(format!(
                    "{id} announced more features but its page at startIndex {start_index} \
                     had none that were new"
                )));
            }
        }
        Err(UpstreamError::decode(format!(
            "{id} matched more than {} features around one point",
            read.len()
        )))
    }

    /// The reservoirs whose wet-day flood extent contains `point`, asked of
    /// the WFS with the geometry left out.
    ///
    /// The upstream does the containment test (the point is sent as
    /// longitude then latitude, `SRID=4326`: latitude first matches nothing,
    /// which would read as "no reservoir"). The answer must say how many it
    /// matched and that must be how many it sent: a cut-off or garbled answer
    /// is an error, never "none".
    pub async fn reservoirs(
        &self,
        point: Point<f64>,
        deadline: Instant,
    ) -> Result<Vec<Reservoir>, UpstreamError> {
        let url = format!("{}/geoservices/datasets/{RESERVOIR_DATASET}/wfs", self.base);
        let filter = format!(
            "INTERSECTS(shape,SRID=4326;POINT({} {}))",
            point.x(),
            point.y()
        );
        let count = (MAX_RESERVOIRS + 1).to_string();
        let response = self
            .http
            .get(&url)
            .query(&[
                ("service", "WFS"),
                ("version", "2.0.0"),
                ("request", "GetFeature"),
                ("typeNames", RESERVOIR_TYPE),
                ("outputFormat", "application/json"),
                (
                    "propertyName",
                    "reservoir,llfa_name,undertaker,risk_designation",
                ),
                ("count", count.as_str()),
                ("cql_filter", filter.as_str()),
            ])
            .header(ACCEPT, HeaderValue::from_static("application/json"))
            .send(deadline)
            .await?
            .error_for_status()?;
        let answer: WfsAnswer = response.json()?;
        let sent = answer.features.len() as u64;
        if answer.number_matched != sent {
            return Err(UpstreamError::decode(format!(
                "{RESERVOIR_TYPE} said it matched {} reservoirs but sent {sent}",
                answer.number_matched
            )));
        }
        if sent > MAX_RESERVOIRS {
            return Err(UpstreamError::decode(format!(
                "{RESERVOIR_TYPE} matched more than {MAX_RESERVOIRS} reservoirs at one point"
            )));
        }
        let mut reservoirs: Vec<Reservoir> = answer
            .features
            .iter()
            .map(|f| reservoir(f.properties.as_ref()))
            .collect();
        reservoirs.sort_by(|a, b| a.name.cmp(&b.name));
        reservoirs.dedup();
        Ok(reservoirs)
    }
}

/// A `Content-Crs` header, when the server sends one, must name CRS84.
/// (Recorded fixtures do not keep the header, so its absence is accepted;
/// the features' positions are checked in `within` either way.)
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
