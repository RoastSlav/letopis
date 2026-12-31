//! The golden-set runner: `letopis eval` over cases with a fake LLM
//! — the table and the total, the `--min` exit codes, Sensitive cases filing at
//! Sensitive, updates to seeded items scoring, the real store staying untouched
//! and the `eval` job: the report to the user, the
//! report in `kv`, and the cases that got worse by number.

// Test code fails loudly on broken preconditions; R6's ban on unwrap/expect/panic is for
// library code (same reason as the testkit's crate-level allow).
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use common::Testbed;
use jiff::{SignedDuration, Timestamp};
use letopis_core::chat::{Command, MessageRef, Outbound};
use letopis_core::error::ChatError;
use letopis_core::golden::{GoldenExpected, GoldenItem, GoldenKind, NewGoldenCase};
use letopis_core::ids::JobId;
use letopis_core::item::{ItemKind, ItemStatus, Provenance, Sensitivity};
use letopis_core::job::{Job, JobKind};
use letopis_core::model::Role;
use letopis_core::ports::{
    CaptureRepo, ChangeLogRead, Clock, GoldenRepo, ItemRead, JobQueue, KvStore, TurnRepo,
};
use letopis_core::turn::{Speaker, Turn};
use letopis_engine::commands::Commands;
use letopis_engine::deps::Store;
use letopis_engine::eval::{EvalJob, ScratchStores, is_below, render_json, render_table, run};
use letopis_engine::worker::{JobHandler, Worker};
use letopis_testkit::MemoryStore;
use letopis_testkit::filing::{FilingItem, FilingReply};
use serde_json::{Value, json};
use std::sync::Arc;

/// A fresh in-memory store per case: the scratch factory the runner and the hub
/// wire.
fn scratch() -> ScratchStores {
    Arc::new(|| -> Arc<dyn Store> { Arc::new(MemoryStore::new()) })
}

/// An expected item: open, extracted, no anchor, topics, project or person.
fn exp(kind: ItemKind, title: &str) -> GoldenExpected {
    GoldenExpected {
        kind: Some(kind),
        title: title.to_string(),
        status: Some(ItemStatus::Open),
        due: None,
        repeat: None,
        topics: Vec::new(),
        project: None,
        person: None,
        provenance: Provenance::Extracted,
        strength: None,
        waiting_on: None,
        update_of: None,
    }
}

/// A snapshot of an item the case refers to: open, no anchor, no price or link.
fn snap(kind: ItemKind, title: &str) -> GoldenItem {
    GoldenItem {
        kind,
        title: title.to_string(),
        body: None,
        status: ItemStatus::Open,
        due: None,
        waiting_on: None,
        price: None,
        strength: None,
        url: None,
    }
}

/// A filing case: the message and the expected items, Normal sensitivity.
fn filing_case(capture: &str, expected: Vec<GoldenExpected>) -> NewGoldenCase {
    NewGoldenCase {
        kind: GoldenKind::Filing,
        capture_text: capture.to_string(),
        conversation: Vec::new(),
        items: Vec::new(),
        expected,
        answer_note: None,
        sensitivity: Sensitivity::Normal,
        source_run: None,
    }
}

/// A filing reply that creates one item of `kind` titled `title`, no refs.
fn create_reply(kind: &str, title: &str) -> Value {
    FilingReply::new("capture")
        .item(FilingItem::new(kind, title))
        .build()
}

