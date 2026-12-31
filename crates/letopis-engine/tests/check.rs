//! The check step against the in-memory store, scripted models and a recording chat.

// Test code fails loudly on broken preconditions; R6's ban on unwrap/expect/panic is for
// library code (same reason as the testkit's crate-level allow).
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use common::{Testbed, process_job};
use jiff::SignedDuration;
use letopis_core::capture::CaptureStatus;
use letopis_core::change::{ChangeOp, ChangeSet, ItemPatch, RunKind, UndoTarget};
use letopis_core::chat::ButtonAction;
use letopis_core::ids::{CaptureId, JobId, RunId};
use letopis_core::item::{ItemKind, Provenance, Sensitivity};
use letopis_core::job::{Job, JobKind};
use letopis_core::model::Role;
use letopis_core::ports::{ChangeLogRead, Clock, ItemRead, JobQueue, KnowledgeWrite};
use letopis_engine::check::{CheckCapture, CheckPrompt};
use letopis_engine::process::ProcessCapture;
use letopis_engine::prompt;
use letopis_engine::quick_pass::QuickPass;
use letopis_engine::worker::JobHandler;
use letopis_testkit::filing::{FilingItem, FilingReply};
use letopis_testkit::{Hook, HookedStore};
use serde_json::{Value, json};
use std::sync::Arc;

/// The check prompt (same file, included here for the snapshot).
const TEMPLATE: &str = include_str!("../prompts/check.md");

/// Renders the prompt for `parts`, as the step does.
fn render(parts: &CheckPrompt) -> String {
    let owned = parts.prompt_values();
    let values: Vec<(&str, &str)> = owned
        .iter()
        .map(|(name, value)| (*name, value.as_str()))
        .collect();
    prompt::render(TEMPLATE, &values)
}

/// A claimed-style `check_capture` job for a capture and its filing run.
fn check_job(capture: CaptureId, run: RunId) -> Job {
    Job {
        id: JobId::new(),
        kind: JobKind::check_capture(),
        payload: json!({ "capture": capture, "run": run }),
        attempt: 1,
        max_attempts: 3,
        unique_key: None,
    }
}

/// The lease used when claiming jobs in tests.
const LEASE: SignedDuration = SignedDuration::from_mins(10);

/// A filing reply that creates one task with the given title and details.
fn task_reply(title: &str, details: Option<&str>) -> Value {
    FilingReply::new("capture")
        .item(FilingItem::new("task", title).details(details))
        .build()
}

/// A check reply with no fixes and no question: the faithful-filing answer.
fn no_fixes() -> Value {
    json!({ "fixes": [], "question": null })
}

/// One fix on item `number`.
fn fix(
    number: usize,
    title: Option<&str>,
    details: Option<&str>,
    remove: bool,
    why: &str,
) -> Value {
    json!({
        "item": number, "title": title, "details": details, "remove": remove, "why": why
    })
}

/// Runs the check step on a filed capture and panics on failure.
async fn run_check(tb: &Testbed, capture: CaptureId, run: RunId) {
    CheckCapture::new(tb.deps())
        .run(&check_job(capture, run))
        .await
        .unwrap();
}

/// Outage wait keys are cleared when the check job ends.
#[tokio::test]
async fn outage_keys_are_cleared_after_a_successful_check() {
    use letopis_core::ports::KvStore;
    let tb = Testbed::new();
    tb.models
        .answer_json(Role::QuickPass, task_reply("Order a pump", None));
    tb.models.answer_json(Role::Check, no_fixes());
    let (id, run) = tb.file("order a pump for the car").await;
    let run = run.unwrap();
    let job = check_job(id, run);
    tb.store
        .kv_set(&format!("outage:waits:{}", job.id), &json!(2))
        .await
        .unwrap();
    tb.store
        .kv_set(
            &format!("outage:first_wait:{}", job.id),
            &json!("2026-05-13T10:00:00Z"),
        )
        .await
        .unwrap();
    CheckCapture::new(tb.deps()).run(&job).await.unwrap();
    let keys = tb.store.kv_keys("outage:").await.unwrap();
    assert!(keys.is_empty(), "keys should be cleared: {keys:?}");
}

/// A faithful filing — the model returns no fixes and no question; there is no
/// message, no check run, and the capture is `Checked`.
#[tokio::test]
async fn a_faithful_filing_says_nothing() {
    let tb = Testbed::new();
    tb.models
        .answer_json(Role::QuickPass, task_reply("Order a pump", None));
    tb.models.answer_json(Role::Check, no_fixes());
    let (id, run) = tb.file("order a pump for the car").await;

    run_check(&tb, id, run.expect("the filing applied a run")).await;

    assert_eq!(tb.load(id).await.status, CaptureStatus::Checked);
    assert!(tb.chat.sent().is_empty(), "no message was sent");
    let runs = tb
        .store
        .recent_runs(Some(RunKind::Check), 10)
        .await
        .unwrap();
    assert!(runs.is_empty(), "no check run was recorded");
    assert_eq!(tb.models.requests_for(Role::Check).len(), 1);
}

/// A wrong detail is fixed — the fix is applied as a `Check` run, one message
/// with an Undo button goes out, and undoing the run restores the filing's version.
#[tokio::test]
async fn a_wrong_detail_is_fixed_and_undo_restores_it() {
    let tb = Testbed::new();
    tb.models.answer_json(
        Role::QuickPass,
        task_reply("Order a pump", Some("the green one")),
    );
    tb.models.answer_json(
        Role::Check,
        json!({
            "fixes": [fix(1, None, Some("the blue one"), false, "the message says blue")],
            "question": null
        }),
    );
    let (id, run) = tb.file("order a pump, the blue one").await;

    run_check(&tb, id, run.expect("the filing applied a run")).await;

    // The fix landed as a Check run on the item.
    let check_runs = tb
        .store
        .recent_runs(Some(RunKind::Check), 10)
        .await
        .unwrap();
    assert_eq!(check_runs.len(), 1, "one check run");
    assert_eq!(check_runs[0].changes, 1, "one operation");
    assert_eq!(tb.item_titled("Order a pump").await.body, "the blue one");

    // One message: the fix line and an Undo button for the check run.
    let sent = tb.chat.sent();
    assert_eq!(sent.len(), 1, "one message: {sent:?}");
    assert!(
        sent[0]
            .text
            .contains("-# check: corrected **Order a pump**"),
        "{}",
        sent[0].text
    );
    let ButtonAction::Undo(UndoTarget::Run(check_run)) = sent[0].buttons[0].action else {
        panic!("the message has an Undo button: {:?}", sent[0].buttons);
    };
    assert_eq!(
        check_run, check_runs[0].run,
        "the button undoes the check run"
    );

    // Undoing the run restores the filing's version.
    tb.store
        .undo(UndoTarget::Run(check_run), tb.clock.now())
        .await
        .unwrap();
    assert_eq!(tb.item_titled("Order a pump").await.body, "the green one");
}

