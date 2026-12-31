//! Conversation turns.

use crate::ids::{CaptureId, TurnId};
use crate::item::Sensitivity;
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use uuid::Uuid;

/// Who spoke.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Speaker {
    /// The user.
    User,
    /// Bayun.
    Bayun,
    /// An assistant app's reply (a Hermes exchange stored through the API), not Bayun.
    Assistant,
}

impl TurnId {
    /// The id of an API turn, derived from who sent it, which session and the sender's own key:
    /// the first 16 bytes of `sha256("{client}\n{session}\n{key}")` with the version-8 and RFC
    /// variant bits set. The same turn sent twice has the same id, so storing it twice is
    /// recognised without an extra column.
    #[must_use]
    pub fn derived(client: &str, session: &str, key: &str) -> Self {
        let digest = Sha256::digest(format!("{client}\n{session}\n{key}").as_bytes());
        let mut bytes = [0u8; 16];
        bytes.copy_from_slice(&digest[..16]);
        bytes[6] = (bytes[6] & 0x0f) | 0x80;
        bytes[8] = (bytes[8] & 0x3f) | 0x80;
        Self(Uuid::from_bytes(bytes))
    }
}

/// One message of the conversation, kept raw.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Turn {
    /// Its id.
    pub id: TurnId,
    /// The channel or conversation.
    pub channel: String,
    /// Who spoke.
    pub speaker: Speaker,
    /// What was said (for the user: the text the model read, transcript included).
    pub text: String,
    /// The capture behind a user turn.
    pub capture: Option<CaptureId>,
    /// Whether the text may go to an untrusted model: raised with its capture, never lowered.
    #[serde(default)]
    pub sensitivity: Sensitivity,
    /// When.
    pub at: Timestamp,
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The same inputs give the same id, any change gives another, and it is a version-8 UUID.
    #[test]
    fn a_derived_turn_id_is_stable_and_version_8() {
        let id = TurnId::derived("hermes", "s1", "k1");
        assert_eq!(id, TurnId::derived("hermes", "s1", "k1"));
        assert_ne!(id, TurnId::derived("hermes", "s1", "k2"));
        assert_ne!(id, TurnId::derived("hermes", "s2", "k1"));
        assert_ne!(id, TurnId::derived("other", "s1", "k1"));
        assert_eq!(id.0.get_version_num(), 8);
        assert_eq!(id.0.get_variant(), uuid::Variant::RFC4122);
    }
}
