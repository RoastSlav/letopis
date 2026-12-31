//! The web login's service types: the policy, the seed port, the
//! session view and issuance result, and the login error. The secrets in the
//! views print as placeholders only.

use std::fmt;

use async_trait::async_trait;
use jiff::{SignedDuration, Timestamp};
use zeroize::{Zeroize, ZeroizeOnDrop};

use crate::auth::totp::Seed;

/// The login and session rules of the web UI. `idle` and
/// `touch_after` are used by the session checks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AuthPolicy {
    /// How long a session may go untouched before it dies.
    pub idle: SignedDuration,
    /// The absolute session lifetime, from creation.
    pub absolute: SignedDuration,
    /// How long a step-up stays fresh after a step-up or a TOTP login.
    pub stepup: SignedDuration,
    /// The failures counted before the lock engages.
    pub max_failures: u32,
    /// How long the lock lasts once it engages.
    pub lock: SignedDuration,
    /// How long `last_seen_at` stays valid between touches.
    pub touch_after: SignedDuration,
}

impl Default for AuthPolicy {
    /// The defaults: 12 h idle, 30 days absolute, 5 min step-up, 5 failures,
    /// 15 min lock, 60 s touch window.
    fn default() -> Self {
        Self {
            idle: SignedDuration::from_secs(12 * 3600),
            absolute: SignedDuration::from_secs(30 * 24 * 3600),
            stepup: SignedDuration::from_secs(5 * 60),
            max_failures: 5,
            lock: SignedDuration::from_secs(15 * 60),
            touch_after: SignedDuration::from_secs(60),
        }
    }
}

/// The TOTP seed, asked for on every login (never cached) so `letopis web reset`
/// takes effect with no restart. `Ok(None)` means no seed is stored; the
/// `String` error never holds the seed.
#[async_trait]
pub trait SeedProvider: Send + Sync {
    /// The stored seed, or `None` when no seed is stored.
    async fn seed(&self) -> Result<Option<Seed>, String>;
}

/// What the rest of the system may know about a session: the hashes and the
/// deadlines, never the token.
#[derive(Clone, PartialEq)]
pub struct SessionView {
    /// The session's token hash, the row's key. Never printed in full.
    pub token_hash: String,
    /// The CSRF token for the session's forms. Never printed.
    pub csrf_token: String,
    /// Whether the session shows sensitive items (the sensitivity path).
    pub show_sensitive: bool,
    /// While set and later than now, the session is stepped up.
    pub stepup_until: Option<Timestamp>,
    /// The absolute deadline.
    pub expires_at: Timestamp,
}

impl SessionView {
    /// Whether the session is stepped up at `now`.
    pub fn stepped_up(&self, now: Timestamp) -> bool {
        self.stepup_until.is_some_and(|until| until > now)
    }
}

impl fmt::Debug for SessionView {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // The token hash and the CSRF token are secrets: only a short prefix of
        // the hash (enough to tell sessions apart) and a placeholder print.
        let prefix = self.token_hash.get(..8).unwrap_or(self.token_hash.as_str());
        f.debug_struct("SessionView")
            .field("token_hash", &format!("{prefix}.."))
            .field("csrf_token", &"..")
            .field("show_sensitive", &self.show_sensitive)
            .field("stepup_until", &self.stepup_until)
            .field("expires_at", &self.expires_at)
            .finish()
    }
}

/// A session just issued: the cookie token — the only time it exists in the
/// clear — and its view. The token is wiped on drop.
#[derive(Clone, PartialEq, Zeroize, ZeroizeOnDrop)]
pub struct Issued {
    /// The cookie value. Never printed, never logged; wiped on drop.
    pub token: String,
    /// What the rest of the system may know. Skipped by the wipe: the view
    /// also holds the CSRF token in the clear, and `SessionView` is out of
    /// the scope.
    #[zeroize(skip)]
    pub view: SessionView,
}

impl fmt::Debug for Issued {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Issued(..)")
    }
}

/// Why a login failed. `Refused` is the one answer for a wrong password, a wrong
/// code, a wrong recovery code, an uninitialised login and no seed: no variant
/// says which part was wrong or whether a password exists. `Locked { until }` is
/// returned only when the lock was already in force at the start of the attempt.
/// `Unavailable` is a store or seed error (logged as a warning without values).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LoginError {
    /// The password or the code was wrong, or there is nothing to log in to.
    Refused,
    /// The lock was already in force when the attempt started.
    Locked {
        /// When the lock ends.
        until: Timestamp,
    },
    /// The store or the seed provider failed; nothing was recorded.
    Unavailable,
}
