//! The EPC register's API (England and Wales): a typed client for the
//! address list and the certificates behind it.
//!
//! [`Epc`] is the client. Two things are built on it:
//!
//! - [`EpcCertificates`], the report source: at building precision it shows
//!   the latest certificate registered for the property's UPRN (the
//!   `epc.certificate` card) and the catches drawn from it (3.4):
//!   `epc.rental-minimum`, `epc.solid-walls` and `epc.fabric`, from the
//!   certificate's full record. Without a UPRN, or with no certificate for
//!   it, the card is `UNAVAILABLE` / `NO_PROPERTY_MATCH`. The rules for what
//!   each card rates are in the `classify` module's docs.
//! - The address picker (`GET /v1/postcodes/{postcode}/addresses`, in the API
//!   crate), which lists the register's addresses for a postcode through
//!   [`Engine::fetcher`](undercroft_engine::Engine::fetcher).
//!
//! Both call it with a [`Fetcher`], so every payload goes through the cache.
//!
//! | Call | Request | Cache key | TTL |
//! | --- | --- | --- | --- |
//! | [`Epc::search_postcode`] | `GET /api/domestic/search?postcode=` | the postcode | 30 days |
//! | [`Epc::search_uprn`] | `GET /api/domestic/search?uprn=` | the UPRN | 30 days |
//! | [`Epc::certificate`] | `GET /api/certificate?certificate_number=` | the certificate number | 30 days |
//!
//! Everything is keyed by `certificateNumber`, which replaced the retired
//! `LMK_KEY` (March 2026); the two cannot be mapped to each other.
//!
//! # Not configured
//!
//! Without `UNDERCROFT_EPC_TOKEN` the client is built but every call returns
//! [`SourceError::NotConfigured`] without touching the network, and
//! [`Epc::requirements`] tells the engine so, so that a source built on it is
//! `UNAVAILABLE` / `NOT_CONFIGURED` and startup carries on.
//!
//! # Limits, and one instance
//!
//! The API allows 6,000 requests per 5 minutes per IP and token (429 above
//! that). The client paces itself at 5,000 per 5 minutes, bursts of 50, so
//! that the limit is never reached (see [`DEFAULT_RATE_LIMIT`]).
//!
//! That pace is kept by the [`Epc`] itself, so **a deployment must have one**:
//! two would each send 5,000. [`Epc::new`] makes sure of it: it returns clones
//! of one client for a [`SourcesConfig`] and all its clones, so build the
//! config once at startup and give every source that needs EPC (3.3 and 3.4)
//! `Epc::new(&config)`. ([`Epc::with_base_url`], for tests against a mock
//! server, makes a client of its own.)
//!
//! # For 3.3 and 3.4
//!
//! - **No jurisdiction guard here.** The register covers England and Wales. A
//!   Scottish or Northern Irish postcode just comes back as "no
//!   certificates", so a source built on this must declare
//!   [`coverage::ENGLAND_AND_WALES`](undercroft_engine::coverage) only and must
//!   never turn an empty result into a `CLEAR` card.
//! - **A search can skip records** ([`SearchResults::skipped`]): say so
//!   instead of presenting what is left as everything.
//! - **[`latest_per_uprn`] trusts the UPRN as the identity of a property.**
//!   Address-matched UPRNs collide (one UPRN has been seen on certificates for
//!   two different flats), and collapsing by UPRN then hides one of them. It
//!   breaks a tie on the same `registration_date` by the higher certificate
//!   number, which is arbitrary but stable.
//! - **Show the attribution** ([`attributions`]) whenever EPC data is shown.
//! - **No stale-if-error:** see [`TTL`].
//!
//! # Licence and personal data
//!
//! The address and postcode fields are licensed for energy-efficiency
//! purposes only, and the data is personal data under UK GDPR. They live in
//! [`Address`], which cannot be serialised, displayed or logged, and every
//! payload is cached for [`TTL`] and no longer (the cache's own ceiling for
//! EPC is 30 days, whatever TTL a caller asks for).

mod classify;
mod client;
mod fabric;
mod model;
mod token;

use std::time::Duration;

use std::sync::{Arc, Mutex, PoisonError};

use undercroft_cache::Fetched;
use undercroft_core::{
    Attribution, CatchCard, Category, Country, OGL_V3, Postcode, SourceId, SourceRef, Uprn,
};
use undercroft_engine::{
    Fetcher, ReportContext, Requirements, Retrieval, Source, SourceError, StandIn, coverage,
};
use undercroft_upstream::{BreakerState, UpstreamError, Url};

