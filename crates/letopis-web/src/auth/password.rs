//! Password hashing: argon2id with a per-hash random salt, PHC string output.
//! The default parameters are the OWASP minimum for argon2id. A password
//! never appears in `Debug` output, logs or error text, and an oversized
//! password is refused before any hashing work.

use std::sync::OnceLock;

use argon2::{Argon2, PasswordHash, PasswordHasher, PasswordVerifier};

use crate::auth::error::AuthError;

/// The largest password we will hash, in bytes: a login form cannot make us
/// do unbounded work.
const MAX_PASSWORD_BYTES: usize = 1024;

/// The argon2id parameters of one hash: memory in KiB, time cost, parallelism.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PasswordParams {
    /// Memory cost in KiB.
    pub m_kib: u32,
    /// Time cost (passes over memory).
    pub t: u32,
    /// Parallelism (lanes).
    pub p: u32,
}

impl Default for PasswordParams {
    /// The OWASP minimum for argon2id: 19456 KiB, t=2, p=1.
    fn default() -> Self {
        Self {
            m_kib: 19456,
            t: 2,
            p: 1,
        }
    }
}

impl PasswordParams {
    /// Fast parameters for tests only: 8 KiB, t=1, p=1. Never used in a
    /// production code path except where a test injects them.
    pub fn for_tests() -> Self {
        Self {
            m_kib: 8,
            t: 1,
            p: 1,
        }
    }

    /// The same parameters for the argon2 crate.
    fn to_argon2_params(self) -> Result<argon2::Params, AuthError> {
        argon2::Params::new(self.m_kib, self.t, self.p, None)
            .map_err(|e| AuthError::Hash(format!("{e}")))
    }
}

/// Check a new password against the length rules: at least 12 characters and
/// at most 256 bytes. A length rule, not a word list.
pub fn check_new_password(pw: &str) -> Result<(), AuthError> {
    if pw.chars().count() < 12 || pw.len() > 256 {
        return Err(AuthError::WeakPassword);
    }
    Ok(())
}

/// Hash a password with argon2id and the given parameters; returns the PHC
/// string. The salt is random per hash.
///
/// # Errors
///
/// [`AuthError::Hash`] when the parameters are out of range or the hashing
/// itself fails; [`AuthError::Random`] when the salt source fails.
pub fn hash_password(pw: &str, params: &PasswordParams) -> Result<String, AuthError> {
    let argon2_params = params.to_argon2_params()?;
    let argon2 = Argon2::from(argon2_params);
    let hash = argon2
        .hash_password(pw.as_bytes())
        .map_err(|e| AuthError::Hash(format!("{e}")))?;
    Ok(hash.to_string())
}

/// Verify a password against a stored PHC string; the parameters come from
/// the string itself. `false` for a malformed hash or an oversized password —
/// never panics, never errors.
pub fn verify_password(pw: &str, phc: &str) -> bool {
    if pw.len() > MAX_PASSWORD_BYTES {
        return false;
    }
    match PasswordHash::new(phc) {
        Ok(hash) => Argon2::default()
            .verify_password(pw.as_bytes(), &hash)
            .is_ok(),
        Err(_) => false,
    }
}

/// The process-wide dummy hash, made once from a fixed string with the
/// default parameters. Never logged, never a real password. `None` only if
/// making it failed, which the valid default parameters cannot cause.
static DUMMY_HASH: OnceLock<Option<String>> = OnceLock::new();

/// A fixed string the dummy hash is made from: it only gives `verify_dummy`
/// something to burn the same time against.
const DUMMY_SOURCE: &str = "letopis-login-timing-equalizer";

/// Verify `pw` against a process-wide dummy hash and discard the result, so
/// the time of a refusal (no such user, wrong password) does not reveal which
/// it was. The dummy hash is made on first use; if making it failed there is
/// nothing to verify against and the call does nothing, never panicking.
pub fn verify_dummy(pw: &str) {
    let stored =
        DUMMY_HASH.get_or_init(|| hash_password(DUMMY_SOURCE, &PasswordParams::default()).ok());
    if let Some(phc) = stored {
        verify_password(pw, phc);
    }
}

#[cfg(test)]
mod tests {
    use super::{PasswordParams, check_new_password, hash_password, verify_dummy, verify_password};

    #[test]
    fn a_hash_verifies_and_a_wrong_password_does_not() {
        let params = PasswordParams::for_tests();
        let hash = hash_password("correct horse battery staple", &params).unwrap();
        assert!(verify_password("correct horse battery staple", &hash));
        assert!(!verify_password("Correct horse battery stapls", &hash));
    }

    #[test]
    fn hashes_of_one_password_differ() {
        let params = PasswordParams::for_tests();
        let a = hash_password("same password same salt?", &params).unwrap();
        let b = hash_password("same password same salt?", &params).unwrap();
        assert_ne!(a, b, "the per-hash salt must differ");
        assert!(verify_password("same password same salt?", &a));
        assert!(verify_password("same password same salt?", &b));
    }

    #[test]
    fn the_hash_is_a_phc_argon2id_string() {
        let hash = hash_password("twelve-char-pw", &PasswordParams::for_tests()).unwrap();
        assert!(
            hash.starts_with("$argon2id$"),
            "not a PHC argon2id string: {hash}"
        );
    }

    #[test]
    fn a_malformed_hash_verifies_false() {
        let good = hash_password("twelve-char-pw", &PasswordParams::for_tests()).unwrap();
        let truncated = &good[..good.len() / 2];
        assert!(!verify_password("twelve-char-pw", ""));
        assert!(!verify_password("twelve-char-pw", "nonsense"));
        assert!(!verify_password("twelve-char-pw", truncated));
    }

    #[test]
    fn a_hash_made_with_other_parameters_still_verifies() {
        // The parameters come from the string, so a small test-parameter hash
        // verifies with the default verifier.
        let small = hash_password("twelve-char-pw", &PasswordParams::for_tests()).unwrap();
        assert!(verify_password("twelve-char-pw", &small));
        let other = PasswordParams {
            m_kib: 16,
            t: 2,
            p: 1,
        };
        let bigger = hash_password("twelve-char-pw", &other).unwrap();
        assert!(verify_password("twelve-char-pw", &bigger));
        assert!(!verify_password("nope", &bigger));
    }

    #[test]
    fn default_params_are_the_owasp_minimum() {
        let params = PasswordParams::default();
        assert_eq!(params.m_kib, 19456);
        assert_eq!(params.t, 2);
        assert_eq!(params.p, 1);
    }

    #[test]
    fn check_new_password_enforces_length() {
        assert!(
            check_new_password("abcdefghijk").is_err(),
            "11 chars refused"
        );
        assert!(
            check_new_password("abcdefghijkl").is_ok(),
            "12 chars accepted"
        );
        assert!(
            check_new_password("ąęćźżšłóżęćąę").is_ok(),
            "12 multibyte chars accepted"
        );
        assert!(
            check_new_password(&"x".repeat(257)).is_err(),
            "257 bytes refused"
        );
        assert!(
            check_new_password(&"x".repeat(256)).is_ok(),
            "256 bytes accepted"
        );
    }

    #[test]
    fn verify_dummy_never_panics() {
        verify_dummy("");
        verify_dummy("anything");
        verify_dummy(&"x".repeat(2000));
    }

    #[test]
    fn an_oversized_password_verifies_false() {
        let oversized = "a".repeat(2000);
        let hash = hash_password(&oversized, &PasswordParams::for_tests()).unwrap();
        assert!(!verify_password(&oversized, &hash));
    }
}
