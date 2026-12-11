//! The source registry: every source module, added to the engine's builder.

use std::net::IpAddr;

use undercroft_engine::EngineBuilder;
use undercroft_upstream::{BuildError, FixtureMode, UpstreamConfig, Url};

use crate::SourcesConfig;

/// A source could not be set up.
#[derive(Debug, thiserror::Error)]
pub enum SourcesError {
    /// An upstream client could not be built.
    #[error(transparent)]
    Client(#[from] BuildError),
    /// An [`Overrides`](crate::Overrides) URL is not on this machine.
    /// Overrides bypass fixtures, rate limits aside, and are for tests
    /// against a local mock server only.
    #[error("the override {0} is not a loopback address; overrides are for local mock servers")]
    NotLoopback(Url),
}

/// Whether `url` points at this machine: `localhost`, or a loopback IP.
fn is_loopback(url: &Url) -> bool {
    match url.host_str() {
        Some("localhost") => true,
        Some(host) => host
            .trim_start_matches('[')
            .trim_end_matches(']')
            .parse::<IpAddr>()
            .is_ok_and(|ip| ip.is_loopback()),
        None => false,
    }
}

/// Adds every source module to `builder`.
///
/// Building a source fails only if its HTTP client cannot be built, so this
/// returns a `Result`; a missing key never fails it (the source is registered
/// and reports `NOT_CONFIGURED`).
///
/// Each source PR adds one line under its own marker below, in roadmap order.
/// The markers are separated by blank lines so the PRs do not conflict.
/// Registration order only breaks ties between cards with the same id.
pub fn register(
    builder: EngineBuilder,
    config: &SourcesConfig,
) -> Result<EngineBuilder, SourcesError> {
    tracing::debug!(fixtures = ?config.upstream.fixtures, "registering sources");

    let urls = &config.overrides;
    for url in [
        &urls.planning_url,
        &urls.flood_live_url,
        &urls.flood_risk_url,
        &urls.police_url,
        &urls.epc_url,
        &urls.price_paid_url,
        &urls.ofcom_url,
        &urls.coal_url,
        &urls.ea_environment_url,
        &urls.nrw_flood_url,
        &urls.sepa_flood_url,
        &urls.noise_url,
        &urls.planit_url,
        &urls.london_datahub_url,
    ]
    .into_iter()
    .flatten()
    {
        if !is_loopback(url) {
            return Err(SourcesError::NotLoopback(url.clone()));
        }
    }
    // A source pointed at a mock server talks to it directly, whatever the
    // fixture mode: fixtures are keyed by the real upstream's URL, so this is
    // how a test replays some sources and mocks others.
    let mocked = SourcesConfig {
        upstream: UpstreamConfig {
            fixtures: FixtureMode::Off,
            ..config.upstream.clone()
        },
        ..config.clone()
    };

    // 2.2 planning constraints
    let builder = builder.source(match &urls.planning_url {
        Some(url) => crate::planning::PlanningData::with_base_url(&mocked.upstream, url.as_str())?,
        None => crate::planning::PlanningData::new(&config.upstream)?,
    });

    // 2.3 live flood warnings
    let builder = builder.source(match &urls.flood_live_url {
        Some(url) => crate::flood_live::FloodLive::with_base_url(&mocked, url)?,
        None => crate::flood_live::FloodLive::new(config)?,
    });

    // 2.4 flood risk
    let builder = builder.source(match &urls.flood_risk_url {
        Some(url) => crate::flood_risk::FloodRisk::with_base_url(&mocked.upstream, url)?,
        None => crate::flood_risk::FloodRisk::new(&config.upstream)?,
    });

    // 2.5 crime
    let builder = builder.source(
        match &urls.police_url {
        Some(url) => crate::crime::PoliceUk::with_base_url_and_rate_limit(
            &mocked.upstream,
            url,
            urls.police_rate_limit
                .unwrap_or(crate::crime::DEFAULT_RATE_LIMIT),
        )?,
        None => crate::crime::PoliceUk::new(&config.upstream)?,
    }
    // 4.3 crime from the police archive
    .with_archive(config.database.as_ref().map(|db| db.pool().clone())),
    );

    // 3.3 EPC certificates, on the deployment's one EPC client (which the
    // address picker shares through `Epc::new(config)`)
    let epc_certificates = crate::epc::EpcCertificates::new(crate::epc::Epc::new(config)?);
    let epc_certificates = match config.overrides.epc_today {
        Some(today) => epc_certificates.with_today(today),
        None => epc_certificates,
    };
    let builder = builder.source(epc_certificates);

    // 3.6 price paid, sharing the deployment's one EPC client
    let builder = builder.source(crate::price_paid::PricePaid::new(
        config,
        crate::epc::Epc::new(config)?,
    )?);

    // 3.5 broadband (UNAVAILABLE / NOT_CONFIGURED without UNDERCROFT_OFCOM_KEY)
    let builder = builder.source(crate::broadband::Broadband::new(config)?);

    // 4.2 coal mining
    let builder = builder.source(match (&urls.coal_url, &config.coal_url) {
        (Some(url), _) => crate::coal::CoalMining::with_base_url(&mocked.upstream, url)?,
        (None, Some(url)) => crate::coal::CoalMining::with_base_url(&config.upstream, url)?,
        (None, None) => crate::coal::CoalMining::new(&config.upstream)?,
    });

    // 4.2 radon (UNAVAILABLE / NOT_CONFIGURED without a database)
    let builder = builder.source(crate::radon::Radon::new(config));

    // 4.4 EA extras (historic landfill, reservoir flood extents, coastal erosion)
    let builder = builder.source(match &urls.ea_environment_url {
        Some(url) => crate::ea_environment::EaEnvironment::with_base_url(&mocked.upstream, url)?,
        None => crate::ea_environment::EaEnvironment::new(&config.upstream)?,
    });

    // 4.5 road and rail noise
    let builder = builder.source(match &urls.noise_url {
        Some(url) => crate::noise::DefraNoise::with_base_url(&mocked.upstream, url)?,
        None => crate::noise::DefraNoise::new(&config.upstream)?,
    });

    // 4.1 nearby planning applications (PlanIt and the London Planning Datahub, each behind
    // its own flag: NOT_CONFIGURED unless one is on)
    let builder = builder.source(crate::planning_applications::PlanningApplications::new(
        config,
    )?);

    // 4.3 deprivation (UNAVAILABLE / NOT_CONFIGURED without the database)
    let builder = builder.source(crate::deprivation::Deprivations::new(
        config.database.as_ref().map(|db| db.pool().clone()),
    ));

    // 4.6 devolved flood: NRW (Wales)
    let builder = builder.source(match &urls.nrw_flood_url {
        Some(url) => crate::nrw_flood::NrwFlood::with_base_url(&mocked.upstream, url)?,
        None => crate::nrw_flood::NrwFlood::new(&config.upstream)?,
    });

    // 4.6 devolved flood: SEPA (Scotland)
    let builder = builder.source(match &urls.sepa_flood_url {
        Some(url) => crate::sepa_flood::SepaFlood::with_base_url(&mocked.upstream, url)?,
        None => crate::sepa_flood::SepaFlood::new(&config.upstream)?,
    });

    Ok(builder)
}

#[cfg(test)]
mod tests {
    use undercroft_cache::Cache;
    use undercroft_engine::Engine;

