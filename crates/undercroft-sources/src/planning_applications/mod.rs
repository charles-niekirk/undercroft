//! Nearby planning applications, from PlanIt and the London Planning Datahub.
//!
//! Both are opt-in (`UNDERCROFT_ENABLE_PLANIT`,
//! `UNDERCROFT_ENABLE_LONDON_DATAHUB`), because neither publishes licence
//! terms: with neither on the source is `NOT_CONFIGURED`, and startup is not
//! affected. PlanIt covers councils across the UK by reading their websites;
//! the Datahub is the Greater London Authority's feed from the London
//! boroughs and is asked only about properties in London. One card is made
//! from what both hold, each application counted once by its council's
//! reference.
//!
//! A report asks each upstream once for the nearest applications within
//! 500 m, and again, for major developments within 250 m, only if the first
//! answer was cut off before reaching that far (a dense town centre).
//! Each read is cached for a day under the property's point, rounded to about
//! 10 m, which PlanIt's one-request-a-minute limit needs: see [`planit`].
//!
//! The two reads are cached separately, because PlanIt cannot be asked twice
//! in a minute. On a cold report in a dense town centre the nearest page is
//! read, and the follow-up for major developments is refused by the pacing
//! at once: the card says so, is not kept, and the next report, a minute on,
//! takes the nearest page from the cache and spends its one request on the
//! major developments.
//!
//! If one upstream fails and the other answers, the card shows what was
//! found, with a caveat, and is never `CLEAR`.

mod classify;
mod datahub;
mod model;
mod planit;

use std::time::Duration;

use geo::Point;
use std::future::Future;
use time::Date;
use undercroft_cache::Fetched;
use undercroft_core::{Attribution, CatchCard, Category, Country, SourceId};
use undercroft_engine::{
    Fetcher, ReportContext, Requirements, Retrieval, Source, SourceError, StandIn, coverage,
};

use undercroft_upstream::{BuildError, Instant, RateLimit, UpstreamConfig, UpstreamError};

pub use classify::{
    APPLICATIONS, Findings, LICENCE, LIST_METRES, LISTED, MAJOR_METRES, Majors, Part, Read,
    SLACK_METRES, coverage_caveat,
};
pub use datahub::{DEFAULT_BASE_URL as DATAHUB_BASE_URL, DatahubClient};
pub use model::{Application, DESCRIPTION_LIMIT, Page, Size, Status};
pub use planit::{
    DEFAULT_BASE_URL as PLANIT_BASE_URL, DEFAULT_RATE_LIMIT as PLANIT_RATE_LIMIT, PAGE_SIZE,
    PlanitClient, RECENT_DAYS,
};

use crate::SourcesConfig;

/// How long a read is kept. PlanIt re-scrapes councils daily at most.
pub const TTL: Duration = Duration::from_hours(24);

/// The pace of requests to a mock server given in
/// [`Overrides`](crate::Overrides), where PlanIt's own limit has no meaning.
const MOCK_RATE_LIMIT: RateLimit = RateLimit::per_second(100_000);

/// The 33 local planning authorities the Datahub is fed by: the 32 London
/// boroughs and the City of London, as the geocoder names their districts,
/// lowercase.
const LONDON_AUTHORITIES: [&str; 33] = [
    "barking and dagenham",
    "barnet",
    "bexley",
    "brent",
    "bromley",
    "camden",
    "city of london",
    "croydon",
    "ealing",
    "enfield",
    "greenwich",
    "hackney",
    "hammersmith and fulham",
    "haringey",
    "harrow",
    "havering",
    "hillingdon",
    "hounslow",
    "islington",
    "kensington and chelsea",
    "kingston upon thames",
    "lambeth",
    "lewisham",
    "merton",
    "newham",
    "redbridge",
    "richmond upon thames",
    "southwark",
    "sutton",
    "tower hamlets",
    "waltham forest",
    "wandsworth",
    "westminster",
];

