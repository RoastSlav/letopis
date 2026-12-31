//! Shared support for the web login's HTTP tests:
//! the injected failures and seed providers the auth tests need. The shared
//! app, request helpers and canned admin live in `crate::support`.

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
use letopis_core::ports::WebAuthRepo;
use letopis_core::web_auth::{WebCredentials, WebSession, WebThrottle};
use letopis_testkit::{FakeClock, MemoryStore};
use letopis_web::auth::session::SeedProvider;
use letopis_web::auth::totp::Seed;

/// How long [`InjectedRepo`] holds `web_credentials`: longer than the
/// dropped-connection test aborts the handler, so the detached login is still
/// running when the response is gone.
const SLOW_SECS_MS: u64 = 300;

/// The app over an uninitialised store: no credentials at all, every login
/// refused.
pub async fn app_uninitialised() -> crate::support::App {
    let store = Arc::new(MemoryStore::new());
    let clock = Arc::new(FakeClock::new());
    let service = crate::support::service(store.clone(), clock.clone());
    crate::support::parts(store, clock, service)
}

/// A repo wrapper with the failures the HTTP tests need: `web_session` fails
/// with a store error when `fail_session` is set; `web_credentials` holds for
/// [`SLOW_SECS_MS`] milliseconds first when `slow_credentials` is set.
pub struct InjectedRepo {
    inner: Arc<MemoryStore>,
    fail_session: bool,
    slow_credentials: bool,
}

impl InjectedRepo {
    /// The wrapper over the inner store.
    pub fn new(inner: Arc<MemoryStore>) -> Self {
        Self {
            inner,
            fail_session: false,
            slow_credentials: false,
        }
    }

    /// Make `web_session` fail (builder).
    #[must_use]
    pub fn with_fail_session(mut self) -> Self {
        self.fail_session = true;
        self
    }

    /// Make `web_credentials` slow (builder).
    #[must_use]
    pub fn with_slow_credentials(mut self) -> Self {
        self.slow_credentials = true;
        self
    }
}

#[async_trait]
impl WebAuthRepo for InjectedRepo {
    async fn web_credentials(&self) -> Result<Option<WebCredentials>, StoreError> {
        if self.slow_credentials {
            tokio::time::sleep(std::time::Duration::from_millis(SLOW_SECS_MS)).await;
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
        self.inner.use_recovery_code(code_hash).await
    }

    async fn recovery_codes_left(&self) -> Result<u32, StoreError> {
        self.inner.recovery_codes_left().await
    }

    async fn insert_web_session(&self, session: &WebSession) -> Result<(), StoreError> {
        self.inner.insert_web_session(session).await
    }

    async fn web_session(&self, token_hash: &str) -> Result<Option<WebSession>, StoreError> {
        if self.fail_session {
            return Err(StoreError::Backend("the test store is down".to_string()));
        }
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

/// A seed provider that panics its first `panics` calls, then hands out the
/// fixed seed: the panicking-login test (a panicking detached task must not
/// leak a login permit).
pub struct FlakySeed {
    panics: AtomicUsize,
}

impl FlakySeed {
    /// The provider: `panics` panics before the fixed seed works.
    #[must_use]
    pub fn new(panics: usize) -> Self {
        Self {
            panics: AtomicUsize::new(panics),
        }
    }
}

#[async_trait]
impl SeedProvider for FlakySeed {
    /// Panics while the counter holds, then the RFC seed.
    async fn seed(&self) -> Result<Option<Seed>, String> {
        if self.panics.load(Ordering::Relaxed) > 0 {
            self.panics.fetch_sub(1, Ordering::Relaxed);
            panic!("the seed provider is down");
        }
        Ok(Some(crate::support::seed()))
    }
}
