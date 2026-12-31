//! The web login operations over the memory store: init, reset,
//! sessions, revoke, and one end-to-end login through the real service.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "test code fails loudly on broken preconditions"
)]

use std::sync::Arc;

use async_trait::async_trait;
use jiff::{SignedDuration, Timestamp};
use letopis_config::Secret;
use letopis_core::error::StoreError;
use letopis_core::ports::{Clock, SecretRepo, WebAuthRepo};
use letopis_core::settings::SealedSecret;
use letopis_core::web_auth::{WebCredentials, WebSession, WebThrottle};
use letopis_hub::secret_box::MasterKey;
use letopis_hub::web_ops::{self, PasswordParams};
use letopis_hub::web_seed::{HubSeed, auth_service};
use letopis_testkit::{FakeClock, MemoryStore};
use letopis_web::auth::recovery::{self, RecoveryKey};
use letopis_web::auth::totp::{Seed, code_at, step_of};
use secrecy::ExposeSecret;

const KEY_HEX: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
/// A password of 12+ characters, distinctive enough to never appear by accident.
const PASSWORD: &str = "correct horse battery staple";
const HASH_A: &str = "a1b2c3d400000000000000000000000000000000000000000000000000000000";
const HASH_B: &str = "e5f6a7b811111111111111111111111111111111111111111111111111111111";
const HASH_C: &str = "c9d0e1f222222222222222222222222222222222222222222222222222222222";

fn key() -> MasterKey {
    MasterKey::from_secret(&Secret::new(KEY_HEX)).unwrap()
}

/// The keyed recovery key of the test master key: a real key always derives
/// one.
fn recovery_key() -> RecoveryKey {
    key().recovery_key().expect("a real key derives")
}

fn ts(s: &str) -> Timestamp {
    s.parse().unwrap()
}

/// The recovery codes of an init/reset text: the 8 indented lines after the
/// codes' header line.
fn codes_of(text: &str) -> Vec<String> {
    text.lines()
        .skip(5)
        .take(8)
        .map(|l| l.trim().to_string())
        .collect()
}

/// The base32 seed line of an init/reset text.
fn seed_line_of(text: &str) -> String {
    text.lines()
        .nth(2)
        .expect("the seed line")
        .trim()
        .to_string()
}

async fn insert_session(store: &MemoryStore, hash: &str, created: Timestamp) {
    store
        .insert_web_session(&WebSession {
            token_hash: hash.to_string(),
            created_at: created,
            last_seen_at: created,
            expires_at: created + SignedDuration::from_secs(30 * 24 * 3600),
            stepup_until: None,
            show_sensitive: false,
            csrf_token: "csrf-token".to_string(),
        })
        .await
        .unwrap();
}

/// Init stores the hash, the sealed seed and the codes: the secret opens to
/// the base32 in the text, the 8 codes in the text hash-match the stored
/// ones (each consumes), and 8 codes are left.
#[tokio::test]
async fn init_stores_hash_seed_and_codes() {
    let store = MemoryStore::new();
    let clock = FakeClock::new();
    let params = PasswordParams::for_tests();
    let text = web_ops::init(&store, Some(&key()), &clock, &params, PASSWORD)
        .await
        .unwrap();
    assert!(store.web_credentials().await.unwrap().is_some());
    assert_eq!(store.recovery_codes_left().await.unwrap(), 8);
    let sealed = store
        .secret("web_totp")
        .await
        .unwrap()
        .expect("the seed secret");
    let opened = key().open(&sealed).unwrap();
    assert!(
        text.contains(opened.expose_secret()),
        "the seed is in the text"
    );
    let codes = codes_of(&text);
    assert_eq!(codes.len(), 8, "{text}");
    for code in &codes {
        // The plain hash is not stored (probe it first: a successful keyed
        // probe would consume the code); the keyed hash is.
        assert!(
            !store
                .use_recovery_code(&recovery::hash(code))
                .await
                .unwrap(),
            "the plain hash is not stored"
        );
        let keyed = recovery::hash_keyed(&recovery_key(), code).expect("the MAC builds");
        assert!(
            store.use_recovery_code(&keyed).await.unwrap(),
            "the keyed hash is stored"
        );
    }
    assert_eq!(store.recovery_codes_left().await.unwrap(), 0);
}

/// The setup text never holds the password or its hash.
#[tokio::test]
async fn init_text_holds_no_password() {
    let store = MemoryStore::new();
    let clock = FakeClock::new();
    let params = PasswordParams::for_tests();
    let text = web_ops::init(&store, Some(&key()), &clock, &params, PASSWORD)
        .await
        .unwrap();
    assert!(!text.contains(PASSWORD), "{text}");
    let creds = store
        .web_credentials()
        .await
        .unwrap()
        .expect("the credentials");
    assert!(!text.contains(&creds.password_hash), "{text}");
}

