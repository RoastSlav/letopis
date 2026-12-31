//! The web login's storage, in memory: one mutex around the credentials row,
//! the recovery codes and the sessions.

use async_trait::async_trait;
use jiff::Timestamp;
use letopis_core::error::StoreError;
use letopis_core::ports::WebAuthRepo;
use letopis_core::web_auth::{WebCredentials, WebSession, WebThrottle};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use super::MemoryStore;

/// The recovery-code hashes. The hashes are secrets: the `Debug` prints only the count,
/// never the set.
#[derive(Clone, Default)]
pub(crate) struct RecoveryHashes(pub(crate) BTreeSet<String>);

impl fmt::Debug for RecoveryHashes {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("RecoveryHashes")
            .field(&self.0.len())
            .finish()
    }
}

/// The sessions, by token hash. The hashes are secrets: the `Debug` prints only the
/// count, never the map.
#[derive(Clone, Default)]
pub(crate) struct SessionMap(pub(crate) BTreeMap<String, WebSession>);

impl fmt::Debug for SessionMap {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("SessionMap").field(&self.0.len()).finish()
    }
}

#[async_trait]
impl WebAuthRepo for MemoryStore {
    async fn web_credentials(&self) -> Result<Option<WebCredentials>, StoreError> {
        Ok(self.lock().web_auth.clone())
    }

    async fn put_web_credentials(
        &self,
        password_hash: &str,
        recovery_hashes: &[String],
        now: Timestamp,
    ) -> Result<(), StoreError> {
        let mut state = self.lock();
        // The Postgres store's unique index refuses a duplicate code in the list: the
        // same clash, nothing changed.
        let mut seen = BTreeSet::new();
        for hash in recovery_hashes {
            if !seen.insert(hash.as_str()) {
                return Err(StoreError::Conflict("duplicate recovery code".into()));
            }
        }
        state.web_auth = Some(WebCredentials {
            password_hash: password_hash.to_string(),
            last_totp_step: None,
            failed: 0,
            locked_until: None,
            updated_at: now,
        });
        state.web_recovery.0.clear();
        state.web_recovery.0.extend(recovery_hashes.iter().cloned());
        state.web_sessions.0.clear();
        Ok(())
    }

    async fn claim_totp_step(&self, step: i64) -> Result<bool, StoreError> {
        let mut state = self.lock();
        match state.web_auth.as_mut() {
            Some(creds) if creds.last_totp_step.is_none_or(|last| last < step) => {
                creds.last_totp_step = Some(step);
                Ok(true)
            }
            _ => Ok(false),
        }
    }

    async fn record_web_failure(
        &self,
        now: Timestamp,
        max_failures: u32,
        lock_secs: i64,
    ) -> Result<WebThrottle, StoreError> {
        let mut state = self.lock();
        let Some(creds) = state.web_auth.as_mut() else {
            return Ok(WebThrottle::default());
        };
        if creds.locked_until.is_some_and(|until| until > now) {
            return Ok(WebThrottle {
                failed: creds.failed,
                locked_until: creds.locked_until,
            });
        }
        let mut failed = creds.failed + 1;
        let mut locked = None;
        if failed >= max_failures {
            locked = Some(
                now.checked_add(jiff::SignedDuration::from_secs(lock_secs))
                    .map_err(|e| StoreError::Backend(format!("lock overflow: {e}")))?,
            );
            failed = 0;
        }
        creds.failed = failed;
        creds.locked_until = locked;
        Ok(WebThrottle {
            failed,
            locked_until: locked,
        })
    }

    async fn clear_web_failures(&self) -> Result<(), StoreError> {
        if let Some(creds) = self.lock().web_auth.as_mut() {
            creds.failed = 0;
            creds.locked_until = None;
        }
        Ok(())
    }

    async fn use_recovery_code(&self, code_hash: &str) -> Result<bool, StoreError> {
        Ok(self.lock().web_recovery.0.remove(code_hash))
    }

    async fn recovery_codes_left(&self) -> Result<u32, StoreError> {
        Ok(self.lock().web_recovery.0.len() as u32)
    }

    async fn insert_web_session(&self, session: &WebSession) -> Result<(), StoreError> {
        let mut state = self.lock();
        // The Postgres store's primary key refuses an existing hash: the same clash,
        // the first session stays.
        if state.web_sessions.0.contains_key(&session.token_hash) {
            return Err(StoreError::Conflict(
                "the session hash already exists".into(),
            ));
        }
        state
            .web_sessions
            .0
            .insert(session.token_hash.clone(), session.clone());
        Ok(())
    }

