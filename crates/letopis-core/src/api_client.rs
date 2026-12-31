//! API clients: every caller of the HTTP API is a named client with its own bearer token,
//! so access can be revoked per client and every call is logged.

use crate::error::DomainError;
use crate::ids::ApiClientId;
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;
use std::fmt;
use std::str::FromStr;

/// The longest client name.
pub const MAX_NAME_CHARS: usize = 40;

/// The longest plugin name in a `plugin:<name>` scope.
pub const MAX_PLUGIN_CHARS: usize = 40;

/// What an API client may do. Stored and shown as `read`, `write`, `collect`, `voice`
/// or `plugin:<name>`.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Scope {
    /// Read items, pages, search and recall.
    Read,
    /// Add captures, turns and sessions, and read back its own captures.
    Write,
    /// Collect data from a device (the desktop collector).
    Collect,
    /// Send a voice recording to the app chat and follow what happens to it (the desktop
    /// push-to-talk helper).
    Voice,
    /// Use one plugin's routes and tools; the name is `[a-z0-9-]{1,40}`.
    Plugin(String),
}

impl Scope {
    /// Every scope that is not per-plugin: read, write, collect and voice.
    pub fn basic() -> [Scope; 4] {
        [Scope::Read, Scope::Write, Scope::Collect, Scope::Voice]
    }

    /// The scope as text.
    pub fn as_text(&self) -> String {
        match self {
            Scope::Read => "read".into(),
            Scope::Write => "write".into(),
            Scope::Collect => "collect".into(),
            Scope::Voice => "voice".into(),
            Scope::Plugin(name) => format!("plugin:{name}"),
        }
    }
}

impl fmt::Display for Scope {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.as_text())
    }
}

impl FromStr for Scope {
    type Err = DomainError;

    fn from_str(text: &str) -> Result<Self, DomainError> {
        match text {
            "read" => Ok(Scope::Read),
            "write" => Ok(Scope::Write),
            "collect" => Ok(Scope::Collect),
            "voice" => Ok(Scope::Voice),
            other => {
                let name = other.strip_prefix("plugin:").ok_or_else(|| {
                    DomainError::invalid(
                        "scope",
                        "must be read, write, collect, voice or plugin:<name>".to_string(),
                    )
                })?;
                let count = name.chars().count();
                let well_formed = (1..=MAX_PLUGIN_CHARS).contains(&count)
                    && name
                        .chars()
                        .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-');
                if !well_formed {
                    return Err(DomainError::invalid(
                        "scope",
                        format!(
                            "a plugin name is 1 to {MAX_PLUGIN_CHARS} characters of a-z, 0-9 and -"
                        ),
                    ));
                }
                Ok(Scope::Plugin(name.to_string()))
            }
        }
    }
}

// Ordered by its text, so every list and column reads the same sorted way.
impl Ord for Scope {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.as_text().cmp(&other.as_text())
    }
}

impl PartialOrd for Scope {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl Serialize for Scope {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.as_text())
    }
}

impl<'de> Deserialize<'de> for Scope {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = String::deserialize(deserializer)?;
        text.parse().map_err(serde::de::Error::custom)
    }
}

/// What a client added without `--scope` may do: read and write, as every client could before
/// scopes existed.
pub fn default_scopes() -> BTreeSet<Scope> {
    BTreeSet::from([Scope::Read, Scope::Write])
}

/// A named caller of the API. The token itself is never kept, only its hash.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApiClient {
    /// Its id.
    pub id: ApiClientId,
    /// Its unique name: 1–40 characters of `[a-z0-9-]`.
    pub name: String,
    /// Whether it may be shown `Sensitive` items. An untrusted client never is.
    pub trusted: bool,
    /// What it may call. A route needing a scope the client lacks answers 403.
    pub scopes: BTreeSet<Scope>,
    /// When it was added.
    pub created_at: Timestamp,
    /// When it was revoked; a revoked client's token no longer works.
    pub revoked_at: Option<Timestamp>,
}