pub use classify::{
    CARD_TITLE, CERTIFICATE_CARD, FABRIC_CARD, RENTAL_MINIMUM_CARD, SOLID_WALLS_CARD,
};
pub use client::{DEFAULT_BASE_URL, DEFAULT_RATE_LIMIT};
pub use model::{
    Address, Certificate, CertificateNumber, CertificateSummary, Detail, Element, EnergyBand,
    InvalidCertificateNumber, Property, SearchResults, UprnConfidence, UprnSource,
    latest_per_address, latest_per_uprn,
};
use model::{RawCertificate, RawSearch};
pub use token::{EpcToken, InvalidToken};

use crate::{SourcesConfig, SourcesError};

/// The environment variable the token is read from.
pub const TOKEN_ENV: &str = "UNDERCROFT_EPC_TOKEN";

/// How long a search or a certificate is kept: the 30 days that SOURCES.md
/// allows for EPC data, which is also the cache's ceiling for it. Certificates
/// are valid for 10 years, but the data is personal, so retention is the TTL.
///
/// Because the TTL *is* the ceiling, and the ceiling bounds the stale window
/// too, EPC has **no stale-if-error window**: an expired entry is never served,
/// even when the API is down. (A shorter [`Epc::with_ttl`] leaves one.)
pub const TTL: Duration = Duration::from_hours(30 * 24);

/// The attributions owed whenever EPC data is shown: the OGL for everything
/// but the address, and the OS and Royal Mail notice that the address and
/// postcode fields come with. The licence asks for a copy of the notice to go
/// with any address data that is shared, so show these wherever the picker's
/// addresses are.
pub fn attributions() -> Vec<Attribution> {
    vec![
        Attribution {
            text: "Contains public sector information licensed under the Open Government \
                   Licence v3.0."
                .into(),
            url: Some(
                "https://www.nationalarchives.gov.uk/doc/open-government-licence/version/3/".into(),
            ),
        },
        Attribution {
            text: ADDRESS_NOTICE.into(),
            url: Some(ADDRESS_NOTICE_URL.into()),
        },
    ]
}

/// The register's Ordnance Survey and Royal Mail notice for its address and
/// postcode fields, as the licensing page words it.
pub const ADDRESS_NOTICE: &str = "Address data (address lines and postcode) is processed against \
    Ordnance Survey's AddressBase Premium product, which incorporates Royal Mail's PAF database. \
    MHCLG has published it with the consent of Ordnance Survey and Royal Mail Group Limited, who \
    reserve all their respective copyright, database rights, trademarks and other intellectual \
    property rights. Its use is permitted solely for purposes related to the energy performance \
    of buildings.";

/// Where the register's data can be checked: the service that publishes it.
pub const REGISTER_URL: &str = "https://get-energy-performance-data.communities.gov.uk";

/// The register, as the cards name it.
pub(crate) fn source_ref() -> SourceRef {
    SourceRef::new(
        SourceId::Epc,
        "Energy Performance of Buildings Register (domestic)",
        REGISTER_URL,
        OGL_V3,
    )
}

