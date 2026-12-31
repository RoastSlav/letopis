//! The hub's seed provider over the memory store: the sealed `web_totp`
//! secret, opened and refused without ever carrying a secret byte.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "test code fails loudly on broken preconditions"
)]

use std::sync::Arc;

use jiff::Timestamp;
use letopis_config::Secret;
use letopis_core::ports::SecretRepo;
use letopis_hub::secret_box::MasterKey;
use letopis_hub::web_seed::HubSeed;
use letopis_testkit::MemoryStore;
use letopis_web::auth::session::SeedProvider;

const KEY_HEX: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
const OTHER_KEY_HEX: &str = "fedcba9876543210fedcba9876543210fedcba9876543210fedcba9876543210";
/// The RFC 4226 test key, as 20 bytes of base32.
const SEED_BASE32: &str = "GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ";
/// A second valid seed (10 bytes), for the reset test.
const OTHER_SEED_BASE32: &str = "MFRGGZDFMZTWQ2LK";

fn key(hex: &str) -> MasterKey {
    MasterKey::from_secret(&Secret::new(hex)).unwrap()
}

fn at() -> Timestamp {
    "2026-12-20T10:00:00Z".parse().unwrap()
}

async fn seal(store: &MemoryStore, key: &MasterKey, text: &str) {
    let sealed = key.seal("web_totp", text, at()).unwrap();
    store.put_secret(&sealed).await.unwrap();
}

/// No secret stored: `Ok(None)`, with or without a key — nothing to log in to.
#[tokio::test]
async fn no_secret_means_no_seed() {
    let store = Arc::new(MemoryStore::new());
    let provider = HubSeed::new(store.clone(), Some(key(KEY_HEX)));
    assert!(provider.seed().await.unwrap().is_none());
    let without_key = HubSeed::new(store, None);
    assert!(without_key.seed().await.unwrap().is_none());
}

/// The sealed seed comes back with the same bytes it was sealed with.
#[tokio::test]
async fn a_sealed_seed_is_returned() {
    let store = Arc::new(MemoryStore::new());
    seal(&store, &key(KEY_HEX), SEED_BASE32).await;
    let provider = HubSeed::new(store, Some(key(KEY_HEX)));
    let seed = provider.seed().await.unwrap().expect("the stored seed");
    assert_eq!(seed.to_base32(), SEED_BASE32);
    assert_eq!(seed.bytes(), b"12345678901234567890");
}

/// A stored secret with no key is the "no master key" error, and the error
/// names no secret byte.
#[tokio::test]
async fn no_key_is_an_error_that_names_no_secret() {
    let store = Arc::new(MemoryStore::new());
    seal(&store, &key(KEY_HEX), SEED_BASE32).await;
    let provider = HubSeed::new(store, None);
    let err = provider.seed().await.unwrap_err();
    assert!(err.contains("no master key"), "{err}");
    assert!(!err.contains(SEED_BASE32), "{err}");
    assert!(!err.contains(KEY_HEX), "{err}");
}

/// A wrong key cannot open the secret: the fixed "cannot open" error, with
/// neither the seed nor the key in it.
#[tokio::test]
async fn a_wrong_key_is_an_error_without_the_text() {
    let store = Arc::new(MemoryStore::new());
    seal(&store, &key(KEY_HEX), SEED_BASE32).await;
    let provider = HubSeed::new(store, Some(key(OTHER_KEY_HEX)));
    let err = provider.seed().await.unwrap_err();
    assert!(err.contains("cannot open the web login seed"), "{err}");
    assert!(!err.contains(SEED_BASE32), "{err}");
    assert!(!err.contains(KEY_HEX), "{err}");
}

/// A value that is not a seed is the "damaged" error.
#[tokio::test]
async fn a_damaged_seed_is_an_error() {
    let store = Arc::new(MemoryStore::new());
    seal(&store, &key(KEY_HEX), "not-valid-base32!!").await;
    let provider = HubSeed::new(store, Some(key(KEY_HEX)));
    let err = provider.seed().await.unwrap_err();
    assert!(
        err.contains("the stored web login seed is damaged"),
        "{err}"
    );
    assert!(!err.contains("not-valid"), "{err}");
}

/// A replaced secret is seen on the next call: the reset path works with no
/// restart, because the store is read every call.
#[tokio::test]
async fn a_reset_seed_is_seen_without_a_restart() {
    let store = Arc::new(MemoryStore::new());
    seal(&store, &key(KEY_HEX), SEED_BASE32).await;
    let provider = HubSeed::new(store.clone(), Some(key(KEY_HEX)));
    let first = provider.seed().await.unwrap().expect("the first seed");
    seal(&store, &key(KEY_HEX), OTHER_SEED_BASE32).await;
    let second = provider.seed().await.unwrap().expect("the replaced seed");
    assert_eq!(first.to_base32(), SEED_BASE32);
    assert_eq!(second.to_base32(), OTHER_SEED_BASE32);
    assert_ne!(first.bytes(), second.bytes());
}

/// No error string carries the seed, the decoded seed bytes or the key.
#[tokio::test]
async fn errors_never_contain_the_seed_or_the_key() {
    let store = Arc::new(MemoryStore::new());
    seal(&store, &key(KEY_HEX), SEED_BASE32).await;
    let no_key = HubSeed::new(store.clone(), None);
    let wrong_key = HubSeed::new(store.clone(), Some(key(OTHER_KEY_HEX)));
    seal(&store, &key(KEY_HEX), "broken!!").await;
    let damaged = HubSeed::new(store, Some(key(KEY_HEX)));
    for provider in [&no_key, &wrong_key, &damaged] {
        let err = provider.seed().await.unwrap_err();
        assert!(!err.contains(SEED_BASE32), "{err}");
        assert!(!err.contains("12345678901234567890"), "{err}");
        assert!(!err.contains(KEY_HEX), "{err}");
        assert!(!err.contains(OTHER_KEY_HEX), "{err}");
    }
}
