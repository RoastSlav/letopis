//! The login service: what a login is, over the [`WebAuthRepo`] port
//! and the auth primitives. No HTTP here; every time comes from the injected
//! [`Clock`] (R14). No password, code, token or hash is ever logged.

use std::sync::Arc;

use async_trait::async_trait;
use jiff::Timestamp;
use letopis_core::error::StoreError;
use letopis_core::ports::{Clock, WebAuthRepo};
use letopis_core::web_auth::WebSession;

use crate::auth::password::{PasswordParams, verify_password};
use crate::auth::recovery::RecoveryKey;
use crate::auth::session::{AuthPolicy, Issued, LoginError, SeedProvider, SessionView};
use crate::auth::totp::Seed;
use crate::auth::{password, recovery, token, totp};

/// The login service: the rules of logging in. One process, one gate: a login
/// holds it from the first store read to the last store write, so a burst of
/// parallel attempts cannot all pass the lock check before any failure is
/// recorded.
pub struct AuthService {
    // Visible to the whole `auth` module: the session methods live in
    // `sessions.rs` and hold the same gate and ports as `login`.
    pub(super) gate: tokio::sync::Mutex<()>,
    pub(super) repo: Arc<dyn WebAuthRepo>,
    pub(super) seeds: Arc<dyn SeedProvider>,
    pub(super) clock: Arc<dyn Clock>,
    pub(super) policy: AuthPolicy,
    params: PasswordParams,
    /// The keyed recovery-code hash's key, when the hub wires one:
    /// a recovery login tries the keyed hash first and the plain hash only
    /// when the keyed lookup removed nothing.
    recovery_key: Option<RecoveryKey>,
}

impl AuthService {
    /// A service over the given ports, with the default policy and password
    /// parameters. Warms the timing dummy once, so the first refused login is
    /// not slower than the ones after it.
    pub fn new(
        repo: Arc<dyn WebAuthRepo>,
        seeds: Arc<dyn SeedProvider>,
        clock: Arc<dyn Clock>,
    ) -> Self {
        password::verify_dummy("");
        Self {
            gate: tokio::sync::Mutex::new(()),
            repo,
            seeds,
            clock,
            policy: AuthPolicy::default(),
            params: PasswordParams::default(),
            recovery_key: None,
        }
    }

    /// The policy override (builder).
    #[must_use]
    pub fn with_policy(mut self, policy: AuthPolicy) -> Self {
        self.policy = policy;
        self
    }

    /// The password parameter override (builder).
    #[must_use]
    pub fn with_params(mut self, params: PasswordParams) -> Self {
        self.params = params;
        self
    }

    /// The keyed recovery-code hash's key (builder): with it a
    /// recovery login tries the keyed hash first and the plain hash only when
    /// the keyed lookup removed nothing, so codes issued before the keyed hash
    /// keep working until `letopis web reset`. Without a key only the plain
    /// hash is tried.
    #[must_use]
    pub fn with_recovery_key(mut self, key: RecoveryKey) -> Self {
        self.recovery_key = Some(key);
        self
    }

    /// Log in: check the password and the TOTP code — both factors, whatever
    /// the first one's result — claim the code's step, and issue a fresh
    /// session. Nothing is burned (step or recovery code) unless the password
    /// was right.
    ///
    /// # Errors
    ///
    /// [`LoginError::Refused`] for anything wrong with the password or the
    /// code, or nothing to log in to; [`LoginError::Locked`] when the lock was
    /// already in force; [`LoginError::Unavailable`] when the store or the seed
    /// provider fails.
    pub async fn login(&self, password: &str, code: &str) -> Result<Issued, LoginError> {
        // One attempt at a time: the guard is held from the
        // first store read to the last store write, so a burst of parallel
        // attempts cannot all pass the lock check before any failure is
        // recorded. The hub is a single process.
        let _attempt = self.gate.lock().await;
        let now = self.clock.now();
        // The code field accepts spaces and dashes: both go before
        // the check; `totp::verify` and the recovery rules see the digits only.
        let code = strip_code(code);
        let Some(creds) = self
            .repo
            .web_credentials()
            .await
            .map_err(store_unavailable)?
        else {
            // No row to count on: burn the same time and refuse alike.
            verify_dummy_blocking(password).await?;
            return Err(LoginError::Refused);
        };
        match creds.locked_until {
            Some(until) if until > now => {
                // A locked attempt records nothing, so the lock is not extended.
                verify_dummy_blocking(password).await?;
                return Err(LoginError::Locked { until });
            }
            _ => {}
        }
        let seed = self.seeds.seed().await.map_err(|_| {
            // Fixed text only: the provider's error message never reaches
            // the log, so nothing it carries can leak.
            tracing::warn!("web: seed provider error");
            LoginError::Unavailable
        })?;
        // Both factors are evaluated whatever the first one's result; the
        // argon2 work runs on the blocking pool so a login does not block the
        // runtime (and the gate bounds how much of it runs at once).
        let pw_ok = verify_password_blocking(password, &creds.password_hash).await?;
        let step = seed
            .as_ref()
            .and_then(|s| totp::verify(s.bytes(), &code, now.as_second()));
        // Nothing is burned unless the password was right: a fresh TOTP step is
        // claimed, and otherwise an exactly-16-hex recovery code is used — the
        // store lookup is by hash, the code is never compared as a string.
        // With a recovery key wired, the keyed lookup goes first and the plain
        // lookup only when the keyed one removed nothing: a store
        // error from the keyed lookup is the login's error and the plain lookup
        // is not tried after it, so a code cannot be burnt or an error hidden.
        let code_ok = if !pw_ok {
            false
        } else if let Some(step) = step {
            self.repo
                .claim_totp_step(step)
                .await
                .map_err(store_unavailable)?
        } else if recovery::is_code(&code) {
            let mut used = false;
            if let Some(key) = &self.recovery_key
                && let Some(hash) = recovery::hash_keyed(key, &code)
            {
                used = self
                    .repo
                    .use_recovery_code(&hash)
                    .await
                    .map_err(store_unavailable)?;
            }
            if !used {
                used = self
                    .repo
                    .use_recovery_code(&recovery::hash(&code))
                    .await
                    .map_err(store_unavailable)?;
            }
            used
        } else {
            false
        };
        if pw_ok && code_ok {
            self.repo
                .clear_web_failures()
                .await
                .map_err(store_unavailable)?;
            // A fresh TOTP counts as a step-up; a recovery code does not.
            let issued = self.issue_session(now, step.is_some()).await?;
            tracing::info!("web: login ok");
            return Ok(issued);
        }
        self.record_failure(now).await?;
        Err(LoginError::Refused)
    }

