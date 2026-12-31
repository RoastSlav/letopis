//! The rustls crypto provider the HTTP-based providers and tests need.

/// Installs ring as this process's default rustls crypto provider.
///
/// reqwest is built with `rustls-no-provider` (R10), so every HTTP client needs a
/// provider installed before it is built; the hub does this at startup, and the tests
/// call it too. `ring::default_provider()` is deprecated upstream, but ring has no
/// post-quantum replacement yet, and installing a provider that is already set is
/// harmless — the call just reports it. One helper per crate (fetch and chat tests have
/// their own), so each crate's deprecated call and `#[allow]` sit in one place.
#[allow(
    deprecated,
    reason = "ring has no post-quantum replacement; reqwest is built with rustls-no-provider (R10)"
)]
pub fn ring_provider() {
    let _ = rustls::crypto::ring::default_provider().install_default();
}
