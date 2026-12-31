//! Settings and sealed secrets: the database is the home of every setting. A section is
//! one JSON object; every change to one is logged and can be undone.

use crate::error::DomainError;
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::fmt;
use uuid::Uuid;

/// One logged change of a settings section. `before` and `after` of `None` mean the section was
/// absent.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SettingsChange {
    /// Its id (uuid v7).
    pub id: Uuid,
    /// The top-level section changed.
    pub section: String,
    /// The section's value before the change.
    pub before: Option<Value>,
    /// The section's value after the change.
    pub after: Option<Value>,
    /// When.
    pub at: Timestamp,
    /// Who changed it.
    pub by: String,
    /// The change this one undoes, when it is an undo.
    pub undoes: Option<Uuid>,
}

/// A fresh change id (uuid v7). Repo implementations call this; `at` comes from the caller.
pub fn new_change_id() -> Uuid {
    Uuid::now_v7()
}

/// Checks a section value: `None` (absent) or a JSON object (the section's table).
pub fn check_section_value(section: &str, value: Option<&Value>) -> Result<(), DomainError> {
    if section.is_empty() {
        return Err(DomainError::invalid(
            "settings section",
            "must not be empty",
        ));
    }
    match value {
        None | Some(Value::Object(_)) => Ok(()),
        Some(_) => Err(DomainError::invalid(
            "settings value",
            "a section must be a JSON object",
        )),
    }
}

/// A secret as stored: already encrypted (the store never sees plaintext). Debug shows the name
/// and the byte lengths only.
#[derive(Clone, PartialEq, Eq)]
pub struct SealedSecret {
    /// Its name: 1-64 characters of `[a-z0-9_]`.
    pub name: String,
    /// The encryption nonce.
    pub nonce: Vec<u8>,
    /// The encrypted value.
    pub ciphertext: Vec<u8>,
    /// When it was first stored; kept when the secret is replaced.
    pub created_at: Timestamp,
    /// When it was last stored.
    pub updated_at: Timestamp,
}

impl SealedSecret {
    /// The longest secret name.
    pub const MAX_NAME_CHARS: usize = 64;

    /// Checks a secret name: 1-64 characters, each a lowercase ASCII letter, a digit or `_`.
    pub fn valid_name(name: &str) -> Result<(), DomainError> {
        let count = name.chars().count();
        if count == 0 || count > Self::MAX_NAME_CHARS {
            return Err(DomainError::invalid(
                "secret name",
                format!(
                    "must be 1 to {} characters, got {count}",
                    Self::MAX_NAME_CHARS
                ),
            ));
        }
        if !name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
        {
            return Err(DomainError::invalid(
                "secret name",
                "only a-z, 0-9 and _ are allowed",
            ));
        }
        Ok(())
    }
}

impl fmt::Debug for SealedSecret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SealedSecret")
            .field("name", &self.name)
            .field("nonce_len", &self.nonce.len())
            .field("ciphertext_len", &self.ciphertext.len())
            .field("created_at", &self.created_at)
            .field("updated_at", &self.updated_at)
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_section_name_is_refused() {
        assert!(check_section_value("", None).is_err());
        assert!(check_section_value("", Some(&serde_json::json!({}))).is_err());
        assert!(check_section_value("schedule", None).is_ok());
    }

    #[test]
    fn debug_shows_lengths_not_bytes() {
        let secret = SealedSecret {
            name: "discord_token".into(),
            nonce: vec![171, 172, 173],
            ciphertext: vec![200, 201, 202, 203],
            created_at: Timestamp::UNIX_EPOCH,
            updated_at: Timestamp::UNIX_EPOCH,
        };
        let shown = format!("{secret:?}");
        assert!(shown.contains("discord_token"));
        assert!(shown.contains("ciphertext_len: 4"));
        assert!(!shown.contains("200") && !shown.contains("171"), "{shown}");
    }

    #[test]
    fn names_are_checked_structurally() {
        for ok in ["a", "discord_token", &"a".repeat(64)] {
            assert!(SealedSecret::valid_name(ok).is_ok(), "{ok}");
        }
        for bad in ["", "Bad-Name", "a b", &"a".repeat(65)] {
            assert!(SealedSecret::valid_name(bad).is_err(), "{bad}");
        }
    }
}