/// The register's full "Ordnance Survey and Royal Mail Copyright and
/// Database Right Notice", copied from the licensing page (December 2026).
///
/// The notice says that whoever shares the address data for a permitted
/// purpose "must include a copy of this copyright and database right notice
/// with the data". [`ADDRESS_NOTICE`] is a summary of it for `attributions`;
/// wherever addresses are handed out (the address picker), this full copy
/// goes with them.
///
/// Copied word for word, slips included, except that the page's stray
/// `/li>` after the second purpose is left out and the purposes are put on
/// lines of their own. Check it against
/// [`ADDRESS_NOTICE_URL`] when the register's terms change.
pub const ADDRESS_NOTICE_FULL: &str = "\
This data contains address data (address 1, address 2, address 3, postcode – processed against \
Ordnance Survey’s Address Base Premium product, which incorporates Royal Mail’s PAF® database \
(Address Data). MHCLG has published the address data with the consent of Ordnance Survey and \
Royal Mail Group Limited; Ordnance Survey and Royal Mail Group Limited reserve all their \
respective copyright, database rights, trademarks and other intellectual property rights. \
Ordnance Survey and Royal Mail Group Limited permit the use of ‘address data’ solely for \
specific purposes related to the energy performance of buildings which are as follows:
- The effective management of properties in the private or public sector with a view to \
promoting energy efficiency (through consideration of factors such as patterns of use, \
maintenance, repairs, improvements and upgrades of building structure or energy using systems).
- Research to provide data, analysis and statistics intended to improve the understanding of \
energy efficiency of buildings or to facilitate innovation and improvement in use, design, \
materials and equipment to this end.
- Research into the effectiveness or impact of energy efficiency improvements including those \
delivered through Government or other energy improvement programmes.
- Promoting and marketing energy efficiency improvements that may be made through a government \
energy efficiency programme or initiative.
- Promotion and better understanding of the current energy efficiency of buildings and \
potential improvement in the building sale or rental markets and/or by building occupiers or \
users.
- To enable enforcement authorities to carry out enforcement duties as required by the Energy \
Performance of Buildings Regulations (England and Wales) 2012 (SI 2012/3118).
- By local authorities in the exercise of their duties under section 91 of the Building Act \
1984, or an approved inspector for the purposes of the inspector’s functions under Part 2 of \
the Building Act 1984.
- For the prevention or detection of crime, the apprehension or prosecution of alleged \
offenders, any proceedings in a court or tribunal or complying with an order or a court or a \
tribunal.
In addition to the purposes set out above there are certain exceptions to copyright which \
permit you to use copyrighted material for specific and limited purposes. These include \
non-commercial research and private study, subject to compliance with certain conditions. \
Further information about these exceptions can be found here.
Where you publish or otherwise share address data with any other person for any of the \
purposes permitted under this copyright and database right notice, you must include a copy of \
this copyright and database right notice with the data.
Any use of address data which is not specified in this notice or covered by one of the \
copyright exceptions requires an appropriate licence from Ordnance Survey. You can contact \
Ordnance Survey at PricingLicensing@os.uk and/or Royal Mail Group Limited \
(address.management@royalmail.com).
By using address data on this website, you will be taken to agree to the terms set out in this \
copyright and database right notice. Failure to comply with this copyright and database right \
notice may lead to Ordnance Survey and/or Royal Mail Group Limited taking legal action against \
you.";

/// The notice's title, as the licensing page heads it.
pub const ADDRESS_NOTICE_TITLE: &str =
    "Ordnance Survey and Royal Mail Copyright and Database Right Notice";

/// Where the register publishes its licensing terms and the notice.
pub const ADDRESS_NOTICE_URL: &str =
    "https://get-energy-performance-data.communities.gov.uk/guidance/licensing-restrictions";

/// The EPC client. Cheap to clone, and clones share one rate limit and circuit
/// breaker: see "Limits, and one instance" in the module docs.
#[derive(Debug, Clone)]
pub struct Epc {
    /// `None` without a token.
    client: Option<Arc<client::EpcClient>>,
    ttl: Duration,
    /// The address picker's share of the rate limit: see
    /// [`picker_certificate`](Self::picker_certificate).
    picker: undercroft_upstream::Budget,
}

/// The address picker's share of the register's rate limit, for the
/// certificates it reads only to say where a UPRN came from: 2 a second,
/// bursts of 10. That is at most a fifth of the client's burst of 50 and an
/// eighth of its 5,000 per 5 minutes, however many pickers run at once, so
/// reports' lookups always find tokens.
pub const PICKER_BUDGET: undercroft_upstream::RateLimit =
    undercroft_upstream::RateLimit::per_second(2).with_burst(10);

/// Where a [`SourcesConfig`] keeps its one [`Epc`], so that every
/// `Epc::new(&config)` shares a rate limit. Leave it at its default.
///
/// It is a cache, not a setting, so it takes no part in comparing configs.
#[derive(Debug, Clone, Default)]
pub struct SharedEpc(Arc<Mutex<Option<Epc>>>);

impl PartialEq for SharedEpc {
    fn eq(&self, _other: &Self) -> bool {
        true
    }
}

impl Eq for SharedEpc {}