/// Test 3 (first half): a duplicate NEW item is removed — the fix is applied as a `Check`
/// run and the message reports it.
#[tokio::test]
async fn a_duplicate_new_item_is_removed() {
    let tb = Testbed::new();
    tb.models
        .answer_json(Role::QuickPass, task_reply("Order a pump", None));
    tb.models.answer_json(
        Role::Check,
        json!({
            "fixes": [fix(1, None, None, true, "the same pump was filed twice")],
            "question": null
        }),
    );
    let (id, run) = tb.file("order a pump").await;

    run_check(&tb, id, run.expect("the filing applied a run")).await;

    assert_eq!(
        tb.item_titled("Order a pump").await.status,
        letopis_core::item::ItemStatus::Removed
    );
    let sent = tb.chat.sent();
    assert_eq!(sent.len(), 1);
    assert!(
        sent[0]
            .text
            .contains("-# check: removed the duplicate **Order a pump**"),
        "{}",
        sent[0].text
    );
}

/// Test 3 (second half): a `remove` on a STORED item is invalid — one repair call, then
/// the valid answer (removing the NEW item) is applied.
#[tokio::test]
async fn a_remove_on_a_stored_item_gets_one_repair() {
    let tb = Testbed::new();
    let dentist = tb.seed(ItemKind::Task, "Call the dentist").await;
    tb.models
        .answer_json(Role::QuickPass, task_reply("Order a pump", None));
    // First: remove the stored item (invalid). Then: remove the NEW item (valid).
    tb.models.answer_json(
        Role::Check,
        json!({ "fixes": [fix(2, None, None, true, "duplicate")], "question": null }),
    );
    tb.models.answer_json(
        Role::Check,
        json!({ "fixes": [fix(1, None, None, true, "duplicate")], "question": null }),
    );
    let (id, run) = tb.file("the dentist call and order a pump").await;

    run_check(&tb, id, run.expect("the filing applied a run")).await;

    let requests = tb.models.requests_for(Role::Check);
    assert_eq!(requests.len(), 2, "one repair attempt");
    assert!(
        requests[1].user.contains("Your reply was not valid"),
        "the repair explains itself"
    );
    assert_eq!(
        tb.item_titled("Order a pump").await.status,
        letopis_core::item::ItemStatus::Removed,
        "the NEW item was removed"
    );
    assert_ne!(
        tb.item_titled("Call the dentist").await.status,
        letopis_core::item::ItemStatus::Removed,
        "the stored item was not removed"
    );
    assert!(
        tb.store.item(dentist).await.unwrap().is_some(),
        "the stored item still exists"
    );
}

/// The model fixes a STORED item that the message contradicts — it is allowed
/// and applied (the item is not confirmed, so no conflict).
#[tokio::test]
async fn a_contradicted_stored_item_is_fixed() {
    let tb = Testbed::new();
    tb.seed(ItemKind::Task, "Meet Ivan at 10").await;
    tb.models.answer_json(
        Role::QuickPass,
        task_reply("Meet Ivan about the move", None),
    );
    tb.models.answer_json(
        Role::Check,
        json!({
            "fixes": [fix(2, Some("Meet Ivan at 11"), None, false, "the message says 11 now")],
            "question": null
        }),
    );
    let (id, run) = tb
        .file("ivan moved the meeting to 11, and file the new meeting")
        .await;

    run_check(&tb, id, run.expect("the filing applied a run")).await;

    assert_eq!(
        tb.item_titled("Meet Ivan at 11").await.title,
        "Meet Ivan at 11",
        "the contradicted stored item was fixed"
    );
    assert!(
        tb.chat.sent().len() == 1
            && tb.chat.sent()[0]
                .text
                .contains("-# check: corrected **Meet Ivan at 11**"),
        "the fix is reported: {:?}",
        tb.chat.sent()
    );
}

/// A fix on a `Confirmed` stored item is skipped (the store protects it), and
/// the rest of the fixes still apply.
#[tokio::test]
async fn a_confirmed_item_is_skipped_and_the_rest_applies() {
    let tb = Testbed::new();
    let dentist = tb.seed(ItemKind::Task, "Call the dentist").await;
    // The user confirmed it: a User run sets the provenance.
    let set = ChangeSet {
        run: RunKind::User,
        capture: None,
        ops: vec![ChangeOp::Update {
            id: dentist,
            patch: ItemPatch {
                provenance: Some(Provenance::Confirmed),
                ..ItemPatch::default()
            },
            reason: "the user confirmed it".to_string(),
        }],
        role: None,
        model: None,
    };
    tb.store.apply(set, tb.clock.now()).await.unwrap();
    tb.models
        .answer_json(Role::QuickPass, task_reply("Order a pump", Some("green")));
    tb.models.answer_json(
        Role::Check,
        json!({
            "fixes": [
                fix(2, Some("Call the dentist twice"), None, false, "wrong title"),
                fix(1, Some("Order a blue pump"), None, false, "the message says blue")
            ],
            "question": null
        }),
    );
    let (id, run) = tb.file("call the dentist and order a pump").await;

    run_check(&tb, id, run.expect("the filing applied a run")).await;

    let confirmed = tb.store.item(dentist).await.unwrap().expect("exists");
    assert_eq!(
        confirmed.title, "Call the dentist",
        "the confirmed item was not touched"
    );
    assert_eq!(
        confirmed.provenance,
        Provenance::Confirmed,
        "and is still confirmed"
    );
    assert_eq!(
        tb.item_titled("Order a blue pump").await.title,
        "Order a blue pump",
        "the other fix still applied"
    );
    let check_runs = tb
        .store
        .recent_runs(Some(RunKind::Check), 10)
        .await
        .unwrap();
    assert_eq!(
        check_runs[0].changes, 1,
        "only the second fix is in the run"
    );
}

/// The prompt snapshot for a fixed context, with a suspects section.
#[tokio::test]
async fn the_prompt_snapshot() {
    let parts = CheckPrompt {
        message: "order a pump, the blue one".to_string(),
        changes: vec![
            "[1] NEW [task] \"Order a pump\" — the green one".to_string(),
            "[2] UPDATED [task] \"Call the dentist\" — in the morning\n    earlier version: [2] \"Call Mom\" — (no details)".to_string(),
        ],
        stored: vec!["[3] [task] \"Fix the brake light\" — (no details)".to_string()],
        suspects: vec![
            "[1] and [3] are both live task \"Order a pump\" that look like the same thing"
                .to_string(),
        ],
    };

    insta::assert_snapshot!(render(&parts));
}

