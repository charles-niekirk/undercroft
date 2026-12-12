//! Server configuration, read from `UNDERCROFT_*` environment variables.
//!
//! Every variable is optional. In particular a missing database URL does not stop
//! the server starting: `/healthz` still answers and `/readyz` reports not ready.

use std::{io::IsTerminal as _, net::SocketAddr, num::NonZeroU32, time::Duration};

use axum::http::HeaderValue;

use crate::{MetricsMode, OtelConfig};

/// How log lines are rendered.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LogFormat {
    /// One JSON object per line, for log shippers.
    Json,
    /// Human-readable, coloured output for local development.
    Pretty,
}

impl LogFormat {
    /// JSON unless stderr is a terminal, so containers get structured logs and
    /// `cargo run` gets readable ones. `UNDERCROFT_LOG_FORMAT` overrides this.
    fn detect() -> Self {
        if std::io::stderr().is_terminal() {
            Self::Pretty
        } else {
            Self::Json
        }
    }
}

/// Which browser origins may call the API cross-origin.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CorsOrigins {
    /// Any origin (`*`). The API is public and read-only, with no cookies.
    Any,
    /// Only these origins, e.g. `https://app.example.com`.
    List(Vec<HeaderValue>),
}

/// Why configuration could not be read.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
#[error("invalid {name}: {reason}")]
pub struct ConfigError {
    name: &'static str,
    reason: String,
}

impl ConfigError {
    fn new(name: &'static str, reason: impl Into<String>) -> Self {
        Self {
            name,
            reason: reason.into(),
        }
    }
}

/// Runtime configuration for the API server.
#[derive(Debug, Clone)]
pub struct Config {
    /// `UNDERCROFT_DATABASE_URL`. `None` means no database: `/readyz` is not ready.
    pub database_url: Option<String>,
    /// `UNDERCROFT_LOG_FORMAT`: `json` or `pretty`.
    pub log_format: LogFormat,
    /// `UNDERCROFT_REQUEST_TIMEOUT_SECS`: hard limit for any one request.
    pub request_timeout: Duration,
    /// `UNDERCROFT_CORS_ORIGINS`: `*` or a comma-separated list of origins.
    pub cors_origins: CorsOrigins,
    /// `UNDERCROFT_MIGRATE_ON_START`: apply pending migrations before serving.
    pub migrate_on_start: bool,
    /// `UNDERCROFT_REQUIRE_API_KEY`: whether `/v1` needs `Authorization: Bearer
    /// <key>`. Unset means `true`, so a deployment that forgets the variable is
    /// closed, not open. Only an explicit `false` (local development) opens it.
    pub require_api_key: bool,
    /// `UNDERCROFT_API_KEY_RATE_PER_MINUTE`: requests an API key may make to
    /// `/v1` a minute, with bursts of up to that many, unless the key has its
    /// own rate (`keys create --rate-per-minute`). Applies only when keys are
    /// required.
    pub api_key_rate_per_minute: NonZeroU32,
    /// `UNDERCROFT_SAVED_REPORTS_PER_KEY`: how many unexpired saved reports
    /// one API key may hold. A save past it is refused with 429
    /// `saved-report-limit`. Applies only when keys are required: in open
    /// mode no key is recorded, so there is nothing to count by.
    pub saved_reports_per_key: NonZeroU32,
    /// `UNDERCROFT_METRICS_ENABLED` and `UNDERCROFT_METRICS_LISTEN`: whether the
    /// Prometheus `/metrics` endpoint is served, and where.
    pub metrics: MetricsMode,
    /// `UNDERCROFT_OTEL_*` and the standard `OTEL_*` variables: OTLP trace export.
    pub otel: OtelConfig,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            database_url: None,
            log_format: LogFormat::Pretty,
            // Above the engine's 6 s report deadline, so the engine always answers first.
            request_timeout: Duration::from_secs(15),
            cors_origins: CorsOrigins::Any,
            migrate_on_start: false,
            require_api_key: true,
            api_key_rate_per_minute: NonZeroU32::new(60).expect("60 is not zero"),
            saved_reports_per_key: NonZeroU32::new(1_000).expect("1,000 is not zero"),
            metrics: MetricsMode::Public,
            otel: OtelConfig::default(),
        }
    }
}

impl Config {
    /// Reads the process environment.
    pub fn from_env() -> Result<Self, ConfigError> {
        Self::from_lookup(|name| std::env::var(name).ok())
    }