    /// Whether the login is set up: the credentials row exists. The
    /// cheap read `/login` makes before it renders the form or answers a POST:
    /// no row answers the not-set-up page, and no attempt is counted for it.
    /// No gate and no timing dummy — the page reveals nothing the row cannot:
    /// a stranger on the user's own network learns only that nobody can log in.
    ///
    /// # Errors
    ///
    /// [`LoginError::Unavailable`] when the store fails — the login page answers
    /// its existing 503.
    pub async fn is_set_up(&self) -> Result<bool, LoginError> {
        Ok(self
            .repo
            .web_credentials()
            .await
            .map_err(store_unavailable)?
            .is_some())
    }

    /// Issue a fresh session: a new token and CSRF token, the store keeps only
    /// the hashes. Also used by the step-up rotation.
    pub(super) async fn issue_session(
        &self,
        now: Timestamp,
        stepped_up: bool,
    ) -> Result<Issued, LoginError> {
        let token = token::new_token().map_err(|_| LoginError::Unavailable)?;
        let csrf = token::new_token().map_err(|_| LoginError::Unavailable)?;
        let expires_at = now
            .checked_add(self.policy.absolute)
            .map_err(|_| LoginError::Unavailable)?;
        let stepup_until = if stepped_up {
            Some(
                now.checked_add(self.policy.stepup)
                    .map_err(|_| LoginError::Unavailable)?,
            )
        } else {
            None
        };
        let session = WebSession {
            token_hash: token::hash_token(&token),
            created_at: now,
            last_seen_at: now,
            expires_at,
            stepup_until,
            show_sensitive: false,
            csrf_token: csrf.clone(),
        };
        self.repo
            .insert_web_session(&session)
            .await
            .map_err(store_unavailable)?;
        Ok(Issued {
            token,
            view: SessionView {
                token_hash: session.token_hash.clone(),
                csrf_token: session.csrf_token,
                show_sensitive: session.show_sensitive,
                stepup_until: session.stepup_until,
                expires_at: session.expires_at,
            },
        })
    }

    /// Record one failed login in the persisted throttle: the count goes up,
    /// and at `max_failures` the row locks for `lock` and the count resets.
    /// Warns when a lock engages. Also used by `step_up`.
    pub(super) async fn record_failure(&self, now: Timestamp) -> Result<(), LoginError> {
        let lock_secs = self.policy.lock.as_secs();
        let throttle = self
            .repo
            .record_web_failure(now, self.policy.max_failures, lock_secs)
            .await
            .map_err(store_unavailable)?;
        if throttle.locked_until.is_some() {
            tracing::warn!("web: login locked after repeated failures");
        }
        Ok(())
    }
}

/// The argon2 verify on the blocking pool, so a login does not block the
/// runtime. A `JoinError` (the runtime shutting down) is `Unavailable`.
async fn verify_password_blocking(password: &str, phc: &str) -> Result<bool, LoginError> {
    let pw = password.to_string();
    let phc = phc.to_string();
    tokio::task::spawn_blocking(move || verify_password(&pw, &phc))
        .await
        .map_err(|_| LoginError::Unavailable)
}

/// The timing dummy on the blocking pool, for the refusals that must take the
/// same time as a real verify. A `JoinError` is `Unavailable`.
async fn verify_dummy_blocking(password: &str) -> Result<(), LoginError> {
    let pw = password.to_string();
    tokio::task::spawn_blocking(move || password::verify_dummy(&pw))
        .await
        .map_err(|_| LoginError::Unavailable)?;
    Ok(())
}

/// A store error is `Unavailable`, logged as a warning without values: a
/// `StoreError` never holds credentials. Shared with the session methods in
/// [`crate::auth::sessions`].
pub(super) fn store_unavailable(error: StoreError) -> LoginError {
    tracing::warn!("web: auth store error: {error}");
    LoginError::Unavailable
}

/// The code with every space and `-` removed: the code field accepts
/// both, so the check sees the digits only. Only spaces and dashes go — no
/// other character is stripped — and [`totp::verify`] stays unchanged; the
/// recovery rules normalise on their own, so they see the same code either way.
pub(super) fn strip_code(code: &str) -> String {
    code.chars().filter(|c| *c != ' ' && *c != '-').collect()
}

/// A seed provider that says no seed is stored: every login is refused until
/// the hub supplies its real provider. The web state can be built
/// with this one where there is none.
pub struct NoSeed;

#[async_trait]
impl SeedProvider for NoSeed {
    /// Always `Ok(None)`: no seed is stored.
    async fn seed(&self) -> Result<Option<Seed>, String> {
        Ok(None)
    }
}
