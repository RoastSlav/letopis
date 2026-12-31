//! `import`: the dry run prints the counts and sends nothing (no token needed), the
//! real run uploads the chat records through the X3 client, a zip path is refused with
//! the unzip message, and a JSON syntax error aborts after the records already sent.
//! The fixture builders live here — `#[cfg(test)]` items are not reachable from the lib.

// Test code: a failed setup or assertion panicking is the point, matching the
// workspace's other integration tests.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::path::Path;
use std::time::Duration;

use letopis_collect::{
    cli::ExportSource,
    config, import,
    sources::chat,
    upload::{self, UploadOutcome},
};
use serde_json::{Value, json};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

/// A config for `server`, or for an unreachable hub when `server` is `None`; the token
/// file is written only when `token` — the dry run must never need it.
fn fixture_config(server: Option<&MockServer>, home: &Path, token: bool) -> config::CollectConfig {
    let hub = match server {
        Some(server) => server.uri(),
        None => "https://letopis.lan".to_string(),
    };
    if token {
        std::fs::write(home.join("collect.token"), "import-test-token\n").expect("write token");
    }
    let text = format!("hub = \"{hub}\"\ntoken = \"file:~/collect.token\"\n");
    config::from_str(&text, home).expect("fixture config")
}

/// A Claude export directory: one conversation, two human messages. The export is an
/// array of conversations.
fn claude_fixture(dir: &Path) {
    let conversation = json!({
        "uuid": "conv-1",
        "name": "Plan the trip",
        "created_at": "2024-01-15T10:00:00Z",
        "chat_messages": [
            { "uuid": "m1", "sender": "human", "created_at": "2024-01-15T10:30:00Z", "text": "plain question" },
            { "uuid": "m2", "sender": "human", "created_at": "2024-01-15T10:31:00Z",
              "content": [{ "type": "text", "text": "block text" }] },
        ],
    });
    std::fs::write(
        dir.join("conversations.json"),
        serde_json::to_vec_pretty(&json!([conversation])).expect("serialize"),
    )
    .expect("write conversations.json");
}

/// One ChatGPT conversation with a single user message `text`, conversation id `id`.
fn chatgpt_conversation_with(id: &str, text: &str) -> Value {
    json!({
        "conversation_id": id,
        "title": "Test thread",
        "create_time": 1700000000.0,
        "current_node": "n1",
        "mapping": {
            "root": { "parent": null },
            "n1": { "parent": "root", "message": {
                "author": { "role": "user" },
                "content": { "content_type": "text", "parts": [text] },
                "create_time": 1700000001.0,
            } },
        },
    })
}

/// One ChatGPT conversation with a single user message on its live thread, keyed
/// `conv-{index}`.
fn chatgpt_conversation(index: usize) -> Value {
    chatgpt_conversation_with(&format!("conv-{index}"), "hello")
}

#[tokio::test]
async fn claude_dry_run_prints_counts_and_sends_nothing() {
    let home = tempfile::tempdir().expect("home");
    let export = tempfile::tempdir().expect("export");
    claude_fixture(export.path());
    // No server, no token file: the dry run must neither connect nor read a token.
    let config = fixture_config(None, home.path(), false);
    let report = import::import(
        &config,
        ExportSource::Claude,
        export.path(),
        &[Duration::ZERO],
        true,
    )
    .await
    .expect("dry run");
    assert!(report.dry_run);
    assert_eq!(report.summary.records, 2);
    assert_eq!(report.outcome, UploadOutcome::default(), "nothing was sent");
    let lines = letopis_collect::output::import_dry_run_lines("claude", &report.summary);
    assert!(
        lines
            .iter()
            .any(|line| line == "claude: 2 records to send, 0 skipped"),
        "{lines:?}"
    );
    // The token file was never read or created.
    assert!(!home.path().join("collect.token").exists());
}

