//! The Claude.ai export source: `conversations.json` — an array of conversations, each
//! `{ uuid, name, created_at, updated_at, chat_messages: [...] }`, linear. The array is
//! streamed one conversation at a time ([`chat::stream_array`]), never held whole; only
//! `human` messages become records. Assistant replies are never stored.

use std::path::Path;

use serde::Deserialize;

use crate::sources::chat::{self, ChatError, ChatRecord, CountSink, Summary};

/// One conversation of a Claude export, as it sits in the JSON.
#[derive(Deserialize)]
struct Conversation {
    /// Required: a conversation without it is a wrong shape and is skipped.
    uuid: String,
    #[serde(default)]
    name: Option<String>,
    /// RFC 3339; may be absent.
    #[serde(default)]
    created_at: Option<String>,
    #[serde(default)]
    updated_at: Option<String>,
    #[serde(default)]
    chat_messages: Vec<ChatMessage>,
}

/// One message of a conversation.
#[derive(Deserialize)]
struct ChatMessage {
    uuid: String,
    /// `"human"` or `"assistant"`.
    sender: String,
    /// RFC 3339; may be absent.
    #[serde(default)]
    created_at: Option<String>,
    #[serde(default)]
    text: Option<String>,
    /// Content blocks; the `text` ones carry the message text.
    #[serde(default)]
    content: Option<Vec<Block>>,
}

/// One content block of a message.
#[derive(Deserialize)]
struct Block {
    #[serde(rename = "type")]
    kind: String,
    #[serde(default)]
    text: Option<String>,
}

/// Reads one export file: every conversation's `human` messages become records through
/// `sink`, one conversation at a time. A wrong-shaped conversation is skipped and
/// counted, a syntax error aborts the file ([`ChatError::BadJson`]), records already
/// pushed stay.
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

/// One conversation's records, in message order. A message without a usable time after
/// every fallback is skipped and counted.
fn conversation_records<S>(
    conversation: &Conversation,
    sink: &mut CountSink<S>,
    summary: &mut Summary,
) -> Result<(), ChatError>
where
    S: FnMut(ChatRecord) -> Result<(), ChatError>,
{
    for message in &conversation.chat_messages {
        if message.sender != "human" {
            continue; // assistant replies are the other model's words
        }
        let text = message_text(message);
        if text.is_empty() {
            continue; // empty texts are skipped
        }
        // The message time, else the conversation's `updated_at`, else `created_at`;
        // nothing usable skips the message and counts it.
        let Some(at) = message
            .created_at
            .as_deref()
            .and_then(chat::timestamp_to_at)
            .or_else(|| {
                conversation
                    .updated_at
                    .as_deref()
                    .and_then(chat::timestamp_to_at)
            })
            .or_else(|| {
                conversation
                    .created_at
                    .as_deref()
                    .and_then(chat::timestamp_to_at)
            })
        else {
            summary.skipped_no_time += 1;
            continue;
        };
        let raw_key = format!("claude:{}:{}", conversation.uuid, message.uuid);
        sink.push(chat::record(
            &raw_key,
            conversation.name.as_deref(),
            "claude.ai",
            &text,
            &at,
            "claude",
            &conversation.uuid,
        ))?;
    }
    Ok(())
}