/// The request has `role == Check` and `reasoning == true`, and asks for JSON
/// at the capture's sensitivity.
#[tokio::test]
async fn the_request_is_check_with_reasoning() {
    let tb = Testbed::new();
    tb.models
        .answer_json(Role::QuickPass, task_reply("Order a pump", None));
    tb.models.answer_json(Role::Check, no_fixes());
    let (id, run) = tb.file("order a pump").await;

    run_check(&tb, id, run.expect("the filing applied a run")).await;

    let requests = tb.models.requests_for(Role::Check);
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].role, Role::Check);
    assert!(requests[0].reasoning, "the check call reasons");
    assert!(requests[0].json, "the check call asks for JSON");
    assert_eq!(requests[0].sensitivity, Sensitivity::Normal);
}

/// With: a `Normal` capture whose check shows a `Sensitive` related item makes
/// the `Check` request `Sensitive`.
#[tokio::test]
async fn a_sensitive_shown_item_makes_the_check_request_sensitive() {
    let tb = Testbed::new();
    tb.seed_item(ItemKind::Note, "Green server", Sensitivity::Sensitive)
        .await;
    tb.models
        .answer_json(Role::QuickPass, task_reply("Order a pump", None));
    tb.models.answer_json(Role::Check, no_fixes());
    let (id, run) = tb.file("the green server is down, and order a pump").await;

    run_check(&tb, id, run.expect("the filing applied a run")).await;

    let request = &tb.models.requests_for(Role::Check)[0];
    assert_eq!(
        request.sensitivity,
        Sensitivity::Sensitive,
        "a shown Sensitive item pins the request"
    );
}

/// A 3000-char `details` is stored cut to the 2000-char cap (char-safe, R13),
/// the same cap as the quick pass.
#[tokio::test]
async fn an_over_long_details_is_stored_cut_to_the_cap() {
    let tb = Testbed::new();
    tb.models
        .answer_json(Role::QuickPass, task_reply("Order a pump", None));
    let long = "d".repeat(3000);
    tb.models.answer_json(
        Role::Check,
        json!({
            "fixes": [fix(1, None, Some(&long), false, "the details are too long")],
            "question": null
        }),
    );
    let (id, run) = tb.file("order a pump").await;

    run_check(&tb, id, run.expect("the filing applied a run")).await;

    let body = tb.item_titled("Order a pump").await.body;
    assert_eq!(body.chars().count(), 2000, "cut to the 2000-char cap");
    assert_eq!(body, "d".repeat(2000));
}

/// A 500-char `why` is cut to 200 chars (R13) and stays in the change log only: the chat
/// line says what was done, not why.
#[tokio::test]
async fn an_over_long_why_stays_in_the_log_cut_and_out_of_the_message() {
    let tb = Testbed::new();
    tb.models
        .answer_json(Role::QuickPass, task_reply("Order a pump", None));
    let why = "w".repeat(500);
    tb.models.answer_json(
        Role::Check,
        json!({
            "fixes": [fix(1, Some("Order a blue pump"), None, false, &why)],
            "question": null
        }),
    );
    let (id, run) = tb.file("order a pump").await;

    run_check(&tb, id, run.expect("the filing applied a run")).await;

    let sent = tb.chat.sent();
    assert_eq!(sent.len(), 1, "one message: {sent:?}");
    assert_eq!(
        sent[0].text, "-# check: corrected **Order a blue pump**",
        "the message says what was done, not why"
    );
    let check_runs = tb
        .store
        .recent_runs(Some(RunKind::Check), 10)
        .await
        .unwrap();
    let records = tb.store.run_changes(check_runs[0].run).await.unwrap();
    let ChangeOp::Update { reason, .. } = &records[0].op else {
        panic!("the check updated the item: {:?}", records[0].op);
    };
    assert_eq!(*reason, "w".repeat(200), "the log keeps the cut reason");
}

/// Every question Bayun asks carries its source — the check prompt says
/// so, checked here with the real template.
#[test]
fn the_check_prompt_makes_a_question_carry_its_source() {
    let parts = CheckPrompt {
        message: "the message".to_string(),
        changes: vec!["[1] NEW [task] \"Fix the pump\" — body".to_string()],
        stored: Vec::new(),
        suspects: Vec::new(),
    };
    let prompt = render(&parts);
    assert!(
        prompt.contains("question carries its source"),
        "the source rule is in the prompt: {prompt}"
    );
    assert!(
        prompt.contains("can be answered later without the"),
        "the reason is given: {prompt}"
    );
}

/// The check prompt's duplicate rules: a NEW item that is the same
/// thing as a changed stored item is removed with its facts written into the stored
/// item's details, and a NEW item replacing a closed one gets the dates, people and
/// budget the message did not change back.
#[test]
fn the_check_prompt_removes_a_duplicate_and_restores_lost_facts() {
    let parts = CheckPrompt {
        message: "the message".to_string(),
        changes: vec!["[1] NEW [task] \"Go to Gabrovo\" — (no details)".to_string()],
        stored: Vec::new(),
        suspects: Vec::new(),
    };
    let prompt = render(&parts);
    assert!(
        prompt.contains("remove the NEW one and write"),
        "the duplicate rule is in the prompt: {prompt}"
    );
    assert!(
        prompt.contains("its new facts into the stored item's"),
        "the new facts go into the stored item's details: {prompt}"
    );
    assert!(
        prompt.contains("write them back into the new item's"),
        "the lost facts come back: {prompt}"
    );
}

/// The check prompt's duplicate rule for projects and people:
/// only items of the same kind can duplicate each other — a project summary or a
/// person whose details mention the new item is its context, not a duplicate, and
/// the NEW item stays (a new decision was removed as a "duplicate" of
/// a project summary that mentioned it).
#[test]
fn the_check_prompt_never_duplicates_a_project_with_an_item() {
    let parts = CheckPrompt {
        message: "the message".to_string(),
        changes: vec!["[1] NEW [task] \"Go to Gabrovo\" — (no details)".to_string()],
        stored: Vec::new(),
        suspects: Vec::new(),
    };
    let prompt = render(&parts);
    assert!(
        prompt.contains("only items of the same kind can duplicate each other"),
        "the same-kind rule is in the prompt: {prompt}"
    );
    assert!(
        prompt.contains("keep the NEW item"),
        "the NEW item stays: {prompt}"
    );
}