impl Epc {
    /// The client for the real API, with the token in `config` if it has one.
    ///
    /// Every call with the same config (or a clone of it) returns clones of
    /// one client, which is what makes the rate limit hold. The token is read
    /// on the first call, so set it before then. A test's
    /// [`Overrides::epc_url`](crate::Overrides::epc_url) points it at a mock
    /// server instead.
    pub fn new(config: &SourcesConfig) -> Result<Self, SourcesError> {
        let mut slot = config
            .epc_instance
            .0
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if let Some(epc) = slot.as_ref() {
            return Ok(epc.clone());
        }
        let epc = match &config.overrides.epc_url {
            // A mock server, called directly whatever the fixture mode, as
            // every override is.
            Some(url) => {
                let mocked = SourcesConfig {
                    upstream: undercroft_upstream::UpstreamConfig {
                        fixtures: undercroft_upstream::FixtureMode::Off,
                        ..config.upstream.clone()
                    },
                    ..config.clone()
                };
                Self::build(&mocked, Some(url), DEFAULT_RATE_LIMIT)?
            }
            None => Self::build(config, None, DEFAULT_RATE_LIMIT)?,
        };
        *slot = Some(epc.clone());
        Ok(epc)
    }

    /// Calls `base_url` instead of the real API, e.g. a mock server in tests.
    /// Uses the token in `config`, so there is still none without one. It is
    /// a client of its own, not the config's shared one.
    pub fn with_base_url(config: &SourcesConfig, base_url: &Url) -> Result<Self, SourcesError> {
        Self::build(config, Some(base_url), DEFAULT_RATE_LIMIT)
    }

    /// Like [`with_base_url`](Self::with_base_url), with its own rate limit.
    pub fn with_base_url_and_rate_limit(
        config: &SourcesConfig,
        base_url: &Url,
        rate_limit: undercroft_upstream::RateLimit,
    ) -> Result<Self, SourcesError> {
        Self::build(config, Some(base_url), rate_limit)
    }

    fn build(
        config: &SourcesConfig,
        base_url: Option<&Url>,
        rate_limit: undercroft_upstream::RateLimit,
    ) -> Result<Self, SourcesError> {
        let client = config
            .epc_token
            .clone()
            .map(|token| client::EpcClient::new(&config.upstream, base_url, token, rate_limit))
            .transpose()?
            .map(Arc::new);
        Ok(Self {
            client,
            ttl: TTL,
            picker: undercroft_upstream::Budget::new(&PICKER_BUDGET),
        })
    }

    /// Gives the address picker this share of the rate limit instead of
    /// [`PICKER_BUDGET`]. For tests.
    #[must_use]
    pub fn with_picker_budget(mut self, limit: &undercroft_upstream::RateLimit) -> Self {
        self.picker = undercroft_upstream::Budget::new(limit);
        self
    }

    /// Keeps entries for `ttl` instead of [`TTL`], when that is shorter (the
    /// cache's ceiling would clamp a longer one). For tests that need entries
    /// to expire.
    #[must_use]
    pub fn with_ttl(mut self, ttl: Duration) -> Self {
        self.ttl = ttl.min(TTL);
        self
    }

    /// Whether there is a token to call the API with.
    pub fn is_configured(&self) -> bool {
        self.client.is_some()
    }

    /// What a source built on this client declares in
    /// [`Source::requires`](undercroft_engine::Source::requires): the token.
    pub fn requirements(&self) -> Requirements {
        Requirements::coordinates().key(TOKEN_ENV, self.is_configured())
    }

    /// Where the API's circuit breaker is, for
    /// [`Source::breakers`](undercroft_engine::Source::breakers). Empty without
    /// a token.
    pub fn breakers(&self) -> Vec<BreakerState> {
        self.client
            .iter()
            .map(|client| client.breaker_state())
            .collect()
    }

    fn client(&self) -> Result<Arc<client::EpcClient>, SourceError> {
        self.client.clone().ok_or(SourceError::NotConfigured)
    }

    /// Every certificate registered for the postcode, newest first. Old
    /// certificates are included: use [`latest_per_uprn`] to keep one for each
    /// property. Empty when the register has none (or the postcode is outside
    /// England and Wales: see the module docs).
    pub async fn search_postcode(
        &self,
        fx: &Fetcher,
        postcode: &Postcode,
    ) -> Result<SearchResults, SourceError> {
        let client = self.client()?;
        let postcode = postcode.as_str().to_owned();
        let key = format!("search/postcode/v1/{postcode}");
        let found: RawSearch = fx
            .cached_for(&key, self.ttl, move |deadline| async move {
                let query = client::Query::Postcode(&postcode);
                Ok(Fetched::new(client.search(query, deadline).await?))
            })
            .await?;
        Ok(found.into())
    }