    async fn web_session(&self, token_hash: &str) -> Result<Option<WebSession>, StoreError> {
        Ok(self.lock().web_sessions.0.get(token_hash).cloned())
    }

    async fn touch_web_session(&self, token_hash: &str, now: Timestamp) -> Result<(), StoreError> {
        if let Some(session) = self.lock().web_sessions.0.get_mut(token_hash) {
            session.last_seen_at = now;
        }
        Ok(())
    }

    async fn set_web_show_sensitive(&self, token_hash: &str, on: bool) -> Result<bool, StoreError> {
        match self.lock().web_sessions.0.get_mut(token_hash) {
            Some(session) => {
                session.show_sensitive = on;
                Ok(true)
            }
            None => Ok(false),
        }
    }

    async fn replace_web_session(
        &self,
        old_hash: &str,
        new: &WebSession,
    ) -> Result<bool, StoreError> {
        let mut state = self.lock();
        let Some(old) = state.web_sessions.0.remove(old_hash) else {
            return Ok(false);
        };
        // The Postgres store rolls the transaction back when the new hash belongs to
        // another row: the same clash, the old session stays.
        if new.token_hash != old_hash && state.web_sessions.0.contains_key(&new.token_hash) {
            state.web_sessions.0.insert(old_hash.to_string(), old);
            return Err(StoreError::Conflict(
                "the new session hash belongs to another session".into(),
            ));
        }
        state
            .web_sessions
            .0
            .insert(new.token_hash.clone(), new.clone());
        Ok(true)
    }

    async fn delete_web_session(&self, token_hash: &str) -> Result<bool, StoreError> {
        Ok(self.lock().web_sessions.0.remove(token_hash).is_some())
    }

    async fn list_web_sessions(&self) -> Result<Vec<WebSession>, StoreError> {
        let mut out: Vec<WebSession> = self.lock().web_sessions.0.values().cloned().collect();
        out.sort_by(|a, b| {
            b.created_at
                .cmp(&a.created_at)
                .then_with(|| a.token_hash.cmp(&b.token_hash))
        });
        Ok(out)
    }

    async fn delete_web_sessions_with_prefix(&self, prefix: &str) -> Result<u64, StoreError> {
        let mut state = self.lock();
        let before = state.web_sessions.0.len();
        state
            .web_sessions
            .0
            .retain(|token_hash, _| !token_hash.starts_with(prefix));
        Ok(u64::try_from(before - state.web_sessions.0.len()).unwrap_or(0))
    }

    async fn delete_all_web_sessions(&self) -> Result<u64, StoreError> {
        let mut state = self.lock();
        let count = state.web_sessions.0.len();
        state.web_sessions.0.clear();
        Ok(u64::try_from(count).unwrap_or(0))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ts(s: &str) -> Timestamp {
        s.parse().unwrap()
    }

    /// The store's derived `Debug` must never print the recovery hashes, the token
    /// hashes or the CSRF token: the two wrappers print only their counts.
    #[tokio::test]
    async fn debug_never_shows_the_web_hashes() {
        let store = MemoryStore::new();
        store
            .put_web_credentials(
                "MARKER-PASSWORD-HASH-0123456789abcdef",
                &["MARKER-RECOVERY-HASH-0123456789abcdef".to_string()],
                ts("2026-12-08T10:00:00Z"),
            )
            .await
            .unwrap();
        store
            .insert_web_session(&WebSession {
                token_hash: "MARKER-TOKEN-HASH-0123456789abcdef".into(),
                created_at: ts("2026-12-08T10:00:00Z"),
                last_seen_at: ts("2026-12-08T10:00:00Z"),
                expires_at: ts("2027-01-07T10:00:00Z"),
                stepup_until: None,
                show_sensitive: false,
                csrf_token: "MARKER-CSRF-TOKEN-0123456789abcdef".into(),
            })
            .await
            .unwrap();
        let printed = format!("{store:?}");
        assert!(
            !printed.contains("MARKER-PASSWORD-HASH"),
            "printed: {printed}"
        );
        assert!(
            !printed.contains("MARKER-RECOVERY-HASH"),
            "printed: {printed}"
        );
        assert!(!printed.contains("MARKER-TOKEN-HASH"), "printed: {printed}");
        assert!(!printed.contains("MARKER-CSRF-TOKEN"), "printed: {printed}");
    }
}
