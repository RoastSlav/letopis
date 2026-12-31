//! "keep what was said": the conversation turn stores the user's raw
//! message, never the quick pass's expanded question; the expansion rides to the model
//! as a labelled addition, and a short command ("fetch the link") reaches the answer
//! step as a command and gets executed.

// Test code fails loudly on broken preconditions; R6's ban on unwrap/expect/panic is for
// library code (same reason as the testkit's crate-level allow).
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use common::Testbed;
use common::fakes::RecordingFetcher;
use jiff::Timestamp;
use letopis_core::ids::TurnId;
use letopis_core::model::Role;
use letopis_core::ports::{Clock, TurnRepo};
use letopis_core::turn::{Speaker, Turn};
use letopis_core::web_page::Page;
use letopis_engine::answer::Bayun;
use letopis_engine::process::ProcessCapture;
use serde_json::json;
use std::sync::Arc;

/// The page the recording fetcher answers with.
fn template_page() -> Page {
    Page {
        url: String::new(),
        final_url: String::new(),
        title: Some("The SOLACE presence sensor".to_string()),
        description: Some("A presence sensor.".to_string()),
        site: None,
        price: None,
        brand: None,
        specs: None,
        text: Some("The SOLACE presence sensor page.".to_string()),
    }
}

/// The stored turn is the user's raw message; the quick pass's expansion is
/// shown to the model as a labelled addition, and the raw text stays the question.
#[tokio::test]
async fn the_turn_stores_the_raw_message_and_the_expansion_is_labelled() {
    let tb = Testbed::new();
    tb.models
        .answer_json(Role::Chat, json!({"answer": "Fetching it.", "show": []}));
    let id = tb.save_enriched_capture("fetch the link").await;
    let expansion = "Which link would you like me to fetch?";

    Bayun::new(tb.deps())
        .answer_full(&tb.load(id).await, expansion)
        .await
        .unwrap();

    let turns = tb
        .store
        .recent_turns("dm", Timestamp::UNIX_EPOCH, 12)
        .await
        .unwrap();
    assert_eq!(turns.len(), 2, "the question and the answer: {turns:?}");
    assert_eq!(turns[0].speaker, Speaker::User);
    assert_eq!(
        turns[0].text, "fetch the link",
        "the turn stores the raw message, not the expansion"
    );

    let requests = tb.models.requests_for(Role::Chat);
    assert_eq!(requests.len(), 1);
    assert!(
        requests[0].user.contains("QUESTION: fetch the link"),
        "the raw message is the question: {}",
        requests[0].user
    );
    assert!(
        requests[0]
            .user
            .contains("THE MESSAGE, READ WITH THE CONVERSATION"),
        "the expansion is labelled as an addition: {}",
        requests[0].user
    );
    assert!(
        requests[0].user.contains(expansion),
        "the expansion text reaches the model: {}",
        requests[0].user
    );
}

/// "fetch the link" after an answer that named one link — the command reaches
/// the answer step and the answer step fetches the link (the fake fetcher records it).
#[tokio::test]
async fn a_command_reaches_the_answer_step_and_fetches_the_link() {
    let tb = Testbed::new();
    let fetcher = Arc::new(RecordingFetcher::new(template_page()));
    let mut deps = tb.deps();
    deps.fetcher = fetcher.clone();
    // The earlier answer named one link, within the recent window.
    tb.store
        .add_turn(&Turn {
            id: TurnId::new(),
            channel: "dm".to_string(),
            speaker: Speaker::Bayun,
            text: "The SOLACE presence sensor is at https://solace.example/sensor — \
                  want me to fetch it?"
                .to_string(),
            capture: None,
            sensitivity: Default::default(),
            at: tb.clock.now(),
        })
        .await
        .unwrap();
    // The quick pass keeps the command as a command, in the user's own words.
    tb.models.answer_json(
        Role::QuickPass,
        json!({
            "intent": "question", "question": "fetch the link",
            "items": [], "people": [], "projects": [], "updates": [],
            "preferences": [], "word_fixes": []
        }),
    );
    // The answer step fetches the link the conversation named, then answers.
    tb.models.answer_json(
        Role::Chat,
        json!({"tool": "fetch_page", "args": {"url": "https://solace.example/sensor"}}),
    );
    tb.models.answer_json(
        Role::Chat,
        json!({"answer": "Fetched: the SOLACE presence sensor page.", "show": []}),
    );
    let id = tb.save_enriched_capture("fetch the link").await;

    let bayun = Arc::new(Bayun::new(deps.clone()));
    let report = ProcessCapture::new(deps, Some(bayun))
        .process_now(id)
        .await
        .unwrap();

    assert_eq!(
        report.answer.as_deref(),
        Some("Fetched: the SOLACE presence sensor page."),
        "the answer came from the fetched page"
    );
    assert_eq!(
        fetcher.urls(),
        vec!["https://solace.example/sensor".to_string()],
        "the answer step fetched the link the conversation named"
    );
    let turns = tb
        .store
        .recent_turns("dm", Timestamp::UNIX_EPOCH, 12)
        .await
        .unwrap();
    let user_turns: Vec<&Turn> = turns
        .iter()
        .filter(|turn| turn.speaker == Speaker::User)
        .collect();
    assert!(
        user_turns.iter().any(|turn| turn.text == "fetch the link"),
        "the stored user turn is the raw command: {turns:?}"
    );
}
