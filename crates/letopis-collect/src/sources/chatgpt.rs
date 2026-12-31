//! The ChatGPT export source: `conversations.json` — a large export may be split into
//! `conversations-NNN.json`. The top-level array streams one conversation at a time
//! ([`chat::stream_array`]); the live thread is walked from `current_node` up to the
//! root (an edited-away branch never emits), and only `user` messages on it with
//! `text`/`multimodal_text` content become records. Assistant replies are never stored.

use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};

use serde::Deserialize;
use serde_json::Value;

use crate::sources::chat::{
    self, ChatError, ChatRecord, CountSink, Summary, join_string_parts, unix_secs_to_at,
};

/// One conversation of a ChatGPT export, as it sits in the JSON.
#[derive(Deserialize)]
struct Conversation {
    #[serde(default)]
    conversation_id: Option<String>,
    /// Older exports carry `id` instead of `conversation_id`; either names the thread.
    #[serde(default)]
    id: Option<String>,
    #[serde(default)]
    title: Option<String>,
    /// Unix seconds; may be absent.
    #[serde(default)]
    create_time: Option<f64>,
    #[serde(default)]
    update_time: Option<f64>,
    /// The node tree: node id -> node. Required — a conversation without it is a
    /// wrong shape and is skipped.
    mapping: BTreeMap<String, Node>,
    /// The live thread's tip; `null` (or absent) skips the conversation.
    #[serde(default)]
    current_node: Option<String>,
}

/// One node of the `mapping` tree.
#[derive(Deserialize)]
struct Node {
    #[serde(default)]
    parent: Option<String>,
    #[serde(default)]
    message: Option<Message>,
}

/// One message of a node.
#[derive(Deserialize)]
struct Message {
    #[serde(default)]
    author: Option<Author>,
    #[serde(default)]
    content: Option<Content>,
    /// Unix seconds; may be `null`.
    #[serde(default)]
    create_time: Option<f64>,
}

/// The message's author.
#[derive(Deserialize)]
struct Author {
    /// `user`, `assistant`, `system` or `tool`.
    role: String,
}

/// The message's content.
#[derive(Deserialize)]
struct Content {
    /// `text`, `multimodal_text`, `user_editable_context`, …; only the first two are
    /// owner text.
    #[serde(default)]
    content_type: Option<String>,
    /// Strings, or dicts for images — the dicts are skipped. `null` is empty.
    #[serde(default)]
    parts: Option<Vec<Value>>,
}

/// Reads one export file: every conversation's live-thread `user` messages become
/// records through `sink`. A wrong-shaped conversation is skipped and counted, a
/// syntax error aborts the file ([`ChatError::BadJson`]), records already pushed stay.
///
/// # Errors
///
/// As [`chat::stream_array`].
pub fn read_file<S>(path: &Path, sink: S) -> Result<Summary, ChatError>
where
    S: FnMut(ChatRecord) -> Result<(), ChatError>,
{
    chat::read_file(path, sink, conversation_records)
}

/// The export files of a directory: `conversations.json` and `conversations-NNN.json`,
/// sorted by name. An unreadable directory holds none.
pub fn export_files(dir: &Path) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut files: Vec<PathBuf> = entries
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| path.is_file() && is_export_name(path))
        .collect();
    files.sort();
    files
}

/// Whether a file name is an export file: `conversations` followed by anything, `.json`.
fn is_export_name(path: &Path) -> bool {
    path.file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| name.starts_with("conversations"))
        && path.extension().is_some_and(|ext| ext == "json")
}