/// Two cases over a fake LLM — the table and the total, and the
/// `--min` exit codes (below → 1, at or above → 0).
#[tokio::test]
async fn the_runner_scores_two_cases_and_prints_a_table() {
    let tb = Testbed::new();
    let now = tb.clock.now();
    // Case 1: the model files the task exactly.
    tb.store
        .add_golden(
            filing_case(
                "remind me to fix the welder pump",
                vec![exp(ItemKind::Task, "Fix the welder pump")],
            ),
            now,
        )
        .await
        .unwrap();
    // Case 2: an answer case — nothing expected; the model files an extra item.
    tb.store
        .add_golden(
            NewGoldenCase {
                kind: GoldenKind::Answer,
                capture_text: "from the expenses import".to_string(),
                conversation: Vec::new(),
                items: Vec::new(),
                expected: Vec::new(),
                answer_note: Some("answers what that import contained; files nothing".to_string()),
                sensitivity: Sensitivity::Normal,
                source_run: None,
            },
            now,
        )
        .await
        .unwrap();
    tb.models
        .answer_json(Role::QuickPass, create_reply("task", "Fix the welder pump"));
    tb.models
        .answer_json(Role::QuickPass, create_reply("note", "Something extra"));

    let cases = tb.store.golden_cases().await.unwrap();
    let report = run(&tb.deps(), &cases, &scratch()).await;
    assert_eq!(report.cases.len(), 2);
    assert_eq!(
        report.cases[0].score,
        Some(1.0),
        "the exact filing scores 1"
    );
    assert_eq!(report.cases[1].score, Some(0.0), "an extra item scores 0");
    assert_eq!(report.cases[1].first_mismatch, Some("extra item"));
    assert_eq!(report.total, 0.5);

    let table = render_table(&report);
    assert!(table.contains("total: 0.50 (2 cases)"), "{table}");
    assert!(table.contains("(extra item)"), "{table}");
    assert!(
        table.contains("remind me to fix the welder pump"),
        "{table}"
    );

    // The exit codes: `--min` exits 1 below the score, 0 at or above it.
    assert!(is_below(&report, 0.6), "0.50 is below 0.6");
    assert!(!is_below(&report, 0.5), "0.50 is not below 0.50");

    // The JSON for machines carries the same numbers.
    let value: Value = serde_json::from_str(&render_json(&report)).unwrap();
    assert_eq!(value["total"], json!(0.5));
    assert_eq!(value["cases"][0]["score"], json!(1.0));
    assert_eq!(value["cases"][1]["first_mismatch"], json!("extra item"));
}

/// A `Sensitive` case files at `Sensitive` — every model request
/// carries it, so only a local provider can answer.
#[tokio::test]
async fn a_sensitive_case_files_at_sensitive() {
    let tb = Testbed::new();
    let now = tb.clock.now();
    let mut case = filing_case(
        "remind me to fix the welder pump",
        vec![exp(ItemKind::Task, "Fix the welder pump")],
    );
    case.sensitivity = Sensitivity::Sensitive;
    tb.store.add_golden(case, now).await.unwrap();
    tb.models
        .answer_json(Role::QuickPass, create_reply("task", "Fix the welder pump"));

    let cases = tb.store.golden_cases().await.unwrap();
    let report = run(&tb.deps(), &cases, &scratch()).await;
    assert_eq!(report.cases[0].score, Some(1.0));
    let requests = tb.models.requests_for(Role::QuickPass);
    assert!(!requests.is_empty(), "the case made a model call");
    assert!(
        requests
            .iter()
            .all(|request| request.sensitivity == Sensitivity::Sensitive),
        "a Sensitive case files at Sensitive: {:?}",
        requests
    );
}

/// Nothing is written to the real store — the run touches only
/// scratch stores, whatever the cases do.
#[tokio::test]
async fn the_real_store_is_untouched() {
    let tb = Testbed::new();
    let now = tb.clock.now();
    tb.store
        .add_golden(
            filing_case(
                "remind me to fix the welder pump",
                vec![exp(ItemKind::Task, "Fix the welder pump")],
            ),
            now,
        )
        .await
        .unwrap();
    // Sentinels in the real store: an item, a capture, a turn, some kv state.
    let sentinel = tb.seed(ItemKind::Note, "Sentinel").await;
    tb.save_enriched_capture("a real capture").await;
    tb.store
        .add_turn(&Turn {
            id: letopis_core::ids::TurnId::new(),
            channel: "dm".to_string(),
            speaker: Speaker::User,
            text: "a real turn".to_string(),
            capture: None,
            sensitivity: Default::default(),
            at: now,
        })
        .await
        .unwrap();
    tb.store.kv_set("sentinel", &json!("kept")).await.unwrap();

    let cases = tb.store.golden_cases().await.unwrap();
    // The sentinel seeding above is one user run; the eval must add none.
    let runs_before = tb.store.recent_runs(None, 10).await.unwrap().len();
    let report = run(&tb.deps(), &cases, &scratch()).await;
    assert_eq!(report.cases.len(), 1);

    // The real store is exactly as it was.
    let items = tb
        .store
        .list_items(&letopis_core::ports::ItemQuery::default())
        .await
        .unwrap();
    assert_eq!(items.len(), 1, "no item was filed into the real store");
    assert_eq!(items[0].id, sentinel);
    let captures = tb
        .store
        .recent_captures(Timestamp::UNIX_EPOCH, 100)
        .await
        .unwrap();
    assert_eq!(
        captures.len(),
        1,
        "no capture was saved into the real store"
    );
    let runs_after = tb.store.recent_runs(None, 10).await.unwrap().len();
    assert_eq!(
        runs_before, runs_after,
        "no run was applied during the eval"
    );
    let turns = tb
        .store
        .recent_turns("dm", Timestamp::UNIX_EPOCH, 100)
        .await
        .unwrap();
    assert_eq!(turns.len(), 1, "no turn was added to the real store");
    assert_eq!(
        tb.store.kv_get("sentinel").await.unwrap(),
        Some(json!("kept"))
    );
    assert_eq!(tb.store.golden_cases().await.unwrap().len(), 1);
}

