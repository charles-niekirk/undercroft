//! What source constructors need from the deployment.

use undercroft_upstream::{InvalidFixtureMode, RateLimit, UpstreamConfig, Url};

use crate::broadband::{self, OfcomKey};
use crate::epc::{self, EpcToken, SharedEpc};

/// Environment variable naming a self-hosted postcodes.io.
pub const POSTCODES_URL_ENV: &str = "UNDERCROFT_POSTCODES_URL";

/// Environment variable naming where the Coal Authority's `ArcGIS` services
/// are, in place of the Authority's `ArcGIS` Online organisation.
pub const COAL_URL_ENV: &str = "UNDERCROFT_COAL_URL";

/// Environment variable that turns PlanIt on. PlanIt publishes no licence
/// terms, so it is off unless this is `true`.
pub const PLANIT_ENABLE_ENV: &str = "UNDERCROFT_ENABLE_PLANIT";

/// Environment variable that turns the London Planning Datahub on. It
/// publishes no licence terms either, so it is off unless this is `true`.
pub const LONDON_DATAHUB_ENABLE_ENV: &str = "UNDERCROFT_ENABLE_LONDON_DATAHUB";

/// Settings shared by the source modules. Later PRs add the keys and URLs
/// that individual sources read (`UNDERCROFT_OFCOM_KEY` and so on).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SourcesConfig {
    /// Live, record or replay transport for every upstream client.
    pub upstream: UpstreamConfig,
    /// Base URL of a self-hosted postcodes.io. `None` uses
    /// `https://api.postcodes.io`.
    pub postcodes_url: Option<Url>,
    /// Base URL of the Coal Authority's `ArcGIS` services, up to and
    /// including `/rest/services`, in place of its `ArcGIS` Online
    /// organisation (`/<service>/FeatureServer/0/query` is appended). `None`
    /// uses [`DEFAULT_BASE_URL`](crate::coal::DEFAULT_BASE_URL).
    pub coal_url: Option<Url>,
    /// The EPC register's bearer token. `None` leaves the EPC client
    /// `NOT_CONFIGURED`; it does not stop startup.
    pub epc_token: Option<EpcToken>,
    /// Ofcom's API subscription key. `None` leaves the broadband source
    /// `NOT_CONFIGURED`; it does not stop startup.
    pub ofcom_key: Option<OfcomKey>,
    /// Whether to ask PlanIt for nearby planning applications. Off by default:
    /// it is a volunteer-run service with no published terms, so each
    /// deployment opts in. Off leaves the nearby-applications source
    /// `NOT_CONFIGURED` unless the London Planning Datahub is on.
    pub enable_planit: bool,
    /// Whether to ask the London Planning Datahub for nearby planning
    /// applications in London. Off by default, for the same reason.
    pub enable_london_datahub: bool,
    /// The database holding the bulk datasets `undercroft ingest` loads, for the
    /// sources that read them. `None` does not stop startup: each such source
    /// says on its card what it cannot check. Not read from the environment:
    /// `serve` sets it from the pool it already holds.
    pub database: Option<Database>,
    /// Where `Epc::new` keeps the deployment's one EPC client, so that its
    /// rate limit is shared. Leave it at its default.
    pub epc_instance: SharedEpc,
    /// Where each source's upstream is, in place of the real one. Not read
    /// from the environment: for tests that run every registered source
    /// against a mock server.
    pub overrides: Overrides,
}

/// The deployment's database pool, for the sources that read bulk datasets.
///
/// It is a handle, not a setting, so it takes no part in comparing configs.
#[derive(Debug, Clone)]
pub struct Database(sqlx::PgPool);

impl Database {
    pub fn new(pool: sqlx::PgPool) -> Self {
        Self(pool)
    }

    pub fn pool(&self) -> &sqlx::PgPool {
        &self.0
    }
}

impl PartialEq for Database {
    fn eq(&self, _other: &Self) -> bool {
        true
    }
}

impl Eq for Database {}