/// One conversation's records: the live thread, oldest message first. A conversation
/// without an id or with a null `current_node` is skipped and counted.
fn conversation_records<S>(
    conversation: &Conversation,
    sink: &mut CountSink<S>,
    summary: &mut Summary,
) -> Result<(), ChatError>
where
    S: FnMut(ChatRecord) -> Result<(), ChatError>,
{
    let Some(conversation_id) = conversation
        .conversation_id
        .as_deref()
        .or(conversation.id.as_deref())
    else {
        summary.skipped += 1;
        return Ok(());
    };
    let Some(current_node) = conversation.current_node.as_deref() else {
        summary.skipped += 1;
        return Ok(());
    };
    for (node_id, node) in live_thread(conversation, current_node) {
        let Some(message) = node.message.as_ref() else {
            continue; // the root and structural nodes hold no message
        };
        if message
            .author
            .as_ref()
            .is_none_or(|author| author.role != "user")
        {
            continue; // assistant replies are the other model's words
        }
        let Some(content) = message.content.as_ref() else {
            continue;
        };
        let owner_text = content
            .content_type
            .as_deref()
            .is_some_and(|content_type| matches!(content_type, "text" | "multimodal_text"));
        if !owner_text {
            continue; // user_editable_context and friends are not owner text
        }
        let text = join_string_parts(content.parts.as_deref().unwrap_or(&[]));
        if text.is_empty() {
            continue; // empty texts are skipped
        }
        // The message time, else the conversation's `update_time`, else `create_time`;
        // nothing usable skips the message and counts it.
        let Some(at) = message
            .create_time
            .and_then(unix_secs_to_at)
            .or_else(|| conversation.update_time.and_then(unix_secs_to_at))
            .or_else(|| conversation.create_time.and_then(unix_secs_to_at))
        else {
            summary.skipped_no_time += 1;
            continue;
        };
        let raw_key = format!("chatgpt:{conversation_id}:{node_id}");
        sink.push(chat::record(
            &raw_key,
            conversation.title.as_deref(),
            "chatgpt",
            &text,
            &at,
            "chatgpt",
            conversation_id,
        ))?;
    }
    Ok(())
}

/// The live thread: `current_node` and its parents up to the root, oldest first. A
/// cycle stops the walk; a node missing from the mapping ends it.
fn live_thread<'a>(
    conversation: &'a Conversation,
    current_node: &'a str,
) -> Vec<(&'a str, &'a Node)> {
    let mut thread = Vec::new();
    let mut seen = HashSet::new();
    let mut current = Some(current_node);
    while let Some(node_id) = current {
        if !seen.insert(node_id) {
            break;
        }
        let Some(node) = conversation.mapping.get(node_id) else {
            break;
        };
        thread.push((node_id, node));
        current = node.parent.as_deref();
    }
    thread.reverse();
    thread
}

#[cfg(test)]
mod tests {
    use super::*;
    use jiff::Timestamp;
    use serde_json::json;

    use crate::sources::chat::collect;

    /// A user message node's content: `content_type` with `parts`.
    fn user_message(content_type: &str, parts: Value, create_time: Option<f64>) -> Value {
        json!({
            "author": { "role": "user" },
            "content": { "content_type": content_type, "parts": parts },
            "create_time": create_time,
        })
    }

    fn assistant_message() -> Value {
        json!({
            "author": { "role": "assistant" },
            "content": { "content_type": "text", "parts": ["the reply"] },
            "create_time": 1700000001.5,
        })
    }

    /// The fixture conversation: root -> n1 (user "one") -> n2 (assistant) ->
    /// n3 (user "three", the tip); n4 (user "edited away") hangs off n2, off the
    /// live thread.
    fn fixture_conversation() -> Value {
        json!({
            "conversation_id": "conv-1",
            "title": "Test thread",
            "create_time": 1700000000.0,
            "update_time": 1700000100.0,
            "current_node": "n3",
            "mapping": {
                "root": { "parent": null, "message": null },
                "n1": { "parent": "root", "message": user_message("text", json!(["one"]), Some(1700000001.0)) },
                "n2": { "parent": "n1", "message": assistant_message() },
                "n3": { "parent": "n2", "message": user_message("text", json!(["three"]), Some(1700000002.0)) },
                "n4": { "parent": "n2", "message": user_message("text", json!(["edited away"]), Some(1700000003.0)) },
            },
        })
    }

    fn write_json(dir: &Path, name: &str, value: &Value) -> PathBuf {
        let path = dir.join(name);
        std::fs::write(&path, serde_json::to_vec_pretty(value).expect("serialize")).expect("write");
        path
    }

    fn at(secs: i64) -> String {
        Timestamp::from_second(secs)
            .expect("valid timestamp")
            .to_string()
    }

