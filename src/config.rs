//! Typed configuration loaded from environment variables.
//!
//! Every variable is validated at startup and *all* problems are reported in one
//! error, so a misconfigured deploy fails immediately with a clear message.

use std::{
    env,
    net::{IpAddr, Ipv4Addr, SocketAddr},
    num::{NonZeroU32, NonZeroU64, NonZeroUsize},
    path::PathBuf,
    str::FromStr,
    time::Duration,
};

use axum::http::HeaderValue;
use url::Url;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LogFormat {
    Pretty,
    Json,
}

/// A token bucket: `burst` requests at once, then one more every `refill_secs`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RateLimit {
    pub burst: NonZeroU32,
    pub refill_secs: NonZeroU64,
}

const MB: u64 = 1024 * 1024;

/// Limits for file uploads (§5.6 of the project docs).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UploadLimits {
    pub max_files: usize,
    pub max_file_bytes: u64,
    pub max_request_bytes: u64,
}

/// How file-processing jobs share the machine.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct JobLimits {
    /// Jobs that may run at the same time. Each image job can peak at about
    /// 500 MB, so keep this at `max(1, (RAM - 200 MB) / 500 MB)`.
    pub max_concurrent: NonZeroUsize,
    /// How long a request waits for a free slot before getting `503 busy`.
    pub queue_wait: Duration,
    /// How long one job may run before getting `503 processing_timeout`.
    pub timeout: Duration,
}

#[derive(Debug, Clone)]
pub struct Config {
    pub host: IpAddr,
    pub port: u16,
    pub database_url: String,
    pub cors_allowed_origins: Vec<HeaderValue>,
    pub log_format: LogFormat,
    /// Public base URL of short links, without a trailing slash,
    /// e.g. `https://nxa.example`. Short URLs are built from this, never from
    /// the request's `Host` header.
    pub short_link_base_url: String,
    /// Where the bare short domain and the 404/410 pages send people.
    pub frontend_url: String,
    /// Lowercase hosts that short links must not point to: the short-link
    /// host plus `BLOCKED_LINK_HOSTS`. Prevents redirect loops and chains.
    pub blocked_link_hosts: Vec<String>,
    /// Read the client IP from `X-Forwarded-For` and similar headers. Only
    /// safe behind a proxy that overwrites them.
    pub trust_proxy_headers: bool,
    pub links_rate_limit: RateLimit,
    pub uploads_rate_limit: RateLimit,
    pub upload_limits: UploadLimits,
    pub job_limits: JobLimits,
    /// Images with more pixels are refused before decoding (decompression
    /// bombs). 50 MP covers 48 MP phone photos.
    pub max_image_pixels: u64,
    /// Where uploads are spooled, one `nexa-*` directory per request. Must be
    /// on disk, not tmpfs, or large uploads use RAM.
    pub temp_dir: PathBuf,
    /// The qpdf program used to merge PDFs: a name looked up on `PATH`, or
    /// a full path. Checked at startup.
    pub qpdf_path: PathBuf,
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
        let short_link_base_url = base_url(&get, "SHORT_LINK_BASE_URL", &mut errors);
        let frontend_url = base_url(&get, "FRONTEND_URL", &mut errors);
        let trust_proxy_headers = parse_or(&get, "TRUST_PROXY_HEADERS", false, &mut errors);
        let links_rate_limit = RateLimit {
            burst: parse_or(
                &get,
                "RATE_LIMIT_LINKS_BURST",
                NonZeroU32::new(5).unwrap(),
                &mut errors,
            ),
            refill_secs: parse_or(
                &get,
                "RATE_LIMIT_LINKS_REFILL_SECS",
                NonZeroU64::new(6).unwrap(),
                &mut errors,
            ),
        };
        let uploads_rate_limit = RateLimit {
            burst: parse_or(
                &get,
                "RATE_LIMIT_UPLOADS_BURST",
                NonZeroU32::new(3).unwrap(),
                &mut errors,
            ),
            refill_secs: parse_or(
                &get,
                "RATE_LIMIT_UPLOADS_REFILL_SECS",
                NonZeroU64::new(10).unwrap(),
                &mut errors,
            ),
        };
        let max_file_mb: NonZeroU64 = parse_or(
            &get,
            "MAX_FILE_SIZE_MB",
            NonZeroU64::new(20).unwrap(),
            &mut errors,
        );
        let max_request_mb: NonZeroU64 = parse_or(
            &get,
            "MAX_REQUEST_SIZE_MB",
            NonZeroU64::new(100).unwrap(),
            &mut errors,
        );
        if max_file_mb > max_request_mb {
            errors.push(format!(
                "MAX_FILE_SIZE_MB ({max_file_mb}) must not be larger than MAX_REQUEST_SIZE_MB ({max_request_mb})"
            ));
        }
        let upload_limits = UploadLimits {
            max_files: parse_or(
                &get,
                "MAX_FILES_PER_REQUEST",
                NonZeroUsize::new(20).unwrap(),
                &mut errors,
            )
            .get(),
            max_file_bytes: max_file_mb.get() * MB,
            max_request_bytes: max_request_mb.get() * MB,
        };
        let job_limits = JobLimits {
            max_concurrent: parse_or(
                &get,
                "MAX_CONCURRENT_JOBS",
                NonZeroUsize::new(1).unwrap(),
                &mut errors,
            ),
            queue_wait: Duration::from_secs(parse_or(
                &get,
                "JOB_QUEUE_WAIT_SECS",
                15_u64,
                &mut errors,
            )),
            timeout: Duration::from_secs(
                parse_or(
                    &get,
                    "JOB_TIMEOUT_SECS",
                    NonZeroU64::new(60).unwrap(),
                    &mut errors,
                )
                .get(),
            ),
        };
        let max_image_pixels = parse_or(
            &get,
            "MAX_IMAGE_PIXELS",
            NonZeroU64::new(50_000_000).unwrap(),
            &mut errors,
        )
        .get();
        let temp_dir = non_empty(&get, "TEMP_DIR").map_or_else(env::temp_dir, PathBuf::from);
        let qpdf_path =
            PathBuf::from(non_empty(&get, "QPDF_PATH").unwrap_or_else(|| "qpdf".to_owned()));