/// The seeding: a case whose items were seeded runs its
/// update against them — the update to the seeded item is the expected result,
/// and a new item instead would score 0 (the scorer's rule, end to end).
#[tokio::test]
async fn an_update_to_a_seeded_item_scores() {
    let tb = Testbed::new();
    let now = tb.clock.now();
    let mut case = filing_case(
        "add the info to each one",
        vec![exp(ItemKind::Intention, "Presence sensor")],
    );
    case.items = vec![snap(ItemKind::Intention, "Presence sensor")];
    tb.store.add_golden(case, now).await.unwrap();
    // The model updates numbered item #1 — the seeded intention — with details.
    tb.models.answer_json(
        Role::QuickPass,
        json!({
            "intent": "capture", "question": null, "items": [], "people": [], "projects": [],
            "updates": [{
                "item": 1, "status": null, "title": null,
                "details": "a presence sensor for the hallway", "price": null, "due": null
            }],
            "preferences": [], "word_fixes": []
        }),
    );

    let cases = tb.store.golden_cases().await.unwrap();
    let report = run(&tb.deps(), &cases, &scratch()).await;
    assert_eq!(
        report.cases[0].score,
        Some(1.0),
        "the update to the seeded item is the expected result"
    );
}

/// A case whose expectation names a seeded item but the model files a new one
/// instead scores 0: "4 updates, 0 new items" is a real expectation (the
/// updates-count addition, end to end).
#[tokio::test]
async fn a_new_item_instead_of_an_update_scores_zero() {
    let tb = Testbed::new();
    let now = tb.clock.now();
    let mut case = filing_case(
        "add the info to each one",
        vec![exp(ItemKind::Intention, "Presence sensor")],
    );
    case.items = vec![snap(ItemKind::Intention, "Presence sensor")];
    tb.store.add_golden(case, now).await.unwrap();
    // The model files a new item with the same title instead of updating.
    tb.models.answer_json(
        Role::QuickPass,
        create_reply("intention", "Presence sensor"),
    );

    let cases = tb.store.golden_cases().await.unwrap();
    let report = run(&tb.deps(), &cases, &scratch()).await;
    assert_eq!(
        report.cases[0].score,
        Some(0.0),
        "a new item is not the update"
    );
    assert_eq!(report.cases[0].first_mismatch, Some("missing item"));
}

