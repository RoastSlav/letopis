//! Shared support for the web login service tests:
//! an [`AuthService`] over a [`MemoryStore`], a [`FakeClock`], the RFC seed and
//! test password parameters, with credentials seeded.

// Test code fails loudly on broken preconditions (same reason as the api tests' allow).
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "test code fails loudly on broken preconditions; R6's ban is for library code"
)]
// The support is shared by more than one test binary; each binary sees only the
// part it uses (same reason as the api tests' support module).
#![allow(
    dead_code,
    reason = "shared test support: unused items in a binary are the other binaries' items"
)]

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use async_trait::async_trait;
use jiff::Timestamp;
use letopis_core::error::StoreError;
use letopis_core::ports::{Clock, WebAuthRepo};
use letopis_core::web_auth::{WebCredentials, WebSession, WebThrottle};
use letopis_testkit::{FakeClock, MemoryStore};
use letopis_web::auth::password::{PasswordParams, hash_password};
use letopis_web::auth::recovery::{self, RecoveryKey};
use letopis_web::auth::service::AuthService;
use letopis_web::auth::session::{LoginError, SeedProvider};
use letopis_web::auth::totp::{Seed, code_at, step_of};

/// The user's password in these tests.
pub const PASSWORD: &str = "correct horse battery";

/// A password that is wrong.
pub const WRONG_PASSWORD: &str = "correct horse batteryy";

/// The RFC 4226 test key, base32: the seed every test uses.
pub const SEED_BASE32: &str = "GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ";

/// Eight distinct recovery codes; the store is seeded with their hashes.
pub fn recovery_codes() -> Vec<String> {
    (0..8)
        .map(|i| format!("{:04x}-{:04x}-{:04x}-{:04x}", i, i + 1, i + 2, i + 3))
        .collect()
}

/// The fixed seed (the RFC key).
pub fn seed() -> Seed {
    Seed::from_base32(SEED_BASE32).expect("the RFC key is valid base32")
}

/// The TOTP code for the clock's current step.
pub fn code_now(clock: &FakeClock) -> String {
    code_at(seed().bytes(), step_of(clock.now().as_second()))
}

/// A seed provider that always gives the fixed seed.
pub struct FixedSeed;

#[async_trait]
impl SeedProvider for FixedSeed {
    async fn seed(&self) -> Result<Option<Seed>, String> {
        Ok(Some(seed()))
    }
}

/// A seed provider that says no seed is stored.
pub struct NoSeed;

#[async_trait]
impl SeedProvider for NoSeed {
    async fn seed(&self) -> Result<Option<Seed>, String> {
        Ok(None)
    }
}

/// A seed provider that always fails.
pub struct BrokenSeed;

#[async_trait]
impl SeedProvider for BrokenSeed {
    async fn seed(&self) -> Result<Option<Seed>, String> {
        Err("the seed is not available".to_string())
    }
}

/// A repo wrapper: forwards everything to the memory store, except that
/// `web_credentials` fails with a store error when `fail_credentials` is set,
/// `set_web_show_sensitive` when `fail_sensitive` is set, and
/// `use_recovery_code` when `fail_recovery` is set (every call is counted).
pub struct FailingRepo {
    inner: Arc<MemoryStore>,
    fail_credentials: bool,
    fail_sensitive: bool,
    fail_recovery: bool,
    recovery_calls: AtomicUsize,
}

impl FailingRepo {
    /// The wrapper: the inner store and whether `web_credentials` fails.
    pub fn new(inner: Arc<MemoryStore>, fail_credentials: bool) -> Self {
        Self {
            inner,
            fail_credentials,
            fail_sensitive: false,
            fail_recovery: false,
            recovery_calls: AtomicUsize::new(0),
        }
    }

    /// Make `set_web_show_sensitive` fail (builder):
    /// the store is down for the sensitive switch alone.
    #[must_use]
    pub fn with_fail_sensitive(mut self) -> Self {
        self.fail_sensitive = true;
        self
    }

    /// Make `use_recovery_code` fail (builder): the store is down for
    /// the recovery lookup alone, and every call is counted.
    #[must_use]
    pub fn with_fail_recovery(mut self) -> Self {
        self.fail_recovery = true;
        self
    }

    /// How many `use_recovery_code` calls reached the wrapper.
    pub fn recovery_calls(&self) -> usize {
        self.recovery_calls.load(Ordering::Relaxed)
    }
}

#[async_trait]
impl WebAuthRepo for FailingRepo {
    async fn web_credentials(&self) -> Result<Option<WebCredentials>, StoreError> {
        if self.fail_credentials {
            return Err(StoreError::Backend("the test store is down".to_string()));
        }
        self.inner.web_credentials().await
    }

