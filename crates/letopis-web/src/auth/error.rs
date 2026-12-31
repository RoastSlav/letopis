//! The error type of the auth primitives. No variant holds a password, code
//! or token — the messages name the failure, never the secret that caused it.

use thiserror::Error;

/// Something went wrong while hashing, generating or checking a login
/// primitive. The wrapped strings are library messages (random-source or
/// hashing failures), never secret material.
#[derive(Debug, Error)]
pub enum AuthError {
    /// The system random source refused to give bytes.
    #[error("random bytes unavailable: {0}")]
    Random(String),
    /// Password hashing or verification failed inside the library.
    #[error("password hashing failed: {0}")]
    Hash(String),
    /// The password breaks a length rule (too short or too long).
    #[error("password is too short or too long")]
    WeakPassword,
    /// A TOTP seed is not valid base32, or is too short to be safe.
    #[error("invalid TOTP seed")]
    BadSeed,
}
