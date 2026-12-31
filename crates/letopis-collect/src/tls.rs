//! The rustls crypto provider the upload client and tests need.

/// Installs ring as this process's default rustls crypto provider.
///
/// reqwest is built with `rustls-no-provider` (R10), so a `reqwest::Client` cannot be
/// built without a provider installed first; the binary calls this at start, and the
/// upload tests call it too. `ring::default_provider()` is deprecated upstream, but
/// ring has no post-quantum replacement yet, and installing a provider that is already
/// set is harmless — the call just reports it.
#[allow(
    deprecated,
    reason = "ring has no post-quantum replacement; reqwest is built with rustls-no-provider (R10)"
)]
pub fn ring_provider() {
    let _ = rustls::crypto::ring::default_provider().install_default();
}