        let mut blocked_link_hosts: Vec<String> = short_link_base_url
            .as_ref()
            .and_then(|url| url.host_str())
            .map(normalize_host)
            .into_iter()
            .collect();
        for host in non_empty(&get, "BLOCKED_LINK_HOSTS")
            .unwrap_or_default()
            .split(',')
            .map(normalize_host)
            .filter(|host| !host.is_empty())
        {
            if host.contains(['/', ':']) && !host.starts_with('[') {
                errors.push(format!(
                    "BLOCKED_LINK_HOSTS entries must be bare hosts like \"api.nexa.example\", got {host:?}"
                ));
            } else if !blocked_link_hosts.contains(&host) {
                blocked_link_hosts.push(host);
            }
        }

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
                short_link_base_url: without_trailing_slash(short_link_base_url),
                frontend_url: without_trailing_slash(frontend_url),
                blocked_link_hosts,
                trust_proxy_headers,
                links_rate_limit,
                uploads_rate_limit,
                upload_limits,
                job_limits,
                max_image_pixels,
                temp_dir,
                qpdf_path,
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

/// Lowercases a host and drops a trailing dot, so `NXA.example.` and
/// `nxa.example` compare equal.
pub fn normalize_host(host: &str) -> String {
    host.trim().trim_end_matches('.').to_ascii_lowercase()
}

/// A required absolute `http(s)` URL with a host and nothing after it but an
/// optional `/`.
fn base_url(
    get: &impl Fn(&str) -> Option<String>,
    key: &str,
    errors: &mut Vec<String>,
) -> Option<Url> {
    let raw = required(get, key, errors)?;
    let valid = Url::parse(&raw).ok().filter(|url| {
        matches!(url.scheme(), "http" | "https")
            && url.host().is_some()
            && url.path() == "/"
            && url.query().is_none()
            && url.fragment().is_none()
            && url.username().is_empty()
            && url.password().is_none()
    });
    if valid.is_none() {
        errors.push(format!(
            "{key} must look like \"https://host[:port]\" with no path, got {raw:?}"
        ));
    }
    valid
}

fn without_trailing_slash(url: Option<Url>) -> String {
    url.map(|url| url.as_str().trim_end_matches('/').to_owned())
        .unwrap_or_default()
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

    const MINIMAL: [(&str, &str); 4] = [
        ("DATABASE_URL", "postgres://nexa:nexa@localhost:5432/nexa"),
        ("CORS_ALLOWED_ORIGINS", "http://localhost:3000"),
        ("SHORT_LINK_BASE_URL", "http://localhost:8080"),
        ("FRONTEND_URL", "http://localhost:3000"),
    ];

    fn with(extra: &[(&'static str, &'static str)]) -> Vec<(&'static str, &'static str)> {
        let mut vars: Vec<_> = MINIMAL
            .iter()
            .filter(|(key, _)| !extra.iter().any(|(k, _)| k == key))
            .copied()
            .collect();
        vars.extend_from_slice(extra);
        vars
    }

    #[test]
    fn minimal_config_uses_defaults() {
        let config = load(&MINIMAL).expect("valid config");
        assert_eq!(config.bind_addr().to_string(), "0.0.0.0:8080");
        assert_eq!(config.log_format, LogFormat::Pretty);
        assert_eq!(config.cors_allowed_origins, ["http://localhost:3000"]);
        assert_eq!(config.short_link_base_url, "http://localhost:8080");
        assert_eq!(config.frontend_url, "http://localhost:3000");
        assert_eq!(config.blocked_link_hosts, ["localhost"]);
        assert!(!config.trust_proxy_headers);
        assert_eq!(config.links_rate_limit.burst.get(), 5);
        assert_eq!(config.links_rate_limit.refill_secs.get(), 6);
        assert_eq!(config.uploads_rate_limit.burst.get(), 3);
        assert_eq!(config.uploads_rate_limit.refill_secs.get(), 10);
        assert_eq!(
            config.upload_limits,
            UploadLimits {
                max_files: 20,
                max_file_bytes: 20 * MB,
                max_request_bytes: 100 * MB,
            }
        );
        assert_eq!(config.job_limits.max_concurrent.get(), 1);
        assert_eq!(config.job_limits.queue_wait, Duration::from_secs(15));
        assert_eq!(config.job_limits.timeout, Duration::from_secs(60));
        assert_eq!(config.max_image_pixels, 50_000_000);
        assert_eq!(config.temp_dir, env::temp_dir());
        assert_eq!(config.qpdf_path, PathBuf::from("qpdf"));
    }

    #[test]
    fn reads_upload_and_job_settings() {
        let config = load(&with(&[
            ("MAX_FILES_PER_REQUEST", "5"),
            ("MAX_FILE_SIZE_MB", "2"),
            ("MAX_REQUEST_SIZE_MB", "8"),
            ("MAX_CONCURRENT_JOBS", "3"),
            ("JOB_QUEUE_WAIT_SECS", "0"),
            ("JOB_TIMEOUT_SECS", "30"),
            ("TEMP_DIR", "/var/tmp/nexa"),
            ("QPDF_PATH", "/opt/qpdf/bin/qpdf"),
        ]))
        .expect("valid config");
        assert_eq!(config.upload_limits.max_files, 5);
        assert_eq!(config.upload_limits.max_file_bytes, 2 * MB);
        assert_eq!(config.upload_limits.max_request_bytes, 8 * MB);
        assert_eq!(config.job_limits.max_concurrent.get(), 3);
        assert_eq!(config.job_limits.queue_wait, Duration::ZERO);
        assert_eq!(config.job_limits.timeout, Duration::from_secs(30));
        assert_eq!(config.temp_dir, PathBuf::from("/var/tmp/nexa"));
        assert_eq!(config.qpdf_path, PathBuf::from("/opt/qpdf/bin/qpdf"));
    }

    #[test]
    fn rejects_impossible_upload_and_job_settings() {
        let err = load(&with(&[
            ("MAX_FILE_SIZE_MB", "200"),
            ("MAX_FILES_PER_REQUEST", "0"),
            ("MAX_CONCURRENT_JOBS", "0"),
            ("JOB_TIMEOUT_SECS", "0"),
        ]))
        .expect_err("must fail");
        let message = err.to_string();
        for key in [
            "MAX_FILE_SIZE_MB (200) must not be larger",
            "MAX_FILES_PER_REQUEST",
            "MAX_CONCURRENT_JOBS",
            "JOB_TIMEOUT_SECS",
        ] {
            assert!(message.contains(key), "{key} missing from: {message}");
        }
    }

    #[test]
    fn reports_every_missing_variable_at_once() {
        let err = load(&[]).expect_err("must fail");
        assert_eq!(err.0.len(), 4, "{err}");
        for key in [
            "DATABASE_URL",
            "CORS_ALLOWED_ORIGINS",
            "SHORT_LINK_BASE_URL",
            "FRONTEND_URL",
        ] {
            assert!(err.to_string().contains(key), "{key} missing from: {err}");
        }
    }

    #[test]
    fn blank_values_count_as_missing() {
        let err = load(&[
            ("DATABASE_URL", "  "),
            ("CORS_ALLOWED_ORIGINS", ""),
            ("SHORT_LINK_BASE_URL", " "),
            ("FRONTEND_URL", ""),
        ])
        .unwrap_err();
        assert_eq!(err.0.len(), 4, "{err}");
    }

    #[test]
    fn rejects_invalid_values() {
        let err = load(&with(&[
            ("PORT", "eighty"),
            ("HOST", "nope"),
            ("LOG_FORMAT", "xml"),
            ("TRUST_PROXY_HEADERS", "yes"),
            ("RATE_LIMIT_LINKS_BURST", "0"),
            ("RATE_LIMIT_LINKS_REFILL_SECS", "-1"),
        ]))
        .unwrap_err();
        assert_eq!(err.0.len(), 6, "{err}");
    }

    #[test]
    fn parses_multiple_origins() {
        let config = load(&with(&[(
            "CORS_ALLOWED_ORIGINS",
            " http://localhost:3000 , https://nexa.example ,",
        )]))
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
            let result = load(&with(&[("CORS_ALLOWED_ORIGINS", bad)]));
            assert!(result.is_err(), "{bad:?} should be rejected");
        }
    }