#[tokio::test]
async fn import_uploads_chat_records_through_the_x3_client() {
    letopis_collect::tls::ring_provider();
    let home = tempfile::tempdir().expect("home");
    let export = tempfile::tempdir().expect("export");
    claude_fixture(export.path());
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/collect"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_string(r#"{"inserted": 2, "updated": 0, "unchanged": 0}"#),
        )
        .mount(&server)
        .await;
    let config = fixture_config(Some(&server), home.path(), true);
    let result = import::import(
        &config,
        ExportSource::Claude,
        export.path(),
        &[Duration::ZERO],
        false,
    )
    .await;
    // The requests are taken and the server dropped before the result's own
    // unwrap and the asserts can panic.
    let requests = server.received_requests().await.expect("requests");
    drop(server);
    let report = result.expect("import");
    assert_eq!(report.outcome.records, 2);
    assert_eq!(report.outcome.inserted, 2);
    assert_eq!(requests.len(), 1);
    let body: Value = serde_json::from_slice(&requests[0].body).expect("body is JSON");
    let record = &body["records"][0];
    assert_eq!(record["kind"], "chat");
    assert_eq!(record["key"], "claude:conv-1:m1");
    assert_eq!(record["title"], "Plan the trip");
    assert_eq!(record["location"], "claude.ai");
    assert_eq!(record["text"], "plain question");
    assert_eq!(record["meta"]["source"], "claude");
    assert_eq!(record["meta"]["conversation"], "conv-1");
    assert!(
        record["at"]
            .as_str()
            .is_some_and(|at| at.parse::<jiff::Timestamp>().is_ok()),
        "at must be RFC 3339: {record}"
    );
    // The second record is the content-block message.
    let second = &body["records"][1];
    assert_eq!(second["key"], "claude:conv-1:m2");
    assert_eq!(second["text"], "block text");
}

#[tokio::test]
async fn a_zip_path_is_refused_with_the_unzip_message() {
    let home = tempfile::tempdir().expect("home");
    let export = tempfile::tempdir().expect("export");
    let zip = export.path().join("export.zip");
    std::fs::write(&zip, "not really a zip").expect("write zip");
    let config = fixture_config(None, home.path(), false);
    let err = import::import(&config, ExportSource::Claude, &zip, &[Duration::ZERO], true)
        .await
        .expect_err("a zip is refused");
    assert!(matches!(err, import::ImportError::Zip { .. }), "{err:?}");
    assert!(err.to_string().contains("unzip it first"), "{err}");
    // Nothing was sent before the refusal: no "sent before it" words.
    assert!(!err.to_string().contains("sent before it"), "{err}");
}

#[tokio::test]
async fn an_error_before_anything_was_sent_stays_unwrapped() {
    letopis_collect::tls::ring_provider();
    let home = tempfile::tempdir().expect("home");
    let export = tempfile::tempdir().expect("export");
    // Broken before the first record: the reader fails with nothing sent, so the
    // error stays unwrapped — no "sent before it" words.
    std::fs::write(export.path().join("conversations.json"), "[{\"broken\": ").expect("write");
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/collect"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_string(r#"{"inserted": 0, "updated": 0, "unchanged": 0}"#),
        )
        .mount(&server)
        .await;
    let config = fixture_config(Some(&server), home.path(), true);
    let result = import::import(
        &config,
        ExportSource::Chatgpt,
        export.path(),
        &[Duration::ZERO],
        false,
    )
    .await;
    // The requests are taken and the server dropped before the result's own
    // unwrap and the asserts can panic.
    let requests = server.received_requests().await.expect("requests");
    drop(server);
    let err = result.expect_err("the syntax error aborts");
    assert!(
        matches!(
            err,
            import::ImportError::Chat(chat::ChatError::BadJson { .. })
        ),
        "{err:?}"
    );
    assert!(!err.to_string().contains("sent before it"), "{err}");
    assert!(requests.is_empty(), "nothing was sent");
}

#[tokio::test]
async fn a_refused_upload_with_nothing_sent_stays_unwrapped() {
    letopis_collect::tls::ring_provider();
    let home = tempfile::tempdir().expect("home");
    let export = tempfile::tempdir().expect("export");
    // A small good file against a hub that answers 401: the first flush fails, so
    // nothing was sent and the upload error stays unwrapped.
    claude_fixture(export.path());
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/collect"))
        .respond_with(ResponseTemplate::new(401))
        .mount(&server)
        .await;
    let config = fixture_config(Some(&server), home.path(), true);
    let result = import::import(
        &config,
        ExportSource::Claude,
        export.path(),
        &[Duration::ZERO],
        false,
    )
    .await;
    // The server is dropped before the result's own unwrap can panic.
    drop(server);
    let err = result.expect_err("the 401 stops the run");
    assert!(
        matches!(
            err,
            import::ImportError::Upload(upload::UploadError::TokenRejected)
        ),
        "{err:?}"
    );
    assert!(!err.to_string().contains("sent before it"), "{err}");
}

