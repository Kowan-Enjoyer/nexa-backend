//! Rules for the URLs people may shorten.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

use axum::http::StatusCode;
use url::{Host, Url};

use crate::{config::normalize_host, error::AppError};

pub const MAX_URL_LENGTH: usize = 2048;

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum InvalidUrl {
    #[error("Enter a URL to shorten.")]
    Empty,
    #[error("That URL is too long. The limit is 2048 characters.")]
    TooLong,
    #[error("That doesn't look like a valid URL. Use a full address such as https://example.com.")]
    Malformed,
    #[error("Only http:// and https:// links can be shortened.")]
    Scheme,
    #[error("Links that contain a username or password can't be shortened.")]
    Credentials,
    #[error("That link already points to this service, so it can't be shortened again.")]
    OwnHost,
    #[error("Links to local or private network addresses can't be shortened.")]
    NotPublic,
}

impl From<InvalidUrl> for AppError {
    fn from(err: InvalidUrl) -> Self {
        AppError::client(StatusCode::BAD_REQUEST, "invalid_url", err.to_string())
    }
}

/// Parses and checks a URL to shorten, returning its normalized form.
/// `blocked_hosts` must be normalized with [`normalize_host`].
pub fn target_url(raw: &str, blocked_hosts: &[String]) -> Result<Url, InvalidUrl> {
    let raw = raw.trim();
    if raw.is_empty() {
        return Err(InvalidUrl::Empty);
    }
    if raw.len() > MAX_URL_LENGTH {
        return Err(InvalidUrl::TooLong);
    }

    let url = Url::parse(raw).map_err(|_| InvalidUrl::Malformed)?;
    if !matches!(url.scheme(), "http" | "https") {
        return Err(InvalidUrl::Scheme);
    }
    // Phishing trick: https://paypal.com@evil.example/ goes to evil.example.
    if !url.username().is_empty() || url.password().is_some() {
        return Err(InvalidUrl::Credentials);
    }
    let host = url.host().ok_or(InvalidUrl::Malformed)?;
    let host_str = url.host_str().map(normalize_host).unwrap_or_default();
    if blocked_hosts.contains(&host_str) {
        return Err(InvalidUrl::OwnHost);
    }
    let public = match host {
        Host::Domain(_) => is_public_domain(&host_str),
        Host::Ipv4(ip) => is_public_ip(IpAddr::V4(ip)),
        Host::Ipv6(ip) => is_public_ip(IpAddr::V6(ip)),
    };
    if !public {
        return Err(InvalidUrl::NotPublic);
    }
    // Normalizing can grow the URL (percent-encoding, punycode).
    if url.as_str().len() > MAX_URL_LENGTH {
        return Err(InvalidUrl::TooLong);
    }
    Ok(url)
}

/// `localhost`, `*.localhost` and single-label names such as `router` only
/// resolve on the visitor's own machine or network.
fn is_public_domain(host: &str) -> bool {
    host != "localhost" && !host.ends_with(".localhost") && host.contains('.')
}

fn is_public_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => is_public_v4(ip),
        IpAddr::V6(ip) => match ip.to_ipv4_mapped() {
            Some(v4) => is_public_v4(v4),
            None => is_public_v6(ip),
        },
    }
}

fn is_public_v4(ip: Ipv4Addr) -> bool {
    let [a, b, ..] = ip.octets();
    let this_network = a == 0; // 0.0.0.0/8
    let shared = a == 100 && (64..128).contains(&b); // 100.64.0.0/10, carrier-grade NAT
    !(this_network
        || shared
        || ip.is_loopback()
        || ip.is_private()
        || ip.is_link_local()
        || ip.is_broadcast()
        || ip.is_multicast()
        || ip.is_documentation())
}

