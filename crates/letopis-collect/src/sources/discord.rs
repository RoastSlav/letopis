//! The Discord data package source: `messages/index.json` names the channels, one
//! folder per channel (`c<id>/`) holds `channel.json` and `messages.json` (older
//! packages carry `messages.csv` with the same columns). Only the user's own messages
//! are in the package; every message with contents becomes a record.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::Deserialize;

use crate::sources::chat::{self, ChatError, ChatRecord, CountSink, Summary, timestamp_to_at};

/// One message row: the `messages.json` fields, and the columns of an old CSV.
#[derive(Deserialize)]
struct MessageRow {
    /// A string, or a number as its decimal text — real packages may carry numeric IDs.
    #[serde(rename = "ID")]
    id: MessageId,
    #[serde(rename = "Timestamp")]
    timestamp: String,
    #[serde(rename = "Contents")]
    contents: String,
}

/// A message ID: a string, or a whole number as its decimal text. Anything else is a
/// wrong shape and the row is skipped.
struct MessageId(String);

impl MessageId {
    /// The ID as text.
    fn as_str(&self) -> &str {
        &self.0
    }
}

impl<'de> Deserialize<'de> for MessageId {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let value = serde_json::Value::deserialize(deserializer)?;
        match value {
            serde_json::Value::String(text) => Ok(MessageId(text)),
            serde_json::Value::Number(number) => number
                .as_u64()
                .map(|id| MessageId(id.to_string()))
                .or_else(|| number.as_i64().map(|id| MessageId(id.to_string())))
                .ok_or_else(|| serde::de::Error::custom("ID must be a whole number")),
            _ => Err(serde::de::Error::custom("ID must be a string or a number")),
        }
    }
}

/// The parts of `channel.json` the reader needs.
#[derive(Deserialize)]
struct ChannelJson {
    #[serde(default)]
    id: Option<String>,
    #[serde(default)]
    name: Option<String>,
}

/// Reads one package's `messages/` folder (or the package folder holding `index.json`
/// directly): every channel folder's messages become records through `sink`, folders in
/// name order. A folder without a usable channel id is skipped and counted; a message
/// without a usable time is skipped and counted; empty contents are skipped.
///
/// # Errors
///
/// [`ChatError::Io`] when the base folder cannot be read, [`ChatError::BadJson`] when a
/// `messages.json` is not valid JSON.
pub fn read_dir<S>(base: &Path, sink: S) -> Result<Summary, ChatError>
where
    S: FnMut(ChatRecord) -> Result<(), ChatError>,
{
    let mut summary = Summary::default();
    let mut counter = CountSink::new(sink);
    let names = channel_names(base);
    let mut folders = channel_folders(base)?;
    folders.sort();
    for path in folders {
        let Some(channel_id) = channel_id(&path) else {
            summary.skipped += 1;
            continue;
        };
        summary.units += 1;
        let title = names
            .get(&channel_id)
            .cloned()
            .or_else(|| channel_json(&path).and_then(|json| json.name))
            .unwrap_or_else(|| format!("DM {channel_id}"));
        read_channel(&path, &channel_id, &title, &mut counter, &mut summary)?;
    }
    summary.records = counter.records();
    Ok(summary)
}

/// The channel folders of `base`: directories that hold a `channel.json` or a messages
/// file.
fn channel_folders(base: &Path) -> Result<Vec<PathBuf>, ChatError> {
    let entries = std::fs::read_dir(base).map_err(|source| ChatError::Io {
        path: base.to_path_buf(),
        source,
    })?;
    let mut folders = Vec::new();
    for entry in entries.filter_map(Result::ok) {
        if !entry.file_type().is_ok_and(|kind| kind.is_dir()) {
            continue;
        }
        let path = entry.path();
        let has_messages =
            path.join("messages.json").is_file() || path.join("messages.csv").is_file();
        if path.join("channel.json").is_file() || has_messages {
            folders.push(path);
        }
    }
    Ok(folders)
}

/// The channel id -> name map of `index.json`; absent or malformed is empty.
fn channel_names(base: &Path) -> BTreeMap<String, String> {
    std::fs::read(base.join("index.json"))
        .ok()
        .and_then(|bytes| serde_json::from_slice::<BTreeMap<String, String>>(&bytes).ok())
        .unwrap_or_default()
}

/// The folder's `channel.json`, when present and parseable.
fn channel_json(path: &Path) -> Option<ChannelJson> {
    let bytes = std::fs::read(path.join("channel.json")).ok()?;
    serde_json::from_slice::<ChannelJson>(&bytes).ok()
}

/// The folder's channel id: the `c<digits>` folder name, else `channel.json`'s `id`.
fn channel_id(path: &Path) -> Option<String> {
    let name = path.file_name().and_then(|name| name.to_str())?;
    let rest = name.strip_prefix('c')?;
    if !rest.is_empty() && rest.bytes().all(|byte| byte.is_ascii_digit()) {
        return Some(rest.to_string());
    }
    channel_json(path).and_then(|json| json.id)
}

