//! The web login's storage types: credentials, sessions and the throttle.
//!
//! These are credentials, not knowledge: the password hash, the last accepted TOTP step
//! (so a code cannot be used twice), the failure count and lock, the recovery codes and
//! the sessions. The port that reads and writes them is [`crate::ports::WebAuthRepo`].
//!
//! The hashes and tokens here are secrets: the `Debug` impls print placeholders, never
//! the values, so a `{:?}` in a log or a panic never leaks them.

use jiff::Timestamp;
use std::fmt;

/// The user's web login credentials: one row, the single gate to the web UI.
#[derive(Clone, PartialEq)]
pub struct WebCredentials {
    /// The password hash as a PHC string. Never printed.
    pub password_hash: String,
    /// The last TOTP step accepted, so a code cannot be used twice.
    pub last_totp_step: Option<i64>,
    /// The failures since the last success or reset.
    pub failed: u32,
    /// When the lock from too many failures runs out; `None` when not locked.
    pub locked_until: Option<Timestamp>,
    /// When the row was last written (init or reset).
    pub updated_at: Timestamp,
}

impl fmt::Debug for WebCredentials {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // The password hash is a secret: only a placeholder is printable.
        f.debug_struct("WebCredentials")
            .field("password_hash", &"..")
            .field("last_totp_step", &self.last_totp_step)
            .field("failed", &self.failed)
            .field("locked_until", &self.locked_until)
            .field("updated_at", &self.updated_at)
            .finish()
    }
}

/// One web session: a cookie token (stored as its SHA-256) with its deadlines.
#[derive(Clone, PartialEq)]
pub struct WebSession {
    /// Lowercase hex SHA-256 of the cookie token; the row's key. Never printed in full.
    pub token_hash: String,
    /// When the session was created.
    pub created_at: Timestamp,
    /// When it was last used; the idle deadline is computed from this.
    pub last_seen_at: Timestamp,
    /// The absolute deadline: created + 30 days.
    pub expires_at: Timestamp,
    /// While set, the session is stepped up for sensitive things.
    pub stepup_until: Option<Timestamp>,
    /// Whether the session shows sensitive items (the sensitivity path).
    pub show_sensitive: bool,
    /// The CSRF token for the session's forms. Never printed.
    pub csrf_token: String,
}

impl fmt::Debug for WebSession {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // The token hash and the CSRF token are secrets: only a short prefix of the
        // hash (enough to tell sessions apart in a log) and a placeholder print.
        let prefix = self.token_hash.get(..8).unwrap_or(self.token_hash.as_str());
        f.debug_struct("WebSession")
            .field("token_hash", &format!("{prefix}.."))
            .field("created_at", &self.created_at)
            .field("last_seen_at", &self.last_seen_at)
            .field("expires_at", &self.expires_at)
            .field("stepup_until", &self.stepup_until)
            .field("show_sensitive", &self.show_sensitive)
            .field("csrf_token", &"..")
            .finish()
    }
}

/// The throttle state after a failed login: the failure count and the lock.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct WebThrottle {
    /// The failures counted so far.
    pub failed: u32,
    /// When the lock runs out; `None` when not locked.
    pub locked_until: Option<Timestamp>,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ts(s: &str) -> Timestamp {
        s.parse().unwrap()
    }

    #[test]
    fn throttle_default_has_no_failures_and_no_lock() {
        let t = WebThrottle::default();
        assert_eq!(t.failed, 0);
        assert_eq!(t.locked_until, None);
    }

    #[test]
    fn debug_never_shows_the_hash_or_the_csrf_token() {
        let creds = WebCredentials {
            password_hash: "HASH-MARKER-PASSWORD-0123456789abcdef".into(),
            last_totp_step: Some(7),
            failed: 2,
            locked_until: Some(ts("2026-12-20T10:00:00Z")),
            updated_at: ts("2026-12-20T09:00:00Z"),
        };
        let session = WebSession {
            token_hash: "TOKENHASHMARKER-0123456789abcdef".into(),
            created_at: ts("2026-12-20T09:00:00Z"),
            last_seen_at: ts("2026-12-20T09:30:00Z"),
            expires_at: ts("2027-01-19T09:00:00Z"),
            stepup_until: None,
            show_sensitive: false,
            csrf_token: "CSRFTOKENMARKER-0123456789abcdef".into(),
        };
        let printed = format!("{creds:?} {session:?}");
        assert!(
            !printed.contains("HASH-MARKER-PASSWORD"),
            "printed: {printed}"
        );
        assert!(!printed.contains("TOKENHASHMARKER"), "printed: {printed}");
        assert!(!printed.contains("CSRFTOKENMARKER"), "printed: {printed}");
    }
}
