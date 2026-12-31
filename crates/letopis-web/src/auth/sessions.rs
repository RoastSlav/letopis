//! The session rules of the login service: what makes a session
//! live, when it dies and what the user can switch on it. Every time comes
//! from the injected [`Clock`] (R14); no token, hash or CSRF token is logged.

use jiff::Timestamp;
use letopis_core::web_auth::WebSession;

use crate::auth::service::{AuthService, store_unavailable, strip_code};
use crate::auth::session::{Issued, LoginError, SessionView};
use crate::auth::{token, totp};

/// The longest token [`AuthService::authenticate`] looks up: an empty or a
/// longer token never reaches the store. Tokens are 64 hex characters, so the
/// byte count is the character count.
const MAX_TOKEN_LEN: usize = 128;

impl AuthService {
    /// Check a session token — the middleware's call on every request. An empty
    /// or over-long token, an unknown token and an expired or idle one all
    /// answer `Ok(None)` (a dead session is deleted on the way out); a live one
    /// answers its [`SessionView`], touching it when `last_seen_at` has gone
    /// stale.
    ///
    /// # Errors
    ///
    /// [`LoginError::Unavailable`] when the store fails — the middleware answers
    /// 503, not a login page.
    pub async fn authenticate(&self, token: &str) -> Result<Option<SessionView>, LoginError> {
        let now = self.clock.now();
        let Some(session) = self.live_session(token, now).await? else {
            return Ok(None);
        };
        Ok(Some(SessionView {
            token_hash: session.token_hash,
            csrf_token: session.csrf_token,
            show_sensitive: session.show_sensitive,
            stepup_until: session.stepup_until,
            expires_at: session.expires_at,
        }))
    }

    /// Log out: delete the session. An unknown token is not an error.
    ///
    /// # Errors
    ///
    /// [`LoginError::Unavailable`] when the store fails.
    pub async fn logout(&self, token: &str) -> Result<(), LoginError> {
        self.repo
            .delete_web_session(&token::hash_token(token))
            .await
            .map_err(store_unavailable)?;
        Ok(())
    }

    /// Switch one session's sensitive items on or off (the sensitivity path);
    /// `false` when the session does not exist. Per session: the switch never
    /// touches another session.
    ///
    /// # Errors
    ///
    /// [`LoginError::Unavailable`] when the store fails.
    pub async fn set_show_sensitive(&self, token_hash: &str, on: bool) -> Result<bool, LoginError> {
        self.repo
            .set_web_show_sensitive(token_hash, on)
            .await
            .map_err(store_unavailable)
    }

    /// The session behind `token` if it is live at `now`: the shape rule (an
    /// empty or over-long token never reaches the store), the lookup, the idle
    /// and absolute deadlines (a dead session is deleted), and the touch when
    /// `last_seen_at` has gone stale. All time arithmetic is checked: an
    /// overflowing idle deadline counts as expired; an elapsed-time computation
    /// that overflows simply does not touch.
    pub(super) async fn live_session(
        &self,
        token: &str,
        now: Timestamp,
    ) -> Result<Option<WebSession>, LoginError> {
        if token.is_empty() || token.len() > MAX_TOKEN_LEN {
            return Ok(None);
        }
        let hash = token::hash_token(token);
        let Some(session) = self
            .repo
            .web_session(&hash)
            .await
            .map_err(store_unavailable)?
        else {
            return Ok(None);
        };
        let expired = now >= session.expires_at
            || session
                .last_seen_at
                .checked_add(self.policy.idle)
                .map_or(true, |deadline| now >= deadline);
        if expired {
            self.repo
                .delete_web_session(&hash)
                .await
                .map_err(store_unavailable)?;
            return Ok(None);
        }
        let stale = session.last_seen_at.duration_until(now) >= self.policy.touch_after;
        if stale {
            self.repo
                .touch_web_session(&hash, now)
                .await
                .map_err(store_unavailable)?;
        }
        Ok(Some(session))
    }

