//! The WCS requests for the road and rail noise rasters.
//!
//! One `GetCoverage` per mode returns the raster's cells for a small window
//! around the point as GML (see [`model`](super::model)). WCS rather than
//! WMS `GetFeatureInfo` because `GetFeatureInfo` answers for one pixel, so
//! looking at a postcode's neighbourhood would cost a request per sample,
//! against an upstream that turns clients away at a few requests a second.
//!
//! Nothing here turns a failure into a level: anything but a 200 grid, or the
//! service's own "empty intersection" (the point is outside the raster), is
//! an error.

use std::time::Duration;

use undercroft_core::SourceId;
use undercroft_upstream::{
    BuildError, Instant, RateLimit, SourcePolicy, UpstreamClient, UpstreamConfig, UpstreamError,
    Url,
};

use super::model::{Grid, Outcome};

/// The Defra Data Services Platform.
pub const DEFAULT_BASE_URL: &str = "https://environment.data.gov.uk";

/// Half a cell's side, in metres. The service returns the cells whose
/// *centres* lie in the window asked for, so the window is widened by this to
/// get every cell that overlaps the area wanted.
const HALF_CELL_METRES: f64 = 5.0;

/// The upstream turns clients away (429, with an HTML page) at about three
/// requests a second. Each mode has its own client and so its own bucket, and
/// both are the same host: one request a second each (a burst of two) keeps
/// the two together at two a second, burst four, under that. Answers are
/// cached for months.
const RATE_LIMIT: RateLimit = RateLimit::per_second(1).with_burst(2);

/// Road or rail: each is its own dataset and service.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Mode {
    Road,
    Rail,
}

impl Mode {
    pub const ALL: [Self; 2] = [Self::Road, Self::Rail];

    pub const fn label(self) -> &'static str {
        match self {
            Self::Road => "road",
            Self::Rail => "rail",
        }
    }

    /// The service's path under the base URL.
    ///
    /// Rail's "All metrics" dataset is published under the shared
    /// `noise-data` service, not one named for the dataset as road's is.
    const fn path(self) -> &'static str {
        match self {
            Self::Road => "/spatialdata/road-noise-all-metrics-england-round-4/wcs",
            Self::Rail => "/spatialdata/noise-data/wcs",
        }
    }

    /// The Lden layer for all sources: every public road, or every railway,
    /// not only the "major" ones (`_Maj`).
    const fn coverage_id(self) -> &'static str {
        match self {
            Self::Road => {
                "562c9d56-7c2d-4d42-83bb-578d6e97a517__Road_Noise_Lden_England_Round_4_All"
            }
            Self::Rail => {
                "3fb3c2d7-292c-4e0a-bd5b-d8e4e1fe2947__Rail_Noise_Lden_England_Round_4_All"
            }
        }
    }

    /// Where the dataset's metadata is.
    pub const fn dataset_url(self) -> &'static str {
        match self {
            Self::Road => {
                "https://environment.data.gov.uk/dataset/562c9d56-7c2d-4d42-83bb-578d6e97a517"
            }
            Self::Rail => {
                "https://environment.data.gov.uk/dataset/3fb3c2d7-292c-4e0a-bd5b-d8e4e1fe2947"
            }
        }
    }
}

/// The client for one mode's service: its own [`UpstreamClient`], so its own
/// circuit breaker and rate limit.
#[derive(Debug, Clone)]
pub(super) struct NoiseClient {
    http: UpstreamClient,
    base: String,
}

impl NoiseClient {
    pub fn new(config: &UpstreamConfig, base_url: Option<&Url>) -> Result<Self, BuildError> {
        let policy = SourcePolicy {
            // Windows of a few hundred cells answer in 0.2–1 s.
            timeout: Duration::from_secs(5),
            rate_limit: Some(RATE_LIMIT),
            ..SourcePolicy::default()
        };
        Ok(Self {
            http: UpstreamClient::new(SourceId::DefraNoise, policy, config)?,
            base: base_url
                .map_or(DEFAULT_BASE_URL, Url::as_str)
                .trim_end_matches('/')
                .to_owned(),
        })
    }

    pub fn breaker_state(&self) -> undercroft_upstream::BreakerState {
        self.http.breaker_state()
    }

    /// What the raster says within `reach` metres of the point (British
    /// National Grid metres).
    pub async fn read(
        &self,
        mode: Mode,
        easting: f64,
        northing: f64,
        reach: f64,
        deadline: Instant,
    ) -> Result<Outcome, UpstreamError> {
        let wide = reach + HALF_CELL_METRES;
        // Whole metres, outwards, so the window never shrinks.
        let window = |centre: f64| ((centre - wide).floor(), (centre + wide).ceil());
        let (east_window, north_window) = (window(easting), window(northing));
        let east = format!("E({},{})", east_window.0, east_window.1);
        let north = format!("N({},{})", north_window.0, north_window.1);
        let response = self
            .http
            .get(format!("{}{}", self.base, mode.path()))
            .query(&[
                ("service", "WCS"),
                ("version", "2.0.1"),
                ("request", "GetCoverage"),
                ("coverageId", mode.coverage_id()),
                ("subset", east.as_str()),
                ("subset", north.as_str()),
                ("format", "application/gml+xml"),
            ])
            .send(deadline)
            .await?;
        let status = response.status();
        if status.as_u16() == 404 && is_empty_intersection(response.text().unwrap_or_default()) {
            // The window is wholly outside the raster: no answer for here,
            // which is not the same as no noise.
            return Ok(Outcome::NoCoverage);
        }
        // Errors and throttling pages can come as a 200; only a grid is read.
        if status.as_u16() != 200 {
            return Err(UpstreamError::Status { status });
        }
        let grid = Grid::parse(response.text()?).map_err(UpstreamError::decode)?;
        // A grid that stops short of the window asked for is not the point's
        // neighbourhood: a loud cell beyond its edge was never looked at.
        grid.check_covers(east_window, north_window)
            .map_err(UpstreamError::decode)?;
        Ok(grid.sample(easting, northing, reach))
    }
}

fn is_empty_intersection(body: &str) -> bool {
    // Other subsetting errors are the request's fault, not a gap in the map.
    body.contains("ExceptionReport")
        && body.contains("exceptionCode=\"InvalidSubsetting\"")
        && body.contains("Empty intersection")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_services_own_empty_intersection_counts_as_no_coverage() {
        assert!(is_empty_intersection(include_str!(
            "../../tests/noise/empty-intersection.xml"
        )));
        assert!(!is_empty_intersection(include_str!(
            "../../tests/noise/no-such-coverage.xml"
        )));
        assert!(!is_empty_intersection("<html>Not found</html>"));
        // Another subsetting complaint is the request's fault, and must not
        // be taken for a gap in the map (and cached as one for months).
        let other = include_str!("../../tests/noise/empty-intersection.xml")
            .replace("Empty intersection", "Bad subset");
        assert!(!is_empty_intersection(&other));
    }
}
