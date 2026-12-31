//! Topic-match nudges: a capture or question that touches a
//! dormant or older item mentions it once — in the receipt or the answer — with Wake and
//! Background buttons; each item is nudged once ever.

// Test code fails loudly on broken preconditions; R6's ban on unwrap/expect/panic is for
// library code (same reason as the testkit's crate-level allow).
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use async_trait::async_trait;
use common::fakes::{FixedAnswer, RecordingEmbedder};
use common::{Testbed, process_job};
use jiff::SignedDuration;
use letopis_core::capture::{Capture, CaptureKind, CaptureSource, NewCapture};
use letopis_core::change::{ChangeOp, ChangeSet, ItemDraft, RunKind, UndoTarget};
use letopis_core::chat::{AnswerLine, ButtonAction, CardAction, LineKind};
use letopis_core::error::{ModelError, StoreError};
use letopis_core::ids::ItemId;
use letopis_core::item::{ItemKind, ItemStatus, Origin, Sensitivity, Topic};
use letopis_core::model::Role;
use letopis_core::ports::{
    CaptureRepo, ChangeLogRead, Clock, ItemRead, KnowledgeWrite, ReviewRepo,
};
use letopis_engine::answer_port::{Answer, Answering};
use letopis_engine::error::EngineError;
use letopis_engine::process::ProcessCapture;
use letopis_engine::review;
use letopis_engine::worker::JobHandler;
use letopis_testkit::filing::{FilingItem, FilingReply};
use letopis_testkit::{Hook, HookedStore};
use serde_json::{Value, json};
use std::sync::Arc;

/// An answering fake that is always down: the failed-answer case.
struct FailingAnswer;

#[async_trait]
impl Answering for FailingAnswer {
    async fn answer(&self, _capture: &Capture, _question: &str) -> Result<Answer, EngineError> {
        Err(EngineError::Model(ModelError::Call(
            "the model is down".to_string(),
        )))
    }
}

