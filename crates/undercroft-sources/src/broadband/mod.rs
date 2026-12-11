//! Ofcom Connected Nations broadband coverage (UK): the predicted speeds
//! Ofcom holds for each UPRN in the property's postcode.
//!
//! # How it reads
//!
//! One call per postcode (`GET /broadband/coverage/{postcode}`, which answers
//! with a row for every UPRN in it), cached for [`TTL`] under
//! `postcode/v1/<postcode>`. At building precision the property's own row is
//! used; otherwise the postcode is summarised as best and worst across its
//! UPRNs. [`classify`] has the severity rules and their reasoning.
//!
//! # Ofcom's terms
//!
//! Ofcom's API terms (2025) shape this module:
//!
//! - **No dataset.** The data must not be cached, aggregated or stored to
//!   build a dataset of our own, and anything cached for performance must go
//!   within one month. So rows live only in the cache, keyed by postcode, for
//!   [`TTL`] (7 days), and the cache's own ceiling for this source is 30 days
//!   whatever TTL is asked for ([`MAX_TTL`]). Nothing is written to a table,
//!   and only the UPRN and speeds of each row are kept, not its address.
//! - **Attribution and disclaimer** go in the report's `attributions[]`
//!   ([`attributions`]), word for word.
//! - **Descriptors** (`Basic`, `Superfast`, `Ultrafast`) are used as Ofcom
//!   writes them.
//! - **Rate limit:** 100 calls a minute on the basic tier; the client paces at 90 a
//!   minute with a burst of 10, so that no 60 seconds see more than 100
//!   ([`DEFAULT_RATE_LIMIT`]).
//!   The 50,000-calls-per-28-days quota is not tracked: the cache makes a
//!   report's call rare.
//!
//! # Not configured
//!
//! Without `UNDERCROFT_OFCOM_KEY` the source is registered but
//! `UNAVAILABLE` / `NOT_CONFIGURED`, and startup carries on.

mod classify;
mod client;
mod key;
mod model;

use std::time::Duration;

use undercroft_cache::Fetched;
use undercroft_core::{Attribution, CatchCard, Category, Country, SourceId, SourceRef};
use undercroft_engine::{
    Fetcher, ReportContext, Requirements, Retrieval, Source, SourceError, StandIn, coverage,
};
use undercroft_upstream::{BreakerState, RateLimit, Url};

pub use classify::{
    BROADBAND_CARD, BROADBAND_TITLE, LISTED_ONLY_CAVEAT, PREDICTION_CAVEAT, Subject,
    TRUNCATED_CAVEAT,
};
pub use client::{DEFAULT_BASE_URL, DEFAULT_RATE_LIMIT};
pub use key::{InvalidKey, OfcomKey};
pub use model::{Coverage, GIGABIT_MBIT, Row, SUPERFAST_MBIT, Speeds, Tier, ULTRAFAST_MBIT};

use crate::{SourcesConfig, SourcesError};

/// The environment variable holding the Ofcom subscription key.
pub const KEY_ENV: &str = "UNDERCROFT_OFCOM_KEY";

/// How long a postcode's rows are kept. Ofcom refreshes its data a few times
/// a year, and its own responses say 30 minutes; a week keeps well inside
/// both the terms and the quota.
pub const TTL: Duration = Duration::from_hours(7 * 24);

/// The longest any row may be kept: Ofcom's terms say "no longer than one
/// month". The cache enforces the same ceiling for this source.
pub const MAX_TTL: Duration = Duration::from_hours(30 * 24);

/// Where a property's broadband can be checked: Ofcom's own checker.
pub const CHECKER_URL: &str = "https://checker.ofcom.org.uk/en-gb/broadband-coverage";

/// Ofcom's API FAQs, which its disclaimer points to.
pub const FAQ_URL: &str =
    "https://www.ofcom.org.uk/__data/assets/pdf_file/0012/130215/API-FAQs.pdf";

/// The "powered by Ofcom API" logo the terms ask for (clause 4.2.1).
pub const LOGO_URL: &str = "https://www.ofcom.org.uk/siteassets/resources/images/illustrations/logos/powered-by-ofcom-api.png";

/// Ofcom's disclaimer for broadband data, word for word from clause 4.2.2 of
/// its API terms of use 2025 (December 2026): it must be shown clearly, near
/// the data.
pub const DISCLAIMER: &str = "The data displayed on broadband coverage availability uses source \
    data from Ofcom. The predicted speeds provided in the API data are provided by the leading \
    UK ISPs. We understand that Ofcom did not receive data for every premise in the UK and that \
    Ofcom continue to work with industry to fill in the gaps. If no predictions are shown for \
    your address this does not necessarily mean broadband is not available and we suggest that \
    you check availability on the ISP websites. For further information about the Ofcom APIs \
    read their FAQs.";

pub(crate) fn source_ref() -> SourceRef {
    SourceRef::new(
        SourceId::OfcomBroadband,
        "Ofcom Connected Nations fixed broadband coverage (predicted speeds)",
        CHECKER_URL,
        "Ofcom API terms of use 2025",
    )
}

/// What Ofcom's terms require wherever its data is shown: the "Powered by
/// Ofcom API" acknowledgement (with the logo's address) and the disclaimer.
pub fn attributions() -> Vec<Attribution> {
    vec![
        Attribution {
            text: "Powered by Ofcom API".into(),
            url: Some(LOGO_URL.into()),
        },
        Attribution {
            text: DISCLAIMER.into(),
            url: Some(FAQ_URL.into()),
        },
    ]
}

