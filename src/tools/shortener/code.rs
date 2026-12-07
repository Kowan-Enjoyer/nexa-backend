//! Short codes: the part of a short link after the slash.
//!
//! Generated codes are 7 characters from `[A-Za-z0-9]` (about 3.5 × 10¹²
//! combinations). People may also pick their own ending (an alias) of 3–32
//! characters from `[A-Za-z0-9_-]`, starting and ending with a letter or digit.
//! Codes are case-sensitive.

use axum::http::StatusCode;
use rand::{RngExt, distr::Alphanumeric};

use crate::error::AppError;

pub const CODE_LENGTH: usize = 7;
pub const MIN_ALIAS_LENGTH: usize = 3;
pub const MAX_ALIAS_LENGTH: usize = 32;

/// Endings that would clash with routes on the short-link host, or that look
/// like they belong to the service itself. Compared case-insensitively.
const RESERVED: &[&str] = &[
    "about",
    "abuse",
    "account",
    "admin",
    "api",
    "app",
    "assets",
    "dashboard",
    "health",
    "help",
    "login",
    "logout",
    "nexa",
    "privacy",
    "register",
    "settings",
    "signin",
    "signup",
    "static",
    "support",
    "terms",
];

/// A random code from the thread-local CSPRNG.
pub fn generate() -> String {
    rand::rng()
        .sample_iter(Alphanumeric)
        .take(CODE_LENGTH)
        .map(char::from)
        .collect()
}

/// Whether `code` could be a stored code, generated or custom. Anything else
/// is answered with 404 without touching the database.
pub fn is_valid(code: &str) -> bool {
    (MIN_ALIAS_LENGTH..=MAX_ALIAS_LENGTH).contains(&code.len())
        && code
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum InvalidAlias {
    #[error("Custom endings need at least 3 characters.")]
    TooShort,
    #[error("Custom endings can be at most 32 characters.")]
    TooLong,
    #[error(
        "Custom endings can use letters, numbers, hyphens and underscores, \
         and must start and end with a letter or number."
    )]
    Characters,
    #[error("That ending is reserved. Please choose another one.")]
    Reserved,
}

impl From<InvalidAlias> for AppError {
    fn from(err: InvalidAlias) -> Self {
        AppError::client(StatusCode::BAD_REQUEST, "invalid_alias", err.to_string())
    }
}

/// Checks an ending someone asked for. `alias` must already be trimmed.
pub fn check_alias(alias: &str) -> Result<(), InvalidAlias> {
    let bytes = alias.as_bytes();
    let allowed = |b: &u8| b.is_ascii_alphanumeric() || *b == b'-' || *b == b'_';
    if !bytes.iter().all(allowed) {
        return Err(InvalidAlias::Characters);
    }
    if alias.len() < MIN_ALIAS_LENGTH {
        return Err(InvalidAlias::TooShort);
    }
    if alias.len() > MAX_ALIAS_LENGTH {
        return Err(InvalidAlias::TooLong);
    }
    let edge_ok = |b: Option<&u8>| b.is_some_and(u8::is_ascii_alphanumeric);
    if !edge_ok(bytes.first()) || !edge_ok(bytes.last()) {
        return Err(InvalidAlias::Characters);
    }
    if RESERVED.iter().any(|r| r.eq_ignore_ascii_case(alias)) {
        return Err(InvalidAlias::Reserved);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generated_codes_are_valid_and_vary() {
        let codes: Vec<String> = (0..200).map(|_| generate()).collect();
        for code in &codes {
            assert_eq!(code.len(), CODE_LENGTH);
            assert!(code.bytes().all(|b| b.is_ascii_alphanumeric()), "{code:?}");
            assert!(is_valid(code), "{code:?}");
            assert_eq!(check_alias(code), Ok(()), "{code:?}");
        }
        let distinct: std::collections::HashSet<_> = codes.iter().collect();
        assert_eq!(
            distinct.len(),
            codes.len(),
            "200 random codes should not collide"
        );
    }

    #[test]
    fn path_shapes_outside_the_code_rules_are_rejected() {
        let too_long = "a".repeat(MAX_ALIAS_LENGTH + 1);
        for bad in ["", "ab", "favicon.ico", "a b", "aB3xK9é", "a/b", &too_long] {
            assert!(!is_valid(bad), "{bad:?} should be invalid");
        }
        for good in [
            "aB3xK9q",
            "abc",
            "my-event_2027",
            &"a".repeat(MAX_ALIAS_LENGTH),
        ] {
            assert!(is_valid(good), "{good:?} should be valid");
        }
    }

    #[test]
    fn accepts_reasonable_aliases() {
        for alias in [
            "abc",
            "Summer-Sale_2027",
            "x1y",
            &"z".repeat(MAX_ALIAS_LENGTH),
        ] {
            assert_eq!(check_alias(alias), Ok(()), "{alias:?}");
        }
    }

    #[test]
    fn rejects_bad_aliases_with_the_matching_reason() {
        let too_long = "a".repeat(MAX_ALIAS_LENGTH + 1);
        let cases = [
            ("ab", InvalidAlias::TooShort),
            (too_long.as_str(), InvalidAlias::TooLong),
            ("my link", InvalidAlias::Characters),
            ("a/b/c", InvalidAlias::Characters),
            ("café", InvalidAlias::Characters),
            ("-abc", InvalidAlias::Characters),
            ("abc_", InvalidAlias::Characters),
            ("api", InvalidAlias::Reserved),
            ("Health", InvalidAlias::Reserved),
            ("ADMIN", InvalidAlias::Reserved),
        ];
        for (alias, reason) in cases {
            assert_eq!(check_alias(alias), Err(reason), "{alias:?}");
        }
    }
}
