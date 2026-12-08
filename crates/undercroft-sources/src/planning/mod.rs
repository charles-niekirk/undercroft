//! planning.data.gov.uk: planning designations at and near the property
//! (England only).
//!
//! Three `entity.json` queries run in parallel, each cached on its own:
//!
//! 1. **Areas:** the point itself (`latitude`, `longitude`) against the area
//!    datasets ([`classify::AREA_DATASETS`]): Article 4, conservation area,
//!    green belt, World Heritage Site and its buffer zone, tree preservation
//!    order, scheduled monument, park and garden, National Landscape, SSSI and
//!    ancient woodland.
//! 2. **Near:** a buffer polygon of about 30 m (`geometry`,
//!    `geometry_relation=intersects`) against listed buildings, their
//!    outlines and Heritage at Risk. Listed buildings are points, so a point
//!    query never finds them.
//! 3. **Brownfield:** a 250 m buffer against brownfield land. It is separate
//!    from the near query because 250 m of a city centre holds hundreds of
//!    listed buildings, which would crowd out the ones that matter.
//!
//! Every response is reduced before it is cached (see [`Designation`]): the
//! distance to each entity is measured on its full geometry, and only a
//! simplified outline is kept. If any query fails the source fails as a
//! whole, so a missing listed-building check can never read as "not listed".

mod classify;
mod client;
mod model;

use std::time::Duration;

use geo::Point;
use time::{Date, OffsetDateTime};
use undercroft_cache::Fetched;
use undercroft_core::{Attribution, CatchCard, Category, Country, SourceId};
use undercroft_engine::{
    Fetcher, ReportContext, Retrieval, Source, SourceError, StandIn, coverage,
};
use undercroft_geo::buffer::{DEFAULT_VERTICES, circle_buffer_wkt, covering_radius_metres};
use undercroft_upstream::{BuildError, UpstreamConfig, UpstreamError};

use classify::{
    AREA_DATASETS, BROWNFIELD_DATASET, NEARBY_DATASETS, NEARBY_RADIUS_METRES, stand_in_source,
};
pub use classify::{
    BROWNFIELD_NEARBY_METRES, CONTAINMENT_TOLERANCE_METRES, HERITAGE_AT_RISK_METRES,
    LISTED_NEARBY_METRES, LISTED_ON_SITE_METRES, MAIN, POSTCODE_CAVEAT,
};
pub use client::DEFAULT_BASE_URL;
use client::{Filter, MAX_LIMIT, PlanningClient};
pub use model::{Designation, Findings};
use model::{FIELDS, Response};

/// How long answers are kept. Designations change rarely; councils and
/// Historic England publish updates every few weeks.
pub const TTL: Duration = Duration::from_hours(7 * 24);

/// How long the three queries may take together.
pub const TIMEOUT: Duration = Duration::from_secs(5);

const OGL: &str = "https://www.nationalarchives.gov.uk/doc/open-government-licence/version/3/";

/// How far beyond a query's reach a returned entity may lie before the
/// response is taken to be unfiltered. Real boundary disagreements are
/// centimetres; an entity this far out means planning.data did not apply the
/// location filter (as it silently ignores `point=`).
pub const FILTER_IGNORED_SLACK_METRES: f64 = 50.0;

/// The planning.data.gov.uk source.
#[derive(Debug, Clone)]
pub struct PlanningData {
    client: PlanningClient,
    ttl: Duration,
}

impl PlanningData {
    /// Calls the public service, through the transport `config` picks.
    pub fn new(config: &UpstreamConfig) -> Result<Self, BuildError> {
        Self::with_base_url(config, DEFAULT_BASE_URL)
    }

    /// Calls planning.data at `base_url` instead, e.g. a test server.
    pub fn with_base_url(config: &UpstreamConfig, base_url: &str) -> Result<Self, BuildError> {
        Ok(Self {
            client: PlanningClient::new(config, base_url)?,
            ttl: TTL,
        })
    }

    /// Keeps answers for `ttl` instead of [`TTL`] (the cache's own ceilings
    /// still apply). For tests that need answers to expire.
    #[must_use]
    pub fn with_ttl(mut self, ttl: Duration) -> Self {
        self.ttl = ttl;
        self
    }

