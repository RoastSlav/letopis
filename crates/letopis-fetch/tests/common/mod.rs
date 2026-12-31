//! The shared helpers for the fetch crate's integration tests.

/// Installs the rustls ring crypto provider for the process. reqwest is built with
/// `rustls-no-provider` (R10), so every HTTP client needs one before it is built;
/// installing one is the binary's job, so tests install it. ring is deprecated
/// upstream but has no post-quantum replacement yet — one helper per crate (llm and the
/// chat tests have their own), so each crate's deprecated call and `#[allow]` sit in one
/// place.
#[allow(
    deprecated,
    reason = "ring has no post-quantum replacement; reqwest is built with rustls-no-provider (R10)"
)]
pub fn ring_provider() {
    let _ = rustls::crypto::ring::default_provider().install_default();
}