/// Two fixes fold into the receipt — 0 new messages, 1 edit. The whole
/// path: the process step sends the receipt and queues the check with it, the check
/// edits the receipt instead of speaking.
#[tokio::test]
async fn check_fixes_fold_into_the_receipt() {
    let tb = Testbed::new();
    tb.models
        .answer_json(Role::QuickPass, task_reply("Order a pump", None));
    let id = tb.save_enriched_capture("order a pump for the car").await;
    ProcessCapture::new(tb.deps(), None)
        .run(&process_job(id, 1, 5))
        .await
        .unwrap();
    let sent = tb.chat.sent();
    assert_eq!(sent.len(), 1, "the receipt: {sent:?}");
    tb.models.answer_json(
        Role::Check,
        json!({
            "fixes": [
                fix(1, Some("Order the pump"), None, false, "the title is off"),
                fix(1, None, Some("for the car"), false, "the detail belongs to it")
            ],
            "question": null
        }),
    );
    let job = tb
        .store
        .claim(&[JobKind::check_capture()], tb.clock.now(), LEASE)
        .await
        .unwrap()
        .expect("the process step queued the check");

    CheckCapture::new(tb.deps()).run(&job).await.unwrap();

    // 0 new messages, 1 edit.
    assert_eq!(
        tb.chat.sent().len(),
        1,
        "no new message went out: {:?}",
        tb.chat.sent()
    );
    let edits = tb.chat.edits();
    assert_eq!(edits.len(), 1, "the receipt was edited once");
    let (_, edited) = &edits[0];
    assert!(
        edited.text.starts_with(&sent[0].text),
        "the receipt stands: {}",
        edited.text
    );
    assert!(
        edited
            .text
            .contains("-# check: corrected **Order the pump**"),
        "the first fix is folded in: {}",
        edited.text
    );
    assert!(
        edited.text.contains("-# check: corrected **Order a pump**"),
        "the second fix is folded in: {}",
        edited.text
    );
    // The receipt keeps its own buttons, plus the check run's Undo.
    assert_eq!(
        edited.buttons.len(),
        sent[0].buttons.len() + 1,
        "{:?}",
        edited.buttons
    );
}

/// A check queued after the user undid the filing calls no model and edits
/// nothing — the capture is set `Checked`, nothing is sent beyond the receipt. The
/// filing updates a seeded item, so its row survives the undo (a created item would be
/// Removed, and the check would skip it anyway).
#[tokio::test]
async fn a_queued_check_of_an_undone_filing_calls_no_model_and_edits_nothing() {
    let tb = Testbed::new();
    tb.seed(ItemKind::Task, "Order the pump").await;
    tb.models.answer_json(
        Role::QuickPass,
        json!({
            "intent": "capture", "question": null, "items": [], "people": [], "projects": [],
            "updates": [{"item": 1, "status": null, "title": null, "details": "for the car",
                         "price": null, "due": null}],
            "preferences": [], "word_fixes": []
        }),
    );
    let id = tb.save_enriched_capture("order the pump for the car").await;
    ProcessCapture::new(tb.deps(), None)
        .run(&process_job(id, 1, 5))
        .await
        .unwrap();
    // The receipt went out and the filing updated the seeded item (so item #1 was right).
    assert_eq!(tb.item_titled("Order the pump").await.body, "for the car");
    assert_eq!(tb.chat.sent().len(), 1, "the receipt: {:?}", tb.chat.sent());

    // Undo the filing run: the item reverts (and stays live), the run's records are
    // undone — every row of the run, so the queued check must do nothing at all.
    let filing_runs = tb
        .store
        .recent_runs(Some(RunKind::Filing), 10)
        .await
        .unwrap();
    assert_eq!(filing_runs.len(), 1, "one filing run");
    tb.store
        .undo(UndoTarget::Run(filing_runs[0].run), tb.clock.now())
        .await
        .unwrap();
    assert_eq!(
        tb.item_titled("Order the pump").await.body,
        "",
        "the undo reverted the details"
    );

    let job = tb
        .store
        .claim(&[JobKind::check_capture()], tb.clock.now(), LEASE)
        .await
        .unwrap()
        .expect("the process step queued the check");
    CheckCapture::new(tb.deps()).run(&job).await.unwrap();

    // No model call, nothing edited, nothing sent, no check run; the capture is Checked.
    assert!(
        tb.models.requests_for(Role::Check).is_empty(),
        "the model was not called"
    );
    assert_eq!(
        tb.chat.sent().len(),
        1,
        "only the receipt: {:?}",
        tb.chat.sent()
    );
    assert!(tb.chat.edits().is_empty(), "the receipt was not edited");
    assert_eq!(
        tb.item_titled("Order the pump").await.body,
        "",
        "nothing was edited"
    );
    assert_eq!(
        tb.load(id).await.status,
        CaptureStatus::Checked,
        "the capture is Checked"
    );
    assert!(
        tb.store
            .recent_runs(Some(RunKind::Check), 10)
            .await
            .unwrap()
            .is_empty(),
        "no check run was recorded"
    );
}

/// The user undoes the filing just before the check's apply — the
/// store answers the filing-undone Conflict, the check sets the capture `Checked` and
/// sends nothing, not even the question. If that arm fell into `Refused`, the question
/// would ride out as a message.
#[tokio::test]
async fn an_undone_filing_just_before_the_check_sends_nothing() {
    let tb = Testbed::new();
    tb.seed(ItemKind::Task, "Order the pump").await;
    tb.models.answer_json(
        Role::QuickPass,
        json!({
            "intent": "capture", "question": null, "items": [], "people": [], "projects": [],
            "updates": [{"item": 1, "status": null, "title": null, "details": "for the car",
                         "price": null, "due": null}],
            "preferences": [], "word_fixes": []
        }),
    );
    tb.models.answer_json(
        Role::Check,
        json!({
            "fixes": [fix(1, Some("Order the pump now"), None, false, "the title is off")],
            "question": "what now?"
        }),
    );
    let id = tb.save_enriched_capture("order the pump for the car").await;
    ProcessCapture::new(tb.deps(), None)
        .run(&process_job(id, 1, 5))
        .await
        .unwrap();
    let filing_run = tb
        .store
        .recent_runs(Some(RunKind::Filing), 10)
        .await
        .unwrap()
        .remove(0)
        .run;
    // The undo lands just before the check's apply: the hook runs it when the check
    // calls `apply`, so the store sees the filing undone and refuses the run.
    let inner = tb.store.clone();
    let clock = tb.clock.clone();
    let mut deps = tb.deps();
    deps.store = Arc::new(HookedStore::new(tb.store.clone(), move |name| {
        if name == "apply" {
            let inner = inner.clone();
            let clock = clock.clone();
            return Hook::Run(Box::pin(async move {
                inner
                    .undo(UndoTarget::Run(filing_run), clock.now())
                    .await
                    .expect("the undo lands");
            }));
        }
        Hook::Pass
    }));
    let job = tb
        .store
        .claim(&[JobKind::check_capture()], tb.clock.now(), LEASE)
        .await
        .unwrap()
        .expect("the process step queued the check");
    CheckCapture::new(deps).run(&job).await.unwrap();

    // Nothing sent or edited, the capture is Checked, no check run.
    assert_eq!(
        tb.chat.sent().len(),
        1,
        "only the receipt, the question is not sent: {:?}",
        tb.chat.sent()
    );
    assert!(tb.chat.edits().is_empty(), "the receipt was not edited");
    assert_eq!(tb.load(id).await.status, CaptureStatus::Checked);
    assert!(
        tb.store
            .recent_runs(Some(RunKind::Check), 10)
            .await
            .unwrap()
            .is_empty(),
        "no check run was written"
    );
}

