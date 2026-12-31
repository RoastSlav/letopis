//! Random tokens for the web login: 32 random bytes as 64 lowercase hex
//! characters — the session cookie value and the CSRF token both come from
//! here. The store keeps only [`hash_token`] values, never the tokens.

use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;
use zeroize::Zeroizing;

use crate::auth::error::AuthError;

/// A new random token: 32 random bytes as 64 lowercase hex characters. Never
/// logged. The random bytes live in a `Zeroizing` array, wiped when this
/// function returns.
///
/// # Errors
///
/// [`AuthError::Random`] when the system random source fails.
pub fn new_token() -> Result<String, AuthError> {
    let mut bytes = Zeroizing::new([0u8; 32]);
    getrandom::fill(&mut bytes[..]).map_err(|e| AuthError::Random(format!("{e}")))?;
    Ok(hex::encode(&bytes[..]))
}

/// Lowercase hex SHA-256 of the token's bytes; the store keeps only this.
pub fn hash_token(token: &str) -> String {
    hex::encode(Sha256::digest(token.as_bytes()))
}

/// Constant-time equality on the bytes ([`subtle`]); unequal lengths are
/// false without comparing contents.
pub fn ct_eq(a: &str, b: &str) -> bool {
    a.as_bytes().ct_eq(b.as_bytes()).into()
}

#[cfg(test)]
mod tests {
    use super::{ct_eq, hash_token, new_token};

    #[test]
    fn new_token_is_64_hex_and_distinct() {
        let a = new_token().unwrap();
        let b = new_token().unwrap();
        assert_eq!(a.len(), 64);
        assert!(
            a.bytes()
                .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
        );
        assert_ne!(a, b);
    }

    #[test]
    fn hash_token_is_the_sha256_hex() {
        // The SHA-256 of "abc", the vector every SHA-256 test quotes.
        assert_eq!(
            hash_token("abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[test]
    fn ct_eq_is_true_only_for_equal_strings() {
        assert!(ct_eq("same", "same"));
        assert!(!ct_eq("same", "sane"));
        assert!(!ct_eq("same", "sam"));
        assert!(ct_eq("", ""));
        assert!(!ct_eq("", "x"));
    }
}