impl ApiClient {
    /// Checks a client name: 1–40 characters, each a lowercase ASCII letter, a digit or `-`.
    pub fn validate_name(name: &str) -> Result<(), DomainError> {
        let count = name.chars().count();
        if count == 0 || count > MAX_NAME_CHARS {
            return Err(DomainError::invalid(
                "client name",
                format!("must be 1 to {MAX_NAME_CHARS} characters, got {count}"),
            ));
        }
        if !name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
        {
            return Err(DomainError::invalid(
                "client name",
                "only a-z, 0-9 and - are allowed",
            ));
        }
        Ok(())
    }

    /// Whether the client holds this scope.
    pub fn has_scope(&self, scope: &Scope) -> bool {
        self.scopes.contains(scope)
    }
}

/// One call a client made to the API.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApiCall {
    /// Who called.
    pub client: ApiClientId,
    /// When.
    pub at: Timestamp,
    /// The endpoint called.
    pub endpoint: String,
    /// The HTTP status answered.
    pub status: u16,
    /// How many results the answer held.
    pub results: u32,
}

/// The lowercase hex SHA-256 of a token: what the store keeps in place of the token.
pub fn token_hash(token: &str) -> String {
    hex::encode(Sha256::digest(token.as_bytes()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn token_hash_is_the_known_sha256_hex() {
        assert_eq!(
            token_hash("abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[test]
    fn names_are_checked_structurally() {
        for ok in ["hermes", "claude-code", "a", &"a".repeat(40)] {
            assert!(ApiClient::validate_name(ok).is_ok(), "{ok}");
        }
        for bad in ["", "Hermes", "a b", &"a".repeat(41)] {
            assert!(ApiClient::validate_name(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn scopes_parse_display_and_refuse_the_rest() {
        for ok in ["read", "write", "collect", "plugin:finance", "plugin:a-1"] {
            assert_eq!(ok.parse::<Scope>().unwrap().to_string(), ok);
        }
        let long = format!("plugin:{}", "a".repeat(41));
        for bad in [
            "plugin:Bad",
            "admin",
            "",
            "plugin:",
            "Read",
            "plugin:a b",
            &long,
        ] {
            assert!(bad.parse::<Scope>().is_err(), "{bad}");
        }
    }

    /// the four non-plugin scopes, each round-tripping
    /// through its text and none a plugin.
    #[test]
    fn basic_lists_the_four_non_plugin_scopes_and_each_parses_back() {
        for scope in Scope::basic() {
            assert!(!matches!(scope, Scope::Plugin(_)), "{scope}");
            assert_eq!(scope.as_text().parse::<Scope>().unwrap(), scope);
        }
        assert_eq!(
            Scope::basic().map(|scope| scope.to_string()),
            ["read", "write", "collect", "voice"]
        );
    }

    /// `voice` round-trips through its text and serde.
    #[test]
    fn voice_scope_round_trips() {
        assert_eq!("voice".parse::<Scope>().unwrap(), Scope::Voice);
        assert_eq!(Scope::Voice.to_string(), "voice");
        assert_eq!(serde_json::to_string(&Scope::Voice).unwrap(), "\"voice\"");
        assert_eq!(
            serde_json::from_str::<Scope>("\"voice\"").unwrap(),
            Scope::Voice
        );
    }

    /// the parse error names voice in the full list.
    #[test]
    fn the_scope_error_names_voice() {
        let err = "speak".parse::<Scope>().unwrap_err().to_string();
        assert_eq!(
            err,
            "invalid scope: must be read, write, collect, voice or plugin:<name>"
        );
    }

    #[test]
    fn scopes_sort_by_their_text_and_serialise_as_strings() {
        let set: BTreeSet<Scope> = ["write", "plugin:x", "read", "collect"]
            .iter()
            .map(|s| s.parse().unwrap())
            .collect();
        let text: Vec<String> = set.iter().map(Scope::to_string).collect();
        assert_eq!(text, ["collect", "plugin:x", "read", "write"]);
        assert_eq!(
            serde_json::to_string(&Scope::Plugin("x".into())).unwrap(),
            "\"plugin:x\""
        );
    }
}