    /// Step up: prove the TOTP seed for a live session and rotate it. The code
    /// must be a six-digit TOTP code of the seed — recovery codes are not
    /// step-up material — checked with `claim_totp_step` exactly like a login,
    /// so a code already used by the login must not work again: the user waits
    /// for the next 30-second code. Failure feeds the same persisted throttle;
    /// success clears it and rotates: a new token and CSRF token, same
    /// `created_at`, `expires_at` and `show_sensitive`, `last_seen_at = now`,
    /// `stepup_until = now + stepup`. The old token stops working at once.
    ///
    /// # Errors
    ///
    /// [`LoginError::Refused`] for a dead or unknown session, a wrong or
    /// replayed code, or a session that vanished mid-rotation;
    /// [`LoginError::Locked`] when the lock was already in force;
    /// [`LoginError::Unavailable`] when the store or the seed provider fails.
    pub async fn step_up(&self, token: &str, code: &str) -> Result<Issued, LoginError> {
        // One attempt at a time, exactly like `login`: the gate
        // is held from the first store read to the last store write, so parallel
        // attempts cannot beat the throttle. TOTP only, no argon2, so no
        // blocking pool here.
        let _attempt = self.gate.lock().await;
        let now = self.clock.now();
        // The code field accepts spaces and dashes, like the login's:
        // both go before the check; `totp::verify` stays unchanged.
        let code = strip_code(code);
        // A live session is required; the code is only checked for one.
        let Some(session) = self.live_session(token, now).await? else {
            return Err(LoginError::Refused);
        };
        // The lock check, exactly like `login`: a locked attempt records nothing,
        // so the lock is not extended.
        match self
            .repo
            .web_credentials()
            .await
            .map_err(store_unavailable)?
            .and_then(|creds| creds.locked_until)
        {
            Some(until) if until > now => return Err(LoginError::Locked { until }),
            _ => {}
        }
        // The seed error is fixed text, never the provider's message.
        let seed = self.seeds.seed().await.map_err(|_| {
            tracing::warn!("web: seed provider error");
            LoginError::Unavailable
        })?;
        let step = seed
            .as_ref()
            .and_then(|s| totp::verify(s.bytes(), &code, now.as_second()));
        // Nothing counts unless the code verifies and claims a fresh step: a
        // replay (or a malformed code) is a failure like any other.
        let claimed = match step {
            Some(step) => self
                .repo
                .claim_totp_step(step)
                .await
                .map_err(store_unavailable)?,
            None => false,
        };
        if !claimed {
            self.record_failure(now).await?;
            return Err(LoginError::Refused);
        }
        self.repo
            .clear_web_failures()
            .await
            .map_err(store_unavailable)?;
        // Rotate: the same session under a new token and CSRF token; the row is
        // replaced in one transaction, so the old token stops working at once.
        let new_token = token::new_token().map_err(|_| LoginError::Unavailable)?;
        let new_csrf = token::new_token().map_err(|_| LoginError::Unavailable)?;
        let stepup_until = now
            .checked_add(self.policy.stepup)
            .map_err(|_| LoginError::Unavailable)?;
        let rotated = WebSession {
            token_hash: token::hash_token(&new_token),
            created_at: session.created_at,
            last_seen_at: now,
            expires_at: session.expires_at,
            stepup_until: Some(stepup_until),
            show_sensitive: session.show_sensitive,
            csrf_token: new_csrf.clone(),
        };
        if !self
            .repo
            .replace_web_session(&session.token_hash, &rotated)
            .await
            .map_err(store_unavailable)?
        {
            // The session vanished meanwhile: the code was claimed, the user
            // waits for the next one.
            return Err(LoginError::Refused);
        }
        Ok(Issued {
            token: new_token,
            view: SessionView {
                token_hash: rotated.token_hash,
                csrf_token: new_csrf,
                show_sensitive: rotated.show_sensitive,
                stepup_until: rotated.stepup_until,
                expires_at: rotated.expires_at,
            },
        })
    }
}
