//! Contract: passive records — upsert semantics, search behaviour, counting and
//! the user's forget. Split into parts to stay under the file-size rule (R7).

use super::FullStore;
use crate::fixtures::ts;
use letopis_core::passive::{NewPassiveRecord, PassiveKind, PassiveQuery};

mod delete_keys;
mod forget;
mod search;
mod upsert;

pub use delete_keys::*;
pub use forget::*;
pub use search::*;
pub use upsert::*;

fn record(
    kind: PassiveKind,
    key: &str,
    title: &str,
    location: &str,
    text: &str,
    at: &str,
) -> NewPassiveRecord {
    NewPassiveRecord {
        kind,
        key: key.into(),
        title: title.into(),
        location: location.into(),
        text: text.into(),
        at: ts(at),
        meta: serde_json::json!({}),
    }
}

/// The first batch two tests share: one visit and one file of client `desktop`.
fn batch() -> Vec<NewPassiveRecord> {
    vec![
        record(
            PassiveKind::Visit,
            "v1",
            "Alpha page",
            "https://example.com/a",
            "text one",
            "2026-12-19T10:00:00Z",
        ),
        record(
            PassiveKind::File,
            "f1",
            "Notes",
            "/home/notes",
            "file text",
            "2026-12-19T11:00:00Z",
        ),
    ]
}

fn query(words: &[&str]) -> PassiveQuery {
    PassiveQuery {
        words: words.iter().map(|w| w.to_string()).collect(),
        ..Default::default()
    }
}

/// The keys of a search result, in the order the store returned them.
async fn keys_of(s: &impl FullStore, q: PassiveQuery) -> Vec<String> {
    s.search_passive(&q)
        .await
        .unwrap()
        .into_iter()
        .map(|r| r.key)
        .collect()
}