/// One channel folder's messages: `messages.json`, else an old `messages.csv`.
fn read_channel<S>(
    path: &Path,
    channel_id: &str,
    title: &str,
    counter: &mut CountSink<S>,
    summary: &mut Summary,
) -> Result<(), ChatError>
where
    S: FnMut(ChatRecord) -> Result<(), ChatError>,
{
    let json_path = path.join("messages.json");
    if json_path.is_file() {
        let bytes = std::fs::read(&json_path).map_err(|source| ChatError::Io {
            path: json_path.clone(),
            source,
        })?;
        let values: Vec<serde_json::Value> =
            serde_json::from_slice(&bytes).map_err(|error| ChatError::BadJson {
                path: json_path,
                message: error.to_string(),
            })?;
        for value in values {
            match serde_json::from_value::<MessageRow>(value) {
                Ok(row) => push_row(&row, channel_id, title, counter, summary)?,
                // A wrong-shaped row is skipped and counted on its own, not as a
                // skipped unit.
                Err(_) => summary.skipped_rows += 1,
            }
        }
        return Ok(());
    }
    let csv_path = path.join("messages.csv");
    if csv_path.is_file() {
        let text = std::fs::read_to_string(&csv_path).map_err(|source| ChatError::Io {
            path: csv_path,
            source,
        })?;
        let mut first = true;
        for fields in parse_csv(&text) {
            if first {
                first = false;
                if fields.first().is_some_and(|field| field.trim() == "ID") {
                    continue; // the header row
                }
            }
            if fields.len() < 3 {
                summary.skipped_rows += 1; // a line too short for the three columns
                continue;
            }
            let row = MessageRow {
                id: MessageId(fields[0].clone()),
                timestamp: fields[1].clone(),
                contents: fields[2].clone(),
            };
            push_row(&row, channel_id, title, counter, summary)?;
        }
    }
    Ok(())
}

/// One message row: empty contents are skipped, a time that parses neither as RFC 3339
/// nor as a naive UTC time is skipped and counted.
fn push_row<S>(
    row: &MessageRow,
    channel_id: &str,
    title: &str,
    counter: &mut CountSink<S>,
    summary: &mut Summary,
) -> Result<(), ChatError>
where
    S: FnMut(ChatRecord) -> Result<(), ChatError>,
{
    if row.contents.is_empty() {
        return Ok(());
    }
    let Some(at) = timestamp_to_at(&row.timestamp) else {
        summary.skipped_no_time += 1;
        return Ok(());
    };
    let raw_key = format!("discord:{channel_id}:{}", row.id.as_str());
    counter.push(chat::record(
        &raw_key,
        Some(title),
        "discord",
        &row.contents,
        &at,
        "discord",
        channel_id,
    ))?;
    Ok(())
}

