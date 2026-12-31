//! What an answer was about: a turn where Bayun asked a question — or
//! answered about something specific — records the items it was about, so a later "what
//! do you mean?" can be answered from the recent conversation. Bookkeeping in the key-
//! value store (the turns table is append-only and needs no migration), never
//! knowledge: a failed record or read is logged or skipped, never fatal.

use crate::deps::Deps;
use letopis_core::ids::TurnId;
use letopis_core::turn::{Speaker, Turn};
use serde_json::json;

use super::context::AnswerContext;

/// The most items one turn records as what it was about.
pub(super) const MAX_ABOUT_ENTRIES: usize = 5;
/// Longest recorded title kept in a conversation line, char-safe (rule R13).
const ABOUT_TITLE_CAP: usize = 120;
/// The key prefix every about-record lives under.
pub(super) const KV_PREFIX: &str = "answer_about:";
/// The most about-records kept: turns are append-only, so records
/// for turns outside the conversation window would pile up forever. Turn ids are
/// UUIDv7 — the keys' lexicographic order is chronological — and the readable window
/// (at most twelve turns per channel) is far below this cap, so keeping the newest
/// records never drops one a later question can still read.
pub(super) const MAX_ABOUT_RECORDS: usize = 100;

/// The key under which a turn's "about" entries live.
pub(super) fn kv_key(turn_id: &TurnId) -> String {
    format!("{KV_PREFIX}{turn_id}")
}

/// Deletes the oldest about-records beyond [`MAX_ABOUT_RECORDS`]:
/// they belong to turns that have left the conversation window and are never read
/// again. A failed read or delete is logged, never fatal to the answer.
pub(super) async fn prune(deps: &Deps) {
    let Ok(keys) = deps.store.kv_keys(KV_PREFIX).await else {
        return;
    };
    let stale = keys.len().saturating_sub(MAX_ABOUT_RECORDS);
    for key in keys.iter().take(stale) {
        if let Err(e) = deps.store.kv_delete(key).await {
            tracing::warn!(key = %key, error = %e, "could not prune an old about-record");
        }
    }
}

/// Records the items an answer was about: the `about` numbers become
/// titles and links under the turn's key, rendered into later conversations. A failed
/// read or write is logged, never fatal to the answer.
pub(super) async fn record_about(
    ctx: &AnswerContext,
    deps: &Deps,
    turn_id: &TurnId,
    about: &[usize],
) {
    let ids: Vec<_> = about
        .iter()
        .take(MAX_ABOUT_ENTRIES)
        .filter_map(|number| ctx.items.get(number.checked_sub(1)?).map(|item| item.id))
        .collect();
    if ids.is_empty() {
        return;
    }
    match deps.store.items_by_id(&ids).await {
        Ok(items) => {
            let entries: Vec<serde_json::Value> = items
                .iter()
                .map(|item| json!({"title": item.title, "url": item.url}))
                .collect();
            let key = kv_key(turn_id);
            if let Err(e) = deps
                .store
                .kv_set(&key, &serde_json::Value::Array(entries))
                .await
            {
                tracing::warn!(error = %e, "could not record what the answer was about");
            } else {
                // Records for turns outside the conversation window
                // are never read again — prune the oldest ones so the key space stays
                // bounded.
                prune(deps).await;
            }
        }
        Err(e) => {
            tracing::warn!(error = %e, "could not read the items an answer was about");
        }
    }
}

/// One recent-conversation line: the turn itself, plus " [about: …]" when the turn
/// recorded what it was about. The records are read once for all turns
/// (`kv_get_many` in [`recent_turns`](super::context::recent_turns)); a turn whose
/// record is missing, or whose read failed, keeps the plain line.
pub(super) fn turn_line(turn: &Turn, about: Option<&serde_json::Value>) -> String {
    let mut line = crate::context::turns::turn_line(turn);
    if turn.speaker != Speaker::Bayun {
        return line;
    }
    let Some(value) = about else {
        return line;
    };
    if let Some(suffix) = about_suffix(value) {
        line.push_str(&suffix);
    }
    line
}

/// The " [about: …]" suffix for recorded entries: each as `"title" (url)` or `"title"`,
/// capped and bounded (rule R13). `None` when no entry carries a title.
fn about_suffix(value: &serde_json::Value) -> Option<String> {
    let entries = value.as_array()?;
    let mut parts: Vec<String> = Vec::new();
    for entry in entries.iter().take(MAX_ABOUT_ENTRIES) {
        let Some(title) = entry.get("title").and_then(serde_json::Value::as_str) else {
            continue;
        };
        let title: String = title.chars().take(ABOUT_TITLE_CAP).collect();
        match entry.get("url").and_then(serde_json::Value::as_str) {
            Some(url) => parts.push(format!("\"{title}\" ({url})")),
            None => parts.push(format!("\"{title}\"")),
        }
    }
    if parts.is_empty() {
        return None;
    }
    Some(format!(" [about: {}]", parts.join(", ")))
}
