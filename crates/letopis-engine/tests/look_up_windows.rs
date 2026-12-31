//! Time windows go through `look_up`: the model reads the question and
//! returns what period it is about as structured `since`/`until` dates; the tool filters
//! the search on them. The context's first search runs unfiltered, a bad window is an
//! error the model sees (the call still counts), and an empty window reruns unfiltered
//! with a note. These are the filter tests the old `timewords` suite carried, moved here.

// Test code fails loudly on broken preconditions; R6's ban on unwrap/expect/panic is for
// library code (same reason as the testkit's crate-level allow).
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use common::Testbed;
use jiff::Timestamp;
use letopis_core::change::{ChangeOp, ChangeSet, ItemDraft, RunKind};
use letopis_core::ids::ItemId;
use letopis_core::item::{ItemKind, Sensitivity};
use letopis_core::model::Role;
use letopis_core::ports::{Clock, KnowledgeWrite};
use letopis_engine::answer::Bayun;
use letopis_testkit::fixtures::ts;
use serde_json::json;

/// Files one item from a capture said at `when`, applied at the clock's time: the item's
/// stated time is the capture's `said_at`, not the apply time.
async fn seed_said(tb: &Testbed, title: &str, when: Timestamp) -> ItemId {
    let capture = tb.save_capture_at(title, Sensitivity::Normal, when).await;
    tb.seed_draft_in(
        ItemDraft::new(ItemKind::Note, title),
        Some(capture),
        tb.clock.now(),
    )
    .await
}

/// Answers `question` with the scripted replies and returns every request's user text.
async fn requests_of(tb: &Testbed, question: &str, replies: Vec<serde_json::Value>) -> Vec<String> {
    for reply in replies {
        tb.models.answer_json(Role::Chat, reply);
    }
    let id = tb.save_enriched_capture(question).await;
    Bayun::new(tb.deps())
        .answer_full(&tb.load(id).await, question)
        .await
        .unwrap();
    tb.models
        .requests_for(Role::Chat)
        .into_iter()
        .map(|request| request.user)
        .collect()
}

/// The tool-result section of a request: everything from its `TOOL RESULT` marker on.
fn tool_result(user: &str) -> &str {
    user.rfind("TOOL RESULT")
        .map(|at| &user[at..])
        .expect("the request carries a tool result")
}

/// 1. A fake model calling `look_up {"query": "import", "since":
///    "2026-12-01", "until": "2026-12-07"}` gets only the item said in that window —
///    the import said 2026-12-05, not the one said 2026-10-01 (both filed today, so only
///    the stated time tells them apart).
#[tokio::test]
async fn a_windowed_look_up_returns_only_items_said_in_the_window() {
    let tb = Testbed::new();
    seed_said(&tb, "Old import", ts("2026-10-01T10:00:00Z")).await;
    seed_said(&tb, "Fresh import", ts("2026-12-05T10:00:00Z")).await;

    let requests = requests_of(
        &tb,
        "what did I import last week?",
        vec![
            json!({"tool": "look_up", "args": {
                "query": "import", "since": "2026-12-01", "until": "2026-12-07"
            }}),
            json!({"answer": "You imported the telescope notes.", "show": []}),
        ],
    )
    .await;

    assert_eq!(requests.len(), 2, "one tool call, then the answer");
    let result = tool_result(&requests[1]);
    assert!(
        result.contains("Fresh import"),
        "the item said in the window is there: {result}"
    );
    assert!(
        !result.contains("Old import"),
        "the item said outside the window is not: {result}"
    );
}

/// 2. `since > until` — an error result the model sees; the call still counts (the
///    answer is asked again right after, two requests in all).
#[tokio::test]
async fn since_after_until_is_an_error_the_model_sees() {
    let tb = Testbed::new();
    tb.seed(ItemKind::Task, "Fix the bike chain").await;

    let requests = requests_of(
        &tb,
        "what happened on the bike?",
        vec![
            json!({"tool": "look_up", "args": {
                "query": "bike", "since": "2026-12-07", "until": "2026-12-01"
            }}),
            json!({"answer": "The chain slips.", "show": []}),
        ],
    )
    .await;

    assert_eq!(requests.len(), 2, "the bad call counted, then the answer");
    let result = tool_result(&requests[1]);
    assert!(
        result.contains("error:"),
        "the result says it errored: {result}"
    );
    assert!(
        result.contains("since 2026-12-07 is after until 2026-12-01"),
        "the error names the impossible window: {result}"
    );
}

/// 3. A window with nothing in it: the search reruns unfiltered and the result says so
///    ("nothing in that window; unfiltered results:"), carrying the unfiltered hits.
#[tokio::test]
async fn an_empty_window_reruns_unfiltered_with_a_note() {
    let tb = Testbed::new();
    tb.seed(ItemKind::Task, "Fix the bike chain").await;

    let requests = requests_of(
        &tb,
        "what about the bike?",
        vec![
            json!({"tool": "look_up", "args": {
                "query": "bike", "since": "2025-01-01", "until": "2025-01-05"
            }}),
            json!({"answer": "The chain slips on the big ring.", "show": []}),
        ],
    )
    .await;

    let result = tool_result(&requests[1]);
    assert!(
        result.contains("nothing in that window; unfiltered results:"),
        "the note says the window was empty: {result}"
    );
    assert!(
        result.contains("Fix the bike chain"),
        "the unfiltered results follow: {result}"
    );
}

/// 4. The context's first search runs unfiltered even for a period question:
///    "what did I import last week?" shows both imports in KNOWLEDGE —
///    the window is the model's to ask for through `look_up`, never a word the code
///    reads (the old `timewords` parser filtered here).
#[tokio::test]
async fn the_context_search_runs_unfiltered_even_for_a_period_question() {
    let tb = Testbed::new();
    seed_said(&tb, "Old import", ts("2026-10-01T10:00:00Z")).await;
    seed_said(&tb, "Fresh import", ts("2026-12-05T10:00:00Z")).await;

    let requests = requests_of(
        &tb,
        "what did I import last week?",
        vec![json!({"answer": "You imported things.", "show": []})],
    )
    .await;

    assert!(
        requests[0].contains("Fresh import"),
        "the recent import is in context: {}",
        requests[0]
    );
    assert!(
        requests[0].contains("Old import"),
        "the older import is too — nothing was filtered: {}",
        requests[0]
    );
}

/// 5. A question about today does
///    not filter out old items: the task applied in June and due today stays in context.
#[tokio::test]
async fn a_question_about_today_does_not_filter_out_old_items() {
    let tb = Testbed::new();
    let mut draft = ItemDraft::new(ItemKind::Task, "Passport renewal");
    draft.due = Some("2026-12-08".parse().unwrap());
    draft.body = "the embassy appointment for the passport".to_string();
    let set = ChangeSet {
        run: RunKind::User,
        capture: None,
        ops: vec![ChangeOp::Create {
            draft,
            reason: "test fixture".to_string(),
        }],
        role: None,
        model: None,
    };
    tb.store
        .apply(set, ts("2026-06-01T10:00:00Z"))
        .await
        .unwrap();

    let requests = requests_of(
        &tb,
        "what's due today for the passport?",
        vec![json!({"answer": "The passport appointment.", "show": []})],
    )
    .await;

    assert!(
        requests[0].contains("Passport renewal"),
        "the old task due today is still in context: {}",
        requests[0]
    );
}