    /// Every certificate registered for the UPRN, newest first. Empty when the
    /// register has none.
    pub async fn search_uprn(
        &self,
        fx: &Fetcher,
        uprn: Uprn,
    ) -> Result<SearchResults, SourceError> {
        let client = self.client()?;
        let padded = uprn.zero_padded();
        let key = format!("search/uprn/v1/{padded}");
        let found: RawSearch = fx
            .cached_for(&key, self.ttl, move |deadline| async move {
                let query = client::Query::Uprn(&padded);
                Ok(Fetched::new(client.search(query, deadline).await?))
            })
            .await?;
        Ok(found.into())
    }

    /// The full certificate, or `None` if the register has no such number.
    pub async fn certificate(
        &self,
        fx: &Fetcher,
        number: &CertificateNumber,
    ) -> Result<Option<Certificate>, SourceError> {
        let client = self.client()?;
        let key = format!("certificate/v1/{number}");
        let fetching = number.clone();
        let raw: Option<RawCertificate> = fx
            .cached_for(&key, self.ttl, move |deadline| async move {
                Ok(Fetched::new(client.certificate(&fetching, deadline).await?))
            })
            .await?;
        Ok(raw.map(|raw| Certificate::new(number.clone(), raw)))
    }

    /// Like [`certificate`](Self::certificate), for the address picker: a
    /// read the cache cannot answer first takes a token from the picker's
    /// share of the rate limit ([`PICKER_BUDGET`]), and without one fails as
    /// `RATE_LIMITED` without calling the register. Cached reads are free.
    pub async fn picker_certificate(
        &self,
        fx: &Fetcher,
        number: &CertificateNumber,
    ) -> Result<Option<Certificate>, SourceError> {
        let client = self.client()?;
        let key = format!("certificate/v1/{number}");
        let fetching = number.clone();
        let budget = self.picker.clone();
        let raw: Option<RawCertificate> = fx
            .cached_for(&key, self.ttl, move |deadline| async move {
                if !budget.try_take() {
                    return Err(UpstreamError::RateLimited { retry_after: None }.into());
                }
                Ok(Fetched::new(client.certificate(&fetching, deadline).await?))
            })
            .await?;
        Ok(raw.map(|raw| Certificate::new(number.clone(), raw)))
    }
}

/// The report source: the latest certificate registered for the property's
/// UPRN, at building precision only (it declares [`Requirements::uprn`], so a
/// postcode-only report shows `UNAVAILABLE` / `NO_PROPERTY_MATCH` without
/// calling the register). England and Wales only: the register has no
/// Scottish or Northern Irish certificates, and Scotland's own register is
/// never scraped.
#[derive(Debug, Clone)]
pub struct EpcCertificates {
    epc: Epc,
    /// The date a certificate's age is judged against; today when `None`.
    today: Option<time::Date>,
}

impl EpcCertificates {
    /// The source on `epc`, which should be the deployment's one
    /// [`Epc::new`].
    pub fn new(epc: Epc) -> Self {
        Self { epc, today: None }
    }

    /// Judges whether a certificate has expired against `today` instead of
    /// the date of the report. For tests, so that they do not start failing
    /// when their fixtures' certificates age.
    #[must_use]
    pub fn with_today(mut self, today: time::Date) -> Self {
        self.today = Some(today);
        self
    }
}

impl Source for EpcCertificates {
    type Payload = Property;

    fn id(&self) -> SourceId {
        SourceId::Epc
    }