#[tokio::test]
async fn a_syntax_error_after_more_than_one_batch_sends_every_chunk() {
    letopis_collect::tls::ring_provider();
    let home = tempfile::tempdir().expect("home");
    let export = tempfile::tempdir().expect("export");
    // 600 ChatGPT conversations with one user message each: the first 500 records fill
    // one batch, then the array breaks mid-file.
    let conversations: Vec<Value> = (0..600)
        .map(|index| {
            json!({
                "conversation_id": format!("conv-{index}"),
                "current_node": "n1",
                "mapping": {
                    "root": { "parent": null },
                    "n1": { "parent": "root", "message": {
                        "author": { "role": "user" },
                        "content": { "content_type": "text", "parts": [format!("text {index}")] },
                        "create_time": 1700000001.0,
                    } },
                },
            })
        })
        .collect();
    let mut text = serde_json::to_string(&conversations).expect("serialize");
    text.truncate(text.len() - 1); // drop the closing `]`
    text.push_str(", {\"broken\": ");
    std::fs::write(export.path().join("conversations.json"), text).expect("write");
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/collect"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_string(r#"{"inserted": 500, "updated": 0, "unchanged": 0}"#),
        )
        .mount(&server)
        .await;
    let config = fixture_config(Some(&server), home.path(), true);
    let result = import::import(
        &config,
        ExportSource::Chatgpt,
        export.path(),
        &[Duration::ZERO],
        false,
    )
    .await;
    // The requests are taken and the server dropped before the result's own
    // unwrap and the asserts can panic.
    let requests = server.received_requests().await.expect("requests");
    drop(server);
    let err = result.expect_err("the syntax error aborts");
    let import::ImportError::Partial { sent, source } = &err else {
        panic!("the error names the records sent before it: {err:?}");
    };
    assert_eq!(*sent, 600);
    assert!(
        matches!(
            source.as_ref(),
            import::ImportError::Chat(chat::ChatError::BadJson { .. })
        ),
        "{source:?}"
    );
    assert!(err.to_string().contains("600 records sent"), "{err}");
    // Both chunks went up: the first 500 records filled one batch while the reader was
    // still going, and the partial chunk of the last 100 was flushed before the error.
    assert_eq!(requests.len(), 2);
    let first: Value = serde_json::from_slice(&requests[0].body).expect("body is JSON");
    let second: Value = serde_json::from_slice(&requests[1].body).expect("body is JSON");
    let first_records = first["records"].as_array().expect("records");
    let second_records = second["records"].as_array().expect("records");
    assert_eq!(first_records.len(), 500);
    assert_eq!(second_records.len(), 100);
    assert_eq!(first_records[0]["key"], "chatgpt:conv-0:n1");
    assert_eq!(second_records[0]["key"], "chatgpt:conv-500:n1");
}

#[tokio::test]
async fn a_late_syntax_error_in_a_small_export_still_sends_what_was_read() {
    letopis_collect::tls::ring_provider();
    let home = tempfile::tempdir().expect("home");
    let export = tempfile::tempdir().expect("export");
    // Three conversations, then the array breaks: the three records read so far must
    // still reach the hub before the error is returned.
    let conversations: Vec<Value> = (0..3).map(chatgpt_conversation).collect();
    let mut text = serde_json::to_string(&conversations).expect("serialize");
    text.truncate(text.len() - 1); // drop the closing `]`
    text.push_str(", {\"broken\": ");
    std::fs::write(export.path().join("conversations.json"), text).expect("write");
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/collect"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_string(r#"{"inserted": 3, "updated": 0, "unchanged": 0}"#),
        )
        .mount(&server)
        .await;
    let config = fixture_config(Some(&server), home.path(), true);
    let result = import::import(
        &config,
        ExportSource::Chatgpt,
        export.path(),
        &[Duration::ZERO],
        false,
    )
    .await;
    // The requests are taken and the server dropped before the result's own
    // unwrap and the asserts can panic.
    let requests = server.received_requests().await.expect("requests");
    drop(server);
    let err = result.expect_err("the syntax error aborts");
    let import::ImportError::Partial { sent, source } = &err else {
        panic!("the error names the records sent before it: {err:?}");
    };
    assert_eq!(*sent, 3);
    assert!(
        matches!(
            source.as_ref(),
            import::ImportError::Chat(chat::ChatError::BadJson { .. })
        ),
        "{source:?}"
    );
    // The error names the file and carries serde's message, never a text from it.
    let message = err.to_string();
    assert!(message.contains("conversations.json"), "{message}");
    assert!(
        !message.contains("broken"),
        "no text from the file: {message}"
    );
    assert!(message.contains("3 records sent"), "{message}");
    // The partial chunk went up as one request with the three records read.
    assert_eq!(requests.len(), 1);
    let body: Value = serde_json::from_slice(&requests[0].body).expect("body is JSON");
    let records = body["records"].as_array().expect("records");
    assert_eq!(records.len(), 3);
    assert_eq!(records[0]["key"], "chatgpt:conv-0:n1");
    assert_eq!(records[2]["key"], "chatgpt:conv-2:n1");
}

