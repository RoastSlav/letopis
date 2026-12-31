//! Names shared by the store's queries.

/// The database file inside the plugin's data directory.
pub const FINANCE_DB_FILE: &str = "finance.sqlite";

/// The lock file next to it: held while a process opens and migrates the database.
pub const LOCK_FILE: &str = "finance.lock";

/// A connection's state, as stored.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConnectionStatus {
    /// Authorised and holding accounts.
    Active,
    /// Authorised but no account came back.
    Empty,
    /// The consent expired or was revoked: the user must log in again before sync.
    ReauthRequired,
    /// A newer connection to the same bank took over every account.
    Replaced,
    /// The user ended it.
    Disconnected,
}

impl ConnectionStatus {
    /// The stored word.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::Empty => "empty",
            Self::ReauthRequired => "reauth_required",
            Self::Replaced => "replaced",
            Self::Disconnected => "disconnected",
        }
    }
}