/// A second init is refused with the "use reset" text.
#[tokio::test]
async fn init_twice_is_refused() {
    let store = MemoryStore::new();
    let clock = FakeClock::new();
    let params = PasswordParams::for_tests();
    web_ops::init(&store, Some(&key()), &clock, &params, PASSWORD)
        .await
        .unwrap();
    let err = web_ops::init(&store, Some(&key()), &clock, &params, PASSWORD)
        .await
        .unwrap_err()
        .to_string();
    assert!(err.contains("use 'letopis web reset'"), "{err}");
}

/// Without a master key nothing is stored and the error says how to make one.
#[tokio::test]
async fn init_without_a_key_is_refused() {
    let store = MemoryStore::new();
    let clock = FakeClock::new();
    let params = PasswordParams::for_tests();
    let err = web_ops::init(&store, None, &clock, &params, PASSWORD)
        .await
        .unwrap_err()
        .to_string();
    assert!(err.contains("no master key"), "{err}");
    assert!(store.web_credentials().await.unwrap().is_none());
    assert!(store.secret("web_totp").await.unwrap().is_none());
}

/// A short password is refused before anything is sealed or written.
#[tokio::test]
async fn a_short_password_is_refused_and_nothing_is_stored() {
    let store = MemoryStore::new();
    let clock = FakeClock::new();
    let params = PasswordParams::for_tests();
    let err = web_ops::init(&store, Some(&key()), &clock, &params, "short")
        .await
        .unwrap_err()
        .to_string();
    assert!(err.contains("at least 12 characters"), "{err}");
    assert!(store.web_credentials().await.unwrap().is_none());
    assert!(store.secret("web_totp").await.unwrap().is_none());
}

/// Reset replaces everything and ends every session: the row from before is
/// gone, the old recovery code hash is gone, the new seed differs, and the
/// text says so.
#[tokio::test]
async fn reset_replaces_everything_and_ends_every_session() {
    let store = MemoryStore::new();
    let clock = FakeClock::new();
    let params = PasswordParams::for_tests();
    let first = web_ops::init(&store, Some(&key()), &clock, &params, PASSWORD)
        .await
        .unwrap();
    let old_seed = seed_line_of(&first);
    let old_code = codes_of(&first).remove(0);
    insert_session(&store, HASH_A, ts("2026-12-19T10:00:00Z")).await;
    let second = web_ops::reset(
        &store,
        Some(&key()),
        &clock,
        &params,
        "another good password",
    )
    .await
    .unwrap();
    assert!(second.contains("All web sessions were ended."), "{second}");
    assert!(store.list_web_sessions().await.unwrap().is_empty());
    // The old code is gone under both hashes (plain first: the keyed probe of
    // the old code would miss anyway, and a stored one must not be consumed
    // before the check).
    assert!(
        !store
            .use_recovery_code(&recovery::hash(&old_code))
            .await
            .unwrap(),
        "the old code's plain hash is gone"
    );
    assert!(
        !store
            .use_recovery_code(
                &recovery::hash_keyed(&recovery_key(), &old_code).expect("the MAC builds")
            )
            .await
            .unwrap(),
        "the old code's keyed hash is gone"
    );
    assert_ne!(seed_line_of(&second), old_seed);
    assert_eq!(store.recovery_codes_left().await.unwrap(), 8);
    assert!(store.web_credentials().await.unwrap().is_some());
    // The new code is stored under its keyed hash.
    let new_code = codes_of(&second)[0].clone();
    let keyed = recovery::hash_keyed(&recovery_key(), &new_code).expect("the MAC builds");
    assert!(
        store.use_recovery_code(&keyed).await.unwrap(),
        "the new code's keyed hash is stored"
    );
}

/// Reset before init is refused with the "run init" text.
#[tokio::test]
async fn reset_before_init_is_refused() {
    let store = MemoryStore::new();
    let clock = FakeClock::new();
    let params = PasswordParams::for_tests();
    let err = web_ops::reset(&store, Some(&key()), &clock, &params, PASSWORD)
        .await
        .unwrap_err()
        .to_string();
    assert!(err.contains("run 'letopis web init'"), "{err}");
}

/// Sessions list prefixes only: the first 8 characters per line, newest
/// first, never a full 64-character hash.
#[tokio::test]
async fn sessions_lists_prefixes_only() {
    let store = MemoryStore::new();
    let clock = FakeClock::new();
    insert_session(&store, HASH_A, ts("2026-12-19T10:00:00Z")).await;
    insert_session(&store, HASH_B, ts("2026-12-19T11:00:00Z")).await;
    let text = web_ops::sessions(&store, &clock).await.unwrap();
    assert!(text.contains("e5f6a7b8"), "{text}");
    assert!(text.contains("a1b2c3d4"), "{text}");
    assert!(!text.contains(HASH_A), "{text}");
    assert!(!text.contains(HASH_B), "{text}");
    let newer = text.find("e5f6a7b8").expect("the newer prefix");
    let older = text.find("a1b2c3d4").expect("the older prefix");
    assert!(newer < older, "newest first: {text}");
    assert!(text.contains("created 2026-12-19 11:00:00Z"), "{text}");
    assert!(text.contains("recovery codes left: 0"), "{text}");
}

