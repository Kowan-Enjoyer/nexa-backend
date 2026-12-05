//! Typed configuration loaded from environment variables.
//!
//! Every variable is validated at startup and *all* problems are reported in one
//! error, so a misconfigured deploy fails immediately with a clear message.

use std::{
    env,
    net::{IpAddr, Ipv4Addr, SocketAddr},
    str::FromStr,
};

use axum::http::HeaderValue;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LogFormat {
    Pretty,
    Json,
}

#[derive(Debug, Clone)]
pub struct Config {
    pub host: IpAddr,
    pub port: u16,
    pub database_url: String,
    pub cors_allowed_origins: Vec<HeaderValue>,
    pub log_format: LogFormat,
}

#[derive(Debug, thiserror::Error)]
#[error("invalid configuration:\n  - {}", .0.join("\n  - "))]
pub struct ConfigError(pub Vec<String>);

impl Config {
    /// Reads configuration from the process environment.
    pub fn from_env() -> Result<Self, ConfigError> {
        Self::from_lookup(|key| env::var(key).ok())
    }

    /// Reads configuration through `get`, which makes it testable without
    /// touching the process environment.
    pub fn from_lookup(get: impl Fn(&str) -> Option<String>) -> Result<Self, ConfigError> {
        let mut errors = Vec::new();

        let host = parse_or(&get, "HOST", IpAddr::V4(Ipv4Addr::UNSPECIFIED), &mut errors);
        let port = parse_or(&get, "PORT", 8080_u16, &mut errors);
        let database_url = required(&get, "DATABASE_URL", &mut errors).unwrap_or_default();
        let cors_allowed_origins = required(&get, "CORS_ALLOWED_ORIGINS", &mut errors)
            .map(|raw| parse_origins(&raw, &mut errors))
            .unwrap_or_default();
        let log_format = match non_empty(&get, "LOG_FORMAT").as_deref() {
            None | Some("pretty") => LogFormat::Pretty,
            Some("json") => LogFormat::Json,
            Some(other) => {
                errors.push(format!(
                    "LOG_FORMAT must be \"pretty\" or \"json\", got {other:?}"
                ));
                LogFormat::Pretty
            }
        };

        if errors.is_empty() {
            Ok(Self {
                host,
                port,
                database_url,
                cors_allowed_origins,
                log_format,
            })
        } else {
            Err(ConfigError(errors))
        }
    }

    pub fn bind_addr(&self) -> SocketAddr {
        SocketAddr::new(self.host, self.port)
    }
}

/// Returns the trimmed value, treating unset and blank the same.
fn non_empty(get: &impl Fn(&str) -> Option<String>, key: &str) -> Option<String> {
    get(key)
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty())
}

fn required(
    get: &impl Fn(&str) -> Option<String>,
    key: &str,
    errors: &mut Vec<String>,
) -> Option<String> {
    let value = non_empty(get, key);
    if value.is_none() {
        errors.push(format!("{key} is required but not set"));
    }
    value
}

fn parse_or<T: FromStr>(
    get: &impl Fn(&str) -> Option<String>,
    key: &str,
    default: T,
    errors: &mut Vec<String>,
) -> T {
    match non_empty(get, key) {
        None => default,
        Some(raw) => raw.parse().unwrap_or_else(|_| {
            errors.push(format!("{key} has an invalid value: {raw:?}"));
            default
        }),
    }
}

/// Parses a comma-separated list of exact origins such as
/// `http://localhost:3000,https://nexa.example`.
fn parse_origins(raw: &str, errors: &mut Vec<String>) -> Vec<HeaderValue> {
    let mut origins = Vec::new();
    for origin in raw.split(',').map(str::trim).filter(|o| !o.is_empty()) {
        let rest = origin
            .strip_prefix("https://")
            .or_else(|| origin.strip_prefix("http://"));
        match rest {
            Some(host) if !host.is_empty() && !host.contains('/') => {
                match HeaderValue::from_str(origin) {
                    Ok(value) => origins.push(value),
                    Err(_) => errors.push(format!(
                        "CORS_ALLOWED_ORIGINS contains an invalid origin: {origin:?}"
                    )),
                }
            }
            _ => errors.push(format!(
                "CORS_ALLOWED_ORIGINS entries must look like \"https://host[:port]\" \
                 with no path or trailing slash, got {origin:?}"
            )),
        }
    }
    if origins.is_empty() && errors.is_empty() {
        errors.push("CORS_ALLOWED_ORIGINS must contain at least one origin".to_owned());
    }
    origins
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn load(vars: &[(&str, &str)]) -> Result<Config, ConfigError> {
        let map: HashMap<String, String> = vars
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect();
        Config::from_lookup(|key| map.get(key).cloned())
    }

    const MINIMAL: [(&str, &str); 2] = [
        ("DATABASE_URL", "postgres://nexa:nexa@localhost:5432/nexa"),
        ("CORS_ALLOWED_ORIGINS", "http://localhost:3000"),
    ];

    #[test]
    fn minimal_config_uses_defaults() {
        let config = load(&MINIMAL).expect("valid config");
        assert_eq!(config.bind_addr().to_string(), "0.0.0.0:8080");
        assert_eq!(config.log_format, LogFormat::Pretty);
        assert_eq!(config.cors_allowed_origins, ["http://localhost:3000"]);
    }

    #[test]
    fn reports_every_missing_variable_at_once() {
        let err = load(&[]).expect_err("must fail");
        assert_eq!(err.0.len(), 2, "{err}");
        assert!(err.to_string().contains("DATABASE_URL"));
        assert!(err.to_string().contains("CORS_ALLOWED_ORIGINS"));
    }

    #[test]
    fn blank_values_count_as_missing() {
        let err = load(&[("DATABASE_URL", "  "), ("CORS_ALLOWED_ORIGINS", "")]).unwrap_err();
        assert_eq!(err.0.len(), 2, "{err}");
    }

    #[test]
    fn rejects_invalid_values() {
        let mut vars = MINIMAL.to_vec();
        vars.extend([("PORT", "eighty"), ("HOST", "nope"), ("LOG_FORMAT", "xml")]);
        let err = load(&vars).unwrap_err();
        assert_eq!(err.0.len(), 3, "{err}");
    }

    #[test]
    fn parses_multiple_origins() {
        let config = load(&[
            MINIMAL[0],
            (
                "CORS_ALLOWED_ORIGINS",
                " http://localhost:3000 , https://nexa.example ,",
            ),
        ])
        .unwrap();
        assert_eq!(
            config.cors_allowed_origins,
            ["http://localhost:3000", "https://nexa.example"]
        );
    }

    #[test]
    fn rejects_origins_with_paths_or_wrong_scheme() {
        for bad in [
            "https://nexa.example/",
            "https://nexa.example/app",
            "nexa.example",
            "ftp://nexa.example",
            "https://",
        ] {
            let result = load(&[MINIMAL[0], ("CORS_ALLOWED_ORIGINS", bad)]);
            assert!(result.is_err(), "{bad:?} should be rejected");
        }
    }
}