    /// One query, read through the cache and reduced around `point`.
    async fn query(
        &self,
        fx: &Fetcher,
        point: Point<f64>,
        coordinates: &str,
        query: Query,
    ) -> Result<Vec<Designation>, SourceError> {
        let client = self.client.clone();
        let key = query.cache_key(coordinates);
        fx.cached(&key, move |deadline| async move {
            let response = client
                .entities(query.filter.as_filter(), query.datasets, deadline)
                .await?;
            // Measuring and simplifying large boundaries takes tens of
            // milliseconds of CPU, which must not stall the async workers.
            let (designations, entered) = tokio::task::spawn_blocking(move || {
                reduce(response, query.datasets, point, query.reach_metres)
            })
            .await
            .map_err(|error| SourceError::Panicked(error.to_string().into()))??;
            let fetched = Fetched::new(designations);
            Ok(match entered {
                Some(date) => fetched.with_data_as_of(date),
                None => fetched,
            })
        })
        .await
    }
}

/// One of the three requests.
struct Query {
    /// Names the query in its cache key.
    name: &'static str,
    filter: OwnedFilter,
    datasets: &'static [&'static str],
    /// The farthest a matching entity can be from the point: the containment
    /// tolerance, or the buffer's covering radius.
    reach_metres: f64,
}

impl Query {
    /// `v1/<name>/<hash of the request's shape>/<lat>,<lon>`. The hash covers
    /// the datasets, the fields and the reach, so changing any of them can
    /// never serve an entry fetched without the change. Bump `v1` when
    /// [`Designation`] changes shape.
    fn cache_key(&self, coordinates: &str) -> String {
        let shape = format!(
            "{}|{}|{}",
            self.datasets.join(","),
            FIELDS.join(","),
            self.reach_metres
        );
        format!(
            "v1/{}/{:016x}/{coordinates}",
            self.name,
            fnv1a(shape.as_bytes())
        )
    }
}

/// FNV-1a, 64-bit: a stable hash (unlike `DefaultHasher`) for cache keys that
/// outlive the process in the L2 cache.
fn fnv1a(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf2_9ce4_8422_2325, |hash, &byte| {
        (hash ^ u64::from(byte)).wrapping_mul(0x0000_0100_0000_01b3)
    })
}

/// A [`Filter`] that owns its text, so it can move into a cached fetch.
enum OwnedFilter {
    Containing { latitude: String, longitude: String },
    Intersecting { wkt: String },
}

impl OwnedFilter {
    fn as_filter(&self) -> Filter<'_> {
        match self {
            Self::Containing {
                latitude,
                longitude,
            } => Filter::Containing {
                latitude,
                longitude,
            },
            Self::Intersecting { wkt } => Filter::Intersecting { wkt },
        }
    }
}

/// Reduces a response to what is cached, with the newest `entry-date` among
/// its entities.
///
/// A response that cannot be the whole, filtered answer is an error, never a
/// shorter list: classification measures distances itself, so a truncated or
/// unfiltered list (the first 500 listed buildings in England, say) would
/// otherwise read as "nothing nearby". That covers a response that matched
/// more than it returned, one with a dataset that was not asked for, and one
/// with an entity well beyond the query's reach.
fn reduce(
    response: Response,
    datasets: &[&str],
    point: Point<f64>,
    reach_metres: f64,
) -> Result<(Vec<Designation>, Option<Date>), UpstreamError> {
    let returned = response.entities.len();
    let limit = usize::try_from(MAX_LIMIT).unwrap_or(usize::MAX);
    let truncated = match response.count {
        Some(count) => count > u64::try_from(returned).unwrap_or(u64::MAX),
        // Without a count, a full page may have been cut short.
        None => returned >= limit,
    };
    if truncated || response.count_is_capped == Some(true) {
        return Err(UpstreamError::decode(format!(
            "planning.data matched {} entities but returned {returned}{}",
            response
                .count
                .map_or_else(|| "an unknown number of".to_owned(), |c| c.to_string()),
            if response.count_is_capped == Some(true) {
                " (count capped)"
            } else {
                ""
            },
        )));
    }

    let mut entered: Option<Date> = None;
    let mut designations = Vec::with_capacity(returned);
    for entity in response.entities {
        if !datasets.contains(&entity.dataset.as_str()) {
            return Err(UpstreamError::decode(format!(
                "planning.data returned entity {} of dataset `{}`, which was not asked for",
                entity.entity, entity.dataset
            )));
        }
        if let Some(date) = entity.entry_date() {
            entered = entered.max(Some(date));
        }
        let designation = Designation::reduce(entity, point);
        if let Some(metres) = designation.distance_metres
            && metres > reach_metres + FILTER_IGNORED_SLACK_METRES
        {
            return Err(UpstreamError::decode(format!(
                "planning.data returned entity {} ({}) {metres:.0} m from the point, beyond \
                 the query's {reach_metres:.0} m reach; the location filter was not applied",
                designation.entity, designation.dataset
            )));
        }
        designations.push(designation);
    }
    Ok((designations, entered))
}