/// The message text: its `text`, else — when `text` is absent or empty — its `text`
/// blocks joined with newlines.
fn message_text(message: &ChatMessage) -> String {
    let text = message.text.as_deref().unwrap_or_default();
    if !text.is_empty() {
        return text.to_string();
    }
    message
        .content
        .iter()
        .flatten()
        .filter(|block| block.kind == "text")
        .filter_map(|block| block.text.as_deref())
        .collect::<Vec<_>>()
        .join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    use crate::sources::chat::collect;

    /// One conversation with `messages`; `created_at`/`updated_at` fixed.
    fn conversation(uuid: &str, name: Value, messages: Value) -> Value {
        json!({
            "uuid": uuid,
            "name": name,
            "created_at": "2024-01-15T10:00:00Z",
            "updated_at": "2024-01-16T10:00:00Z",
            "chat_messages": messages,
        })
    }

    fn human(
        uuid: &str,
        created_at: Option<&str>,
        text: Option<&str>,
        content: Option<Value>,
    ) -> Value {
        json!({
            "uuid": uuid,
            "sender": "human",
            "created_at": created_at,
            "text": text,
            "content": content,
        })
    }

    #[test]
    fn text_and_content_blocks_both_read_and_only_human_messages_emit() {
        let dir = tempfile::tempdir().expect("dir");
        let path = dir.path().join("conversations.json");
        let fixture = json!([conversation(
            "conv-1",
            json!("Plan the trip"),
            json!([
                human("m1", Some("2024-01-15T10:30:00Z"), Some("plain question"), None),
                human(
                    "m2",
                    Some("2024-01-15T11:00:00Z"),
                    None,
                    Some(json!([
                        { "type": "text", "text": "a" },
                        { "type": "image", "source": "fake" },
                        { "type": "text", "text": "b" },
                    ])),
                ),
                { "uuid": "m3", "sender": "assistant", "created_at": "2024-01-15T10:31:00Z", "text": "the reply" },
                human("m4", Some("2024-01-15T12:00:00Z"), Some(""), None), // empty: skipped
            ]),
        )]);
        std::fs::write(
            &path,
            serde_json::to_vec_pretty(&fixture).expect("serialize"),
        )
        .expect("write");
        let (summary, records) = collect!(&path);
        assert_eq!(records.len(), 2);
        assert_eq!(records[0].key, "claude:conv-1:m1");
        assert_eq!(records[0].text, "plain question");
        assert_eq!(records[0].title.as_deref(), Some("Plan the trip"));
        assert_eq!(records[0].location, "claude.ai");
        assert_eq!(records[0].at, "2024-01-15T10:30:00Z");
        assert_eq!(
            records[0].meta,
            json!({ "source": "claude", "conversation": "conv-1" })
        );
        assert_eq!(records[1].key, "claude:conv-1:m2");
        assert_eq!(records[1].text, "a\nb");
        assert_eq!(summary.units, 1);
        assert_eq!(summary.records, 2);
    }

    #[test]
    fn two_hundred_conversations_are_processed_one_at_a_time() {
        let dir = tempfile::tempdir().expect("dir");
        let path = dir.path().join("conversations.json");
        let conversations: Vec<Value> = (0..200)
            .map(|index| {
                conversation(
                    &format!("conv-{index}"),
                    json!(null),
                    json!([
                        human(
                            &format!("m{index}a"),
                            Some("2024-01-15T10:00:00Z"),
                            Some("a"),
                            None
                        ),
                        human(
                            &format!("m{index}b"),
                            Some("2024-01-15T10:01:00Z"),
                            Some("b"),
                            None
                        ),
                    ]),
                )
            })
            .collect();
        std::fs::write(
            &path,
            serde_json::to_vec(&conversations).expect("serialize"),
        )
        .expect("write");
        let (summary, records) = collect!(&path);
        assert_eq!(records.len(), 400);
        assert_eq!(summary.units, 200);
        assert_eq!(summary.skipped, 0);
    }

    #[test]
    fn a_sink_error_after_the_first_conversation_still_yields_its_records() {
        let dir = tempfile::tempdir().expect("dir");
        let path = dir.path().join("conversations.json");
        let fixture = json!([
            conversation(
                "conv-a",
                json!("first"),
                json!([
                    human("m1", Some("2024-01-15T10:00:00Z"), Some("one"), None),
                    human("m2", Some("2024-01-15T10:01:00Z"), Some("two"), None),
                ]),
            ),
            conversation(
                "conv-b",
                json!("second"),
                json!([human(
                    "m3",
                    Some("2024-01-15T10:02:00Z"),
                    Some("three"),
                    None
                )]),
            ),
            // conv-c: when the visitor breaks inside conv-b, `end_seq` fails on this
            // remaining element — the sink's error must still win.
            conversation(
                "conv-c",
                json!("third"),
                json!([human(
                    "m4",
                    Some("2024-01-15T10:03:00Z"),
                    Some("four"),
                    None
                )]),
            ),
        ]);
        std::fs::write(
            &path,
            serde_json::to_vec_pretty(&fixture).expect("serialize"),
        )
        .expect("write");
        // The sink stops at the third record — the second conversation's first message,
        // in a conversation that is not the last one: the reader must return the
        // sink's error (not a JSON one), and the first conversation's records must
        // already be through the sink.
        let mut records = Vec::new();
        let err = read_file(&path, |record| {
            if records.len() == 2 {
                return Err(ChatError::Io {
                    path: Path::new("stop").to_path_buf(),
                    source: std::io::Error::other("sink stop"),
                });
            }
            records.push(record);
            Ok(())
        })
        .expect_err("the sink stops the read");
        assert!(
            err.to_string().contains("sink stop"),
            "the sink's error must come back, not a JSON one: {err}"
        );
        let keys: Vec<&str> = records.iter().map(|record| record.key.as_str()).collect();
        assert_eq!(keys, ["claude:conv-a:m1", "claude:conv-a:m2"]);
    }

    #[test]
    fn null_times_fall_back_and_wrong_shapes_are_skipped() {
        let dir = tempfile::tempdir().expect("dir");
        let path = dir.path().join("conversations.json");
        let fixture = json!([
            conversation("conv-1", json!(null), json!([
                human("m1", None, Some("x"), None), // -> updated_at
            ])),
            conversation("conv-2", json!(null), json!([
                { "uuid": "m2", "sender": "human", "created_at": "not a time", "text": "y" },
            ])),
            { "name": "no uuid at all" }, // wrong shape: skipped and counted
        ]);
        std::fs::write(
            &path,
            serde_json::to_vec_pretty(&fixture).expect("serialize"),
        )
        .expect("write");
        let (summary, records) = collect!(&path);
        // conv-1's message falls back to updated_at; conv-2's unparseable time falls
        // through both conversation times (both fixed above, so it lands on updated_at).
        assert_eq!(records.len(), 2);
        assert_eq!(records[0].at, "2024-01-16T10:00:00Z");
        assert_eq!(records[1].at, "2024-01-16T10:00:00Z");
        assert_eq!(summary.skipped, 1);
        assert_eq!(
            summary.units, 2,
            "the shape-skipped conversation was never parsed"
        );
    }

    #[test]
    fn an_empty_text_falls_back_to_the_content_blocks() {
        let dir = tempfile::tempdir().expect("dir");
        let path = dir.path().join("conversations.json");
        // The message carries an empty `text` and text blocks in `content`: the
        // blocks are the text.
        let fixture = json!([conversation(
            "conv-1",
            json!("blocks"),
            json!([human(
                "m1",
                Some("2024-01-15T10:00:00Z"),
                Some(""),
                Some(json!([
                    { "type": "text", "text": "from blocks" },
                ])),
            )]),
        )]);
        std::fs::write(
            &path,
            serde_json::to_vec_pretty(&fixture).expect("serialize"),
        )
        .expect("write");
        let (summary, records) = collect!(&path);
        assert_eq!(records.len(), 1);
        assert_eq!(records[0].text, "from blocks");
        assert_eq!(summary.records, 1);
    }
}