/// Revoke by prefix ends the matching sessions.
#[tokio::test]
async fn revoke_by_prefix() {
    let store = MemoryStore::new();
    insert_session(&store, HASH_A, ts("2026-12-19T10:00:00Z")).await;
    insert_session(&store, HASH_B, ts("2026-12-19T11:00:00Z")).await;
    let text = web_ops::revoke(&store, &HASH_A[..6]).await.unwrap();
    assert_eq!(text, "ended 1 web session\n");
    let left = store.list_web_sessions().await.unwrap();
    assert_eq!(left.len(), 1);
    assert_eq!(left[0].token_hash, HASH_B);
}

/// A prefix that is short, not hex or uppercase is refused.
#[tokio::test]
async fn revoke_refuses_a_short_or_non_hex_prefix() {
    let store = MemoryStore::new();
    insert_session(&store, HASH_A, ts("2026-12-19T10:00:00Z")).await;
    for bad in ["abc", "abcdefg", "ABCDEF", "a1b2c3g4"] {
        let err = web_ops::revoke(&store, bad).await.unwrap_err().to_string();
        assert!(err.contains("at least 6 hex characters"), "{err}");
    }
    assert_eq!(store.list_web_sessions().await.unwrap().len(), 1);
}

/// An unknown (but valid) prefix is an error.
#[tokio::test]
async fn revoke_unknown_prefix_is_an_error() {
    let store = MemoryStore::new();
    insert_session(&store, HASH_A, ts("2026-12-19T10:00:00Z")).await;
    let err = web_ops::revoke(&store, "fffff1")
        .await
        .unwrap_err()
        .to_string();
    assert!(err.contains("no web session starts with that"), "{err}");
}

/// Revoke --all counts what it ended.
#[tokio::test]
async fn revoke_all_counts() {
    let store = MemoryStore::new();
    insert_session(&store, HASH_A, ts("2026-12-19T10:00:00Z")).await;
    insert_session(&store, HASH_B, ts("2026-12-19T11:00:00Z")).await;
    insert_session(&store, HASH_C, ts("2026-12-19T12:00:00Z")).await;
    let text = web_ops::revoke_all(&store).await.unwrap();
    assert_eq!(text, "ended 3 web sessions\n");
    assert!(store.list_web_sessions().await.unwrap().is_empty());
}

/// End to end: init, then the real service over the hub's seed provider
/// logs in with the password and the code of the seed in the setup text.
#[tokio::test]
async fn an_end_to_end_login_works() {
    let store = Arc::new(MemoryStore::new());
    let clock = Arc::new(FakeClock::new());
    let params = PasswordParams::for_tests();
    let text = web_ops::init(&*store, Some(&key()), &*clock, &params, PASSWORD)
        .await
        .unwrap();
    let seed = Seed::from_base32(&seed_line_of(&text)).unwrap();
    let code = code_at(seed.bytes(), step_of(clock.now().as_second()));
    let service = auth_service(store.clone(), HubSeed::new(store, Some(key())), clock);
    let issued = service
        .login(PASSWORD, &code)
        .await
        .expect("the login works");
    assert!(!issued.token.is_empty());
}

/// A recovery code from `init` logs in through the hub's wiring
/// (`web_seed::auth_service`): the keyed hash is wired, so the code
/// stored under it answers — a missed wiring would refuse every new code.
#[tokio::test]
async fn a_recovery_code_from_init_logs_in_through_the_hub_wiring() {
    let store = Arc::new(MemoryStore::new());
    let clock = Arc::new(FakeClock::new());
    let params = PasswordParams::for_tests();
    let text = web_ops::init(&*store, Some(&key()), &*clock, &params, PASSWORD)
        .await
        .unwrap();
    let code = codes_of(&text)[0].clone();
    let service = auth_service(
        store.clone(),
        HubSeed::new(store, Some(key())),
        clock.clone(),
    );
    service
        .login(PASSWORD, &code)
        .await
        .expect("the recovery code logs in through the wiring");
}

/// A store whose secret write fails: every other method goes to the inner
/// memory store unchanged: the reset order is under test.
struct FailingSecretStore(Arc<MemoryStore>);