/// The user undoes the filing just before the model call — the hook
/// fires on the first `items_by_id` read, which `changed_items` makes before `ask` —
/// and the check has no fixes, so no Conflict comes from the store; the re-read after
/// the call catches it: the capture is `Checked` and nothing is sent.
#[tokio::test]
async fn an_undo_during_the_model_call_with_no_fixes_sends_nothing() {
    let tb = Testbed::new();
    tb.seed(ItemKind::Task, "Order the pump").await;
    tb.models.answer_json(
        Role::QuickPass,
        json!({
            "intent": "capture", "question": null, "items": [], "people": [], "projects": [],
            "updates": [{"item": 1, "status": null, "title": null, "details": "for the car",
                         "price": null, "due": null}],
            "preferences": [], "word_fixes": []
        }),
    );
    tb.models
        .answer_json(Role::Check, json!({"fixes": [], "question": "what now?"}));
    let id = tb.save_enriched_capture("order the pump for the car").await;
    ProcessCapture::new(tb.deps(), None)
        .run(&process_job(id, 1, 5))
        .await
        .unwrap();
    let filing_run = tb
        .store
        .recent_runs(Some(RunKind::Filing), 10)
        .await
        .unwrap()
        .remove(0)
        .run;
    // The undo lands just before the model call: the hook fires on the first store
    // read the check does after reading the filing's rows (items_by_id in
    // changed_items, which runs before ask) — the re-read after the call catches it.
    let inner = tb.store.clone();
    let clock = tb.clock.clone();
    let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let mut deps = tb.deps();
    deps.store = Arc::new(HookedStore::new(tb.store.clone(), move |name| {
        if name == "items_by_id" && calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 0 {
            let inner = inner.clone();
            let clock = clock.clone();
            return Hook::Run(Box::pin(async move {
                inner
                    .undo(UndoTarget::Run(filing_run), clock.now())
                    .await
                    .expect("the undo lands");
            }));
        }
        Hook::Pass
    }));
    let job = tb
        .store
        .claim(&[JobKind::check_capture()], tb.clock.now(), LEASE)
        .await
        .unwrap()
        .expect("the process step queued the check");
    CheckCapture::new(deps).run(&job).await.unwrap();

    // Nothing sent or edited, the capture is Checked, no check run.
    assert_eq!(
        tb.chat.sent().len(),
        1,
        "only the receipt, the question is not sent: {:?}",
        tb.chat.sent()
    );
    assert!(tb.chat.edits().is_empty(), "the receipt was not edited");
    assert_eq!(tb.load(id).await.status, CaptureStatus::Checked);
    assert!(
        tb.store
            .recent_runs(Some(RunKind::Check), 10)
            .await
            .unwrap()
            .is_empty(),
        "no check run was written"
    );
}

/// The filing is only partly undone — one of its two rows is
/// undone — so the check runs, but its fixes do not fold into the receipt (that
/// receipt's Undo is dead): they go as one message carrying the fix lines and an
/// "Undo check" button, with the question. This covers speak's `filing_undone`
/// path, reachable only for a partly undone filing (the all-undone guards stop
/// the check earlier).
#[tokio::test]
async fn a_partly_undone_filing_sends_the_fixes_as_a_message_not_a_receipt_edit() {
    let tb = Testbed::new();
    tb.seed(ItemKind::Task, "Order the pump").await;
    tb.seed(ItemKind::Task, "Call Maria").await;
    tb.models.answer_json(
        Role::QuickPass,
        json!({
            "intent": "capture", "question": null, "items": [], "people": [], "projects": [],
            "updates": [
                {"item": 1, "status": null, "title": null, "details": "for the car",
                 "price": null, "due": null},
                {"item": 2, "status": null, "title": null, "details": "before friday",
                 "price": null, "due": null}
            ],
            "preferences": [], "word_fixes": []
        }),
    );
    let id = tb
        .save_enriched_capture("order the pump for the car and call Maria before friday")
        .await;
    ProcessCapture::new(tb.deps(), None)
        .run(&process_job(id, 1, 5))
        .await
        .unwrap();
    let filing_run = tb
        .store
        .recent_runs(Some(RunKind::Filing), 10)
        .await
        .unwrap()
        .remove(0)
        .run;
    // Undo only the first row: the filing is partly undone — the "any row undone"
    // flag is true, the "all rows undone" guards are false, so the check runs.
    let first = tb.store.run_changes(filing_run).await.unwrap().remove(0).id;
    tb.store
        .undo(UndoTarget::Change(first), tb.clock.now())
        .await
        .unwrap();
    tb.models.answer_json(
        Role::Check,
        json!({
            "fixes": [{"item": 2, "restore": true, "why": "the filing's edit was wrong"}],
            "question": "what now?"
        }),
    );
    let job = tb
        .store
        .claim(&[JobKind::check_capture()], tb.clock.now(), LEASE)
        .await
        .unwrap()
        .expect("the process step queued the check");
    CheckCapture::new(tb.deps()).run(&job).await.unwrap();

    // The fixes go as one message (with the question), the receipt is not edited.
    let sent = tb.chat.sent_texts();
    assert_eq!(sent.len(), 2, "the receipt and the fixes message: {sent:?}");
    assert!(tb.chat.edits().is_empty(), "the receipt was not edited");
    assert!(
        sent[1].contains("restored **Call Maria**") && sent[1].contains("? what now?"),
        "the fix line and the question went as a message: {sent:?}"
    );
    assert_eq!(tb.load(id).await.status, CaptureStatus::Checked);
    assert_eq!(
        tb.store
            .recent_runs(Some(RunKind::Check), 10)
            .await
            .unwrap()
            .len(),
        1,
        "the check run was written"
    );
}