/// Where Greater London is, roughly: a box around it. It takes in Watford,
/// Epsom, Dartford and Brentwood, so it is used only where the property's
/// district is not known.
const LONDON_LATITUDES: std::ops::RangeInclusive<f64> = 51.28..=51.70;
const LONDON_LONGITUDES: std::ops::RangeInclusive<f64> = -0.52..=0.34;

/// Whether the Datahub, which holds the London boroughs' applications and
/// nothing else, can know about a property. Outside the boroughs it holds
/// nothing, and "nothing" must not read as "none nearby".
///
/// The property's local authority district decides, if it is known: one of
/// the 33 London planning authorities. Only without one is the box around
/// Greater London used.
pub fn in_greater_london(admin_district: Option<&str>, latitude: f64, longitude: f64) -> bool {
    match admin_district.map(london_authority_name) {
        Some(name) if !name.is_empty() => LONDON_AUTHORITIES.contains(&name.as_str()),
        _ => LONDON_LATITUDES.contains(&latitude) && LONDON_LONGITUDES.contains(&longitude),
    }
}

/// A district's name as the list above has it: "London Borough of Sutton",
/// "Royal Borough of Kensington & Chelsea" and "City of Westminster" are
/// "sutton", "kensington and chelsea" and "westminster".
fn london_authority_name(name: &str) -> String {
    let words: Vec<String> = name
        .replace('&', " and ")
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(str::to_lowercase)
        .collect();
    let mut text = words.join(" ");
    for prefix in [
        "the royal borough of ",
        "royal borough of ",
        "london borough of ",
        "city of westminster",
    ] {
        if let Some(rest) = text.strip_prefix(prefix) {
            text = if prefix == "city of westminster" {
                format!("westminster{rest}")
            } else {
                rest.to_owned()
            };
        }
    }
    text
}

/// The nearby planning applications source.
#[derive(Debug, Clone)]
pub struct PlanningApplications {
    planit: Option<PlanitClient>,
    datahub: Option<DatahubClient>,
    ttl: Duration,
    /// The date the search window ends at, in place of today's, for tests.
    today: Option<Date>,
}

impl PlanningApplications {
    /// The source for a deployment: each upstream is asked only if its flag
    /// is on. An upstream given an override URL is called there directly,
    /// whatever the fixture mode.
    pub fn new(config: &SourcesConfig) -> Result<Self, BuildError> {
        let mocked = UpstreamConfig {
            fixtures: undercroft_upstream::FixtureMode::Off,
            ..config.upstream.clone()
        };
        let planit = if config.enable_planit {
            Some(match &config.overrides.planit_url {
                Some(url) => {
                    PlanitClient::with_base_url_and_rate_limit(&mocked, url, MOCK_RATE_LIMIT)?
                }
                None => PlanitClient::new(&config.upstream)?,
            })
        } else {
            None
        };
        let datahub = if config.enable_london_datahub {
            Some(match &config.overrides.london_datahub_url {
                Some(url) => DatahubClient::with_base_url(&mocked, url)?,
                None => DatahubClient::new(&config.upstream)?,
            })
        } else {
            None
        };
        Ok(Self::from_clients(planit, datahub))
    }

    /// The source over the given clients: `None` is an upstream that is
    /// turned off.
    pub fn from_clients(planit: Option<PlanitClient>, datahub: Option<DatahubClient>) -> Self {
        Self {
            planit,
            datahub,
            ttl: TTL,
            today: None,
        }
    }

    /// Keeps reads for `ttl` instead of [`TTL`]. For tests that need entries
    /// to expire.
    #[must_use]
    pub fn with_ttl(mut self, ttl: Duration) -> Self {
        self.ttl = ttl;
        self
    }

    /// Searches back from `today` instead of the day of the report, so that
    /// recorded requests, which carry the date, still match.
    #[must_use]
    pub fn with_today(mut self, today: Date) -> Self {
        self.today = Some(today);
        self
    }

    /// One PlanIt read: the nearest page, and if that was cut off before
    /// 250 m, the major developments within it.
    async fn planit_part(&self, fx: &Fetcher, point: Point<f64>) -> Part {
        let Some(client) = self.planit.clone() else {
            return Part::Off;
        };
        let majors_client = client.clone();
        read_part(
            fx,
            "planit",
            point,
            move |deadline| async move {
                client
                    .near(point, LIST_METRES + SLACK_METRES, deadline)
                    .await
            },
            move |deadline| async move {
                majors_client
                    .majors(point, MAJOR_METRES + SLACK_METRES, deadline)
                    .await
            },
        )
        .await
    }