#[async_trait]
impl SecretRepo for FailingSecretStore {
    /// Always fails: the reset's seed write is the one under test.
    async fn put_secret(&self, _secret: &SealedSecret) -> Result<(), StoreError> {
        Err(StoreError::Backend("the secret write fails".to_string()))
    }
    async fn secret(&self, name: &str) -> Result<Option<SealedSecret>, StoreError> {
        self.0.secret(name).await
    }
    async fn secrets(&self) -> Result<Vec<SealedSecret>, StoreError> {
        self.0.secrets().await
    }
    async fn delete_secret(&self, name: &str) -> Result<bool, StoreError> {
        self.0.delete_secret(name).await
    }
}

#[async_trait]
impl WebAuthRepo for FailingSecretStore {
    async fn web_credentials(&self) -> Result<Option<WebCredentials>, StoreError> {
        self.0.web_credentials().await
    }
    async fn put_web_credentials(
        &self,
        password_hash: &str,
        recovery_hashes: &[String],
        now: Timestamp,
    ) -> Result<(), StoreError> {
        self.0
            .put_web_credentials(password_hash, recovery_hashes, now)
            .await
    }
    async fn claim_totp_step(&self, step: i64) -> Result<bool, StoreError> {
        self.0.claim_totp_step(step).await
    }
    async fn record_web_failure(
        &self,
        now: Timestamp,
        max_failures: u32,
        lock_secs: i64,
    ) -> Result<WebThrottle, StoreError> {
        self.0
            .record_web_failure(now, max_failures, lock_secs)
            .await
    }
    async fn clear_web_failures(&self) -> Result<(), StoreError> {
        self.0.clear_web_failures().await
    }
    async fn use_recovery_code(&self, code_hash: &str) -> Result<bool, StoreError> {
        self.0.use_recovery_code(code_hash).await
    }
    async fn recovery_codes_left(&self) -> Result<u32, StoreError> {
        self.0.recovery_codes_left().await
    }
    async fn insert_web_session(&self, session: &WebSession) -> Result<(), StoreError> {
        self.0.insert_web_session(session).await
    }
    async fn web_session(&self, token_hash: &str) -> Result<Option<WebSession>, StoreError> {
        self.0.web_session(token_hash).await
    }
    async fn touch_web_session(&self, token_hash: &str, now: Timestamp) -> Result<(), StoreError> {
        self.0.touch_web_session(token_hash, now).await
    }
    async fn set_web_show_sensitive(&self, token_hash: &str, on: bool) -> Result<bool, StoreError> {
        self.0.set_web_show_sensitive(token_hash, on).await
    }
    async fn replace_web_session(
        &self,
        old_hash: &str,
        new: &WebSession,
    ) -> Result<bool, StoreError> {
        self.0.replace_web_session(old_hash, new).await
    }
    async fn delete_web_session(&self, token_hash: &str) -> Result<bool, StoreError> {
        self.0.delete_web_session(token_hash).await
    }
    async fn list_web_sessions(&self) -> Result<Vec<WebSession>, StoreError> {
        self.0.list_web_sessions().await
    }
    async fn delete_web_sessions_with_prefix(&self, prefix: &str) -> Result<u64, StoreError> {
        self.0.delete_web_sessions_with_prefix(prefix).await
    }
    async fn delete_all_web_sessions(&self) -> Result<u64, StoreError> {
        self.0.delete_all_web_sessions().await
    }
}

/// A reset whose seed write fails leaves the OLD seed in place: the
/// credentials are already the new ones, so a login with the old seed's code
/// and the NEW password works, and the error says to run reset again.
#[tokio::test]
async fn a_failed_reset_seed_write_leaves_the_old_seed_working() {
    let inner = Arc::new(MemoryStore::new());
    let clock = Arc::new(FakeClock::new());
    let params = PasswordParams::for_tests();
    let first = web_ops::init(&*inner, Some(&key()), &*clock, &params, PASSWORD)
        .await
        .unwrap();
    let old_seed = Seed::from_base32(&seed_line_of(&first)).unwrap();
    let store = FailingSecretStore(inner.clone());
    let err = web_ops::reset(
        &store,
        Some(&key()),
        &*clock,
        &params,
        "another good password",
    )
    .await
    .unwrap_err()
    .to_string();
    assert!(err.contains("letopis web reset"), "{err}");
    // The old seed is still the stored one, sealed with the same key.
    let sealed = store
        .secret("web_totp")
        .await
        .unwrap()
        .expect("the seed secret");
    assert_eq!(
        key().open(&sealed).unwrap().expose_secret(),
        seed_line_of(&first)
    );
    // The credentials are the new ones: the old seed's code with the new password logs in.
    let code = code_at(old_seed.bytes(), step_of(clock.now().as_second()));
    let service = auth_service(
        inner.clone(),
        HubSeed::new(inner, Some(key())),
        clock.clone(),
    );
    let issued = service
        .login("another good password", &code)
        .await
        .expect("the old seed with the new password logs in");
    assert!(!issued.token.is_empty());
}
