//! One-time recovery codes for the web login: `n` codes of 8 random bytes,
//! shown as 16 lowercase hex characters in groups of four joined by `-`. The
//! store keeps only hash values, never the codes themselves: [`hash_keyed`]
//! (HMAC-SHA256 under a [`RecoveryKey`] the hub derives from the master key)
//! for newly issued codes, and the plain [`hash`] for older rows.

use std::fmt;

use hmac::{Hmac, KeyInit, Mac};
use sha2::{Digest, Sha256};
use zeroize::{Zeroize, ZeroizeOnDrop, Zeroizing};

use crate::auth::error::AuthError;

/// Make `n` recovery codes, each 8 random bytes as 16 lowercase hex
/// characters in groups of four joined by `-` (`ab12-cd34-ef56-0789`). The
/// random bytes and the intermediate hex live in `Zeroizing` buffers, wiped
/// each loop turn, and each code is built in a buffer reserved
/// for its exact 19 characters, so nothing reallocates and frees a buffer
/// holding most of a code (.1).
///
/// # Errors
///
/// [`AuthError::Random`] when the system random source fails.
pub fn generate(n: usize) -> Result<Vec<String>, AuthError> {
    let mut codes = Vec::with_capacity(n);
    for _ in 0..n {
        let mut bytes = Zeroizing::new([0u8; 8]);
        getrandom::fill(&mut bytes[..]).map_err(|e| AuthError::Random(format!("{e}")))?;
        let hex = Zeroizing::new(hex::encode(&bytes[..]));
        // 16 hex characters and 3 dashes: the exact length, reserved up front.
        let mut code = String::with_capacity(19);
        code.push_str(&hex[..4]);
        code.push('-');
        code.push_str(&hex[4..8]);
        code.push('-');
        code.push_str(&hex[8..12]);
        code.push('-');
        code.push_str(&hex[12..]);
        codes.push(code);
    }
    Ok(codes)
}

/// Lowercase and drop every character that is not an ASCII hex digit — so
/// case, dashes and spaces do not change a code.
pub fn normalise(input: &str) -> String {
    input
        .chars()
        .filter(|c| c.is_ascii_hexdigit())
        .map(|c| c.to_ascii_lowercase())
        .collect()
}

/// Lowercase hex SHA-256 of the normalised code. The
/// keyed form below is used for new codes, and rows with this plain form keep working
/// through this hash until `letopis web reset`.
pub fn hash(code: &str) -> String {
    hex::encode(Sha256::digest(normalise(code).as_bytes()))
}

/// The key of the keyed recovery-code hash: 32 bytes the hub derives from the
/// master key — the web crate never sees the master key itself. The bytes never
/// appear in `Debug` output, logs or error text, and they are wiped on drop.
#[derive(Zeroize, ZeroizeOnDrop)]
pub struct RecoveryKey([u8; 32]);

impl fmt::Debug for RecoveryKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("RecoveryKey(..)")
    }
}

impl RecoveryKey {
    /// A key from its 32 bytes.
    pub fn new(bytes: [u8; 32]) -> Self {
        Self(bytes)
    }
}

/// Lowercase hex HMAC-SHA256 of the normalised code under `key` — the keyed
/// form `init` and `reset` store. `None` only if the MAC constructor
/// refuses the key: HMAC accepts any key length, so in practice never, and a
/// refusal is never an empty hash that would match — the login treats `None`
/// as not matched.
pub fn hash_keyed(key: &RecoveryKey, code: &str) -> Option<String> {
    let mut mac = <Hmac<Sha256> as KeyInit>::new_from_slice(&key.0).ok()?;
    mac.update(normalise(code).as_bytes());
    Some(hex::encode(mac.finalize().into_bytes()))
}

/// Whether `input` is a recovery code: exactly 16 hex characters once the case
/// is folded and the dashes and spaces are removed — the shape [`generate`]
/// makes. Surrounding whitespace (including tabs and newlines: a pasted code
/// often carries a trailing newline) is dropped first. Padded or malformed input
/// (extra hex digits, any other character) is not a code: it is never looked up
/// in the store and never burns a code, even when its hex digits alone would
/// match a stored one.
pub fn is_code(input: &str) -> bool {
    let mut cleaned = String::with_capacity(16);
    for c in input.trim().chars() {
        match c {
            '-' | ' ' => {}
            _ => cleaned.push(c.to_ascii_lowercase()),
        }
    }
    cleaned.len() == 16 && cleaned.bytes().all(|b| b.is_ascii_hexdigit())
}

#[cfg(test)]
mod tests {
    use super::{RecoveryKey, generate, hash, hash_keyed, is_code, normalise};