    use super::*;

    /// Every registered source must fit the engine: unique ids, matching
    /// stand-in cards and no overlapping shared stand-ins. Source PRs get this
    /// check for free by adding their line to `register`.
    #[test]
    fn registered_sources_build_into_an_engine() {
        let builder = register(
            Engine::builder(Cache::builder().build()),
            &SourcesConfig::default(),
        )
        .expect("sources register");

        builder.build().expect("registered sources fit together");
    }

    #[test]
    fn overrides_must_be_loopback() {
        for local in [
            "http://localhost:1234",
            "http://127.0.0.1:1234",
            "http://[::1]:1234",
        ] {
            assert!(is_loopback(&Url::parse(local).unwrap()), "{local}");
        }
        for remote in [
            "https://data.police.uk",
            "http://10.0.0.1",
            "http://[2001:db8::1]",
        ] {
            assert!(!is_loopback(&Url::parse(remote).unwrap()), "{remote}");
        }

        let config = SourcesConfig {
            overrides: crate::Overrides {
                police_url: Some(Url::parse("https://data.police.uk").unwrap()),
                ..crate::Overrides::default()
            },
            ..SourcesConfig::default()
        };
        let Err(err) = register(Engine::builder(Cache::builder().build()), &config) else {
            panic!("a remote override is refused");
        };
        assert!(matches!(err, SourcesError::NotLoopback(_)), "{err}");
    }
}