/// Replacements for the sources' upstreams, so that
/// [`register`](crate::register) can be tested end to end against a mock
/// server. Every field defaults to the real upstream. A source given a URL
/// here calls it directly even when [`SourcesConfig::upstream`] replays
/// fixtures, so a test can replay some sources and mock others.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Overrides {
    /// planning.data.gov.uk.
    pub planning_url: Option<Url>,
    /// The EA real-time flood monitoring API.
    pub flood_live_url: Option<Url>,
    /// The EA geoservices (flood risk) API.
    pub flood_risk_url: Option<Url>,
    /// data.police.uk.
    pub police_url: Option<Url>,
    /// The pace of requests to `police_url`, in place of
    /// [`DEFAULT_RATE_LIMIT`](crate::crime::DEFAULT_RATE_LIMIT).
    pub police_rate_limit: Option<RateLimit>,
    /// The EPC register's API. [`Epc::new`](crate::epc::Epc::new) reads it,
    /// so the report source and the address picker share the mocked client.
    pub epc_url: Option<Url>,
    /// The date the EPC certificate's age is judged against, in place of the
    /// day of the report, so that a test's fixtures do not age out.
    pub epc_today: Option<time::Date>,
    /// HM Land Registry's SPARQL endpoint (the full URL, path included).
    pub price_paid_url: Option<Url>,
    /// Ofcom's broadband API (the base URL; `/broadband/coverage/{postcode}`
    /// is appended).
    pub ofcom_url: Option<Url>,
    /// The Coal Authority's `ArcGIS` services (the base URL;
    /// `/<service>/FeatureServer/0/query` is appended).
    pub coal_url: Option<Url>,
    /// The EA data services platform for landfill, reservoir flood extents
    /// and coastal erosion (the base URL; the dataset paths are appended).
    pub ea_environment_url: Option<Url>,
    /// `DataMapWales`, for NRW's flood risk (the base URL; `/geoserver/ows` is
    /// appended).
    pub nrw_flood_url: Option<Url>,
    /// SEPA's `ArcGIS` server, for its flood maps (the base URL; the service
    /// path is appended).
    pub sepa_flood_url: Option<Url>,
    /// The Defra data services platform for the road and rail noise rasters
    /// (the base URL; the WCS paths are appended).
    pub noise_url: Option<Url>,
    /// PlanIt (the base URL; `/api/applics/json` is appended).
    pub planit_url: Option<Url>,
    /// The London Planning Datahub (the base URL; `/api-guest/applications/_search`
    /// is appended).
    pub london_datahub_url: Option<Url>,
}