    fn jurisdictions(&self) -> &'static [Country] {
        coverage::ENGLAND_AND_WALES
    }

    fn requires(&self) -> Requirements {
        self.epc.requirements().uprn()
    }

    fn ttl(&self) -> Duration {
        self.epc.ttl
    }

    fn timeout(&self) -> Duration {
        Duration::from_secs(4)
    }

    fn breakers(&self) -> Vec<BreakerState> {
        self.epc.breakers()
    }

    fn stand_in(&self) -> StandIn {
        StandIn::new(
            CERTIFICATE_CARD,
            Category::RunningCosts,
            CARD_TITLE,
            source_ref(),
        )
    }

    fn attributions(&self) -> Vec<Attribution> {
        attributions()
    }

    async fn fetch(&self, ctx: &ReportContext, fx: &Fetcher) -> Result<Property, SourceError> {
        // The engine runs this source only with a UPRN.
        let uprn = ctx.uprn.ok_or(SourceError::NoPropertyMatch)?;
        let results = self.epc.search_uprn(fx, uprn).await?;
        if results.certificates.is_empty() {
            if results.skipped > 0 {
                // The register has certificates here that could not be read:
                // not "no certificate".
                return Err(UpstreamError::decode(format!(
                    "none of the {} certificates for the UPRN could be read",
                    results.skipped
                ))
                .into());
            }
            // No certificate: never registered, or opted out of the public
            // register. Not a CLEAR.
            return Err(SourceError::NoPropertyMatch);
        }
        // The full record of the latest, for its fabric and the pre-2030
        // catches. If it cannot be had, the search still stands: the band
        // card is built from it, and the cards that need the full record say
        // why they could not be checked (3.3's band card must survive).
        let latest = &results.certificates[0];
        let detail = match self.epc.certificate(fx, &latest.certificate_number).await {
            Ok(Some(certificate)) => Detail::Read(Box::new(certificate)),
            Ok(None) => Detail::NotFound,
            Err(err) => {
                tracing::warn!(error = %err, "the EPC full certificate could not be fetched");
                Detail::Failed(err.unavailable_reason())
            }
        };
        Ok(Property { results, detail })
    }

    fn classify(
        &self,
        ctx: &ReportContext,
        property: Property,
        retrieval: &Retrieval,
    ) -> Vec<CatchCard> {
        classify::cards(
            &property.results,
            &property.detail,
            ctx.uprn,
            retrieval,
            self.today
                .unwrap_or_else(|| time::OffsetDateTime::now_utc().date()),
        )
    }
}

#[cfg(test)]
mod tests {
    use undercroft_cache::DEFAULT_MAX_TTLS;
    use undercroft_core::SourceId;

    use super::*;

    #[test]
    fn the_ttl_is_within_the_caches_ceiling_for_epc() {
        let ceiling = DEFAULT_MAX_TTLS
            .iter()
            .find(|(source, _)| *source == SourceId::Epc)
            .map(|(_, ceiling)| *ceiling)
            .expect("EPC has a ceiling");
        assert!(TTL <= ceiling);
    }

    #[test]
    fn without_a_token_it_is_not_configured() {
        let epc = Epc::new(&SourcesConfig::default()).unwrap();
        assert!(!epc.is_configured());
        assert_eq!(epc.breakers().len(), 0);
    }

    #[test]
    fn one_config_gives_one_client_and_so_one_rate_limit() {
        let config = SourcesConfig {
            epc_token: Some(EpcToken::new("tok").unwrap()),
            ..SourcesConfig::default()
        };
        let first = Epc::new(&config).unwrap();
        let second = Epc::new(&config.clone()).unwrap();
        assert!(Arc::ptr_eq(
            first.client.as_ref().unwrap(),
            second.client.as_ref().unwrap()
        ));
        // A separately built config is a separate deployment.
        let other = Epc::new(&SourcesConfig {
            epc_token: config.epc_token.clone(),
            ..SourcesConfig::default()
        })
        .unwrap();
        assert!(!Arc::ptr_eq(
            first.client.as_ref().unwrap(),
            other.client.as_ref().unwrap()
        ));
    }

    #[test]
    fn the_attribution_names_the_ogl_and_the_address_notice() {
        let attributions = attributions();
        assert_eq!(attributions.len(), 2);
        assert!(attributions[0].text.contains("Open Government Licence"));
        assert!(attributions[1].text.contains("Royal Mail"));
    }

    #[test]
    fn the_full_notice_is_whole() {
        assert!(ADDRESS_NOTICE_FULL.starts_with("This data contains address data"));
        assert!(ADDRESS_NOTICE_FULL.contains(
            "you must include a copy of this copyright and database right notice with the data."
        ));
        assert!(ADDRESS_NOTICE_FULL.ends_with("taking legal action against you."));
        assert_eq!(
            ADDRESS_NOTICE_FULL.matches("\n- ").count(),
            8,
            "eight purposes"
        );
        assert!(!ADDRESS_NOTICE_FULL.contains("/li>"));
        assert!(!ADDRESS_NOTICE_FULL.contains("  "), "no doubled spaces");
    }

    #[test]
    fn a_longer_ttl_than_the_default_is_refused() {
        let epc = Epc::new(&SourcesConfig::default())
            .unwrap()
            .with_ttl(Duration::from_hours(24 * 90));
        assert_eq!(epc.ttl, TTL);
    }
}
