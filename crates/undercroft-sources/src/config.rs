//! What source constructors need from the deployment.

use undercroft_upstream::{InvalidFixtureMode, UpstreamConfig, Url};

/// Environment variable naming a self-hosted postcodes.io.
pub const POSTCODES_URL_ENV: &str = "UNDERCROFT_POSTCODES_URL";

/// Settings shared by the source modules. Later PRs add the keys and URLs
/// that individual sources read (`UNDERCROFT_EPC_TOKEN` and so on).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SourcesConfig {
    /// Live, record or replay transport for every upstream client.
    pub upstream: UpstreamConfig,
    /// Base URL of a self-hosted postcodes.io. `None` uses
    /// `https://api.postcodes.io`.
    pub postcodes_url: Option<Url>,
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
    /// Reads `UNDERCROFT_FIXTURES` and `UNDERCROFT_POSTCODES_URL`. Unset or
    /// empty means the default.
    pub fn from_env() -> Result<Self, ConfigError> {
        Ok(Self {
            upstream: UpstreamConfig::from_env()?,
            postcodes_url: postcodes_url(std::env::var(POSTCODES_URL_ENV).ok().as_deref())?,
        })
    }
}

fn postcodes_url(value: Option<&str>) -> Result<Option<Url>, ConfigError> {
    let invalid = |reason: &str| ConfigError::Invalid {
        name: POSTCODES_URL_ENV,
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unset_or_blank_is_the_public_instance() {
        assert_eq!(postcodes_url(None), Ok(None));
        assert_eq!(postcodes_url(Some("")), Ok(None));
        assert_eq!(postcodes_url(Some("  ")), Ok(None));
    }

    #[test]
    fn a_self_hosted_url_is_accepted() {
        let url = postcodes_url(Some("http://localhost:8000"))
            .unwrap()
            .unwrap();
        assert_eq!(url.as_str(), "http://localhost:8000/");
        assert!(postcodes_url(Some("https://geo.example.com/postcodes-io/")).is_ok());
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
                matches!(postcodes_url(Some(bad)), Err(ConfigError::Invalid { .. })),
                "{bad}"
            );
        }
    }
}