#[tokio::test]
async fn large_records_make_no_tiny_extra_batches() {
    letopis_collect::tls::ring_provider();
    let home = tempfile::tempdir().expect("home");
    let export = tempfile::tempdir().expect("export");
    // 250 conversations with 8000-character texts: the byte limit is reached well
    // before 500 records, so every request holds whole batches and none is a tiny
    // extra one.
    let text = "x".repeat(chat::MAX_TEXT_CHARS);
    let conversations: Vec<Value> = (0..250)
        .map(|index| chatgpt_conversation_with(&format!("conv-{index}"), &text))
        .collect();
    std::fs::write(
        export.path().join("conversations.json"),
        serde_json::to_string(&conversations).expect("serialize"),
    )
    .expect("write");
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/collect"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_string(r#"{"inserted": 250, "updated": 0, "unchanged": 0}"#),
        )
        .mount(&server)
        .await;
    let config = fixture_config(Some(&server), home.path(), true);
    let result = import::import(
        &config,
        ExportSource::Chatgpt,
        export.path(),
        &[Duration::ZERO],
        false,
    )
    .await;
    // The requests are taken and the server dropped before the result's own
    // unwrap and the asserts can panic.
    let requests = server.received_requests().await.expect("requests");
    drop(server);
    let report = result.expect("import");
    assert_eq!(report.summary.records, 250);
    assert_eq!(report.outcome.records, 250);
    assert_eq!(requests.len(), 3, "whole batches, no tiny extra one");
    let mut sent = 0;
    for request in &requests {
        assert!(
            request.body.len() <= upload::MAX_BATCH_BYTES,
            "a body passed the byte limit: {}",
            request.body.len()
        );
        let body: Value = serde_json::from_slice(&request.body).expect("body is JSON");
        sent += body["records"].as_array().expect("records").len();
    }
    assert_eq!(sent, 250);
}

#[tokio::test]
async fn a_record_over_the_byte_limit_goes_alone_between_two_small_ones() {
    letopis_collect::tls::ring_provider();
    let home = tempfile::tempdir().expect("home");
    let export = tempfile::tempdir().expect("export");
    // The middle conversation carries a 1 MB id, which rides unclamped in the
    // record's meta: that record is larger than the byte limit on its own, so it
    // goes alone between the two small ones — three requests, in order.
    let huge_id = "h".repeat(1_000_000);
    let conversations = vec![
        chatgpt_conversation_with("conv-a", "hello"),
        chatgpt_conversation_with(&huge_id, "hello"),
        chatgpt_conversation_with("conv-b", "hello"),
    ];
    std::fs::write(
        export.path().join("conversations.json"),
        serde_json::to_string(&conversations).expect("serialize"),
    )
    .expect("write");
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/collect"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_string(r#"{"inserted": 3, "updated": 0, "unchanged": 0}"#),
        )
        .mount(&server)
        .await;
    let config = fixture_config(Some(&server), home.path(), true);
    let result = import::import(
        &config,
        ExportSource::Chatgpt,
        export.path(),
        &[Duration::ZERO],
        false,
    )
    .await;
    // The requests are taken and the server dropped before the result's own
    // unwrap and the asserts can panic.
    let requests = server.received_requests().await.expect("requests");
    drop(server);
    let report = result.expect("import");
    assert_eq!(report.outcome.records, 3);
    assert_eq!(requests.len(), 3);
    let first: Value = serde_json::from_slice(&requests[0].body).expect("body is JSON");
    let middle: Value = serde_json::from_slice(&requests[1].body).expect("body is JSON");
    let last: Value = serde_json::from_slice(&requests[2].body).expect("body is JSON");
    let first_records = first["records"].as_array().expect("records");
    let middle_records = middle["records"].as_array().expect("records");
    let last_records = last["records"].as_array().expect("records");
    assert_eq!(first_records.len(), 1);
    assert_eq!(first_records[0]["key"], "chatgpt:conv-a:n1");
    assert_eq!(middle_records.len(), 1, "the over-limit record goes alone");
    assert_eq!(middle_records[0]["meta"]["conversation"], huge_id);
    assert_eq!(last_records.len(), 1);
    assert_eq!(last_records[0]["key"], "chatgpt:conv-b:n1");
    // The two small requests stay within the limit; the over-limit one is the only
    // request that may pass it, because the record itself does.
    assert!(requests[0].body.len() <= upload::MAX_BATCH_BYTES);
    assert!(requests[2].body.len() <= upload::MAX_BATCH_BYTES);
}