    #[test]
    fn the_live_thread_follows_current_node_and_only_user_messages_emit() {
        let dir = tempfile::tempdir().expect("dir");
        let path = write_json(
            dir.path(),
            "conversations.json",
            &json!([fixture_conversation()]),
        );
        let (summary, records) = collect!(&path);
        // n1 and n3 are on the live thread; n4 (edited away) and the assistant's
        // reply are not. Oldest first.
        assert_eq!(records.len(), 2);
        assert_eq!(records[0].key, "chatgpt:conv-1:n1");
        assert_eq!(records[0].text, "one");
        assert_eq!(records[1].key, "chatgpt:conv-1:n3");
        assert_eq!(records[1].text, "three");
        assert_eq!(records[0].title.as_deref(), Some("Test thread"));
        assert_eq!(records[0].location, "chatgpt");
        assert_eq!(records[0].at, at(1700000001));
        assert_eq!(
            records[0].meta,
            json!({ "source": "chatgpt", "conversation": "conv-1" })
        );
        assert_eq!(summary.units, 1);
        assert_eq!(summary.records, 2);
        assert_eq!(summary.skipped, 0);
        assert_eq!(summary.skipped_no_time, 0);
    }

    #[test]
    fn string_parts_join_and_only_text_content_types_are_owner_text() {
        let dir = tempfile::tempdir().expect("dir");
        // One conversation: a multimodal_text message with a dict part between two
        // strings, a user_editable_context message, and an `id`-only conversation id.
        let conversation = json!({
            "id": "conv-2",
            "title": null,
            "current_node": "n1",
            "mapping": {
                "root": { "parent": null, "message": null },
                "n1": {
                    "parent": "root",
                    "message": user_message(
                        "multimodal_text",
                        json!(["a", { "image": "fake" }, "b"]),
                        Some(1700000001.0),
                    ),
                },
                "n2": {
                    "parent": "root",
                    "message": user_message(
                        "user_editable_context",
                        json!(["context"]),
                        Some(1700000002.0),
                    ),
                },
            },
        });
        let path = write_json(dir.path(), "conversations.json", &json!([conversation]));
        let (summary, records) = collect!(&path);
        assert_eq!(records.len(), 1, "only the text parts are owner text");
        assert_eq!(records[0].key, "chatgpt:conv-2:n1");
        assert_eq!(records[0].text, "a\nb");
        assert_eq!(records[0].title, None);
        assert_eq!(summary.units, 1);
    }

    #[test]
    fn a_null_create_time_falls_back_to_the_conversation_times() {
        let dir = tempfile::tempdir().expect("dir");
        let thread = |update: Option<f64>, create: Option<f64>| {
            json!({
                "conversation_id": "conv-3",
                "update_time": update,
                "create_time": create,
                "current_node": "n1",
                "mapping": {
                    "root": { "parent": null, "message": null },
                    "n1": { "parent": "root", "message": user_message("text", json!(["x"]), None) },
                },
            })
        };
        let path = write_json(
            dir.path(),
            "conversations.json",
            &json!([
                thread(Some(1700000100.0), Some(1700000000.0)), // -> update_time
                thread(None, Some(1700000000.0)),               // -> create_time
                thread(None, None),                             // -> skipped, counted
            ]),
        );
        let (summary, records) = collect!(&path);
        assert_eq!(records.len(), 2);
        assert_eq!(records[0].at, at(1700000100));
        assert_eq!(records[1].at, at(1700000000));
        assert_eq!(summary.skipped_no_time, 1);
        assert_eq!(summary.units, 3);
    }

    #[test]
    fn unknown_shapes_are_skipped_and_counted() {
        let dir = tempfile::tempdir().expect("dir");
        let path = write_json(
            dir.path(),
            "conversations.json",
            &json!([
                { "title": "no mapping at all" },                    // wrong shape
                { "conversation_id": "c", "mapping": {}, "current_node": null }, // null tip
                { "mapping": { "x": { "parent": null } }, "current_node": "x" }, // no id
                fixture_conversation(),                              // the one good one
            ]),
        );
        let (summary, records) = collect!(&path);
        assert_eq!(records.len(), 2);
        assert_eq!(
            summary.skipped, 3,
            "shape, null tip and missing id all count"
        );
        assert_eq!(summary.units, 3, "every parsed conversation counts as seen");
    }

