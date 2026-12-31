//! The MCP write tools: remember and capture_status.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod support;

use letopis_core::capture::{Capture, CaptureSource};
use letopis_core::ids::CaptureId;
use letopis_core::model::Role;
use letopis_core::ports::CaptureRepo;
use letopis_engine::process::ProcessCapture;
use serde_json::json;
use support::{Server, calls_to};

/// The capture id in a remember answer.
fn saved_id(text: &str) -> CaptureId {
    let (_, rest) = text.split_once("(capture: ").unwrap();
    rest.trim_end_matches(')').parse().unwrap()
}

async fn stored(server: &Server, id: CaptureId) -> Capture {
    server.store.capture(id).await.unwrap().unwrap()
}

/// 1. Remember saves an `Api` capture whose channel carries the MCP session id; two calls
///    save two captures (every call has its own key); the answer says it will be filed; the
///    call log row counts one result.
#[tokio::test]
async fn remember_saves_a_capture_under_the_mcp_session() {
    let server = Server::start(None).await;
    let mut mcp = server.ready("tok-hermes").await;
    let session = mcp.session.clone().unwrap();
    let (error, text) = mcp
        .tool(
            "letopis_remember",
            json!({ "text": "Call Ivan about the bike" }),
        )
        .await;
    assert!(!error, "{text}");
    assert!(text.starts_with("saved; Letopis will file it"), "{text}");
    let first = stored(&server, saved_id(&text)).await;
    assert_eq!(first.input.source, CaptureSource::Api);
    assert_eq!(
        first.input.channel.as_deref(),
        Some(format!("api:hermes:{session}").as_str())
    );

    let (_, again) = mcp
        .tool(
            "letopis_remember",
            json!({ "text": "Call Ivan about the bike" }),
        )
        .await;
    assert_ne!(saved_id(&again), saved_id(&text));

    let rows = calls_to(&server.store, server.hermes, "mcp:letopis_remember").await;
    assert_eq!(rows.len(), 2);
    assert!(rows.iter().all(|c| c.status == 200 && c.results == 1));
}

/// 2. An empty or over-long text is a tool error with a short message, logged as a 400.
#[tokio::test]
async fn remember_refuses_empty_and_too_long_texts() {
    let server = Server::start(None).await;
    let mut mcp = server.ready("tok-hermes").await;
    for text in [" ".to_string(), "x".repeat(8001)] {
        let (error, answer) = mcp.tool("letopis_remember", json!({ "text": text })).await;
        assert!(error);
        assert_eq!(answer, "text must be 1 to 8000 characters");
    }
    let rows = calls_to(&server.store, server.hermes, "mcp:letopis_remember").await;
    assert_eq!(rows.len(), 2);
    assert!(rows.iter().all(|c| c.status == 400));
}

/// 3. Capture status shows a remembered text pending, then its status and the filed item lines
///    after a scripted filing; unknown ids, bad ids and chat captures are tool errors.
#[tokio::test]
async fn capture_status_shows_pending_then_the_filed_lines() {
    let server = Server::start(None).await;
    let mut mcp = server.ready("tok-hermes").await;
    let (_, text) = mcp
        .tool(
            "letopis_remember",
            json!({ "text": "Call Ivan about the bike" }),
        )
        .await;
    let id = saved_id(&text);
    let (error, pending) = mcp
        .tool("letopis_capture_status", json!({ "id": id.to_string() }))
        .await;
    assert!(!error, "{pending}");
    assert!(pending.starts_with("status: pending"), "{pending}");
    assert!(pending.contains("filed: nothing yet"));

    server.models.answer_json(
        Role::QuickPass,
        json!({
            "intent": "capture", "question": null,
            "items": [{
                "kind": "task", "title": "Call Ivan about the bike", "details": null,
                "person": null, "project": null, "strength": null, "waiting_on": null,
                "due": null, "url": null, "price": null, "topics": []
            }],
            "people": [], "projects": [], "updates": [], "preferences": [], "word_fixes": []
        }),
    );
    ProcessCapture::new(server.deps.clone(), None)
        .process_now(id)
        .await
        .unwrap();
    let (error, filed) = mcp
        .tool("letopis_capture_status", json!({ "id": id.to_string() }))
        .await;
    assert!(!error, "{filed}");
    assert!(filed.starts_with("status: filed"), "{filed}");
    assert!(filed.contains("Call Ivan about the bike"), "{filed}");
    assert!(filed.contains("(id: "));

    let discord = server
        .store
        .save_capture(
            letopis_testkit::fixtures::text_capture("hi", support::at()),
            support::at(),
        )
        .await
        .unwrap();
    for (given, expected) in [
        (discord.id.to_string(), "no such capture"),
        (CaptureId::new().to_string(), "no such capture"),
        ("nope".to_string(), "the capture id is not a valid id"),
    ] {
        let (error, answer) = mcp
            .tool("letopis_capture_status", json!({ "id": given }))
            .await;
        assert!(error);
        assert_eq!(answer, expected);
    }
    let rows = calls_to(&server.store, server.hermes, "mcp:letopis_capture_status").await;
    let mut statuses: Vec<(u16, u32)> = rows.iter().map(|c| (c.status, c.results)).collect();
    statuses.sort_unstable();
    assert_eq!(statuses, [(200, 0), (200, 1), (400, 0), (404, 0), (404, 0)]);
}
