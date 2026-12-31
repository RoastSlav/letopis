//! Web login primitives: argon2id password hashing, TOTP (RFC 6238),
//! recovery codes and random tokens. Pure functions only — no store, no HTTP,
//! no clock. No secret (password, TOTP seed, recovery code or token) is ever
//! printed: nothing here derives `Debug` over secret bytes, and no error text
//! carries one.

pub mod base32;
pub mod error;
pub mod password;
pub mod recovery;
pub mod service;
pub mod session;
pub mod sessions;
pub mod setup;
pub mod token;
pub mod totp;