    /// Reads configuration through `lookup`, so tests need not touch the environment.
    /// Unset and empty values both mean "use the default", matching `.env.example`.
    pub fn from_lookup(lookup: impl Fn(&str) -> Option<String>) -> Result<Self, ConfigError> {
        let get = |name: &str| {
            lookup(name)
                .map(|v| v.trim().to_owned())
                .filter(|v| !v.is_empty())
        };
        let defaults = Self::default();

        Ok(Self {
            database_url: get("UNDERCROFT_DATABASE_URL"),
            log_format: match get("UNDERCROFT_LOG_FORMAT").as_deref() {
                None => LogFormat::detect(),
                Some("json") => LogFormat::Json,
                Some("pretty") => LogFormat::Pretty,
                Some(other) => {
                    return Err(ConfigError::new(
                        "UNDERCROFT_LOG_FORMAT",
                        format!("expected `json` or `pretty`, got `{other}`"),
                    ));
                }
            },
            request_timeout: match get("UNDERCROFT_REQUEST_TIMEOUT_SECS") {
                None => defaults.request_timeout,
                Some(v) => match v.parse::<u64>() {
                    Ok(secs) if secs > 0 => Duration::from_secs(secs),
                    _ => {
                        return Err(ConfigError::new(
                            "UNDERCROFT_REQUEST_TIMEOUT_SECS",
                            format!("expected a positive number of seconds, got `{v}`"),
                        ));
                    }
                },
            },
            cors_origins: match get("UNDERCROFT_CORS_ORIGINS").as_deref() {
                None | Some("*") => CorsOrigins::Any,
                Some(list) => CorsOrigins::List(
                    list.split(',')
                        .map(str::trim)
                        .filter(|origin| !origin.is_empty())
                        .map(|origin| {
                            HeaderValue::from_str(origin).map_err(|_| {
                                ConfigError::new(
                                    "UNDERCROFT_CORS_ORIGINS",
                                    format!("`{origin}` is not a valid origin"),
                                )
                            })
                        })
                        .collect::<Result<_, _>>()?,
                ),
            },
            otel: OtelConfig::from_lookup(&get)
                .map_err(|(name, reason)| ConfigError::new(name, reason))?,
            metrics: metrics_mode(
                get("UNDERCROFT_METRICS_ENABLED").as_deref(),
                get("UNDERCROFT_METRICS_LISTEN").as_deref(),
            )?,
            migrate_on_start: match get("UNDERCROFT_MIGRATE_ON_START").as_deref() {
                None | Some("false") => false,
                Some("true") => true,
                Some(other) => {
                    return Err(ConfigError::new(
                        "UNDERCROFT_MIGRATE_ON_START",
                        format!("expected `true` or `false`, got `{other}`"),
                    ));
                }
            },
            require_api_key: match get("UNDERCROFT_REQUIRE_API_KEY").as_deref() {
                None | Some("true") => true,
                Some("false") => false,
                Some(other) => {
                    return Err(ConfigError::new(
                        "UNDERCROFT_REQUIRE_API_KEY",
                        format!("expected `true` or `false`, got `{other}`"),
                    ));
                }
            },
            api_key_rate_per_minute: match get("UNDERCROFT_API_KEY_RATE_PER_MINUTE") {
                None => defaults.api_key_rate_per_minute,
                Some(v) => v.parse().map_err(|_| {
                    ConfigError::new(
                        "UNDERCROFT_API_KEY_RATE_PER_MINUTE",
                        format!("expected a positive whole number, got `{v}`"),
                    )
                })?,
            },
            saved_reports_per_key: match get("UNDERCROFT_SAVED_REPORTS_PER_KEY") {
                None => defaults.saved_reports_per_key,
                Some(v) => v.parse().map_err(|_| {
                    ConfigError::new(
                        "UNDERCROFT_SAVED_REPORTS_PER_KEY",
                        format!("expected a positive whole number, got `{v}`"),
                    )
                })?,
            },
        })
    }
}

/// `enabled` is `true` (the default) or `false`; `listen` moves `/metrics` to its
/// own address.
fn metrics_mode(enabled: Option<&str>, listen: Option<&str>) -> Result<MetricsMode, ConfigError> {
    let enabled = match enabled {
        None | Some("true") => true,
        Some("false") => false,
        Some(other) => {
            return Err(ConfigError::new(
                "UNDERCROFT_METRICS_ENABLED",
                format!("expected `true` or `false`, got `{other}`"),
            ));
        }
    };
    let listen = listen
        .map(|addr| {
            addr.parse::<SocketAddr>().map_err(|_| {
                ConfigError::new(
                    "UNDERCROFT_METRICS_LISTEN",
                    format!("expected an address like `127.0.0.1:9090`, got `{addr}`"),
                )
            })
        })
        .transpose()?;
    Ok(match (enabled, listen) {
        (false, _) => MetricsMode::Off,
        (true, None) => MetricsMode::Public,
        (true, Some(addr)) => MetricsMode::Separate(addr),
    })
}

#[cfg(test)]
mod tests {
    use std::{collections::HashMap, time::Duration};

    use axum::http::HeaderValue;

    use super::{Config, CorsOrigins, LogFormat};

    fn parse(vars: &[(&str, &str)]) -> Result<Config, super::ConfigError> {
        let vars: HashMap<_, _> = vars.iter().copied().collect();
        Config::from_lookup(|name| vars.get(name).map(|v| (*v).to_owned()))
    }