/// The scorer's `update_of` end to end: the expectation names the seeded item it
/// must update, and the runner carries each produced update's seeded title
/// through (`Produced::seeded_title`). The note is the search hit (number 1), the
/// open task continues the list (number 2). A reply that renames and updates the
/// named task scores 1; a reply that updates the note instead scores below 1.
#[tokio::test]
async fn update_of_names_the_seeded_item_the_run_must_update() {
    let tb = Testbed::new();
    let now = tb.clock.now();
    let mut case = filing_case(
        "the welder pump is rattling",
        vec![GoldenExpected {
            kind: Some(ItemKind::Task),
            title: "Fix the dryer vent".to_string(),
            status: Some(ItemStatus::Open),
            due: None,
            repeat: None,
            topics: Vec::new(),
            project: None,
            person: None,
            provenance: Provenance::Extracted,
            strength: None,
            waiting_on: None,
            update_of: Some("Dryer vent".to_string()),
        }],
    );
    case.items = vec![
        snap(ItemKind::Note, "Welder pump"),
        snap(ItemKind::Task, "Dryer vent"),
    ];
    tb.store.add_golden(case.clone(), now).await.unwrap();
    tb.clock.advance(SignedDuration::from_secs(1));
    tb.store.add_golden(case, tb.clock.now()).await.unwrap();
    // Case 1: the reply renames and updates number 2 — the named task.
    tb.models.answer_json(
        Role::QuickPass,
        json!({
            "intent": "capture", "question": null, "items": [], "people": [], "projects": [],
            "updates": [{
                "item": 2, "status": null, "title": "Fix the dryer vent",
                "details": "the hose is cracked", "price": null, "due": null
            }],
            "verdicts": [{"item": 1, "verdict": "unrelated", "details": null, "price": null}],
            "preferences": [], "word_fixes": []
        }),
    );
    // Case 2: the reply updates number 1 — the note, not the named task.
    tb.models.answer_json(
        Role::QuickPass,
        json!({
            "intent": "capture", "question": null, "items": [], "people": [], "projects": [],
            "updates": [{
                "item": 1, "status": null, "title": "Fix the dryer vent",
                "details": "the hose is cracked", "price": null, "due": null
            }],
            "verdicts": [{"item": 1, "verdict": "unrelated", "details": null, "price": null}],
            "preferences": [], "word_fixes": []
        }),
    );

    let cases = tb.store.golden_cases().await.unwrap();
    let report = run(&tb.deps(), &cases, &scratch()).await;
    assert_eq!(
        report.cases[0].score,
        Some(1.0),
        "the update of the named seeded item is the expected result"
    );
    assert!(
        report.cases[1].score.unwrap_or(1.0) < 1.0,
        "an update of another seeded item is not the named one: {:?}",
        report.cases[1]
    );
    // The expectation matched nothing at all: a wrongly matched item would be a
    // field miss, not a missing item.
    assert_eq!(
        report.cases[1].first_mismatch,
        Some("missing item"),
        "the expectation matched nothing: {:?}",
        report.cases[1]
    );
}

/// A claimed-style `eval` job.
fn eval_job() -> Job {
    Job {
        id: JobId::new(),
        kind: JobKind::eval(),
        payload: json!({}),
        attempt: 1,
        max_attempts: 3,
        unique_key: None,
    }
}

/// An answer case: nothing expected, the note for a later grader.
fn answer_case(capture: &str, note: &str) -> NewGoldenCase {
    NewGoldenCase {
        kind: GoldenKind::Answer,
        capture_text: capture.to_string(),
        conversation: Vec::new(),
        items: Vec::new(),
        expected: Vec::new(),
        answer_note: Some(note.to_string()),
        sensitivity: Sensitivity::Normal,
        source_run: None,
    }
}

/// The `eval` job: runs the set, sends the user the summary and the table
/// (worst cases first), stores the report in `kv`; a second run compares
/// against the first ("unchanged").
#[tokio::test]
async fn the_eval_job_reports_to_the_owner_and_stores_the_report() {
    let tb = Testbed::new();
    let now = tb.clock.now();
    tb.store
        .add_golden(
            filing_case(
                "remind me to fix the welder pump",
                vec![exp(ItemKind::Task, "Fix the welder pump")],
            ),
            now,
        )
        .await
        .unwrap();
    tb.store
        .add_golden(
            answer_case("from the expenses import", "files nothing"),
            now,
        )
        .await
        .unwrap();
    tb.models
        .answer_json(Role::QuickPass, create_reply("task", "Fix the welder pump"));
    tb.models
        .answer_json(Role::QuickPass, create_reply("note", "Something extra"));

    let job = EvalJob::new(tb.deps(), scratch());
    job.run(&eval_job()).await.unwrap();
    let sent = tb.chat.sent_texts();
    assert_eq!(sent.len(), 1, "one report to the owner");
    assert!(sent[0].contains("Filing tests: 0.50"), "{}", sent[0]);
    assert!(sent[0].contains("no earlier report"), "{}", sent[0]);
    assert!(sent[0].contains("(extra item)"), "{}", sent[0]);
    // Worst cases first: the 0.00 case comes before the 1.00 one.
    let extra_at = sent[0].find("from the expenses import").unwrap();
    let task_at = sent[0].find("remind me to fix the welder pump").unwrap();
    assert!(extra_at < task_at, "worst cases first: {}", sent[0]);
    // The report is stored in kv for the next comparison.
    assert!(tb.store.kv_get("eval:last").await.unwrap().is_some());

    // A second run with the same scores: "unchanged", "was 0.50".
    tb.models
        .answer_json(Role::QuickPass, create_reply("task", "Fix the welder pump"));
    tb.models
        .answer_json(Role::QuickPass, create_reply("note", "Something extra"));
    job.run(&eval_job()).await.unwrap();
    let sent = tb.chat.sent_texts();
    assert_eq!(sent.len(), 2);
    assert!(
        sent[1].contains("Filing tests: 0.50 (was 0.50)"),
        "{}",
        sent[1]
    );
    assert!(sent[1].contains("unchanged"), "{}", sent[1]);
}