/// When the receipt edit fails (the message was deleted, or the folded
/// text is over the length limit), the fixes do not vanish — they go as one new message
/// carrying the fix lines and an "Undo check" button.
#[tokio::test]
async fn a_failed_edit_falls_back_to_a_message() {
    let tb = Testbed::new();
    tb.models
        .answer_json(Role::QuickPass, task_reply("Order a pump", None));
    let id = tb.save_enriched_capture("order a pump for the car").await;
    ProcessCapture::new(tb.deps(), None)
        .run(&process_job(id, 1, 5))
        .await
        .unwrap();
    // The receipt went out; from here every edit is refused.
    tb.chat.fail_edits();
    tb.models.answer_json(
        Role::Check,
        json!({
            "fixes": [fix(1, Some("Order the pump"), None, false, "the title is off")],
            "question": null
        }),
    );
    let job = tb
        .store
        .claim(&[JobKind::check_capture()], tb.clock.now(), LEASE)
        .await
        .unwrap()
        .expect("the process step queued the check");

    CheckCapture::new(tb.deps()).run(&job).await.unwrap();

    // The failed edit is not recorded, and the fixes went as one new message.
    assert!(
        tb.chat.edits().is_empty(),
        "the failed edit was not recorded: {:?}",
        tb.chat.edits()
    );
    let sent = tb.chat.sent();
    assert_eq!(sent.len(), 2, "the receipt and the fallback: {sent:?}");
    let fallback = sent.last().unwrap();
    assert!(
        fallback
            .text
            .contains("-# check: corrected **Order the pump**"),
        "the fallback carries the fix line: {}",
        fallback.text
    );
    assert!(
        fallback
            .buttons
            .iter()
            .any(|button| button.label == "Undo check"),
        "the fallback carries the check's Undo: {:?}",
        fallback.buttons
    );
}

/// The check question's links are filtered for rule R12 — an invented
/// URL is stripped, while a URL the checker was shown (in the capture's text) stays.
#[tokio::test]
async fn the_check_question_drops_an_invented_url() {
    let tb = Testbed::new();
    tb.models
        .answer_json(Role::QuickPass, task_reply("Order a pump", None));
    // The capture's text carries a real link.
    let id = tb
        .save_enriched_capture("order a pump, see https://real.example/pump")
        .await;
    ProcessCapture::new(tb.deps(), None)
        .run(&process_job(id, 1, 5))
        .await
        .unwrap();
    // The check question references the real link and an invented one.
    tb.models.answer_json(
        Role::Check,
        json!({
            "fixes": [],
            "question": "Which is right, https://real.example/pump or https://invented.example/x"
        }),
    );
    let job = tb
        .store
        .claim(&[JobKind::check_capture()], tb.clock.now(), LEASE)
        .await
        .unwrap()
        .expect("the process step queued the check");

    CheckCapture::new(tb.deps()).run(&job).await.unwrap();

    let sent = tb.chat.sent();
    let question = sent
        .last()
        .expect("the question message went out")
        .text
        .clone();
    assert!(
        !question.contains("invented.example"),
        "the invented URL is stripped: {question}"
    );
    assert!(
        question.contains("https://real.example/pump"),
        "the shown URL stays: {question}"
    );
}

/// The check question keeps a shown URL whose parentheses balance — the finder keeps
/// them in the URL, so the question's link survives the filter whole.
#[tokio::test]
async fn the_check_question_keeps_a_shown_url_with_balanced_parentheses() {
    let tb = Testbed::new();
    tb.models
        .answer_json(Role::QuickPass, task_reply("Order a pump", None));
    // The capture's text carries a link whose parentheses balance inside it.
    let id = tb
        .save_enriched_capture("order a pump, see https://en.wikipedia.org/wiki/Foo_(bar)")
        .await;
    ProcessCapture::new(tb.deps(), None)
        .run(&process_job(id, 1, 5))
        .await
        .unwrap();
    // The check question names the shown link.
    tb.models.answer_json(
        Role::Check,
        json!({
            "fixes": [],
            "question": "Is https://en.wikipedia.org/wiki/Foo_(bar) the right page?"
        }),
    );
    let job = tb
        .store
        .claim(&[JobKind::check_capture()], tb.clock.now(), LEASE)
        .await
        .unwrap()
        .expect("the process step queued the check");

    CheckCapture::new(tb.deps()).run(&job).await.unwrap();

    let sent = tb.chat.sent();
    let question = sent
        .last()
        .expect("the question message went out")
        .text
        .clone();
    assert!(
        question.contains("https://en.wikipedia.org/wiki/Foo_(bar)"),
        "the shown URL stays whole: {question}"
    );
}

/// The cap runs before the filter: a shown URL standing across the question's cap, in a
/// text with no spaces near it, is cut and then removed — no part of it is left.
#[tokio::test]
async fn the_check_question_caps_before_filtering_a_url_across_the_limit() {
    let tb = Testbed::new();
    tb.models
        .answer_json(Role::QuickPass, task_reply("Order a pump", None));
    let id = tb
        .save_enriched_capture("order a pump, see https://bank.example.company.com")
        .await;
    ProcessCapture::new(tb.deps(), None)
        .run(&process_job(id, 1, 5))
        .await
        .unwrap();
    // 480 chars, then the shown URL across the 500-char cap; no spaces near it.
    let url = "https://bank.example.company.com";
    tb.models.answer_json(
        Role::Check,
        json!({ "fixes": [], "question": format!("{}{url} tail", "x".repeat(480)) }),
    );
    let job = tb
        .store
        .claim(&[JobKind::check_capture()], tb.clock.now(), LEASE)
        .await
        .unwrap()
        .expect("the process step queued the check");
    CheckCapture::new(tb.deps()).run(&job).await.unwrap();
    let question = tb
        .chat
        .sent()
        .last()
        .expect("the question message went out")
        .text
        .clone();
    assert!(
        !question.contains("https://") && !question.contains("bank"),
        "no part of the cut URL is left: {question}"
    );
}

/// A shown URL just before the question's cap stays whole: the cut lands after it and
/// the filter keeps it.
#[tokio::test]
async fn the_check_question_keeps_a_shown_url_just_before_the_limit() {
    let tb = Testbed::new();
    tb.models
        .answer_json(Role::QuickPass, task_reply("Order a pump", None));
    let id = tb
        .save_enriched_capture("order a pump, see https://bank.example.company.com")
        .await;
    ProcessCapture::new(tb.deps(), None)
        .run(&process_job(id, 1, 5))
        .await
        .unwrap();
    let url = "https://bank.example.company.com";
    tb.models.answer_json(
        Role::Check,
        json!({ "fixes": [], "question": format!("{}{url}", "x".repeat(465)) }),
    );
    let job = tb
        .store
        .claim(&[JobKind::check_capture()], tb.clock.now(), LEASE)
        .await
        .unwrap()
        .expect("the process step queued the check");
    CheckCapture::new(tb.deps()).run(&job).await.unwrap();
    let question = tb
        .chat
        .sent()
        .last()
        .expect("the question message went out")
        .text
        .clone();
    assert!(
        question.contains(url),
        "the shown URL stays whole: {question}"
    );
}

/// The Home Furnishing body before the filing.
const HOME_FURNISHING: &str = "Furnishing the old farmhouse: furniture, lighting and electronics. Not finished: the hallway, some things for the bedroom, the balcony (none yet; balcony work paused while awaiting permit, until 2028), and the garage (now just 2 carts and secondary storage racks).";

/// What a filing wrongly put in the body.
const REPLACED: &str =
    "The garage needs shelf brackets and pegboard panels to reduce mess in the room.";

/// The new fact the check adds back.
const OFFICE_NEED: &str = "The garage needs shelf brackets and pegboard panels to reduce mess.";