    /// The same from the Datahub, if it is on and the property is in London.
    async fn datahub_part(
        &self,
        fx: &Fetcher,
        point: Point<f64>,
        in_london: bool,
        since: Date,
    ) -> Part {
        let Some(client) = self.datahub.clone() else {
            return Part::Off;
        };
        if !in_london {
            return Part::OutsideLondon;
        }
        let majors_client = client.clone();
        read_part(
            fx,
            "datahub",
            point,
            move |deadline| async move {
                client
                    .near(point, LIST_METRES + SLACK_METRES, since, deadline)
                    .await
            },
            move |deadline| async move {
                majors_client
                    .majors(point, MAJOR_METRES + SLACK_METRES, since, deadline)
                    .await
            },
        )
        .await
    }
}

/// One upstream's read through the cache: the nearest applications, then,
/// only if that page was cut off before reaching 250 m, the major
/// developments within 250 m. Each is cached on its own, so a failed second
/// request is tried again by the next report without repeating the first.
async fn read_part<N, NFut, M, MFut>(
    fx: &Fetcher,
    upstream: &str,
    point: Point<f64>,
    near: N,
    majors: M,
) -> Part
where
    N: FnOnce(Instant) -> NFut + Send + 'static,
    NFut: Future<Output = Result<Page, UpstreamError>> + Send + 'static,
    M: FnOnce(Instant) -> MFut + Send + 'static,
    MFut: Future<Output = Result<Page, UpstreamError>> + Send + 'static,
{
    let near = fx
        .cached(
            &key(&format!("{upstream}/near"), point),
            move |deadline| async move { Ok(Fetched::new(near(deadline).await?)) },
        )
        .await;
    let near = match near {
        Ok(page) => page,
        Err(error) => return Part::Failed(error),
    };
    let majors = if near.covers(MAJOR_METRES + SLACK_METRES) {
        Majors::Covered
    } else {
        let result = fx
            .cached(
                &key(&format!("{upstream}/majors"), point),
                move |deadline| async move { Ok(Fetched::new(majors(deadline).await?)) },
            )
            .await;
        match result {
            Ok(page) => Majors::Read(page),
            Err(error) => Majors::Missing(error),
        }
    };
    Part::Read(Box::new(Read { near, majors }))
}

/// A cache key for a read around `point`.
fn key(what: &str, point: Point<f64>) -> String {
    format!("{what}/{:.4},{:.4}", point.y(), point.x())
}

/// The point rounded to 4 decimal places, about 10 m: neighbours share
/// reads. The upstreams are asked from it with [`SLACK_METRES`] to spare, and
/// distances are measured again from the property's own point.
fn rounded(latitude: f64, longitude: f64) -> Point<f64> {
    let round = |degrees: f64| (degrees * 1e4).round() / 1e4;
    Point::new(round(longitude), round(latitude))
}

impl Source for PlanningApplications {
    type Payload = Findings;

    fn id(&self) -> SourceId {
        SourceId::Planit
    }