    #[test]
    fn empty_environment_uses_defaults() {
        let config = parse(&[]).unwrap();

        assert_eq!(config.database_url, None);
        assert_eq!(config.request_timeout, Duration::from_secs(15));
        assert_eq!(config.cors_origins, CorsOrigins::Any);
        assert!(!config.migrate_on_start);
        assert!(config.require_api_key, "unset must fail closed");
        assert_eq!(config.api_key_rate_per_minute.get(), 60);
        assert_eq!(config.saved_reports_per_key.get(), 1_000);
        assert!(Config::default().require_api_key);
    }

    #[test]
    fn empty_values_count_as_unset() {
        let config = parse(&[
            ("UNDERCROFT_DATABASE_URL", ""),
            ("UNDERCROFT_MIGRATE_ON_START", " "),
            ("UNDERCROFT_REQUIRE_API_KEY", ""),
        ])
        .unwrap();

        assert_eq!(config.database_url, None);
        assert!(!config.migrate_on_start);
        assert!(config.require_api_key);
    }

    #[test]
    fn reads_every_variable() {
        let config = parse(&[
            ("UNDERCROFT_DATABASE_URL", "postgres://db/undercroft"),
            ("UNDERCROFT_LOG_FORMAT", "json"),
            ("UNDERCROFT_REQUEST_TIMEOUT_SECS", "30"),
            (
                "UNDERCROFT_CORS_ORIGINS",
                "https://a.example, https://b.example",
            ),
            ("UNDERCROFT_MIGRATE_ON_START", "true"),
            ("UNDERCROFT_REQUIRE_API_KEY", "false"),
            ("UNDERCROFT_API_KEY_RATE_PER_MINUTE", "600"),
            ("UNDERCROFT_SAVED_REPORTS_PER_KEY", "50"),
        ])
        .unwrap();

        assert_eq!(
            config.database_url.as_deref(),
            Some("postgres://db/undercroft")
        );
        assert_eq!(config.log_format, LogFormat::Json);
        assert_eq!(config.request_timeout, Duration::from_secs(30));
        assert_eq!(
            config.cors_origins,
            CorsOrigins::List(vec![
                HeaderValue::from_static("https://a.example"),
                HeaderValue::from_static("https://b.example"),
            ])
        );
        assert!(config.migrate_on_start);
        assert!(!config.require_api_key);
        assert_eq!(config.api_key_rate_per_minute.get(), 600);
        assert_eq!(config.saved_reports_per_key.get(), 50);
    }

    #[test]
    fn metrics_are_public_unless_turned_off_or_moved() {
        use crate::MetricsMode;

        assert_eq!(parse(&[]).unwrap().metrics, MetricsMode::Public);
        assert_eq!(
            parse(&[("UNDERCROFT_METRICS_ENABLED", "false")])
                .unwrap()
                .metrics,
            MetricsMode::Off
        );
        let moved = parse(&[("UNDERCROFT_METRICS_LISTEN", "127.0.0.1:9090")]).unwrap();
        assert_eq!(
            moved.metrics,
            MetricsMode::Separate("127.0.0.1:9090".parse().unwrap())
        );
        // Off wins over an address: nothing is served.
        let off = parse(&[
            ("UNDERCROFT_METRICS_ENABLED", "false"),
            ("UNDERCROFT_METRICS_LISTEN", "127.0.0.1:9090"),
        ])
        .unwrap();
        assert_eq!(off.metrics, MetricsMode::Off);
    }

    #[test]
    fn rejects_malformed_values() {
        for (name, value) in [
            ("UNDERCROFT_LOG_FORMAT", "xml"),
            ("UNDERCROFT_REQUEST_TIMEOUT_SECS", "0"),
            ("UNDERCROFT_REQUEST_TIMEOUT_SECS", "soon"),
            ("UNDERCROFT_MIGRATE_ON_START", "yes"),
            ("UNDERCROFT_REQUIRE_API_KEY", "no"),
            ("UNDERCROFT_REQUIRE_API_KEY", "0"),
            ("UNDERCROFT_REQUIRE_API_KEY", "False"),
            ("UNDERCROFT_API_KEY_RATE_PER_MINUTE", "0"),
            ("UNDERCROFT_API_KEY_RATE_PER_MINUTE", "-1"),
            ("UNDERCROFT_API_KEY_RATE_PER_MINUTE", "lots"),
            ("UNDERCROFT_SAVED_REPORTS_PER_KEY", "0"),
            ("UNDERCROFT_SAVED_REPORTS_PER_KEY", "unlimited"),
            ("UNDERCROFT_METRICS_ENABLED", "maybe"),
            ("UNDERCROFT_METRICS_LISTEN", "9090"),
            ("UNDERCROFT_OTEL_SAMPLE_RATIO", "2"),
        ] {
            let err = parse(&[(name, value)]).unwrap_err();
            assert!(err.to_string().contains(name), "{err}");
        }
    }
}