/// A buffer polygon's WKT that covers the whole circle of `radius_metres`.
fn buffer(point: Point<f64>, radius_metres: f64) -> Result<String, SourceError> {
    circle_buffer_wkt(
        point,
        covering_radius_metres(radius_metres, DEFAULT_VERTICES),
        DEFAULT_VERTICES,
    )
    // Only a point outside WGS84's range gets here, which the geocoder never
    // produces; it is no request planning.data could answer.
    .map_err(|error| UpstreamError::decode(error).into())
}

impl Source for PlanningData {
    type Payload = Findings;

    fn id(&self) -> SourceId {
        SourceId::PlanningData
    }

    fn jurisdictions(&self) -> &'static [Country] {
        coverage::ENGLAND
    }

    fn ttl(&self) -> Duration {
        self.ttl
    }

    fn timeout(&self) -> Duration {
        TIMEOUT
    }

    fn breakers(&self) -> Vec<undercroft_upstream::BreakerState> {
        vec![self.client.breaker_state()]
    }

    fn stand_in(&self) -> StandIn {
        StandIn::new(
            MAIN,
            Category::RenovationRestrictions,
            "Planning constraints",
            stand_in_source(),
        )
    }

    fn attributions(&self) -> Vec<Attribution> {
        attributions(OffsetDateTime::now_utc().year())
    }

    async fn fetch(&self, ctx: &ReportContext, fx: &Fetcher) -> Result<Findings, SourceError> {
        // Six decimal places (about 0.1 m) in both the request and its key.
        let latitude = format!("{:.6}", ctx.coordinates.wgs84.latitude);
        let longitude = format!("{:.6}", ctx.coordinates.wgs84.longitude);
        let point = Point::new(
            ctx.coordinates.wgs84.longitude,
            ctx.coordinates.wgs84.latitude,
        );
        let coordinates = format!("{latitude},{longitude}");
        let areas = Query {
            name: "areas",
            filter: OwnedFilter::Containing {
                latitude,
                longitude,
            },
            datasets: &AREA_DATASETS,
            reach_metres: CONTAINMENT_TOLERANCE_METRES,
        };
        let near = Query {
            name: "near",
            filter: OwnedFilter::Intersecting {
                wkt: buffer(point, NEARBY_RADIUS_METRES)?,
            },
            datasets: &NEARBY_DATASETS,
            reach_metres: covering_radius_metres(NEARBY_RADIUS_METRES, DEFAULT_VERTICES),
        };
        let wide = Query {
            name: "brownfield",
            filter: OwnedFilter::Intersecting {
                wkt: buffer(point, BROWNFIELD_NEARBY_METRES)?,
            },
            datasets: &[BROWNFIELD_DATASET],
            reach_metres: covering_radius_metres(BROWNFIELD_NEARBY_METRES, DEFAULT_VERTICES),
        };

        let (areas, nearby, brownfield) = tokio::try_join!(
            self.query(fx, point, &coordinates, areas),
            self.query(fx, point, &coordinates, near),
            self.query(fx, point, &coordinates, wide),
        )?;
        Ok(Findings {
            areas,
            nearby,
            brownfield,
        })
    }

    fn classify(
        &self,
        ctx: &ReportContext,
        findings: Findings,
        retrieval: &Retrieval,
    ) -> Vec<CatchCard> {
        classify::classify(ctx, &findings, retrieval, OffsetDateTime::now_utc().date())
    }
}

