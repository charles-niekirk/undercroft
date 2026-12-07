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
use time::OffsetDateTime;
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
use model::Response;
pub use model::{Designation, Findings};

/// How long answers are kept. Designations change rarely; councils and
/// Historic England publish updates every few weeks.
pub const TTL: Duration = Duration::from_hours(7 * 24);

/// How long the three queries may take together.
pub const TIMEOUT: Duration = Duration::from_secs(5);

const OGL: &str = "https://www.nationalarchives.gov.uk/doc/open-government-licence/version/3/";

/// The planning.data.gov.uk source.
#[derive(Debug, Clone)]
pub struct PlanningData {
    client: PlanningClient,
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
        })
    }

    /// One query, read through the cache and reduced around `point`.
    async fn query(
        &self,
        fx: &Fetcher,
        key: String,
        filter: OwnedFilter,
        datasets: &'static [&'static str],
        point: Point<f64>,
    ) -> Result<Vec<Designation>, SourceError> {
        let client = self.client.clone();
        fx.cached(&key, move |deadline| async move {
            let response = client
                .entities(filter.as_filter(), datasets, deadline)
                .await?;
            // Measuring and simplifying large boundaries takes tens of
            // milliseconds of CPU, which must not stall the async workers.
            let designations =
                tokio::task::spawn_blocking(move || reduce(response, datasets, point))
                    .await
                    .map_err(|error| SourceError::Panicked(error.to_string().into()))?;
            Ok(Fetched::new(designations))
        })
        .await
    }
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

/// Reduces a response to what is cached. Entities of datasets that were not
/// asked for are dropped: they would mean planning.data ignored a filter.
fn reduce(response: Response, datasets: &[&str], point: Point<f64>) -> Vec<Designation> {
    let returned = response.entities.len();
    if let Some(count) = response.count
        && count > u64::try_from(returned).unwrap_or(u64::MAX)
    {
        // Not reachable with the radii used (500 entities within 30 m, or
        // 500 brownfield sites within 250 m), but say so if it ever is.
        tracing::warn!(
            count,
            returned,
            limit = MAX_LIMIT,
            "planning.data matched more entities than it returned"
        );
    }
    response
        .entities
        .into_iter()
        .filter(|entity| {
            let asked = datasets.contains(&entity.dataset.as_str());
            if !asked {
                tracing::warn!(
                    entity = entity.entity,
                    dataset = %entity.dataset,
                    "planning.data returned a dataset that was not asked for"
                );
            }
            asked
        })
        .map(|entity| Designation::reduce(entity, point))
        .collect()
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
        TTL
    }

    fn timeout(&self) -> Duration {
        TIMEOUT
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
        let near_wkt = buffer(point, NEARBY_RADIUS_METRES)?;
        let brownfield_wkt = buffer(point, BROWNFIELD_NEARBY_METRES)?;

        let (areas, nearby, brownfield) = tokio::try_join!(
            self.query(
                fx,
                format!("v1/areas/{latitude},{longitude}"),
                OwnedFilter::Containing {
                    latitude: latitude.clone(),
                    longitude: longitude.clone(),
                },
                &AREA_DATASETS,
                point,
            ),
            self.query(
                fx,
                format!("v1/near/{NEARBY_RADIUS_METRES}/{latitude},{longitude}"),
                OwnedFilter::Intersecting { wkt: near_wkt },
                &NEARBY_DATASETS,
                point,
            ),
            self.query(
                fx,
                format!("v1/brownfield/{BROWNFIELD_NEARBY_METRES}/{latitude},{longitude}"),
                OwnedFilter::Intersecting {
                    wkt: brownfield_wkt
                },
                &[BROWNFIELD_DATASET],
                point,
            ),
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