fn is_public_v6(ip: Ipv6Addr) -> bool {
    !(ip.is_unspecified()
        || ip.is_loopback()
        || ip.is_unique_local()
        || ip.is_unicast_link_local()
        || ip.is_multicast())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn check(raw: &str) -> Result<String, InvalidUrl> {
        target_url(
            raw,
            &["nxa.example".to_owned(), "api.nexa.example".to_owned()],
        )
        .map(String::from)
    }

    #[test]
    fn accepts_and_normalizes_public_http_urls() {
        assert_eq!(
            check("https://example.com").unwrap(),
            "https://example.com/"
        );
        assert_eq!(
            check("  HTTP://Example.COM/a b?q=1#top ").unwrap(),
            "http://example.com/a%20b?q=1#top"
        );
        assert_eq!(check("https://8.8.8.8/").unwrap(), "https://8.8.8.8/");
        assert_eq!(
            check("https://[2606:4700::1111]/").unwrap(),
            "https://[2606:4700::1111]/"
        );
        assert_eq!(
            check("https://bücher.example/").unwrap(),
            "https://xn--bcher-kva.example/"
        );
    }

    #[test]
    fn rejects_empty_and_malformed() {
        assert_eq!(check("   "), Err(InvalidUrl::Empty));
        assert_eq!(check("example.com"), Err(InvalidUrl::Malformed));
        assert_eq!(check("https://"), Err(InvalidUrl::Malformed));
        assert_eq!(check("not a url"), Err(InvalidUrl::Malformed));
    }

    #[test]
    fn rejects_other_schemes() {
        for raw in [
            "javascript:alert(1)",
            "JavaScript:alert(1)",
            "data:text/html,<script>alert(1)</script>",
            "ftp://example.com/file",
            "file:///etc/passwd",
            "mailto:someone@example.com",
        ] {
            assert_eq!(check(raw), Err(InvalidUrl::Scheme), "{raw}");
        }
    }

    #[test]
    fn rejects_credentials() {
        assert_eq!(
            check("https://paypal.com@evil.example/"),
            Err(InvalidUrl::Credentials)
        );
        assert_eq!(
            check("https://user:pw@example.com/"),
            Err(InvalidUrl::Credentials)
        );
    }

    #[test]
    fn rejects_own_hosts_in_any_spelling() {
        for raw in [
            "https://nxa.example/aB3xK9q",
            "http://NXA.example:8443/x",
            "https://nxa.example./x",
            "https://api.nexa.example/api/links",
        ] {
            assert_eq!(check(raw), Err(InvalidUrl::OwnHost), "{raw}");
        }
        assert!(
            check("https://www.nxa.example/").is_ok(),
            "other hosts are fine"
        );
    }

    #[test]
    fn rejects_local_and_private_addresses() {
        for raw in [
            "http://localhost:3000/",
            "http://app.localhost/",
            "http://router/",
            "http://127.0.0.1/",
            "http://0x7f.1/",
            "http://2130706433/",
            "http://0.0.0.0/",
            "http://10.1.2.3/",
            "http://172.16.0.1/",
            "http://192.168.1.1/",
            "http://169.254.169.254/latest/meta-data/",
            "http://100.64.0.1/",
            "http://[::1]/",
            "http://[::]/",
            "http://[fd00::1]/",
            "http://[fe80::1]/",
            "http://[::ffff:192.168.0.1]/",
        ] {
            assert_eq!(check(raw), Err(InvalidUrl::NotPublic), "{raw}");
        }
    }

    #[test]
    fn enforces_the_length_limit() {
        let base = "https://example.com/";
        let fits = format!("{base}{}", "a".repeat(MAX_URL_LENGTH - base.len()));
        assert!(check(&fits).is_ok());
        let too_long = format!("{fits}a");
        assert_eq!(check(&too_long), Err(InvalidUrl::TooLong));
        // Each space becomes %20 when normalized.
        let grows = format!("{base}{}", " x".repeat(700));
        assert_eq!(check(&grows), Err(InvalidUrl::TooLong));
    }
}