    async fn put_web_credentials(
        &self,
        password_hash: &str,
        recovery_hashes: &[String],
        now: Timestamp,
    ) -> Result<(), StoreError> {
        self.inner
            .put_web_credentials(password_hash, recovery_hashes, now)
            .await
    }

    async fn claim_totp_step(&self, step: i64) -> Result<bool, StoreError> {
        self.inner.claim_totp_step(step).await
    }

    async fn record_web_failure(
        &self,
        now: Timestamp,
        max_failures: u32,
        lock_secs: i64,
    ) -> Result<WebThrottle, StoreError> {
        self.inner
            .record_web_failure(now, max_failures, lock_secs)
            .await
    }

    async fn clear_web_failures(&self) -> Result<(), StoreError> {
        self.inner.clear_web_failures().await
    }

    async fn use_recovery_code(&self, code_hash: &str) -> Result<bool, StoreError> {
        self.recovery_calls.fetch_add(1, Ordering::Relaxed);
        if self.fail_recovery {
            return Err(StoreError::Backend("the recovery lookup fails".to_string()));
        }
        self.inner.use_recovery_code(code_hash).await
    }

    async fn recovery_codes_left(&self) -> Result<u32, StoreError> {
        self.inner.recovery_codes_left().await
    }

    async fn insert_web_session(&self, session: &WebSession) -> Result<(), StoreError> {
        self.inner.insert_web_session(session).await
    }

    async fn web_session(&self, token_hash: &str) -> Result<Option<WebSession>, StoreError> {
        self.inner.web_session(token_hash).await
    }

    async fn touch_web_session(&self, token_hash: &str, now: Timestamp) -> Result<(), StoreError> {
        self.inner.touch_web_session(token_hash, now).await
    }

    async fn set_web_show_sensitive(&self, token_hash: &str, on: bool) -> Result<bool, StoreError> {
        if self.fail_sensitive {
            return Err(StoreError::Backend("the test store is down".to_string()));
        }
        self.inner.set_web_show_sensitive(token_hash, on).await
    }

    async fn replace_web_session(
        &self,
        old_hash: &str,
        new: &WebSession,
    ) -> Result<bool, StoreError> {
        self.inner.replace_web_session(old_hash, new).await
    }

    async fn delete_web_session(&self, token_hash: &str) -> Result<bool, StoreError> {
        self.inner.delete_web_session(token_hash).await
    }

    async fn list_web_sessions(&self) -> Result<Vec<WebSession>, StoreError> {
        self.inner.list_web_sessions().await
    }

    async fn delete_web_sessions_with_prefix(&self, prefix: &str) -> Result<u64, StoreError> {
        self.inner.delete_web_sessions_with_prefix(prefix).await
    }

    async fn delete_all_web_sessions(&self) -> Result<u64, StoreError> {
        self.inner.delete_all_web_sessions().await
    }
}

/// A repo wrapper that counts `web_session` lookups: the token-shape rule says
/// an empty or over-long token never reaches the store.
pub struct CountingRepo {
    inner: Arc<MemoryStore>,
    session_lookups: AtomicUsize,
}

impl CountingRepo {
    /// The wrapper: the inner store and a zero lookup count.
    pub fn new(inner: Arc<MemoryStore>) -> Self {
        Self {
            inner,
            session_lookups: AtomicUsize::new(0),
        }
    }

    /// How many `web_session` lookups reached the store.
    pub fn session_lookups(&self) -> usize {
        self.session_lookups.load(Ordering::Relaxed)
    }
}

#[async_trait]
impl WebAuthRepo for CountingRepo {
    async fn web_credentials(&self) -> Result<Option<WebCredentials>, StoreError> {
        self.inner.web_credentials().await
    }

    async fn put_web_credentials(
        &self,
        password_hash: &str,
        recovery_hashes: &[String],
        now: Timestamp,
    ) -> Result<(), StoreError> {
        self.inner
            .put_web_credentials(password_hash, recovery_hashes, now)
            .await
    }

    async fn claim_totp_step(&self, step: i64) -> Result<bool, StoreError> {
        self.inner.claim_totp_step(step).await
    }

    async fn record_web_failure(
        &self,
        now: Timestamp,
        max_failures: u32,
        lock_secs: i64,
    ) -> Result<WebThrottle, StoreError> {
        self.inner
            .record_web_failure(now, max_failures, lock_secs)
            .await
    }

    async fn clear_web_failures(&self) -> Result<(), StoreError> {
        self.inner.clear_web_failures().await
    }

    async fn use_recovery_code(&self, code_hash: &str) -> Result<bool, StoreError> {
        self.inner.use_recovery_code(code_hash).await
    }