/// A setting could not be read.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum ConfigError {
    #[error(transparent)]
    Fixtures(#[from] InvalidFixtureMode),
    #[error("invalid {name}: {reason}")]
    Invalid { name: &'static str, reason: String },
}

impl SourcesConfig {
    /// Reads `UNDERCROFT_FIXTURES`, `UNDERCROFT_POSTCODES_URL`, `UNDERCROFT_COAL_URL`,
    /// `UNDERCROFT_EPC_TOKEN`, `UNDERCROFT_OFCOM_KEY`, `UNDERCROFT_ENABLE_PLANIT`
    /// and `UNDERCROFT_ENABLE_LONDON_DATAHUB`. Unset or empty means the default
    /// (no token or key, and the two opt-in sources off). A token or key that
    /// cannot be sent in a header is an error, which does not repeat it, and
    /// so is an opt-in that is not a boolean.
    pub fn from_env() -> Result<Self, ConfigError> {
        Ok(Self {
            upstream: UpstreamConfig::from_env()?,
            postcodes_url: base_url(
                POSTCODES_URL_ENV,
                std::env::var(POSTCODES_URL_ENV).ok().as_deref(),
            )?,
            coal_url: base_url(COAL_URL_ENV, std::env::var(COAL_URL_ENV).ok().as_deref())?,
            epc_token: epc_token(std::env::var(epc::TOKEN_ENV).ok().as_deref())?,
            ofcom_key: ofcom_key(std::env::var(broadband::KEY_ENV).ok().as_deref())?,
            enable_planit: flag(
                PLANIT_ENABLE_ENV,
                std::env::var(PLANIT_ENABLE_ENV).ok().as_deref(),
            )?,
            enable_london_datahub: flag(
                LONDON_DATAHUB_ENABLE_ENV,
                std::env::var(LONDON_DATAHUB_ENABLE_ENV).ok().as_deref(),
            )?,
            database: None,
            epc_instance: SharedEpc::default(),
            overrides: Overrides::default(),
        })
    }
}

/// An on/off setting: `true` or `false` (also `1`/`0`, `yes`/`no`, `on`/`off`,
/// in any case). Unset or empty is off.
fn flag(name: &'static str, value: Option<&str>) -> Result<bool, ConfigError> {
    let Some(value) = value.map(str::trim).filter(|v| !v.is_empty()) else {
        return Ok(false);
    };
    match value.to_ascii_lowercase().as_str() {
        "true" | "1" | "yes" | "on" => Ok(true),
        "false" | "0" | "no" | "off" => Ok(false),
        _ => Err(ConfigError::Invalid {
            name,
            reason: "expected true or false".to_owned(),
        }),
    }
}

/// A base URL setting: `http(s)`, without a query or fragment. Unset or
/// empty is `None`.
fn base_url(name: &'static str, value: Option<&str>) -> Result<Option<Url>, ConfigError> {
    let invalid = |reason: &str| ConfigError::Invalid {
        name,
        reason: reason.to_owned(),
    };
    let Some(value) = value.map(str::trim).filter(|v| !v.is_empty()) else {
        return Ok(None);
    };
    let url = Url::parse(value).map_err(|e| invalid(&e.to_string()))?;
    if !matches!(url.scheme(), "http" | "https") || url.host_str().is_none() {
        return Err(invalid(
            "expected an http(s) URL such as http://localhost:8000",
        ));
    }
    if url.query().is_some() || url.fragment().is_some() {
        return Err(invalid("expected a base URL without a query or fragment"));
    }
    Ok(Some(url))
}

fn epc_token(value: Option<&str>) -> Result<Option<EpcToken>, ConfigError> {
    let Some(value) = value.map(str::trim).filter(|v| !v.is_empty()) else {
        return Ok(None);
    };
    // The error carries no part of the value.
    EpcToken::new(value)
        .map(Some)
        .map_err(|e| ConfigError::Invalid {
            name: epc::TOKEN_ENV,
            reason: e.to_string(),
        })
}

fn ofcom_key(value: Option<&str>) -> Result<Option<OfcomKey>, ConfigError> {
    let Some(value) = value.map(str::trim).filter(|v| !v.is_empty()) else {
        return Ok(None);
    };
    // The error carries no part of the value.
    OfcomKey::new(value)
        .map(Some)
        .map_err(|e| ConfigError::Invalid {
            name: broadband::KEY_ENV,
            reason: e.to_string(),
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn opt_ins_are_off_unless_true() {
        assert_eq!(flag(PLANIT_ENABLE_ENV, None), Ok(false));
        assert_eq!(flag(PLANIT_ENABLE_ENV, Some("  ")), Ok(false));
        assert_eq!(flag(PLANIT_ENABLE_ENV, Some("false")), Ok(false));
        assert_eq!(flag(PLANIT_ENABLE_ENV, Some("0")), Ok(false));
        for on in ["true", " TRUE ", "1", "yes", "On"] {
            assert_eq!(flag(PLANIT_ENABLE_ENV, Some(on)), Ok(true), "{on}");
        }
        // A typo is an error naming the setting, not a quiet "off" or "on".
        let err = flag(LONDON_DATAHUB_ENABLE_ENV, Some("ture")).unwrap_err();
        assert!(err.to_string().contains(LONDON_DATAHUB_ENABLE_ENV), "{err}");
        assert!(!SourcesConfig::default().enable_planit);
        assert!(!SourcesConfig::default().enable_london_datahub);
    }

    #[test]
    fn the_coal_url_is_an_optional_base_url_named_in_errors() {
        assert_eq!(base_url(COAL_URL_ENV, None), Ok(None));
        let url = base_url(
            COAL_URL_ENV,
            Some("https://gis.example.com/arcgis/rest/services"),
        )
        .unwrap()
        .unwrap();
        assert_eq!(url.host_str(), Some("gis.example.com"));
        let err = base_url(COAL_URL_ENV, Some("ftp://gis.example.com")).unwrap_err();
        assert!(err.to_string().contains(COAL_URL_ENV), "{err}");
    }

    #[test]
    fn the_ofcom_key_is_optional_and_never_echoed() {
        assert_eq!(ofcom_key(None), Ok(None));
        assert_eq!(ofcom_key(Some("  ")), Ok(None));
        assert!(ofcom_key(Some(" abc123 ")).unwrap().is_some());

        let err = ofcom_key(Some("not a key")).unwrap_err();
        assert!(matches!(err, ConfigError::Invalid { .. }));
        assert!(!err.to_string().contains("not a key"), "{err}");
        let config = SourcesConfig {
            ofcom_key: ofcom_key(Some("s3cr3t")).unwrap(),
            ..SourcesConfig::default()
        };
        assert!(!format!("{config:?}").contains("s3cr3t"));
    }

    #[test]
    fn the_epc_token_is_optional_and_never_echoed() {
        assert_eq!(epc_token(None), Ok(None));
        assert_eq!(epc_token(Some("  ")), Ok(None));
        assert!(epc_token(Some(" abc.def-123 ")).unwrap().is_some());

        let err = epc_token(Some("not a token")).unwrap_err();
        assert!(matches!(err, ConfigError::Invalid { .. }));
        assert!(!err.to_string().contains("not a token"), "{err}");
        // A config holding one is safe to log.
        let config = SourcesConfig {
            epc_token: epc_token(Some("s3cr3t")).unwrap(),
            ..SourcesConfig::default()
        };
        assert!(!format!("{config:?}").contains("s3cr3t"));
    }

    #[test]
    fn unset_or_blank_is_the_public_instance() {
        assert_eq!(base_url(POSTCODES_URL_ENV, None), Ok(None));
        assert_eq!(base_url(POSTCODES_URL_ENV, Some("")), Ok(None));
        assert_eq!(base_url(POSTCODES_URL_ENV, Some("  ")), Ok(None));
    }

    #[test]
    fn a_self_hosted_url_is_accepted() {
        let url = base_url(POSTCODES_URL_ENV, Some("http://localhost:8000"))
            .unwrap()
            .unwrap();
        assert_eq!(url.as_str(), "http://localhost:8000/");
        assert!(
            base_url(
                POSTCODES_URL_ENV,
                Some("https://geo.example.com/postcodes-io/")
            )
            .is_ok()
        );
    }

    #[test]
    fn anything_else_is_rejected() {
        for bad in [
            "localhost:8000",
            "ftp://example.com",
            "not a url",
            "http://example.com/?key=x",
            "http://example.com/#frag",
        ] {
            assert!(
                matches!(
                    base_url(POSTCODES_URL_ENV, Some(bad)),
                    Err(ConfigError::Invalid { .. })
                ),
                "{bad}"
            );
        }
    }
}