    fn jurisdictions(&self) -> &'static [Country] {
        coverage::UNITED_KINGDOM
    }

    fn requires(&self) -> Requirements {
        Requirements::coordinates().key(
            // Either turns the source on; the log names both.
            "UNDERCROFT_ENABLE_PLANIT or UNDERCROFT_ENABLE_LONDON_DATAHUB",
            self.planit.is_some() || self.datahub.is_some(),
        )
    }

    fn ttl(&self) -> Duration {
        self.ttl
    }

    fn timeout(&self) -> Duration {
        // Each upstream is asked at most twice, one request after the other.
        // PlanIt's pacing refuses the second at once (it comes a minute
        // after the first), so a report does not wait for it; see
        // [`planit`]. The Datahub's two are quick.
        Duration::from_secs(9)
    }

    fn breakers(&self) -> Vec<undercroft_upstream::BreakerState> {
        self.planit
            .iter()
            .map(PlanitClient::breaker_state)
            .chain(self.datahub.iter().map(DatahubClient::breaker_state))
            .collect()
    }

    fn stand_in(&self) -> StandIn {
        StandIn::new(
            APPLICATIONS,
            Category::NearbyDevelopment,
            "Nearby planning applications",
            classify::source(&Findings {
                planit: Part::Off,
                datahub: Part::Off,
                in_london: false,
            }),
        )
    }

    fn attributions(&self) -> Vec<Attribution> {
        let mut attributions = Vec::new();
        if self.planit.is_some() {
            attributions.push(Attribution {
                text: "Planning application data from UK PlanIt (planit.org.uk), collected from \
                       council planning registers."
                    .into(),
                url: Some("https://www.planit.org.uk/acknowledgements/".into()),
            });
        }
        if self.datahub.is_some() {
            attributions.push(Attribution {
                text: "Planning application data from the Planning London Datahub, supplied by \
                       the London boroughs to the Greater London Authority."
                    .into(),
                url: Some("https://www.london.gov.uk/programmes-strategies/planning/digital-planning/planning-london-datahub".into()),
            });
        }
        attributions
    }

    async fn fetch(&self, ctx: &ReportContext, fx: &Fetcher) -> Result<Findings, SourceError> {
        let wgs84 = ctx.coordinates.wgs84;
        let point = rounded(wgs84.latitude, wgs84.longitude);
        let in_london = in_greater_london(
            ctx.admin_district.as_deref(),
            wgs84.latitude,
            wgs84.longitude,
        );
        let since = self.today.unwrap_or_else(|| fx.now().date())
            - time::Duration::days(i64::from(RECENT_DAYS));

        let (planit, datahub) = futures_util::future::join(
            self.planit_part(fx, point),
            self.datahub_part(fx, point, in_london, since),
        )
        .await;

        for (name, part) in [("planit", &planit), ("london_datahub", &datahub)] {
            match part {
                Part::Failed(error) => tracing::warn!(
                    source = %SourceId::Planit,
                    upstream = name,
                    error = %undercroft_upstream::ErrorChain(error),
                    "planning applications could not be read",
                ),
                Part::Read(read) => {
                    if let Majors::Missing(error) = &read.majors {
                        tracing::warn!(
                            source = %SourceId::Planit,
                            upstream = name,
                            error = %undercroft_upstream::ErrorChain(error),
                            "major developments nearby could not be read",
                        );
                    }
                }
                Part::Off | Part::OutsideLondon => {}
            }
        }

        let asked = |part: &Part| matches!(part, Part::Read(_) | Part::Failed(_));
        if !asked(&planit) && !asked(&datahub) {
            // Nothing was asked: PlanIt is off, and the Datahub, the only one
            // on, does not cover here. Never "none nearby".
            return Err(SourceError::NotConfigured);
        }
        // Nothing answered: let the engine show its stand-in with the reason.
        let answered = |part: &Part| matches!(part, Part::Read(_));
        if !answered(&planit) && !answered(&datahub) {
            let error = match (planit, datahub) {
                (Part::Failed(error), _) | (_, Part::Failed(error)) => error,
                _ => SourceError::NotConfigured,
            };
            return Err(error);
        }
        // What an answered part is missing, or a failed one is, a later
        // report may complete: do not keep this report.
        let incomplete = |part: &Part| match part {
            Part::Failed(_) => true,
            Part::Read(read) => matches!(read.majors, Majors::Missing(_)),
            Part::Off | Part::OutsideLondon => false,
        };
        if incomplete(&planit) || incomplete(&datahub) {
            fx.mark_incomplete();
        }
        Ok(Findings {
            planit,
            datahub,
            in_london,
        })
    }

    fn classify(
        &self,
        ctx: &ReportContext,
        findings: Findings,
        retrieval: &Retrieval,
    ) -> Vec<CatchCard> {
        vec![classify::card(ctx, &findings, retrieval)]
    }
}