    async fn recovery_codes_left(&self) -> Result<u32, StoreError> {
        self.inner.recovery_codes_left().await
    }

    async fn insert_web_session(&self, session: &WebSession) -> Result<(), StoreError> {
        self.inner.insert_web_session(session).await
    }

    async fn web_session(&self, token_hash: &str) -> Result<Option<WebSession>, StoreError> {
        self.session_lookups.fetch_add(1, Ordering::Relaxed);
        self.inner.web_session(token_hash).await
    }

    async fn touch_web_session(&self, token_hash: &str, now: Timestamp) -> Result<(), StoreError> {
        self.inner.touch_web_session(token_hash, now).await
    }

    async fn set_web_show_sensitive(&self, token_hash: &str, on: bool) -> Result<bool, StoreError> {
        self.inner.set_web_show_sensitive(token_hash, on).await
    }

    async fn replace_web_session(
        &self,
        old_hash: &str,
        new: &WebSession,
    ) -> Result<bool, StoreError> {
        self.inner.replace_web_session(old_hash, new).await
    }

    async fn delete_web_session(&self, token_hash: &str) -> Result<bool, StoreError> {
        self.inner.delete_web_session(token_hash).await
    }

    async fn list_web_sessions(&self) -> Result<Vec<WebSession>, StoreError> {
        self.inner.list_web_sessions().await
    }

    async fn delete_web_sessions_with_prefix(&self, prefix: &str) -> Result<u64, StoreError> {
        self.inner.delete_web_sessions_with_prefix(prefix).await
    }

    async fn delete_all_web_sessions(&self) -> Result<u64, StoreError> {
        self.inner.delete_all_web_sessions().await
    }
}

/// The harness parts: the store and clock behind the service, and the service.
pub struct Harness {
    pub store: Arc<MemoryStore>,
    pub clock: Arc<FakeClock>,
    pub service: AuthService,
}

/// A service over a fresh memory store and fake clock, seeded with credentials
/// (`PASSWORD` hashed with the test parameters, and the hashes of
/// `recovery_codes()`) at the clock's start.
pub async fn harness() -> Harness {
    let store = Arc::new(MemoryStore::new());
    let clock = Arc::new(FakeClock::new());
    let hashes: Vec<String> = recovery_codes()
        .iter()
        .map(|code| recovery::hash(code))
        .collect();
    let hash =
        hash_password(PASSWORD, &PasswordParams::for_tests()).expect("hash the test password");
    store
        .put_web_credentials(&hash, &hashes, clock.now())
        .await
        .expect("seed the credentials");
    let service = AuthService::new(store.clone(), Arc::new(FixedSeed), clock.clone())
        .with_params(PasswordParams::for_tests());
    Harness {
        store,
        clock,
        service,
    }
}

/// The failure count on the credentials row.
pub async fn failures(h: &Harness) -> u32 {
    h.store
        .web_credentials()
        .await
        .expect("credentials")
        .map(|creds| creds.failed)
        .unwrap_or(0)
}

/// The recovery key the keyed-hash tests use: 32 bytes that differ
/// from every other value in these tests.
pub fn recovery_key() -> RecoveryKey {
    RecoveryKey::new([0x5a; 32])
}

/// The keyed hashes of [`recovery_codes`]: what `init` and `reset` store from
/// on.
pub fn keyed_recovery_hashes() -> Vec<String> {
    recovery_codes()
        .iter()
        .map(|code| recovery::hash_keyed(&recovery_key(), code).expect("the MAC builds"))
        .collect()
}

/// A service over a fresh store seeded with the keyed hashes of
/// `recovery_codes()` and the recovery key wired: what the hub wires
/// after `init`.
pub async fn keyed_harness() -> Harness {
    let store = Arc::new(MemoryStore::new());
    let clock = Arc::new(FakeClock::new());
    let hash =
        hash_password(PASSWORD, &PasswordParams::for_tests()).expect("hash the test password");
    store
        .put_web_credentials(&hash, &keyed_recovery_hashes(), clock.now())
        .await
        .expect("seed the credentials");
    let service = AuthService::new(store.clone(), Arc::new(FixedSeed), clock.clone())
        .with_params(PasswordParams::for_tests())
        .with_recovery_key(recovery_key());
    Harness {
        store,
        clock,
        service,
    }
}

/// Five wrong logins, so the lock engages; returns the instant the lock ends.
pub async fn lock_after_five_failures(h: &Harness) -> Timestamp {
    for _ in 0..5 {
        assert_eq!(
            h.service.login(WRONG_PASSWORD, "111111").await,
            Err(LoginError::Refused)
        );
    }
    h.store
        .web_credentials()
        .await
        .expect("credentials")
        .expect("the credentials row")
        .locked_until
        .expect("the lock engaged")
}