/// A run that scores worse lists the cases that got worse by their `/tests`
/// number — the auto-run's "worse on N cases" line.
#[tokio::test]
async fn the_report_lists_the_cases_that_got_worse() {
    let tb = Testbed::new();
    let now = tb.clock.now();
    tb.store
        .add_golden(
            filing_case(
                "remind me to fix the welder pump",
                vec![exp(ItemKind::Task, "Fix the welder pump")],
            ),
            now,
        )
        .await
        .unwrap();
    tb.store
        .add_golden(filing_case("nothing to file here", Vec::new()), now)
        .await
        .unwrap();
    // First run: both perfect — the task files exactly, the chitchat files nothing.
    tb.models
        .answer_json(Role::QuickPass, create_reply("task", "Fix the welder pump"));
    tb.models.answer_json(
        Role::QuickPass,
        json!({
            "intent": "chitchat", "question": null, "items": [], "people": [], "projects": [],
            "updates": [], "preferences": [], "word_fixes": []
        }),
    );
    let job = EvalJob::new(tb.deps(), scratch());
    job.run(&eval_job()).await.unwrap();
    let first = tb.chat.sent_texts();
    assert!(first[0].contains("Filing tests: 1.00"), "{}", first[0]);

    // Second run: case 2 files an extra item instead — worse on #2.
    tb.models
        .answer_json(Role::QuickPass, create_reply("task", "Fix the welder pump"));
    tb.models
        .answer_json(Role::QuickPass, create_reply("note", "Something extra"));
    job.run(&eval_job()).await.unwrap();
    let sent = tb.chat.sent_texts();
    assert!(
        sent[1].contains("Filing tests: 0.50 (was 1.00)"),
        "{}",
        sent[1]
    );
    assert!(sent[1].contains("worse on 1 case (#2)"), "{}", sent[1]);
}

/// `/eval` queues the golden-set run; a second press while one is queued
/// answers "already running" — one at a time.
#[tokio::test]
async fn the_eval_command_queues_one_run_at_a_time() {
    let tb = Testbed::new();
    let now = tb.clock.now();
    tb.store
        .add_golden(
            filing_case(
                "remind me to fix the welder pump",
                vec![exp(ItemKind::Task, "Fix the welder pump")],
            ),
            now,
        )
        .await
        .unwrap();
    let commands = Commands::new(tb.deps());
    let reply = commands
        .run(&Command {
            name: "eval".to_string(),
            options: Vec::new(),
        })
        .await
        .unwrap();
    assert!(
        reply.text.contains("Running the golden set"),
        "{}",
        reply.text
    );
    assert_eq!(
        tb.store
            .queued(&[JobKind::eval()], tb.clock.now())
            .await
            .unwrap(),
        1,
        "the job is queued"
    );
    // A second press: already running, and nothing queued twice.
    let reply = commands
        .run(&Command {
            name: "eval".to_string(),
            options: Vec::new(),
        })
        .await
        .unwrap();
    assert!(reply.text.contains("already running"), "{}", reply.text);
    assert_eq!(
        tb.store
            .queued(&[JobKind::eval()], tb.clock.now())
            .await
            .unwrap(),
        1
    );
}

/// A budget refusal (the hard cap) stops the run: the case reports
/// "budget" and the cases after it are not run.
#[tokio::test]
async fn a_budget_refusal_stops_the_run() {
    let tb = Testbed::new();
    let now = tb.clock.now();
    tb.store
        .add_golden(
            filing_case("the first case", vec![exp(ItemKind::Task, "First")]),
            now,
        )
        .await
        .unwrap();
    tb.store
        .add_golden(
            filing_case("the second case", vec![exp(ItemKind::Task, "Second")]),
            now,
        )
        .await
        .unwrap();
    tb.models.fail(
        Role::QuickPass,
        letopis_core::error::ModelError::BudgetSpent {
            detail: "over the cap".to_string(),
        },
    );
    let cases = tb.store.golden_cases().await.unwrap();
    let report = run(&tb.deps(), &cases, &scratch()).await;
    assert_eq!(
        report.cases.len(),
        1,
        "the run stopped after the refused case"
    );
    assert!(report.budget_stopped);
    assert_eq!(report.cases[0].score, None);
    assert!(
        report.cases[0]
            .error
            .as_deref()
            .unwrap_or("")
            .contains("budget"),
        "{:?}",
        report.cases[0].error
    );
    let table = render_table(&report);
    assert!(table.contains("budget:"), "{table}");
}

