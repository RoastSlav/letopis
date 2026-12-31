//! Passive records: re-collectable copies of outside data — browser history, a
//! folder index, AI-chat / Discord exports. They are not the user's messages: searchable,
//! never filed, never in the change log, sensitive by default. Deleted only by the
//! owner's explicit `letopis passive forget`, never automatically.

use crate::error::DomainError;
use crate::item::Sensitivity;
use crate::search::search_words;
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use std::fmt;
use std::str::FromStr;
use uuid::Uuid;

/// The words of a passive query: split the way every search splits them (non-alphanumerics
/// are boundaries), lowercased and deduplicated, so both stores match the same tokens.
pub fn query_words(words: &[String]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for word in words {
        for token in search_words(word) {
            if !out.contains(&token) {
                out.push(token);
            }
        }
    }
    out
}

/// The kind of a passive record. Structural record types of the collector (like
/// [`CaptureKind`](crate::capture::CaptureKind)), not natural-language categories.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PassiveKind {
    /// One browser-history visit.
    Visit,
    /// One file of a folder index.
    File,
    /// One message of an AI-chat or Discord export.
    Chat,
}

impl PassiveKind {
    /// Every kind, in the order the wire names list them. The filters and the
    /// kind selects build their option lists from this — no fixed word table
    /// — and a new kind joins them by joining this array.
    pub const ALL: [Self; 3] = [Self::Visit, Self::File, Self::Chat];

    /// The wire text (`visit`, `file`, `chat`).
    pub fn as_wire(&self) -> &'static str {
        match self {
            PassiveKind::Visit => "visit",
            PassiveKind::File => "file",
            PassiveKind::Chat => "chat",
        }
    }

    /// Parses the wire text; unknown kinds are `None` (the API answers 400 with the field).
    pub fn from_wire(wire: &str) -> Option<Self> {
        match wire {
            "visit" => Some(PassiveKind::Visit),
            "file" => Some(PassiveKind::File),
            "chat" => Some(PassiveKind::Chat),
            _ => None,
        }
    }
}

impl fmt::Display for PassiveKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_wire())
    }
}

impl FromStr for PassiveKind {
    type Err = DomainError;

    fn from_str(text: &str) -> Result<Self, DomainError> {
        PassiveKind::from_wire(text)
            .ok_or_else(|| DomainError::invalid("kind", "must be visit, file or chat"))
    }
}

/// One record as the collector hands it over. The store fills in the id, the sensitivity
/// (always `Sensitive`) and the created/updated stamps.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NewPassiveRecord {
    /// What it is.
    pub kind: PassiveKind,
    /// The collector's key for it; unique per (client, kind).
    pub key: String,
    /// Short label; empty when the collector has none.
    pub title: String,
    /// The URL or path it came from.
    pub location: String,
    /// The collected text.
    pub text: String,
    /// When it happened.
    pub at: Timestamp,
    /// Extra structured data; `{}` when there is none.
    pub meta: serde_json::Value,
}

/// One stored passive record.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PassiveRecord {
    /// Its id.
    pub id: Uuid,
    /// The API client that collected it.
    pub client: String,
    /// What it is.
    pub kind: PassiveKind,
    /// The collector's key for it.
    pub key: String,
    /// Short label.
    pub title: String,
    /// The URL or path it came from.
    pub location: String,
    /// The collected text.
    pub text: String,
    /// When it happened.
    pub at: Timestamp,
    /// Always `Sensitive`: passive data is sensitive by default.
    pub sensitivity: Sensitivity,
    /// Extra structured data.
    pub meta: serde_json::Value,
    /// When it was first stored.
    pub created_at: Timestamp,
    /// When its content last changed.
    pub updated_at: Timestamp,
}

/// A passive search. Words match the title and the text — never the location/URL. Ranking:
/// more matched words first, ties newest `at` first. `since`/`until` bound `at`, inclusive
/// on both ends.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct PassiveQuery {
    /// Words to match; any one of them matches a record.
    pub words: Vec<String>,
    /// Only this kind; `None` is every kind.
    pub kind: Option<PassiveKind>,
    /// Only records at or after this time, inclusive.
    pub since: Option<Timestamp>,
    /// Only records at or before this time, inclusive.
    pub until: Option<Timestamp>,
    /// At most this many; the endpoint caps it at 50. `0` is no cap.
    pub limit: u32,
}

/// What one upsert batch did: stored for the first time, changed, already identical.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpsertCounts {
    /// Rows stored for the first time.
    pub inserted: u64,
    /// Rows whose title, location, text, `at` or meta changed.
    pub updated: u64,
    /// Rows already identical, left alone.
    pub unchanged: u64,
}

/// How much passive data there is: the total count and the newest update, for `/status`.
#[derive(Debug, Clone, PartialEq)]
pub struct PassiveStats {
    /// How many records exist.
    pub count: u64,
    /// The client of the record with the newest `updated_at`, and that time; `None` when
    /// there are no records.
    pub last: Option<(String, Timestamp)>,
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The three kinds parse from their wire text and back; anything else is refused.
    #[test]
    fn kinds_round_trip_their_wire_text() {
        for kind in [PassiveKind::Visit, PassiveKind::File, PassiveKind::Chat] {
            assert_eq!(PassiveKind::from_wire(kind.as_wire()), Some(kind));
            assert_eq!(kind.to_string(), kind.as_wire());
            assert_eq!(
                serde_json::to_string(&kind).unwrap(),
                format!("\"{}\"", kind.as_wire())
            );
        }
        for bad in ["bookmark", "Visit", "", "visit "] {
            assert_eq!(PassiveKind::from_wire(bad), None, "{bad}");
            assert!(bad.parse::<PassiveKind>().is_err(), "{bad}");
        }
    }

    /// [`PassiveKind::ALL`] lists every kind once, in the order the wire names
    /// give, and each one's wire text round-trips back through [`PassiveKind::from_wire`].
    #[test]
    fn all_lists_every_kind_once_and_round_trips_through_the_wire_text() {
        assert_eq!(PassiveKind::ALL.len(), 3);
        for (i, kind) in PassiveKind::ALL.iter().enumerate() {
            for other in PassiveKind::ALL.iter().skip(i + 1) {
                assert_ne!(kind, other, "every kind appears once");
            }
            assert_eq!(PassiveKind::from_wire(kind.as_wire()), Some(*kind));
            assert_eq!(kind.to_string(), kind.as_wire());
        }
        assert_eq!(PassiveKind::ALL[0], PassiveKind::Visit);
        assert_eq!(PassiveKind::ALL[1], PassiveKind::File);
        assert_eq!(PassiveKind::ALL[2], PassiveKind::Chat);
    }
}