    #[test]
    fn hash_keyed_depends_on_the_key_and_ignores_case_and_dashes() {
        let key = RecoveryKey::new([0x11; 32]);
        let other = RecoveryKey::new([0x22; 32]);
        let code = "ab12-cd34-ef56-0789";
        let hashed = hash_keyed(&key, code).expect("the MAC builds");
        // Case, dashes and spaces change nothing.
        assert_eq!(
            hash_keyed(&key, "AB12-CD34 -ef56-0789").as_deref(),
            Some(hashed.as_str())
        );
        assert_eq!(
            hash_keyed(&key, "ab12cd34ef560789").as_deref(),
            Some(hashed.as_str())
        );
        // Another key gives another hash, and the keyed hash is not the plain one.
        assert_ne!(hash_keyed(&other, code).as_deref(), Some(hashed.as_str()));
        assert_ne!(hashed, hash(code));
        // 64 lowercase hex characters, and never the code itself.
        assert_eq!(hashed.len(), 64);
        assert!(
            hashed
                .bytes()
                .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
        );
        assert_ne!(hashed, normalise(code));
    }

    #[test]
    fn recovery_key_debug_hides_the_key() {
        assert_eq!(
            format!("{:?}", RecoveryKey::new([0x11; 32])),
            "RecoveryKey(..)"
        );
    }

    #[test]
    fn is_code_accepts_the_generated_shape_in_any_case_dashes_and_spaces() {
        assert!(is_code("ab12-cd34-ef56-0789"));
        assert!(is_code("AB12-CD34 -ef56-0789"));
        assert!(is_code("ab12cd34ef560789"));
    }

    #[test]
    fn is_code_refuses_padded_and_malformed_input() {
        // Junk appended: not a code, even though the hex digits alone match one.
        assert!(!is_code("ab12-cd34-ef56-0789zzz"));
        // Extra hex digits: 17 characters, not a code.
        assert!(!is_code("ab12-cd34-ef56-07890"));
        // Too short, a non-hex character inside, and empty.
        assert!(!is_code("ab12-cd34-ef56"));
        assert!(!is_code("ab12-cd34-ef56-078z"));
        assert!(!is_code(""));
    }

    #[test]
    fn is_code_strips_surrounding_whitespace_including_tabs_and_newlines() {
        // A pasted code often carries a trailing newline: accepted.
        assert!(is_code("ab12-cd34-ef56-0789\n"));
        assert!(is_code("\tab12-cd34-ef56-0789\r\n"));
        assert!(is_code("  ab12-cd34-ef56-0789  "));
        // Whitespace inside the code is not surrounding: not a code.
        assert!(!is_code("ab12-cd34\nef56-0789"));
        assert!(!is_code("ab12 -cd34-ef56-0789".replace(' ', "\t").as_str()));
    }

    #[test]
    fn generate_makes_n_distinct_codes_in_the_grouped_shape() {
        let codes = generate(5).unwrap();
        assert_eq!(codes.len(), 5);
        for code in &codes {
            let groups: Vec<&str> = code.split('-').collect();
            assert_eq!(groups.len(), 4, "code {code} is not four groups");
            for group in groups {
                assert_eq!(group.len(), 4, "group of {code} is not four characters");
                assert!(
                    group
                        .bytes()
                        .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()),
                    "group of {code} is not lowercase hex"
                );
            }
        }
        let unique: std::collections::HashSet<&String> = codes.iter().collect();
        assert_eq!(unique.len(), 5, "codes must be distinct");
    }

    #[test]
    fn generated_codes_reserve_their_exact_length() {
        // 16 hex characters and 3 dashes: every code is 19 characters in a
        // buffer reserved for exactly that, so nothing reallocates and frees
        // a buffer holding most of a code (.1).
        for code in generate(5).unwrap() {
            assert_eq!(code.len(), 19);
            assert_eq!(code.capacity(), 19);
        }
    }

    #[test]
    fn normalise_and_hash_ignore_case_dashes_and_spaces() {
        assert_eq!(normalise("AB12-CD34 -ef56-0789"), "ab12cd34ef560789");
        assert_eq!(hash("AB12-CD34 -ef56-0789"), hash("ab12cd34ef560789"));
    }

    #[test]
    fn hash_is_64_lowercase_hex_and_is_not_the_code() {
        let code = "ab12-cd34-ef56-0789";
        let hashed = hash(code);
        assert_eq!(hashed.len(), 64);
        assert!(
            hashed
                .bytes()
                .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
        );
        assert_ne!(hashed, normalise(code));
    }
}