/// A budget-stopped run is partial: the message still goes
/// out, but the last full report in `kv` is **not** overwritten — the next run
/// compares against the report from before the budget ran out.
#[tokio::test]
async fn a_budget_stopped_run_keeps_the_last_report() {
    let tb = Testbed::new();
    let now = tb.clock.now();
    tb.store
        .add_golden(
            filing_case(
                "remind me to fix the welder pump",
                vec![exp(ItemKind::Task, "Fix the welder pump")],
            ),
            now,
        )
        .await
        .unwrap();
    // First run: perfect, the report is saved (total 1.0).
    tb.models
        .answer_json(Role::QuickPass, create_reply("task", "Fix the welder pump"));
    let job = EvalJob::new(tb.deps(), scratch());
    job.run(&eval_job()).await.unwrap();

    // Second run: the budget refuses; the run stops.
    tb.models.fail(
        Role::QuickPass,
        letopis_core::error::ModelError::BudgetSpent {
            detail: "over the cap".to_string(),
        },
    );
    job.run(&eval_job()).await.unwrap();
    let sent = tb.chat.sent_texts();
    assert_eq!(sent.len(), 2, "the owner still gets the message");
    assert!(
        sent[1].contains("budget: the run stopped early"),
        "{}",
        sent[1]
    );

    // The stored report is still the first run's: total 1.0, not the partial 0.0.
    let stored = tb
        .store
        .kv_get("eval:last")
        .await
        .unwrap()
        .expect("the first report is kept");
    let last: letopis_engine::eval::LastReport = serde_json::from_value(stored).unwrap();
    assert_eq!(last.total, 1.0, "the partial run did not overwrite kv");
}

/// A chat gateway that refuses every send: the eval job must finish anyway.
struct FailingChat;

#[async_trait::async_trait]
impl letopis_core::ports::ChatGateway for FailingChat {
    async fn send(&self, _: Outbound) -> Result<MessageRef, ChatError> {
        Err(ChatError::Refused("the channel is gone".to_string()))
    }
    async fn edit(&self, _: &MessageRef, _: Outbound) -> Result<(), ChatError> {
        Err(ChatError::Refused("the channel is gone".to_string()))
    }
    async fn react(&self, _: &MessageRef, _: &str) -> Result<(), ChatError> {
        Err(ChatError::Refused("the channel is gone".to_string()))
    }
    async fn unreact(&self, _: &MessageRef, _: &str) -> Result<(), ChatError> {
        Err(ChatError::Refused("the channel is gone".to_string()))
    }
    async fn respond(
        &self,
        _: &letopis_core::chat::InteractionRef,
        _: Outbound,
    ) -> Result<(), ChatError> {
        Err(ChatError::Refused("the channel is gone".to_string()))
    }
    async fn acknowledge(&self, _: &letopis_core::chat::InteractionRef) -> Result<(), ChatError> {
        Err(ChatError::Refused("the channel is gone".to_string()))
    }
}

/// A failed Discord send after the report is saved does not retry the job
/// the job finishes — a retry would re-run every model call
/// to re-send one message — and the report stays in `kv` for the next run.
#[tokio::test]
async fn a_failed_send_finishes_the_job() {
    let tb = Testbed::new();
    let now = tb.clock.now();
    tb.store
        .add_golden(
            filing_case(
                "remind me to fix the welder pump",
                vec![exp(ItemKind::Task, "Fix the welder pump")],
            ),
            now,
        )
        .await
        .unwrap();
    tb.models
        .answer_json(Role::QuickPass, create_reply("task", "Fix the welder pump"));
    let mut deps = tb.deps();
    deps.chat = Arc::new(FailingChat);
    let job = EvalJob::new(deps, scratch());
    assert!(
        job.run(&eval_job()).await.is_ok(),
        "the job finishes even though the send failed"
    );
    // The report is still saved: the next run compares against it.
    assert!(tb.store.kv_get("eval:last").await.unwrap().is_some());
}

