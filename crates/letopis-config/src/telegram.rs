//! The `[telegram]` section: the Bot API token and the user's user id.

use serde::Deserialize;

use crate::ConfigError;
use crate::secret::{self, Refs, Secret};

/// The Telegram bot (optional section).
#[derive(Debug, Clone, PartialEq)]
pub struct Telegram {
    /// The bot token (a secret).
    pub token: Secret,
    /// The user's Telegram user id. A private chat with the bot has the same id.
    pub owner_id: i64,
}

/// The raw `[telegram]` section.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct RawTelegram {
    /// The bot token (a secret reference).
    pub(crate) token: String,
    /// The user's Telegram user id.
    pub(crate) owner_id: i64,
}

/// Resolves the token of the raw section.
///
/// # Errors
///
/// [`ConfigError`] from the secret resolution, at `telegram.token`.
pub(crate) fn build_telegram(raw: &RawTelegram, refs: &Refs<'_>) -> Result<Telegram, ConfigError> {
    Ok(Telegram {
        token: secret::resolve("telegram.token", &raw.token, refs)?,
        owner_id: raw.owner_id,
    })
}