    #[test]
    fn base_urls_drop_the_trailing_slash() {
        let config = load(&with(&[
            ("SHORT_LINK_BASE_URL", "https://NXA.example/"),
            ("FRONTEND_URL", "https://nexa.example"),
        ]))
        .unwrap();
        assert_eq!(config.short_link_base_url, "https://nxa.example");
        assert_eq!(config.frontend_url, "https://nexa.example");
    }

    #[test]
    fn rejects_base_urls_with_paths_or_wrong_scheme() {
        for bad in [
            "nxa.example",
            "ftp://nxa.example",
            "https://nxa.example/s",
            "https://nxa.example/?a=1",
            "https://user:pw@nxa.example",
        ] {
            let result = load(&with(&[("SHORT_LINK_BASE_URL", bad)]));
            assert!(result.is_err(), "{bad:?} should be rejected");
        }
    }

    #[test]
    fn blocked_hosts_include_the_short_link_host() {
        let config = load(&with(&[
            ("SHORT_LINK_BASE_URL", "https://nxa.example"),
            ("BLOCKED_LINK_HOSTS", " API.nexa.example. , nxa.example,"),
        ]))
        .unwrap();
        assert_eq!(
            config.blocked_link_hosts,
            ["nxa.example", "api.nexa.example"]
        );

        let err = load(&with(&[("BLOCKED_LINK_HOSTS", "https://api.nexa.example")]));
        assert!(err.is_err(), "a URL is not a bare host");
    }
}