/// The Ofcom broadband source.
#[derive(Debug, Clone)]
pub struct Broadband {
    /// `None` without a key: every fetch is `NOT_CONFIGURED`.
    client: Option<client::BroadbandClient>,
    ttl: Duration,
}

impl Broadband {
    /// The source for the real API, or for
    /// [`Overrides::ofcom_url`](crate::Overrides::ofcom_url) in a test. With
    /// no [`SourcesConfig::ofcom_key`] it is built, and says it is not
    /// configured.
    pub fn new(config: &SourcesConfig) -> Result<Self, SourcesError> {
        let upstream = match &config.overrides.ofcom_url {
            // A mock server, called directly whatever the fixture mode.
            Some(_) => undercroft_upstream::UpstreamConfig {
                fixtures: undercroft_upstream::FixtureMode::Off,
                ..config.upstream.clone()
            },
            None => config.upstream.clone(),
        };
        let client = config
            .ofcom_key
            .clone()
            .map(|key| {
                client::BroadbandClient::new(
                    &upstream,
                    config.overrides.ofcom_url.as_ref(),
                    key,
                    DEFAULT_RATE_LIMIT,
                )
            })
            .transpose()?;
        Ok(Self { client, ttl: TTL })
    }

    /// Calls `base_url` instead (e.g. a mock server), with its own rate limit.
    pub fn with_base_url(
        config: &undercroft_upstream::UpstreamConfig,
        base_url: &Url,
        key: OfcomKey,
        rate_limit: RateLimit,
    ) -> Result<Self, SourcesError> {
        Ok(Self {
            client: Some(client::BroadbandClient::new(
                config,
                Some(base_url),
                key,
                rate_limit,
            )?),
            ttl: TTL,
        })
    }

    /// Keeps a postcode's rows for `ttl` instead of [`TTL`], and never longer
    /// than [`MAX_TTL`]. For tests.
    #[must_use]
    pub fn with_ttl(mut self, ttl: Duration) -> Self {
        self.ttl = ttl.min(MAX_TTL);
        self
    }
}

impl Source for Broadband {
    type Payload = Coverage;

    fn id(&self) -> SourceId {
        SourceId::OfcomBroadband
    }

    fn jurisdictions(&self) -> &'static [Country] {
        coverage::UNITED_KINGDOM
    }

    fn requires(&self) -> Requirements {
        Requirements::coordinates().key(KEY_ENV, self.client.is_some())
    }

    fn ttl(&self) -> Duration {
        self.ttl
    }

    fn timeout(&self) -> Duration {
        Duration::from_secs(5)
    }

    fn breakers(&self) -> Vec<BreakerState> {
        self.client
            .iter()
            .map(client::BroadbandClient::breaker_state)
            .collect()
    }

    fn stand_in(&self) -> StandIn {
        StandIn::new(
            BROADBAND_CARD,
            Category::Connectivity,
            BROADBAND_TITLE,
            source_ref(),
        )
    }

    fn attributions(&self) -> Vec<Attribution> {
        attributions()
    }

    async fn fetch(&self, ctx: &ReportContext, fx: &Fetcher) -> Result<Coverage, SourceError> {
        let client = self.client.clone().ok_or(SourceError::NotConfigured)?;
        let postcode = ctx.query.postcode.clone();
        let key = format!("postcode/v1/{}", postcode.as_str().replace(' ', ""));
        fx.cached_for(&key, self.ttl, move |deadline| async move {
            Ok(Fetched::new(client.coverage(&postcode, deadline).await?))
        })
        .await
    }

    fn classify(
        &self,
        ctx: &ReportContext,
        coverage: Coverage,
        retrieval: &Retrieval,
    ) -> Vec<CatchCard> {
        let subject = Subject {
            uprn: ctx.uprn,
            uprn_requested: ctx.query.uprn.is_some(),
        };
        classify::cards(&coverage, subject, retrieval)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_ttl_never_outlasts_ofcoms_one_month() {
        assert!(TTL <= MAX_TTL);
        assert_eq!(MAX_TTL, Duration::from_hours(720));
        let source = Broadband::new(&SourcesConfig::default()).unwrap();
        for asked in [TTL, MAX_TTL, Duration::from_hours(24 * 365)] {
            assert!(source.clone().with_ttl(asked).ttl() <= MAX_TTL);
        }
    }

    #[test]
    fn the_attributions_are_ofcoms_acknowledgement_and_disclaimer() {
        let attributions = attributions();
        assert_eq!(attributions[0].text, "Powered by Ofcom API");
        assert!(
            attributions[0]
                .url
                .as_deref()
                .unwrap()
                .ends_with("powered-by-ofcom-api.png")
        );
        assert!(attributions[1].text.contains("uses source data from Ofcom"));
        assert!(
            attributions[1]
                .text
                .contains("does not necessarily mean broadband is not available")
        );
    }

    #[test]
    fn without_a_key_the_source_is_not_configured_and_has_no_breaker() {
        let source = Broadband::new(&SourcesConfig::default()).unwrap();
        assert_eq!(source.breakers().len(), 0);
    }
}