/// An answering fake whose answer carries typed lines: the nudge must ride the lines
/// Discord renders, not only the plain text.
struct TypedAnswer(&'static str, Vec<AnswerLine>);

#[async_trait]
impl Answering for TypedAnswer {
    async fn answer(&self, _capture: &Capture, _question: &str) -> Result<Answer, EngineError> {
        Ok(Answer {
            text: self.0.to_string(),
            images: Vec::new(),
            lines: self.1.clone(),
            trace: Vec::new(),
        })
    }
}

/// Seeds one dormant imported item of `kind` titled `title`, as the import leaves it
/// (imports start dormant), and returns its id.
async fn seed_dormant(tb: &Testbed, kind: ItemKind, title: &str) -> ItemId {
    let mut draft = ItemDraft::new(kind, title);
    draft.dormant = true;
    draft.origin = Origin::Imported;
    tb.seed_draft(draft).await
}

/// A filing reply creating one task per (title, project) pair, with no topics.
fn tasks_reply(tasks: &[(&str, &str)]) -> Value {
    let mut reply = FilingReply::new("capture");
    for (title, project) in tasks {
        reply.item(FilingItem::new("task", title).project(project));
    }
    reply.build()
}

/// The `↪` lines of a message, in order.
fn nudge_lines(text: &str) -> Vec<&str> {
    text.lines().filter(|line| line.starts_with('↪')).collect()
}

/// A capture whose filing links to a dormant imported item — the receipt carries
/// the nudge line and the two buttons, and the item is stamped `nudged_at`. The item's
/// title shares no word with the message, so only the filing's link can find it.
#[tokio::test]
async fn a_filing_that_touches_a_dormant_item_nudges_once() {
    let tb = Testbed::new();
    let project = seed_dormant(&tb, ItemKind::Project, "G3 rack").await;
    tb.models
        .answer_json(Role::QuickPass, tasks_reply(&[("Order a pump", "G3 rack")]));
    let id = tb
        .save_enriched_capture("order a pump for the server")
        .await;

    ProcessCapture::new(tb.deps(), None)
        .run(&process_job(id, 1, 5))
        .await
        .unwrap();

    let sent = tb.chat.sent();
    assert_eq!(sent.len(), 1, "one receipt: {sent:?}");
    let receipt = &sent[0];
    assert!(
        receipt
            .text
            .contains("+ task **Order a pump** · in G3 rack"),
        "{}",
        receipt.text
    );
    assert_eq!(
        nudge_lines(&receipt.text),
        vec!["↪ Related, from 2026: \"G3 rack\" — still relevant?"],
        "the nudge line ends the receipt: {}",
        receipt.text
    );
    // Undo, then the nudge's two buttons.
    assert_eq!(receipt.buttons.len(), 3, "{:?}", receipt.buttons);
    assert!(
        matches!(
            receipt.buttons[0].action,
            ButtonAction::Undo(UndoTarget::Run(_))
        ),
        "the Undo button stays: {:?}",
        receipt.buttons[0]
    );
    for button in &receipt.buttons[1..] {
        let ButtonAction::Card { item, .. } = button.action else {
            panic!("a nudge button: {:?}", button);
        };
        assert_eq!(item, project, "the button is about the nudged item");
    }
    assert_eq!(receipt.buttons[1].label, "Wake");
    assert_eq!(
        receipt.buttons[1].action,
        ButtonAction::Card {
            item: project,
            action: CardAction::Wake
        }
    );
    assert_eq!(receipt.buttons[2].label, "Background");
    assert_eq!(
        receipt.buttons[2].action,
        ButtonAction::Card {
            item: project,
            action: CardAction::Background
        }
    );
    let states = tb.store.review_states(&[project]).await.unwrap();
    assert_eq!(
        states[0].nudged_at,
        Some(tb.clock.now()),
        "the item is stamped as nudged"
    );
}

/// The same item touched again — no second nudge, no nudge buttons.
#[tokio::test]
async fn a_second_touch_does_not_nudge_again() {
    let tb = Testbed::new();
    let project = seed_dormant(&tb, ItemKind::Project, "G3 rack").await;
    tb.models
        .answer_json(Role::QuickPass, tasks_reply(&[("Order a pump", "G3 rack")]));
    let first = tb
        .save_enriched_capture("order a pump for the server")
        .await;
    ProcessCapture::new(tb.deps(), None)
        .run(&process_job(first, 1, 5))
        .await
        .unwrap();

    tb.models
        .answer_json(Role::QuickPass, tasks_reply(&[("Another pump", "G3 rack")]));
    let second = tb
        .save_enriched_capture("order another pump for the g3 rack")
        .await;
    ProcessCapture::new(tb.deps(), None)
        .run(&process_job(second, 1, 5))
        .await
        .unwrap();

    let sent = tb.chat.sent();
    assert_eq!(sent.len(), 2, "two receipts: {sent:?}");
    assert_eq!(nudge_lines(&sent[0].text).len(), 1, "the first nudged");
    assert!(
        nudge_lines(&sent[1].text).is_empty(),
        "the second does not: {}",
        sent[1].text
    );
    assert!(
        sent[1]
            .buttons
            .iter()
            .all(|b| !matches!(b.action, ButtonAction::Card { .. })),
        "no nudge buttons: {:?}",
        sent[1].buttons
    );
    let states = tb.store.review_states(&[project]).await.unwrap();
    assert_eq!(
        states[0].nudged_at,
        Some(tb.clock.now()),
        "the stamp is the first one, unchanged"
    );
}

/// Two candidates — only the best is nudged. "Order pump" is a search hit for the
/// message; "Server rack" is only a link. The search score picks the winner.
#[tokio::test]
async fn two_candidates_nudge_only_the_best() {
    let tb = Testbed::new();
    let scored = seed_dormant(&tb, ItemKind::Project, "Order pump").await;
    let linked = seed_dormant(&tb, ItemKind::Project, "Server rack").await;
    tb.models.answer_json(
        Role::QuickPass,
        tasks_reply(&[("First task", "Order pump"), ("Second task", "Server rack")]),
    );
    let id = tb.save_enriched_capture("order the pump").await;

    ProcessCapture::new(tb.deps(), None)
        .run(&process_job(id, 1, 5))
        .await
        .unwrap();

    let sent = tb.chat.sent();
    assert_eq!(sent.len(), 1, "one receipt: {sent:?}");
    let lines = nudge_lines(&sent[0].text);
    assert_eq!(lines.len(), 1, "exactly one nudge: {}", sent[0].text);
    assert!(
        lines[0].contains("\"Order pump\""),
        "the best candidate: {}",
        lines[0]
    );
    let states = tb.store.review_states(&[scored, linked]).await.unwrap();
    assert!(
        states[0].nudged_at.is_some(),
        "the scored candidate is nudged"
    );
    assert!(
        states[1].nudged_at.is_none(),
        "the link-only candidate waits for its turn"
    );
}

/// Closed, removed, background or recently updated awake items — never nudged,
/// even when the filing links to all of them.
#[tokio::test]
async fn disqualified_items_are_never_nudged() {
    let tb = Testbed::new();
    // Closed: done.
    let done = seed_dormant(&tb, ItemKind::Project, "Done rack").await;
    tb.set_status(done, ItemStatus::Done).await;
    // Removed: kept in history, but not live.
    let removed = seed_dormant(&tb, ItemKind::Project, "Removed rack").await;
    let set = ChangeSet {
        run: RunKind::User,
        capture: None,
        ops: vec![ChangeOp::Remove {
            id: removed,
            reason: "a duplicate".to_string(),
        }],
        role: None,
        model: None,
    };
    tb.store.apply(set, tb.clock.now()).await.unwrap();
    // Background: left alone for good.
    let quiet = seed_dormant(&tb, ItemKind::Project, "Quiet rack").await;
    tb.store
        .set_background(quiet, true, tb.clock.now())
        .await
        .unwrap();
    // Awake and fresh: not dormant, not idle for 60 days.
    let fresh = tb.seed(ItemKind::Project, "Fresh rack").await;

    tb.models.answer_json(
        Role::QuickPass,
        tasks_reply(&[
            ("Task a", "Done rack"),
            ("Task b", "Removed rack"),
            ("Task c", "Quiet rack"),
            ("Task d", "Fresh rack"),
        ]),
    );
    let id = tb.save_enriched_capture("file the rack things").await;
    ProcessCapture::new(tb.deps(), None)
        .run(&process_job(id, 1, 5))
        .await
        .unwrap();

    let sent = tb.chat.sent();
    assert_eq!(sent.len(), 1, "one receipt: {sent:?}");
    assert!(
        nudge_lines(&sent[0].text).is_empty(),
        "nothing is nudged: {}",
        sent[0].text
    );
    assert!(
        sent[0]
            .buttons
            .iter()
            .all(|b| !matches!(b.action, ButtonAction::Card { .. })),
        "no nudge buttons: {:?}",
        sent[0].buttons
    );
    let states = tb
        .store
        .review_states(&[done, removed, quiet, fresh])
        .await
        .unwrap();
    assert!(
        states.iter().all(|state| state.nudged_at.is_none()),
        "none is stamped"
    );
}

/// Wake makes the item awake through an undoable user run; Background sets the
/// review state's background flag and leaves the item itself alone.
#[tokio::test]
async fn wake_and_background_act_on_the_item() {
    let tb = Testbed::new();
    let dormant = seed_dormant(&tb, ItemKind::Task, "Car service at Ivan's").await;
    let quiet = seed_dormant(&tb, ItemKind::Task, "Old thing").await;

    let reply = review::act(&tb.deps(), dormant, CardAction::Wake)
        .await
        .unwrap();
    assert_eq!(reply.text, "OK, it's back.");
    assert!(
        !tb.store.item(dormant).await.unwrap().unwrap().dormant,
        "awake"
    );
    // Every Wake reply carries the Undo button for its run, like Done and Drop.
    assert_eq!(
        reply.buttons.len(),
        1,
        "the reply offers the undo: {:?}",
        reply.buttons
    );
    assert!(
        matches!(
            reply.buttons[0].action,
            ButtonAction::Undo(UndoTarget::Run(_))
        ),
        "the button undoes the wake: {:?}",
        reply.buttons[0]
    );

    // Undoable: the wake is a user run; undoing it puts the item back to sleep.
    let runs = tb.store.recent_runs(Some(RunKind::User), 1).await.unwrap();
    assert_eq!(runs.len(), 1, "the wake is the newest user run");
    tb.store
        .undo(UndoTarget::Run(runs[0].run), tb.clock.now())
        .await
        .unwrap();
    assert!(
        tb.store.item(dormant).await.unwrap().unwrap().dormant,
        "undo sleeps it again"
    );

    let reply = review::act(&tb.deps(), quiet, CardAction::Background)
        .await
        .unwrap();
    assert_eq!(reply.text, "OK, I'll leave it.");
    let states = tb.store.review_states(&[quiet]).await.unwrap();
    assert!(states[0].background, "the review state is background");
    assert!(
        tb.store.item(quiet).await.unwrap().unwrap().dormant,
        "the item itself is untouched"
    );
}

/// End to end: an awake item idle 60+ days is nudged; Wake is a touch through a
/// user run, so `updated_at` becomes fresh and the item cannot be nudged again right
/// after. The Wake reply carries the Undo button.
#[tokio::test]
async fn waking_an_older_item_keeps_it_from_being_nudged_again() {
    let tb = Testbed::new();
    // An awake item, created 61 days ago: old enough to be nudged, but not dormant.
    let older = tb.seed(ItemKind::Project, "G3 rack").await;
    tb.clock.advance(SignedDuration::from_hours(24 * 61));

    // A capture whose filing links to it: the older item is nudged once.
    tb.models
        .answer_json(Role::QuickPass, tasks_reply(&[("Order a pump", "G3 rack")]));
    let first = tb
        .save_enriched_capture("order a pump for the g3 rack")
        .await;
    ProcessCapture::new(tb.deps(), None)
        .run(&process_job(first, 1, 5))
        .await
        .unwrap();
    let sent = tb.chat.sent();
    assert_eq!(
        nudge_lines(&sent[0].text).len(),
        1,
        "the older item is nudged: {}",
        sent[0].text
    );

    // Wake: a touch through a user run, so the item is fresh again.
    let reply = review::act(&tb.deps(), older, CardAction::Wake)
        .await
        .unwrap();
    assert_eq!(reply.text, "OK, it's back.");
    assert_eq!(reply.buttons.len(), 1, "the Wake reply offers the undo");
    let touched = tb.store.item(older).await.unwrap().unwrap();
    assert!(!touched.dormant, "awake");
    assert_eq!(
        touched.updated_at,
        tb.clock.now(),
        "the wake touched it, so it is fresh"
    );

    // A second capture touching it: no second nudge — it is no longer idle.
    tb.models
        .answer_json(Role::QuickPass, tasks_reply(&[("Another pump", "G3 rack")]));
    let second = tb
        .save_enriched_capture("order another pump for the g3 rack")
        .await;
    ProcessCapture::new(tb.deps(), None)
        .run(&process_job(second, 1, 5))
        .await
        .unwrap();
    let sent = tb.chat.sent();
    assert_eq!(sent.len(), 2, "two receipts: {sent:?}");
    assert!(
        nudge_lines(&sent[1].text).is_empty(),
        "the freshly touched item is not nudged again: {}",
        sent[1].text
    );
}

/// The design: the answer reply gets the nudge line too. A question files nothing,
/// so no receipt goes out; the nudge rides on the answer, with the two buttons.
#[tokio::test]
async fn a_question_nudges_on_the_answer() {
    let tb = Testbed::new();
    let project = seed_dormant(&tb, ItemKind::Project, "G3 rack").await;
    tb.models.answer_json(
        Role::QuickPass,
        json!({
            "intent": "question", "question": "what is on the g3 rack?",
            "items": [], "people": [], "projects": [], "updates": [],
            "preferences": [], "word_fixes": []
        }),
    );
    let id = tb.save_enriched_capture("what is on the g3 rack?").await;
    let handler = ProcessCapture::new(tb.deps(), Some(Arc::new(FixedAnswer("the pump kit", &[]))));
    handler.run(&process_job(id, 1, 5)).await.unwrap();

    let sent = tb.chat.sent();
    assert_eq!(sent.len(), 1, "the answer only, no receipt: {sent:?}");
    assert!(
        sent[0].text.starts_with("the pump kit\n"),
        "the answer comes first: {}",
        sent[0].text
    );
    assert_eq!(
        nudge_lines(&sent[0].text),
        vec!["↪ Related, from 2026: \"G3 rack\" — still relevant?"],
        "the nudge line ends the answer: {}",
        sent[0].text
    );
    assert_eq!(sent[0].buttons.len(), 2, "Wake and Background");
    let states = tb.store.review_states(&[project]).await.unwrap();
    assert!(states[0].nudged_at.is_some(), "the item is stamped");
}

/// The nudge rides the answer's typed lines too — Discord renders
/// the lines, so a nudge that only rode `text` would vanish there while its buttons
/// stayed.
#[tokio::test]
async fn the_nudge_rides_the_answer_lines_for_discord() {
    let tb = Testbed::new();
    seed_dormant(&tb, ItemKind::Project, "G3 rack").await;
    tb.models.answer_json(
        Role::QuickPass,
        json!({
            "intent": "question", "question": "what is on the g3 rack?",
            "items": [], "people": [], "projects": [], "updates": [],
            "preferences": [], "word_fixes": []
        }),
    );
    let id = tb.save_enriched_capture("what is on the g3 rack?").await;
    let handler = ProcessCapture::new(
        tb.deps(),
        Some(Arc::new(TypedAnswer(
            "the pump kit",
            vec![AnswerLine {
                kind: LineKind::Stored,
                text: "the pump kit".to_string(),
            }],
        ))),
    );
    handler.run(&process_job(id, 1, 5)).await.unwrap();

    let sent = tb.chat.sent();
    assert_eq!(sent.len(), 1, "the answer only, no receipt: {sent:?}");
    assert!(
        sent[0]
            .lines
            .iter()
            .any(|line| line.text.contains("G3 rack")),
        "the nudge line rides the typed lines Discord renders: {:?}",
        sent[0].lines
    );
    assert_eq!(sent[0].buttons.len(), 2, "Wake and Background");
}

/// The nudge never calls the embedder. A counting embedder sees exactly the quick
/// pass's one query-vector call for the capture's message — no second call from the nudge,
/// which reuses the hits the filing carried in its summary.
#[tokio::test]
async fn the_nudge_never_calls_the_embedder() {
    let tb = Testbed::new();
    let embedder = Arc::new(RecordingEmbedder::new("counting-test", vec![0.5, 0.25]));
    let mut deps = tb.deps();
    deps.embedder = Some(embedder.clone());
    let project = seed_dormant(&tb, ItemKind::Project, "G3 rack").await;
    tb.models
        .answer_json(Role::QuickPass, tasks_reply(&[("Order a pump", "G3 rack")]));
    let id = tb
        .save_enriched_capture("order a pump for the g3 rack")
        .await;

    ProcessCapture::new(deps, None)
        .run(&process_job(id, 1, 5))
        .await
        .unwrap();

    assert_eq!(
        embedder.texts().len(),
        1,
        "only the quick pass's search embeds the message; the nudge reuses its hits"
    );
    let sent = tb.chat.sent();
    assert_eq!(
        nudge_lines(&sent[0].text).len(),
        1,
        "the nudge still happens, on the carried hits: {}",
        sent[0].text
    );
    let states = tb.store.review_states(&[project]).await.unwrap();
    assert!(states[0].nudged_at.is_some(), "the item is stamped");
}

/// Chitchat files nothing and asks nothing — no nudge goes out and the item is
/// not used up. (the message still gets a reply — the fixed line, since
/// this handler has nothing that can answer it; the reply is not a nudge.)
#[tokio::test]
async fn chitchat_gets_no_nudge() {
    let tb = Testbed::new();
    let project = seed_dormant(&tb, ItemKind::Project, "G3 rack").await;
    tb.models.answer_json(
        Role::QuickPass,
        json!({
            "intent": "chitchat", "question": null,
            "items": [], "people": [], "projects": [], "updates": [],
            "preferences": [], "word_fixes": []
        }),
    );
    let id = tb
        .save_enriched_capture("thanks, the g3 rack is fine")
        .await;

    ProcessCapture::new(tb.deps(), None)
        .run(&process_job(id, 1, 5))
        .await
        .unwrap();

    let sent = tb.chat.sent();
    assert_eq!(sent.len(), 1, "the fixed reply only: {sent:?}");
    assert_eq!(sent[0].text, "Got it — nothing to file there.");
    assert!(
        nudge_lines(&sent[0].text).is_empty(),
        "no nudge rides the reply: {}",
        sent[0].text
    );
    let states = tb.store.review_states(&[project]).await.unwrap();
    assert_eq!(
        states[0].nudged_at, None,
        "chitchat uses the item up for nothing"
    );
}

/// A capture with no channel (the CLI's) has nowhere to send a nudge — none goes
/// out and the item is not used up.
#[tokio::test]
async fn a_capture_without_a_channel_gets_no_nudge() {
    let tb = Testbed::new();
    let project = seed_dormant(&tb, ItemKind::Project, "G3 rack").await;
    let saved = tb
        .store
        .save_capture(
            NewCapture {
                source: CaptureSource::Cli,
                kind: CaptureKind::Text,
                raw_text: "order a pump for the g3 rack".to_string(),
                files: Vec::new(),
                said_at: tb.clock.now(),
                channel: None,
                imported_from: None,
                sensitivity: Sensitivity::Normal,
            },
            tb.clock.now(),
        )
        .await
        .unwrap();
    tb.store
        .set_enrichment(saved.id, &Default::default())
        .await
        .unwrap();
    tb.models
        .answer_json(Role::QuickPass, tasks_reply(&[("Order a pump", "G3 rack")]));

    ProcessCapture::new(tb.deps(), None)
        .run(&process_job(saved.id, 1, 5))
        .await
        .unwrap();

    assert!(tb.chat.sent().is_empty(), "nothing to send to");
    let states = tb.store.review_states(&[project]).await.unwrap();
    assert_eq!(
        states[0].nudged_at, None,
        "no channel, no nudge, nothing used up"
    );
}

/// A failed answer carries no nudge and uses nothing up — the item waits for a
/// capture that can actually mention it.
#[tokio::test]
async fn a_failed_answer_carries_no_nudge() {
    let tb = Testbed::new();
    let project = seed_dormant(&tb, ItemKind::Project, "G3 rack").await;
    tb.models.answer_json(
        Role::QuickPass,
        json!({
            "intent": "question", "question": "what is on the g3 rack?",
            "items": [], "people": [], "projects": [], "updates": [],
            "preferences": [], "word_fixes": []
        }),
    );
    let id = tb.save_enriched_capture("what is on the g3 rack?").await;
    let handler = ProcessCapture::new(tb.deps(), Some(Arc::new(FailingAnswer)));
    handler.run(&process_job(id, 1, 5)).await.unwrap();

    let sent = tb.chat.sent();
    assert_eq!(sent.len(), 1, "only the failure notice: {sent:?}");
    assert!(sent[0].text.contains("couldn't answer"), "{}", sent[0].text);
    assert!(
        nudge_lines(&sent[0].text).is_empty(),
        "no nudge on the failure: {}",
        sent[0].text
    );
    let states = tb.store.review_states(&[project]).await.unwrap();
    assert_eq!(
        states[0].nudged_at, None,
        "the failed answer used the item up for nothing"
    );
}

/// A filing reply that files `tasks` and asks `question` at once (intent "both").
fn both_reply(tasks: &[(&str, &str)], question: &str) -> Value {
    let mut reply = FilingReply::new("both");
    reply.question(question);
    for (title, project) in tasks {
        reply.item(FilingItem::new("task", title).project(project));
    }
    reply.build()
}

/// An "both" message files something and asks something — the receipt carries the
/// one nudge (it is stamped there), and the answer carries none.
#[tokio::test]
async fn intent_both_carries_one_nudge_on_the_receipt() {
    let tb = Testbed::new();
    let project = seed_dormant(&tb, ItemKind::Project, "G3 rack").await;
    tb.models.answer_json(
        Role::QuickPass,
        both_reply(&[("Order a pump", "G3 rack")], "should I order one?"),
    );
    let id = tb
        .save_enriched_capture("order a pump for the g3 rack, should I order one?")
        .await;

    ProcessCapture::new(
        tb.deps(),
        Some(Arc::new(FixedAnswer("Sure — a pump.", &[]))),
    )
    .run(&process_job(id, 1, 5))
    .await
    .unwrap();

    let sent = tb.chat.sent();
    assert_eq!(sent.len(), 2, "a receipt and an answer: {sent:?}");
    assert!(
        sent[0].text.contains("order a pump") || sent[0].text.contains("Order a pump"),
        "the receipt: {}",
        sent[0].text
    );
    assert_eq!(
        nudge_lines(&sent[0].text).len(),
        1,
        "the receipt carries the nudge: {}",
        sent[0].text
    );
    assert_eq!(
        nudge_lines(&sent[1].text).len(),
        0,
        "the answer carries none: {}",
        sent[1].text
    );
    let states = tb.store.review_states(&[project]).await.unwrap();
    assert!(
        states[0].nudged_at.is_some(),
        "stamped once, on the receipt's stamp"
    );
}

/// When the stamp itself fails, the nudge never goes out — the receipt still does,
/// without the line, and the item is not used up. A store whose `mark_nudged` always
/// fails; everything else delegates to the inner memory store.
#[tokio::test]
async fn a_failed_stamp_hides_the_nudge() {
    let tb = Testbed::new();
    let project = seed_dormant(&tb, ItemKind::Project, "G3 rack").await;
    tb.models
        .answer_json(Role::QuickPass, tasks_reply(&[("Order a pump", "G3 rack")]));
    let id = tb
        .save_enriched_capture("order a pump for the g3 rack")
        .await;
    let mut deps = tb.deps();
    deps.store = Arc::new(HookedStore::new(tb.store.clone(), |name| {
        if name == "mark_nudged" {
            Hook::Fail(StoreError::Backend(
                "mark_nudged is down in this test".into(),
            ))
        } else {
            Hook::Pass
        }
    }));

    ProcessCapture::new(deps, None)
        .run(&process_job(id, 1, 5))
        .await
        .unwrap();

    let sent = tb.chat.sent();
    assert_eq!(sent.len(), 1, "the receipt still goes out: {sent:?}");
    assert!(
        nudge_lines(&sent[0].text).is_empty(),
        "the nudge is dropped, not shown: {}",
        sent[0].text
    );
    let states = tb.store.review_states(&[project]).await.unwrap();
    assert_eq!(
        states[0].nudged_at, None,
        "the failing stamp wrote nothing: the item waits for a capture that can record it"
    );
}

/// A candidate the search returned outranks one that only shares a topic — the
/// ranking is score first, shared topics second.
#[tokio::test]
async fn a_search_hit_beats_a_topic_only_match() {
    let tb = Testbed::new();
    // "Order pump" shares no topic; the message's words find it in the filing's search.
    let pump = seed_dormant(&tb, ItemKind::Task, "Order pump").await;
    // "Server closet" shares the topic "car" with the filing's new item, but no words.
    let mut closet_draft = ItemDraft::new(ItemKind::Project, "Server closet");
    closet_draft.dormant = true;
    closet_draft.origin = Origin::Imported;
    closet_draft.topics = vec![Topic::parse("car").unwrap()];
    let closet = tb.seed_draft(closet_draft).await;
    tb.models.answer_json(
        Role::QuickPass,
        json!({
            "intent": "capture", "question": null,
            "items": [json!({
                "kind": "task", "title": "Order a pump", "details": null,
                "person": null, "project": null, "strength": null, "waiting_on": null,
                "due": null, "url": null, "price": null, "topics": ["car"]
            })],
            "people": [], "projects": [], "updates": [], "preferences": [], "word_fixes": []
        }),
    );
    let id = tb.save_enriched_capture("order a pump for the shelf").await;

    ProcessCapture::new(tb.deps(), None)
        .run(&process_job(id, 1, 5))
        .await
        .unwrap();

    let sent = tb.chat.sent();
    assert_eq!(sent.len(), 1, "one receipt: {sent:?}");
    let lines = nudge_lines(&sent[0].text);
    assert_eq!(lines.len(), 1, "one nudge: {}", sent[0].text);
    assert!(
        lines[0].contains("Order pump"),
        "the search hit wins: {}",
        lines[0]
    );
    assert!(
        !lines[0].contains("Server closet"),
        "the topic-only match stays quiet: {}",
        lines[0]
    );
    let states = tb.store.review_states(&[pump, closet]).await.unwrap();
    assert!(states[0].nudged_at.is_some(), "the winner is stamped");
    assert_eq!(states[1].nudged_at, None, "the loser is not");
}

/// The topic query's limit must not fill with the freshest items — 60
/// fresh awake items on "car" plus one dormant one: the dormant one is the only candidate
/// a nudge could take, and it is the one nudged.
#[tokio::test]
async fn the_topic_limit_does_not_hide_the_dormant_candidate() {
    let tb = Testbed::new();
    // The dormant candidate first, so the fresh items below are strictly newer: the old
    // `ORDER BY updated_at DESC LIMIT 50` would fill its slots with the fresh ones.
    let mut dormant_draft = ItemDraft::new(ItemKind::Task, "Oil change at Ivan's");
    dormant_draft.dormant = true;
    dormant_draft.origin = Origin::Imported;
    dormant_draft.topics = vec![Topic::parse("car").unwrap()];
    let dormant = tb.seed_draft(dormant_draft).await;
    tb.clock.advance(SignedDuration::from_mins(1));
    for i in 0..60 {
        let mut draft = ItemDraft::new(ItemKind::Note, format!("Fresh note {i:02}"));
        draft.topics = vec![Topic::parse("car").unwrap()];
        tb.seed_draft(draft).await;
    }
    // The message shares no word with any seed, so only the topic query can find the
    // candidate; the filing's new item brings the topic "car".
    tb.models.answer_json(
        Role::QuickPass,
        json!({
            "intent": "capture", "question": null,
            "items": [json!({
                "kind": "task", "title": "Order a pump", "details": null,
                "person": null, "project": null, "strength": null, "waiting_on": null,
                "due": null, "url": null, "price": null, "topics": ["car"]
            })],
            "people": [], "projects": [], "updates": [], "preferences": [], "word_fixes": []
        }),
    );
    let id = tb.save_enriched_capture("order a pump for the shelf").await;

    ProcessCapture::new(tb.deps(), None)
        .run(&process_job(id, 1, 5))
        .await
        .unwrap();

    let sent = tb.chat.sent();
    assert_eq!(sent.len(), 1, "one receipt: {sent:?}");
    let lines = nudge_lines(&sent[0].text);
    assert_eq!(
        lines.len(),
        1,
        "the dormant candidate is nudged: {}",
        sent[0].text
    );
    assert!(
        lines[0].contains("Oil change at Ivan's"),
        "the dormant item, not a fresh one: {}",
        lines[0]
    );
    let states = tb.store.review_states(&[dormant]).await.unwrap();
    assert!(states[0].nudged_at.is_some(), "the dormant item is stamped");
}