/// An interrupted eval must not block `/eval` forever: a job
/// claimed and left unfinished (a hub restart mid-run), claimed again after its
/// lease, is **not** re-run — the worker's second claim takes `attempt: 2`, the
/// handler sends "The last eval was interrupted — run /eval again." and gives
/// up, finishing the row. The unique key is released, so a new `/eval` queues.
#[tokio::test]
async fn an_interrupted_eval_finishes_and_frees_the_key() {
    let tb = Testbed::new();
    let now = tb.clock.now();
    tb.store
        .add_golden(
            filing_case(
                "remind me to fix the welder pump",
                vec![exp(ItemKind::Task, "Fix the welder pump")],
            ),
            now,
        )
        .await
        .unwrap();
    let commands = Commands::new(tb.deps());
    // /eval queues the run (max_attempts 2, key "eval:manual").
    let queued = commands
        .run(&Command {
            name: "eval".to_string(),
            options: Vec::new(),
        })
        .await
        .unwrap();
    assert!(
        queued.text.contains("Running the golden set"),
        "{}",
        queued.text
    );
    // The hub claims it and dies mid-run: claimed (attempt 1), left unfinished.
    let claimed = tb
        .store
        .claim(&[JobKind::eval()], now, SignedDuration::from_mins(5))
        .await
        .unwrap()
        .expect("the eval job is claimable");
    assert_eq!(claimed.attempt, 1);
    assert_eq!(
        tb.store.active(&[JobKind::eval()]).await.unwrap(),
        1,
        "the running job holds the key"
    );
    // A second press now: already running.
    let blocked = commands
        .run(&Command {
            name: "eval".to_string(),
            options: Vec::new(),
        })
        .await
        .unwrap();
    assert!(blocked.text.contains("already running"), "{}", blocked.text);

    // The lease passes; the worker comes back and claims the job again.
    tb.clock.advance(SignedDuration::from_mins(6));
    let deps = tb.deps();
    let mut worker = Worker::new(deps.clone());
    worker.register(JobKind::eval(), Arc::new(EvalJob::new(deps, scratch())));
    assert!(worker.run_once().await.unwrap(), "the worker ran the job");

    // The interrupted path: the user is told, the cases were not re-run, and
    // the row is finished.
    let sent = tb.chat.sent_texts();
    assert_eq!(
        sent,
        vec!["The last eval was interrupted — run /eval again."],
        "the interrupted note is the only message"
    );
    assert_eq!(
        tb.store.active(&[JobKind::eval()]).await.unwrap(),
        0,
        "the interrupted job is finished"
    );

    // The key is free: a new /eval queues a run.
    let again = commands
        .run(&Command {
            name: "eval".to_string(),
            options: Vec::new(),
        })
        .await
        .unwrap();
    assert!(
        again.text.contains("Running the golden set"),
        "{}",
        again.text
    );
    assert_eq!(
        tb.store.active(&[JobKind::eval()]).await.unwrap(),
        1,
        "the new run is queued"
    );
}

/// Errors count 0 in the total: a perfect case and a case
/// whose model call fails average to 0.5 — the failure is a real miss, not a
/// case that disappears from the mean.
#[tokio::test]
async fn an_error_case_counts_zero_in_the_total() {
    let tb = Testbed::new();
    let now = tb.clock.now();
    tb.store
        .add_golden(
            filing_case(
                "remind me to fix the welder pump",
                vec![exp(ItemKind::Task, "Fix the welder pump")],
            ),
            now,
        )
        .await
        .unwrap();
    tb.store
        .add_golden(
            filing_case("the case that fails", vec![exp(ItemKind::Task, "Second")]),
            now,
        )
        .await
        .unwrap();
    tb.models
        .answer_json(Role::QuickPass, create_reply("task", "Fix the welder pump"));
    tb.models.fail(
        Role::QuickPass,
        letopis_core::error::ModelError::Call("the provider is down".to_string()),
    );
    let cases = tb.store.golden_cases().await.unwrap();
    let report = run(&tb.deps(), &cases, &scratch()).await;
    assert_eq!(report.cases.len(), 2, "the run went on after the error");
    assert_eq!(report.cases[0].score, Some(1.0));
    assert_eq!(report.cases[1].score, None);
    assert!(!report.cases[1].skipped);
    assert_eq!(report.total, 0.5, "1.0 + 0.0 over two cases");
}