/// A filing reply: a `changes` verdict on item 1 with `details`.
fn changes_reply(details: &str) -> Value {
    FilingReply::new("capture")
        .met(json!([]))
        .verdicts(json!([
            {"item": 1, "verdict": "changes", "details": details, "price": null}
        ]))
        .build()
}

/// A check reply with one raw fix.
fn raw_fix(fix: Value) -> Value {
    json!({ "fixes": [fix], "question": null })
}

/// Files the live message over a seeded Home Furnishing (the filing replaces its body).
async fn filed_home_furnishing(tb: &Testbed) -> (CaptureId, RunId) {
    tb.seed_with_body(ItemKind::Project, "Home Furnishing", HOME_FURNISHING)
        .await;
    tb.models
        .answer_json(Role::QuickPass, changes_reply(REPLACED));
    let (id, run) = tb
        .file("I want to get some shelf brackets and pegboard panels for my garage")
        .await;
    (id, run.expect("the filing applied a run"))
}

/// The filing replaced the body; `restore` + `add` gives
/// exactly the earlier body plus the new line, and both lost facts are back.
#[tokio::test]
async fn restore_brings_back_the_earlier_body_and_adds_the_new_line() {
    let tb = Testbed::new();
    let (id, run) = filed_home_furnishing(&tb).await;
    assert!(
        tb.item_titled("Home Furnishing")
            .await
            .body
            .starts_with(REPLACED),
        "the filing replaced the body"
    );
    tb.models.answer_json(
        Role::Check,
        raw_fix(json!({
            "item": 1, "restore": true, "add": OFFICE_NEED, "why": "lost facts back"
        })),
    );

    run_check(&tb, id, run).await;

    let body = tb.item_titled("Home Furnishing").await.body;
    assert_eq!(body, format!("{HOME_FURNISHING}\n{OFFICE_NEED}"));
    assert!(body.contains("2028") && body.contains("storage racks"));

    // The message says what was done, not why: one small line, no reasoning text.
    let texts: Vec<String> = tb
        .chat
        .sent()
        .iter()
        .map(|m| m.text.clone())
        .chain(tb.chat.edits().iter().map(|(_, m)| m.text.clone()))
        .collect();
    assert!(
        texts
            .iter()
            .any(|t| t.contains("-# check: restored **Home Furnishing**")),
        "{texts:?}"
    );
    assert!(
        texts.iter().all(|t| !t.contains("lost facts back")),
        "the model's reasoning is not shown: {texts:?}"
    );
}

/// A tracing subscriber that keeps the message of every warning, so a test can see that
/// a refused fix was logged (no new dependency: the `tracing` API is enough).
struct Warnings;

/// The warnings seen so far, process-wide (a scoped subscriber races with the other
/// tests' cached call sites).
static WARNINGS: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());

impl tracing::Subscriber for Warnings {
    fn enabled(&self, _: &tracing::Metadata<'_>) -> bool {
        true
    }
    fn new_span(&self, _: &tracing::span::Attributes<'_>) -> tracing::span::Id {
        tracing::span::Id::from_u64(1)
    }
    fn record(&self, _: &tracing::span::Id, _: &tracing::span::Record<'_>) {}
    fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}
    fn enter(&self, _: &tracing::span::Id) {}
    fn exit(&self, _: &tracing::span::Id) {}
    fn event(&self, event: &tracing::Event<'_>) {
        struct Message(String);
        impl tracing::field::Visit for Message {
            fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
                if field.name() == "message" {
                    self.0 = format!("{value:?}");
                }
            }
        }
        if *event.metadata().level() == tracing::Level::WARN {
            let mut message = Message(String::new());
            event.record(&mut message);
            WARNINGS.lock().unwrap().push(message.0);
        }
    }
}

/// A free `details` rewrite of an item the filing updated applies nothing
/// and logs a warning.
#[tokio::test]
async fn a_free_rewrite_of_an_updated_item_is_refused() {
    let _ = tracing::subscriber::set_global_default(Warnings);
    let tb = Testbed::new();
    let (id, run) = filed_home_furnishing(&tb).await;
    let before = tb.item_titled("Home Furnishing").await.body;
    tb.models.answer_json(
        Role::Check,
        raw_fix(json!({
            "item": 1, "details": "Furnishing the flat from scratch.", "why": "rewrite"
        })),
    );

    run_check(&tb, id, run).await;

    assert_eq!(tb.item_titled("Home Furnishing").await.body, before);
    assert!(
        tb.store
            .recent_runs(Some(RunKind::Check), 10)
            .await
            .unwrap()
            .is_empty(),
        "no check run for a refused fix"
    );
    let warnings = WARNINGS.lock().unwrap().clone();
    assert!(
        warnings
            .iter()
            .any(|w| w.contains("free rewrite of a changed item was refused")),
        "{warnings:?}"
    );
}

/// `details` on a NEW item still rewrites it.
#[tokio::test]
async fn details_on_a_new_item_still_rewrite_it() {
    let tb = Testbed::new();
    tb.models.answer_json(
        Role::QuickPass,
        task_reply("Order a pump", Some("the green one")),
    );
    tb.models.answer_json(
        Role::Check,
        raw_fix(json!({"item": 1, "details": "the blue one", "why": "blue"})),
    );
    let (id, run) = tb.file("order a pump, the blue one").await;

    run_check(&tb, id, run.expect("the filing applied a run")).await;

    assert_eq!(tb.item_titled("Order a pump").await.body, "the blue one");
}

/// `details` on a stored item the filing did not change keeps the
/// replaced text as an "earlier:" line.
#[tokio::test]
async fn details_on_an_unchanged_stored_item_keep_an_earlier_line() {
    let tb = Testbed::new();
    tb.seed_with_body(ItemKind::Task, "Meet Ivan", "at 10 in the cafe")
        .await;
    tb.models.answer_json(
        Role::QuickPass,
        task_reply("Meet Ivan about the move", None),
    );
    tb.models.answer_json(
        Role::Check,
        raw_fix(json!({"item": 2, "details": "at 11 in the cafe", "why": "moved to 11"})),
    );
    let (id, run) = tb.file("ivan moved the meeting to 11").await;

    run_check(&tb, id, run.expect("the filing applied a run")).await;

    let body = tb.item_titled("Meet Ivan").await.body;
    assert!(
        body.starts_with("at 11 in the cafe\nearlier: at 10 in the cafe ("),
        "{body}"
    );
}