#[tokio::test]
async fn duplicate_discord_ids_collapse_to_the_last_record() {
    letopis_collect::tls::ring_provider();
    let home = tempfile::tempdir().expect("home");
    let package = tempfile::tempdir().expect("package");
    // Two rows share the message ID: the hub refuses a duplicate (kind, key) inside
    // one request, so the last record per key must go up instead.
    std::fs::create_dir_all(package.path().join("messages/c111")).expect("dirs");
    std::fs::write(
        package.path().join("messages/index.json"),
        r#"{"111": "General"}"#,
    )
    .expect("index");
    std::fs::write(
        package.path().join("messages/c111/messages.json"),
        serde_json::to_string(&json!([
            { "ID": "m1", "Timestamp": "2023-01-15T10:30:45.000Z", "Contents": "first", "Attachments": [] },
            { "ID": "m1", "Timestamp": "2023-01-15T10:31:00.000Z", "Contents": "last", "Attachments": [] },
        ]))
        .expect("serialize"),
    )
    .expect("messages");
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/collect"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_string(r#"{"inserted": 1, "updated": 0, "unchanged": 0}"#),
        )
        .mount(&server)
        .await;
    let config = fixture_config(Some(&server), home.path(), true);
    let result = import::import(
        &config,
        ExportSource::Discord,
        package.path(),
        &[Duration::ZERO],
        false,
    )
    .await;
    // The requests are taken and the server dropped before the result's own
    // unwrap and the asserts can panic.
    let requests = server.received_requests().await.expect("requests");
    drop(server);
    let report = result.expect("the import succeeds");
    assert_eq!(report.outcome.records, 1);
    assert_eq!(requests.len(), 1);
    let body: Value = serde_json::from_slice(&requests[0].body).expect("body is JSON");
    let records = body["records"].as_array().expect("records");
    assert_eq!(records.len(), 1, "the duplicate key collapsed");
    assert_eq!(records[0]["key"], "discord:111:m1");
    assert_eq!(records[0]["text"], "last", "the last record wins");
}

#[tokio::test]
async fn chatgpt_split_files_upload_and_a_syntax_error_keeps_what_was_sent() {
    letopis_collect::tls::ring_provider();
    let home = tempfile::tempdir().expect("home");
    let export = tempfile::tempdir().expect("export");
    std::fs::write(
        export.path().join("conversations-000.json"),
        serde_json::to_vec(&json!([chatgpt_conversation(1)])).expect("serialize"),
    )
    .expect("write split 000");
    // The second split file is broken JSON: the import aborts after the first file.
    std::fs::write(
        export.path().join("conversations-001.json"),
        "[{\"broken\": ",
    )
    .expect("write split 001");
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/collect"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_string(r#"{"inserted": 1, "updated": 0, "unchanged": 0}"#),
        )
        .mount(&server)
        .await;
    let config = fixture_config(Some(&server), home.path(), true);
    let result = import::import(
        &config,
        ExportSource::Chatgpt,
        export.path(),
        &[Duration::ZERO],
        false,
    )
    .await;
    // The requests are taken and the server dropped before the result's own
    // unwrap and the asserts can panic.
    let requests = server.received_requests().await.expect("requests");
    drop(server);
    let err = result.expect_err("the syntax error aborts");
    let import::ImportError::Partial { sent, source } = &err else {
        panic!("the error names the records sent before it: {err:?}");
    };
    assert_eq!(*sent, 1, "the first file's record counts");
    assert!(
        matches!(
            source.as_ref(),
            import::ImportError::Chat(chat::ChatError::BadJson { .. })
        ),
        "{source:?}"
    );
    // One record: the message says "1 record", singular.
    assert!(err.to_string().contains("1 record sent"), "{err}");
    // The first file's batch was sent before the broken file: the record is there.
    assert_eq!(requests.len(), 1);
    let body: Value = serde_json::from_slice(&requests[0].body).expect("body is JSON");
    let record = &body["records"][0];
    assert_eq!(record["kind"], "chat");
    assert_eq!(record["key"], "chatgpt:conv-1:n1");
    assert_eq!(record["location"], "chatgpt");
}