/// Parses CSV text into records of fields: a quoted field keeps embedded commas,
/// newlines and carriage returns, `""` inside a quoted field is one quote; quotes only
/// open a field at its start. A leading UTF-8 BOM is stripped, so header detection
/// sees the first header cell. An unterminated quote ends the file's last field.
fn parse_csv(text: &str) -> Vec<Vec<String>> {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let mut records = Vec::new();
    let mut fields = Vec::new();
    let mut field = String::new();
    let mut quoted = false;
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '"' if quoted => {
                if chars.peek() == Some(&'"') {
                    chars.next();
                    field.push('"');
                } else {
                    quoted = false;
                }
            }
            '"' if !quoted && field.is_empty() => quoted = true,
            ',' if !quoted => fields.push(std::mem::take(&mut field)),
            '\n' if !quoted => {
                fields.push(std::mem::take(&mut field));
                records.push(std::mem::take(&mut fields));
            }
            '\r' if !quoted => {} // CRLF outside a quote: the `\n` ends the record
            _ => field.push(c),
        }
    }
    if !fields.is_empty() || !field.is_empty() {
        fields.push(field);
        records.push(fields);
    }
    records
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// Reads `base` into the records and the summary.
    fn collect(base: &Path) -> (Summary, Vec<ChatRecord>) {
        let mut records = Vec::new();
        let summary = read_dir(base, |record| {
            records.push(record);
            Ok(())
        })
        .expect("read");
        (summary, records)
    }

    /// Writes one file under `base`, making the directories.
    fn write(base: &Path, rel: &str, text: &str) {
        let path = base.join(rel);
        std::fs::create_dir_all(path.parent().expect("a parent")).expect("dirs");
        std::fs::write(path, text).expect("write");
    }

    #[test]
    fn messages_json_and_an_old_csv_both_read() {
        let dir = tempfile::tempdir().expect("dir");
        let base = dir.path();
        write(base, "index.json", r#"{"111": "General chat"}"#);
        write(base, "c111/channel.json", r#"{"id": "111", "type": 2}"#);
        write(
            base,
            "c111/messages.json",
            &serde_json::to_string(&json!([
                { "ID": "m1", "Timestamp": "2023-01-15T10:30:45.000Z", "Contents": "hello, world", "Attachments": [] },
                { "ID": "m2", "Timestamp": "2023-01-15T10:31:00.000Z", "Contents": "", "Attachments": [] },
                { "ID": "m3", "Timestamp": "not a time", "Contents": "no time", "Attachments": [] },
                { "ID": 987654321, "Timestamp": "2023-01-15T10:32:00.000Z", "Contents": "numeric id", "Attachments": [] },
                { "ID": "m4", "Contents": "no timestamp at all" },
            ]))
            .expect("serialize"),
        );
        write(
            base,
            "c222/channel.json",
            r#"{"id": "222", "name": "Random"}"#,
        );
        write(
            base,
            "c222/messages.csv",
            "ID,Timestamp,Contents,Attachments\n1,\"2023-02-20 08:00:00\",\"line one, with comma\",[]\n2,\"2023-02-21 09:15:00\",\"line one\nline two\",[]\n9\n",
        );
        let (summary, records) = collect(base);
        // m1, the numeric-ID row and the two CSV rows; m2's empty contents and m3's
        // bad time are out.
        assert_eq!(records.len(), 4);
        assert_eq!(records[0].key, "discord:111:m1");
        assert_eq!(records[0].title.as_deref(), Some("General chat")); // from index.json
        assert_eq!(records[0].text, "hello, world");
        assert_eq!(
            records[0].at,
            timestamp_to_at("2023-01-15T10:30:45.000Z").expect("rfc 3339")
        );
        // The numeric ID becomes decimal text in the key.
        assert_eq!(records[1].key, "discord:111:987654321");
        assert_eq!(records[1].text, "numeric id");
        assert_eq!(records[2].key, "discord:222:1");
        assert_eq!(records[2].title.as_deref(), Some("Random")); // from channel.json
        assert_eq!(records[2].text, "line one, with comma");
        assert_eq!(
            records[2].at,
            timestamp_to_at("2023-02-20 08:00:00").expect("naive as utc")
        );
        assert_eq!(records[3].key, "discord:222:2");
        assert_eq!(records[3].text, "line one\nline two");
        assert_eq!(
            records[3].meta,
            json!({ "source": "discord", "conversation": "222" })
        );
        assert_eq!(summary.units, 2);
        assert_eq!(summary.records, 4);
        assert_eq!(summary.skipped_no_time, 1, "m3's time is usable nowhere");
        assert_eq!(
            summary.skipped_rows, 2,
            "the no-timestamp row and the short CSV line"
        );
        assert_eq!(summary.skipped, 0, "rows are not units");
    }

    #[test]
    fn a_channel_without_a_name_is_a_dm_and_an_idless_folder_is_skipped() {
        let dir = tempfile::tempdir().expect("dir");
        let base = dir.path();
        write(
            base,
            "c333/messages.json",
            r#"[{"ID": "m1", "Timestamp": "2023-01-15T10:30:45.000Z", "Contents": "hi"}]"#,
        );
        write(
            base,
            "notes/messages.json",
            r#"[{"ID": "m2", "Timestamp": "2023-01-15T10:30:45.000Z", "Contents": "no id here"}]"#,
        );
        let (summary, records) = collect(base);
        assert_eq!(records.len(), 1);
        assert_eq!(records[0].title.as_deref(), Some("DM 333"));
        assert_eq!(summary.units, 1);
        assert_eq!(
            summary.skipped, 1,
            "the id-less folder is skipped and counted"
        );
    }

    #[test]
    fn the_csv_parser_keeps_quoted_commas_newlines_and_doubled_quotes() {
        let records = parse_csv("a,\"b,c\"\n\"d\"\"e\"\n");
        assert_eq!(
            records,
            vec![
                vec!["a".to_string(), "b,c".to_string()],
                vec!["d\"e".to_string()],
            ]
        );
        // An unterminated quote ends the file's last field.
        assert_eq!(parse_csv("\"abc"), vec![vec!["abc".to_string()]]);
        // An empty file holds no records.
        assert!(parse_csv("").is_empty());
    }

    #[test]
    fn the_csv_parser_keeps_cr_inside_quotes_and_strips_the_bom() {
        let text = "\u{feff}ID,Timestamp,Contents,Attachments\n7,\"2023-03-01 10:00:00\",\"line\r\nbreak\",[]\n";
        let records = parse_csv(text);
        assert_eq!(records.len(), 2, "the header row and the one message row");
        assert_eq!(
            records[0][0], "ID",
            "the BOM is stripped before header detection"
        );
        assert_eq!(
            records[1][2], "line\r\nbreak",
            "a CR inside a quoted field is kept"
        );
    }
}