/// A `Sensitive` case the router refuses — no local model to answer it — is
/// skipped and left out of the total; the run goes on with the
/// next case.
#[tokio::test]
async fn a_sensitive_case_without_a_local_model_is_skipped() {
    let tb = Testbed::new();
    let now = tb.clock.now();
    let mut local = filing_case(
        "remind me to fix the welder pump",
        vec![exp(ItemKind::Task, "Fix the welder pump")],
    );
    local.sensitivity = Sensitivity::Sensitive;
    tb.store.add_golden(local, now).await.unwrap();
    tb.store
        .add_golden(
            filing_case(
                "remind me to call the dentist",
                vec![exp(ItemKind::Task, "Call the dentist")],
            ),
            now,
        )
        .await
        .unwrap();
    tb.models.fail(
        Role::QuickPass,
        letopis_core::error::ModelError::Unavailable {
            tried: vec!["cloud-a".to_string()],
            retry_at: None,
            backed_off: true,
        },
    );
    tb.models
        .answer_json(Role::QuickPass, create_reply("task", "Call the dentist"));
    let cases = tb.store.golden_cases().await.unwrap();
    let report = run(&tb.deps(), &cases, &scratch()).await;
    assert_eq!(report.cases.len(), 2, "the run went on after the skip");
    assert!(report.cases[0].skipped, "the Sensitive case is skipped");
    assert_eq!(report.cases[0].score, None);
    assert_eq!(report.cases[1].score, Some(1.0));
    // The total is over the one case that could run: 1.0, not 0.5.
    assert_eq!(report.total, 1.0);
    let table = render_table(&report);
    assert!(
        table.contains("skipped (sensitive, no local model)"),
        "{table}"
    );
}

/// One at a time on every store: while the eval job is
/// **claimed** — running, not just queued — a second press is refused. The
/// Postgres `queued` count missed running jobs; `active` counts them.
#[tokio::test]
async fn an_eval_command_while_one_is_running_says_already_running() {
    let tb = Testbed::new();
    let now = tb.clock.now();
    tb.store
        .add_golden(
            filing_case(
                "remind me to fix the welder pump",
                vec![exp(ItemKind::Task, "Fix the welder pump")],
            ),
            now,
        )
        .await
        .unwrap();
    // Queue an eval job and claim it: it is running now.
    tb.store
        .enqueue(letopis_core::job::NewJob {
            kind: JobKind::eval(),
            payload: json!({}),
            run_at: now,
            unique_key: Some("eval:manual".to_string()),
            max_attempts: 1,
        })
        .await
        .unwrap()
        .expect("enqueued");
    let claimed = tb
        .store
        .claim(&[JobKind::eval()], now, jiff::SignedDuration::from_mins(60))
        .await
        .unwrap()
        .expect("the eval job is claimable");
    assert_eq!(claimed.kind, JobKind::eval());

    // A second press: already running, and nothing queued twice.
    let commands = Commands::new(tb.deps());
    let reply = commands
        .run(&Command {
            name: "eval".to_string(),
            options: Vec::new(),
        })
        .await
        .unwrap();
    assert!(reply.text.contains("already running"), "{}", reply.text);
    assert_eq!(
        tb.store.active(&[JobKind::eval()]).await.unwrap(),
        1,
        "the running job is the only one"
    );
}

/// `/eval` with no cases: nothing to run, nothing queued.
#[tokio::test]
async fn the_eval_command_without_cases_says_so() {
    let tb = Testbed::new();
    let commands = Commands::new(tb.deps());
    let reply = commands
        .run(&Command {
            name: "eval".to_string(),
            options: Vec::new(),
        })
        .await
        .unwrap();
    assert!(reply.text.contains("No test cases yet"), "{}", reply.text);
    assert_eq!(
        tb.store
            .queued(&[JobKind::eval()], tb.clock.now())
            .await
            .unwrap(),
        0
    );
}

/// The eval report goes to the second home when the first is down.
#[tokio::test]
async fn the_eval_report_falls_through_to_the_next_home() {
    let tb = Testbed::new();
    let now = tb.clock.now();
    tb.store
        .add_golden(
            filing_case(
                "remind me to fix the welder pump",
                vec![exp(ItemKind::Task, "Fix the welder pump")],
            ),
            now,
        )
        .await
        .unwrap();
    tb.models
        .answer_json(Role::QuickPass, create_reply("task", "Fix the welder pump"));
    tb.chat.fail_channel("down:owner");
    let mut deps = tb.deps();
    deps.home = vec![
        letopis_core::chat::ChannelRef("down:owner".to_string()),
        letopis_core::chat::ChannelRef("dm".to_string()),
    ];
    EvalJob::new(deps, scratch())
        .run(&eval_job())
        .await
        .unwrap();
    let sent = tb.chat.sent();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].channel.0, "dm");
}
