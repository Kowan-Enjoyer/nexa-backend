//! Short codes: 7 characters from `[A-Za-z0-9]`, about 3.5 × 10¹² combinations.

use rand::{RngExt, distr::Alphanumeric};

pub const CODE_LENGTH: usize = 7;

/// A random code from the thread-local CSPRNG.
pub fn generate() -> String {
    rand::rng()
        .sample_iter(Alphanumeric)
        .take(CODE_LENGTH)
        .map(char::from)
        .collect()
}

/// Whether `code` has the shape of a short code. Anything else is answered
/// with 404 without touching the database.
pub fn is_valid(code: &str) -> bool {
    code.len() == CODE_LENGTH && code.bytes().all(|b| b.is_ascii_alphanumeric())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generated_codes_are_valid_and_vary() {
        let codes: Vec<String> = (0..200).map(|_| generate()).collect();
        for code in &codes {
            assert!(is_valid(code), "{code:?}");
        }
        let distinct: std::collections::HashSet<_> = codes.iter().collect();
        assert_eq!(
            distinct.len(),
            codes.len(),
            "200 random codes should not collide"
        );
    }

    #[test]
    fn rejects_wrong_length_or_characters() {
        for bad in [
            "",
            "abc",
            "aB3xK9",
            "aB3xK9qq",
            "aB3-K9q",
            "aB3_K9q",
            "aB3xK9é",
            "favicon.ico",
        ] {
            assert!(!is_valid(bad), "{bad:?} should be invalid");
        }
        assert!(is_valid("aB3xK9q"));
    }
}