    #[test]
    fn a_broken_thread_never_loops_and_a_missing_tip_yields_nothing() {
        let dir = tempfile::tempdir().expect("dir");
        // A parent cycle and a tip missing from the mapping: both stop, neither hangs.
        let cycle = json!({
            "conversation_id": "conv-4",
            "current_node": "n1",
            "mapping": {
                "n1": { "parent": "n2", "message": user_message("text", json!(["one"]), Some(1.0)) },
                "n2": { "parent": "n1", "message": null },
            },
        });
        let ghost = json!({
            "conversation_id": "conv-5",
            "current_node": "ghost",
            "mapping": { "root": { "parent": null } },
        });
        let path = write_json(dir.path(), "conversations.json", &json!([cycle, ghost]));
        let (summary, records) = collect!(&path);
        assert_eq!(records.len(), 1);
        assert_eq!(records[0].key, "chatgpt:conv-4:n1");
        assert_eq!(summary.skipped, 0);
    }

    #[test]
    fn split_files_are_both_read() {
        let dir = tempfile::tempdir().expect("dir");
        write_json(
            dir.path(),
            "conversations-000.json",
            &json!([fixture_conversation()]),
        );
        write_json(
            dir.path(),
            "conversations-001.json",
            &json!([json!({
                "conversation_id": "conv-6",
                "current_node": "n1",
                "mapping": {
                    "root": { "parent": null },
                    "n1": { "parent": "root", "message": user_message("text", json!(["six"]), Some(2.0)) },
                },
            })]),
        );
        write_json(dir.path(), "other.json", &json!([fixture_conversation()])); // not an export file
        let files = export_files(dir.path());
        assert_eq!(
            files
                .iter()
                .map(|path| path.file_name().unwrap())
                .collect::<Vec<_>>(),
            [
                std::ffi::OsStr::new("conversations-000.json"),
                std::ffi::OsStr::new("conversations-001.json"),
            ]
        );
        let mut keys = Vec::new();
        for file in &files {
            let (_, records) = collect!(file);
            keys.extend(records.iter().map(|record| record.key.clone()));
        }
        assert_eq!(
            keys,
            [
                "chatgpt:conv-1:n1",
                "chatgpt:conv-1:n3",
                "chatgpt:conv-6:n1"
            ]
        );
    }

    #[test]
    fn a_syntax_error_aborts_the_file_but_keeps_what_was_pushed() {
        let dir = tempfile::tempdir().expect("dir");
        let path = dir.path().join("conversations.json");
        // The good conversation first, then a syntax error inside the array: the
        // reader must stop with BadJson, and the records already pushed stay pushed.
        let conv_text = serde_json::to_string(&fixture_conversation()).expect("serialize");
        std::fs::write(&path, format!("[{conv_text}, {{\"broken\": ")).expect("write");
        let mut records = Vec::new();
        let err = read_file(&path, |record| {
            records.push(record);
            Ok(())
        })
        .expect_err("the syntax error aborts");
        assert!(
            matches!(err, ChatError::BadJson { .. }),
            "expected BadJson, got {err:?}"
        );
        assert_eq!(records.len(), 2, "the first conversation's records stay");
    }

    #[test]
    fn null_parts_are_empty_not_a_wrong_shape() {
        let dir = tempfile::tempdir().expect("dir");
        // A user message with `"parts": null`: empty text, skipped — but the
        // conversation itself is a known shape, not a skipped one.
        let conversation = json!({
            "conversation_id": "conv-7",
            "current_node": "n1",
            "mapping": {
                "root": { "parent": null },
                "n1": { "parent": "root", "message": {
                    "author": { "role": "user" },
                    "content": { "content_type": "text", "parts": null },
                    "create_time": 1700000001.0,
                } },
            },
        });
        let path = write_json(dir.path(), "conversations.json", &json!([conversation]));
        let (summary, records) = collect!(&path);
        assert!(records.is_empty());
        assert_eq!(summary.skipped, 0, "null parts are not a wrong shape");
        assert_eq!(summary.units, 1);
    }
}