/// What the datasets' publishers ask for, as planning.data lists them for
/// each dataset (`attribution-text`). Historic England's asks for the date
/// the data was obtained, which each card's `retrieved_at` gives.
fn attributions(year: i32) -> Vec<Attribution> {
    let text = |text: String| Attribution {
        text,
        url: Some(OGL.to_owned()),
    };
    vec![
        text(
            "Contains public sector information from planning.data.gov.uk licensed under the \
             Open Government Licence v3.0."
                .to_owned(),
        ),
        text(format!(
            "© Historic England {year}. Contains Ordnance Survey data © Crown copyright and \
             database right {year}. The most publicly available up to date Historic England \
             GIS Data can be obtained from https://historicengland.org.uk."
        )),
        text(format!(
            "© Natural England copyright. Contains Ordnance Survey data © Crown copyright and \
             database right {year}."
        )),
        Attribution {
            text: format!(
                "Contains Ordnance Survey data © Crown copyright and database right {year}."
            ),
            url: Some("http://os.uk/opendata/licence".to_owned()),
        },
    ]
}

#[cfg(test)]
#[allow(clippy::unreadable_literal)]
mod tests {
    use super::*;

    fn response(json: &str) -> Response {
        serde_json::from_str(json).unwrap()
    }

    fn bath() -> Point<f64> {
        Point::new(-2.357863, 51.38115)
    }

    #[test]
    fn fnv1a_is_the_standard_hash() {
        // Published FNV-1a 64 test vectors.
        assert_eq!(fnv1a(b""), 0xcbf2_9ce4_8422_2325);
        assert_eq!(fnv1a(b"a"), 0xaf63_dc4c_8601_ec8c);
    }

    #[test]
    fn cache_keys_change_with_the_request_shape() {
        let query = |datasets: &'static [&'static str], reach_metres| Query {
            name: "near",
            filter: OwnedFilter::Intersecting { wkt: String::new() },
            datasets,
            reach_metres,
        };
        let key = query(&NEARBY_DATASETS, 30.3).cache_key("51.381150,-2.357863");
        assert!(key.starts_with("v1/near/"), "{key}");
        assert!(key.ends_with("/51.381150,-2.357863"), "{key}");
        assert_eq!(
            key,
            query(&NEARBY_DATASETS, 30.3).cache_key("51.381150,-2.357863")
        );
        assert_ne!(
            key,
            query(&["listed-building"], 30.3).cache_key("51.381150,-2.357863")
        );
        assert_ne!(
            key,
            query(&NEARBY_DATASETS, 40.0).cache_key("51.381150,-2.357863")
        );
    }

    #[test]
    fn a_complete_response_is_reduced_and_dated() {
        let (designations, entered) = reduce(
            response(
                r#"{"entities":[
                    {"entity":1,"dataset":"listed-building","entry-date":"2010-10-15",
                     "point":"POINT (-2.358108 51.381266)"},
                    {"entity":2,"dataset":"listed-building","entry-date":"2024-01-02",
                     "point":"POINT (-2.357863 51.381177)"}],
                   "count":2,"count_is_capped":false}"#,
            ),
            &NEARBY_DATASETS,
            bath(),
            30.3,
        )
        .unwrap();
        assert_eq!(designations.len(), 2);
        assert_eq!(entered, Some(time::macros::date!(2024 - 01 - 02)));
    }

    #[test]
    fn an_entity_just_beyond_reach_is_kept_for_the_classifier() {
        // About 60 m away against a 30 m reach: within the slack, so a
        // disagreement about a boundary rather than a missing filter.
        let (designations, _) = reduce(
            response(
                r#"{"entities":[{"entity":1,"dataset":"listed-building",
                    "point":"POINT (-2.357863 51.38169)"}],"count":1}"#,
            ),
            &NEARBY_DATASETS,
            bath(),
            30.3,
        )
        .unwrap();
        assert_eq!(designations.len(), 1);
    }

    #[test]
    fn incomplete_or_unfiltered_responses_are_errors() {
        for (why, json) in [
            ("count above returned", r#"{"entities":[],"count":3}"#),
            (
                "capped count",
                r#"{"entities":[],"count":0,"count_is_capped":true}"#,
            ),
            (
                "unasked dataset",
                r#"{"entities":[{"entity":1,"dataset":"border"}],"count":1}"#,
            ),
            (
                "far entity",
                r#"{"entities":[{"entity":1,"dataset":"listed-building",
                    "point":"POINT (-1.6178 54.9783)"}],"count":1}"#,
            ),
        ] {
            let result = reduce(response(json), &NEARBY_DATASETS, bath(), 30.3);
            assert!(
                matches!(result, Err(UpstreamError::Decode(_))),
                "{why}: {result:?}"
            );
        }
    }
}
