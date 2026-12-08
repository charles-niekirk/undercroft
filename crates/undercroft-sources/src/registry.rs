//! The source registry: every source module, added to the engine's builder.

use undercroft_engine::EngineBuilder;
use undercroft_upstream::BuildError;

use crate::SourcesConfig;

/// A source could not be set up.
#[derive(Debug, thiserror::Error)]
pub enum SourcesError {
    /// An upstream client could not be built.
    #[error(transparent)]
    Client(#[from] BuildError),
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

    // 2.2 planning constraints
    let builder = builder.source(match &urls.planning_url {
        Some(url) => crate::planning::PlanningData::with_base_url(&config.upstream, url.as_str())?,
        None => crate::planning::PlanningData::new(&config.upstream)?,
    });

    // 2.3 live flood warnings
    let builder = builder.source(match &urls.flood_live_url {
        Some(url) => crate::flood_live::FloodLive::with_base_url(config, url)?,
        None => crate::flood_live::FloodLive::new(config)?,
    });

    // 2.4 flood risk
    let builder = builder.source(match &urls.flood_risk_url {
        Some(url) => crate::flood_risk::FloodRisk::with_base_url(&config.upstream, url)?,
        None => crate::flood_risk::FloodRisk::new(&config.upstream)?,
    });

    // 2.5 crime
    let builder = builder.source(match &urls.police_url {
        Some(url) => crate::crime::PoliceUk::with_base_url_and_rate_limit(
            &config.upstream,
            url,
            urls.police_rate_limit
                .unwrap_or(crate::crime::DEFAULT_RATE_LIMIT),
        )?,
        None => crate::crime::PoliceUk::new(&config.upstream)?,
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
}