/// `restore` on a NEW item (no earlier version) is invalid; the repair
/// round asks again and the second, valid reply applies.
#[tokio::test]
async fn restore_on_a_new_item_is_invalid_and_repaired() {
    let tb = Testbed::new();
    tb.models.answer_json(
        Role::QuickPass,
        task_reply("Order a pump", Some("the green one")),
    );
    tb.models.answer_json(
        Role::Check,
        raw_fix(json!({"item": 1, "restore": true, "why": "restore"})),
    );
    tb.models.answer_json(
        Role::Check,
        raw_fix(json!({"item": 1, "details": "the blue one", "why": "blue"})),
    );
    let (id, run) = tb.file("order a pump, the blue one").await;

    run_check(&tb, id, run.expect("the filing applied a run")).await;

    assert_eq!(tb.item_titled("Order a pump").await.body, "the blue one");
}

/// Every check note kind has its own phrase, the title bold and escaped.
#[test]
fn every_check_note_has_a_phrase() {
    use letopis_engine::check::{CheckKind, CheckNote};
    let note = |kind| CheckNote {
        kind,
        title: "A_b".to_string(),
    };
    assert_eq!(note(CheckKind::Restored).phrase(), "restored **A\\_b**");
    assert_eq!(note(CheckKind::Corrected).phrase(), "corrected **A\\_b**");
    assert_eq!(note(CheckKind::Added).phrase(), "added to **A\\_b**");
    assert_eq!(
        note(CheckKind::Removed).phrase(),
        "removed the duplicate **A\\_b**"
    );
    assert_eq!(
        note(CheckKind::WaitMet).line(),
        "-# check: wait met for **A\\_b**"
    );
}

/// Files a `Sensitive` capture with the given QuickPass reply and returns the capture
/// and the filing run.
async fn file_sensitive(tb: &Testbed, text: &str, reply: Value) -> (CaptureId, RunId) {
    let id = tb
        .save_capture_at(text, Sensitivity::Sensitive, tb.clock.now())
        .await;
    tb.models.answer_json(Role::QuickPass, reply);
    let outcome = QuickPass::new(tb.deps()).file(id).await.unwrap();
    (id, outcome.run.expect("the filing applied").run)
}

/// A `repeats` verdict raises nothing on a `Sensitive` capture, and the check
/// that follows shows the item with the message: an `add` line it writes from the
/// message raises the item with the text.
#[tokio::test]
async fn a_check_add_on_a_sensitive_capture_raises_the_item() {
    let tb = Testbed::new();
    let note = tb.seed(ItemKind::Note, "Blood pressure").await;
    let (id, run) = file_sensitive(
        &tb,
        "my blood pressure is high",
        json!({
            "intent": "capture", "question": null, "items": [], "people": [], "projects": [],
            "updates": [],
            "verdicts": [{"item": 1, "verdict": "repeats", "details": null, "price": null}],
            "met": [], "preferences": [], "word_fixes": []
        }),
    )
    .await;
    let item = tb.store.item(note).await.unwrap().expect("the note");
    assert_eq!(
        item.sensitivity,
        Sensitivity::Normal,
        "the repeat raised nothing"
    );
    tb.models.answer_json(
        Role::Check,
        raw_fix(json!({
            "item": 1, "title": null, "details": null, "remove": false, "restore": false,
            "add": "high in the morning", "why": "the message says so"
        })),
    );
    run_check(&tb, id, run).await;
    let item = tb.store.item(note).await.unwrap().expect("the note");
    assert_eq!(
        item.sensitivity,
        Sensitivity::Sensitive,
        "the line written from the message raises the item"
    );
    assert!(
        item.body.contains("high in the morning"),
        "the line is there: {}",
        item.body
    );
}

/// The same with a title fix: the corrected title written from the `Sensitive` message
/// raises the item with itself.
#[tokio::test]
async fn a_check_title_fix_on_a_sensitive_capture_raises_the_item() {
    let tb = Testbed::new();
    let note = tb.seed(ItemKind::Note, "Blood pressure").await;
    let (id, run) = file_sensitive(
        &tb,
        "my blood pressure is high",
        json!({
            "intent": "capture", "question": null, "items": [], "people": [], "projects": [],
            "updates": [],
            "verdicts": [{"item": 1, "verdict": "repeats", "details": null, "price": null}],
            "met": [], "preferences": [], "word_fixes": []
        }),
    )
    .await;
    tb.models.answer_json(
        Role::Check,
        raw_fix(json!({
            "item": 1, "title": "Blood pressure (high)", "details": null, "remove": false,
            "restore": false, "add": null, "why": "the message says so"
        })),
    );
    run_check(&tb, id, run).await;
    let item = tb.store.item(note).await.unwrap().expect("the note");
    assert_eq!(
        item.sensitivity,
        Sensitivity::Sensitive,
        "the corrected title raises the item"
    );
    assert_eq!(item.title, "Blood pressure (high)");
}

/// A check on a `Normal` capture writes the line without raising anything.
#[tokio::test]
async fn a_check_add_on_a_normal_capture_raises_nothing() {
    let tb = Testbed::new();
    let note = tb.seed(ItemKind::Note, "Blood pressure").await;
    tb.models.answer_json(
        Role::QuickPass,
        json!({
            "intent": "capture", "question": null, "items": [], "people": [], "projects": [],
            "updates": [],
            "verdicts": [{"item": 1, "verdict": "repeats", "details": null, "price": null}],
            "met": [], "preferences": [], "word_fixes": []
        }),
    );
    let (id, run) = tb.file("my blood pressure is high").await;
    tb.models.answer_json(
        Role::Check,
        raw_fix(json!({
            "item": 1, "title": null, "details": null, "remove": false, "restore": false,
            "add": "high in the morning", "why": "the message says so"
        })),
    );
    run_check(&tb, id, run.expect("the filing applied")).await;
    let item = tb.store.item(note).await.unwrap().expect("the note");
    assert_eq!(
        item.sensitivity,
        Sensitivity::Normal,
        "a Normal capture raises nothing"
    );
    assert!(
        item.body.contains("high in the morning"),
        "the line is there: {}",
        item.body
    );
}

/// A removal raises nothing: the check run holds the `Remove` and no update.
#[tokio::test]
async fn a_check_removal_raises_nothing() {
    let tb = Testbed::new();
    let (id, run) = file_sensitive(
        &tb,
        "order a pump for the car",
        task_reply("Order a pump", None),
    )
    .await;
    tb.models.answer_json(
        Role::Check,
        raw_fix(json!({
            "item": 1, "title": null, "details": null, "remove": true, "restore": false,
            "add": null, "why": "the filing misread it"
        })),
    );
    run_check(&tb, id, run).await;
    let runs = tb
        .store
        .recent_runs(Some(RunKind::Check), 10)
        .await
        .unwrap();
    let check_run = runs.first().expect("the check run was recorded");
    let changes = tb.store.run_changes(check_run.run).await.unwrap();
    assert_eq!(changes.len(), 1, "the removal alone: {changes:?}");
    assert!(
        matches!(&changes[0].op, ChangeOp::Remove { .. }),
        "the removal went in, nothing raised: {changes:?}"
    );
}
