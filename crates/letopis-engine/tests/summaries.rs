//! The summaries dream module against the in-memory store, scripted models and a fake
//! clock.

// Test code fails loudly on broken preconditions; R6's ban on unwrap/expect/panic is for
// library code (same reason as the testkit's crate-level allow).
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use async_trait::async_trait;
use common::Testbed;
use common::dream;
use jiff::{SignedDuration, Timestamp};
use letopis_core::change::{
    ChangeOp, ChangeSet, ItemDraft, ItemPatch, ItemRef, RunKind, UndoTarget,
};
use letopis_core::error::ModelError;
use letopis_core::ids::ItemId;
use letopis_core::item::{ItemKind, ItemStatus, Provenance, Sensitivity};
use letopis_core::model::{Cost, ModelRequest, ModelResponse, ProviderStatus, Role, Usage};
use letopis_core::ports::{
    ChangeLogRead, Clock, ItemRead, KnowledgeWrite, KvStore, Models, ProposalRepo,
};
use letopis_core::proposal::{NewProposal, ProposalKind, ProposalState};
use letopis_engine::deps::Deps;
use letopis_engine::dream::summaries::{
    BuildReport, Outcome, Summaries, assemble, refresh, watermark_key,
};
use letopis_engine::dream::{Budget, BudgetModels, Dream, DreamModule, SummariesModule};
use letopis_testkit::{FakeClock, MemoryStore};
use serde_json::{Value, json};
use std::sync::Arc;

/// The report key of the night the clock sits in.
const TONIGHT: &str = "dream:report:2026-12-09";

/// Seeds a child of `project` and returns its id.
async fn seed_child(tb: &Testbed, project: ItemId, title: &str) -> ItemId {
    let mut draft = ItemDraft::new(ItemKind::Task, title);
    draft.project = Some(ItemRef::Existing(project));
    tb.seed_draft(draft).await
}

/// Updates one item (a run of `kind`), as a correction or a tidy touch would.
async fn update(tb: &Testbed, id: ItemId, patch: ItemPatch, kind: RunKind) {
    let set = ChangeSet {
        run: kind,
        capture: None,
        ops: vec![ChangeOp::Update {
            id,
            patch,
            reason: "test fixture".to_string(),
        }],
        role: None,
        model: None,
    };
    tb.store.apply(set, tb.clock.now()).await.unwrap();
}

/// Renames an item — a qualifying change (a title change counts).
async fn rename(tb: &Testbed, id: ItemId, title: &str) {
    update(
        tb,
        id,
        ItemPatch {
            title: Some(title.to_string()),
            ..ItemPatch::default()
        },
        RunKind::Tidy,
    )
    .await;
}

/// Confirms an item (a user run), as the user's correction would.
async fn confirm(tb: &Testbed, id: ItemId) {
    update(
        tb,
        id,
        ItemPatch {
            provenance: Some(Provenance::Confirmed),
            ..ItemPatch::default()
        },
        RunKind::User,
    )
    .await;
}

/// Sets the project's summary watermark (as a created proposal would leave it).
async fn set_watermark(tb: &Testbed, project: ItemId, at: Timestamp) {
    tb.store
        .kv_set(&watermark_key(project), &json!(at.to_string()))
        .await
        .unwrap();
}

/// Runs one summaries pass; panics on failure.
async fn run_summaries(tb: &Testbed, budget: &Budget) -> BuildReport {
    Summaries::new(tb.deps())
        .run(budget, dream::far_future())
        .await
        .unwrap()
}

/// The newest run that is not undone and not itself an undo — the night's refresh run,
/// panics when none stands.
async fn newest_run(tb: &Testbed) -> letopis_core::ids::RunId {
    let runs = tb.store.recent_runs(None, 10).await.unwrap();
    runs.iter()
        .find(|run| !run.undone && run.kind != RunKind::Undo)
        .map(|run| run.run)
        .expect("a run was applied")
}

/// A whole summary reply from its text.
fn reply(summary: &str) -> Value {
    json!({ "summary": summary })
}
/// A project with changed children gets its summary applied right away: one logged
/// `Tidy` run with an undo, no card; the watermark moves when the body is applied.
#[tokio::test]
async fn a_changed_project_gets_its_summary_applied_in_one_run() {
    let tb = Testbed::new();
    let project = tb.seed(ItemKind::Project, "The car").await;
    // The child's creation is a qualifying change: the project has never had a summary.
    seed_child(&tb, project, "Order new brakes").await;
    tb.models.answer_json(
        Role::Tidy,
        reply("The car: brakes ordered, garage visit planned."),
    );

    let report = run_summaries(&tb, &Budget::new(20)).await;

    assert_eq!(report.refreshed, 1, "one summary was applied");
    assert!(tb.open_proposals().await.is_empty(), "no card is queued");
    // The marked section goes into the project's body right away.
    let body = tb.item_titled("The car").await.body;
    assert!(
        body.starts_with(
            "<!-- summary -->\nThe car: brakes ordered, garage visit planned.\n<!-- /summary -->"
        ),
        "the change inserts the marked section: {body}"
    );
    // The watermark moved: from now on only real child changes re-summarise.
    assert!(
        tb.store
            .kv_get(&watermark_key(project))
            .await
            .unwrap()
            .is_some(),
        "the watermark is set when the body is applied"
    );
    // The run is one logged Tidy run — undoable as a whole.
    let run = newest_run(&tb).await;
    tb.store
        .undo(UndoTarget::Run(run), tb.clock.now())
        .await
        .unwrap();
    assert_eq!(
        tb.item_titled("The car").await.body,
        "",
        "undo restores the body"
    );
}

/// An existing summary section is replaced; the user's text around it is
/// untouched, and the markers appear exactly once each.
#[tokio::test]
async fn an_existing_summary_section_is_replaced() {
    let tb = Testbed::new();
    let project = tb
        .seed_with_body(
            ItemKind::Project,
            "The car",
            "<!-- summary -->\nThe car was at the garage.\n<!-- /summary -->\n\nOwner: keep the receipts.",
        )
        .await;
    seed_child(&tb, project, "Order new brakes").await;
    tb.models
        .answer_json(Role::Tidy, reply("New summary: brakes on the way."));

    run_summaries(&tb, &Budget::new(20)).await;

    let body = tb.item_titled("The car").await.body;
    assert!(body.contains("New summary: brakes on the way."));
    assert!(
        !body.contains("The car was at the garage."),
        "the old summary is gone: {body}"
    );
    assert!(
        body.contains("Owner: keep the receipts."),
        "the owner's text is untouched: {body}"
    );
    assert_eq!(body.matches("<!-- summary -->").count(), 1);
    assert_eq!(body.matches("<!-- /summary -->").count(), 1);
}

/// Test 3 +  : an unchanged project gets no call — and a tidy-only
/// touch (the body reworded, `updated_at` bumped) is not a change either: the change log
/// holds no qualifying row.
#[tokio::test]
async fn an_unchanged_project_gets_no_call() {
    let tb = Testbed::new();
    let project = tb.seed(ItemKind::Project, "The car").await;
    let child = seed_child(&tb, project, "Order new brakes").await;
    // The summary was proposed after the child's creation: the watermark is a minute on.
    tb.clock.advance(SignedDuration::from_secs(60));
    set_watermark(&tb, project, tb.clock.now()).await;

    // Nothing touched since: no call.
    run_summaries(&tb, &Budget::new(20)).await;
    assert!(
        tb.models.requests_for(Role::Tidy).is_empty(),
        "nothing changed"
    );

    // The tidy pass refiles the child: the body changes, `updated_at` bumps — but no
    // qualifying row, so still no call (the lesson's test).
    update(
        &tb,
        child,
        ItemPatch {
            body: Some("reworded by the tidy pass".to_string()),
            ..ItemPatch::default()
        },
        RunKind::Tidy,
    )
    .await;
    run_summaries(&tb, &Budget::new(20)).await;
    assert!(
        tb.models.requests_for(Role::Tidy).is_empty(),
        "a tidy-only touch does not re-summarise the project"
    );
}

/// More than three changed projects — three calls, most-changed first. The
/// qualifying-change counts are A=4, B=3, C=2, D=1, so D waits for the next night.
#[tokio::test]
async fn at_most_three_projects_most_changed_first() {
    let tb = Testbed::new();
    let a = tb.seed(ItemKind::Project, "Project A").await;
    let ac = seed_child(&tb, a, "A child").await;
    rename(&tb, ac, "A child v2").await;
    rename(&tb, ac, "A child v3").await;
    rename(&tb, ac, "A child v4").await;
    let b = tb.seed(ItemKind::Project, "Project B").await;
    let bc = seed_child(&tb, b, "B child").await;
    rename(&tb, bc, "B child v2").await;
    rename(&tb, bc, "B child v3").await;
    let c = tb.seed(ItemKind::Project, "Project C").await;
    let cc = seed_child(&tb, c, "C child").await;
    rename(&tb, cc, "C child v2").await;
    let _d = tb.seed(ItemKind::Project, "Project D").await;
    seed_child(&tb, _d, "D child").await;
    for _ in 0..3 {
        tb.models.answer_json(Role::Tidy, reply("A summary."));
    }

    let report = run_summaries(&tb, &Budget::new(20)).await;

    assert_eq!(report.refreshed, 3, "at most three projects a night");
    let requests = tb.models.requests_for(Role::Tidy);
    assert_eq!(requests.len(), 3);
    // Most-changed first: A (4 changes), then B (3), then C (2); D (1) waits.
    assert!(requests[0].user.contains("PROJECT: Project A"));
    assert!(requests[1].user.contains("PROJECT: Project B"));
    assert!(requests[2].user.contains("PROJECT: Project C"));
    assert!(tb.open_proposals().await.is_empty(), "no card is queued");
    assert!(
        tb.item_titled("Project A")
            .await
            .body
            .contains("A summary."),
        "the most-changed project is refreshed"
    );
    assert!(
        tb.item_titled("Project D").await.body.is_empty(),
        "the least-changed project waits"
    );
}

/// A `Normal` project with a `Sensitive` child makes no model call at all: the
/// request would go out at `Sensitive`, and writing it into the `Normal` body would
/// loosen the level — the skip is counted and the watermark moves as for every attempt.
#[tokio::test]
async fn a_normal_project_with_a_sensitive_child_makes_no_call() {
    let tb = Testbed::new();
    let project = tb.seed(ItemKind::Project, "The car").await;
    let mut draft = ItemDraft::new(ItemKind::Task, "Secret child");
    draft.sensitivity = Sensitivity::Sensitive;
    draft.project = Some(ItemRef::Existing(project));
    tb.seed_draft(draft).await;

    let report = run_summaries(&tb, &Budget::new(20)).await;

    assert!(
        tb.models.requests_for(Role::Tidy).is_empty(),
        "zero model requests"
    );
    assert_eq!(report.refreshed, 0, "nothing was refreshed");
    assert_eq!(report.skipped, 1, "the skip is counted");
    assert!(
        tb.item_titled("The car").await.body.is_empty(),
        "the Normal body stays empty"
    );
    assert!(
        tb.store
            .kv_get(&watermark_key(project))
            .await
            .unwrap()
            .is_some(),
        "the watermark moves with the skip"
    );
}

/// A `Sensitive` project with a `Sensitive` child still asks, at `Sensitive`:
/// the level is not loosened by writing into a `Sensitive` body, and the summary lands.
#[tokio::test]
async fn a_sensitive_project_with_a_sensitive_child_still_asks() {
    let tb = Testbed::new();
    let project = tb
        .seed_item(ItemKind::Project, "The car", Sensitivity::Sensitive)
        .await;
    let mut draft = ItemDraft::new(ItemKind::Task, "Secret child");
    draft.sensitivity = Sensitivity::Sensitive;
    draft.project = Some(ItemRef::Existing(project));
    tb.seed_draft(draft).await;
    tb.models
        .answer_json(Role::Tidy, reply("The car: one child, details local."));

    let report = run_summaries(&tb, &Budget::new(20)).await;

    let requests = tb.models.requests_for(Role::Tidy);
    assert_eq!(requests.len(), 1, "the request goes out");
    assert_eq!(
        requests[0].sensitivity,
        Sensitivity::Sensitive,
        "the request is at Sensitive"
    );
    assert_eq!(report.refreshed, 1, "the summary is applied");
    assert!(
        tb.item_titled("The car")
            .await
            .body
            .contains("details local"),
        "the summary landed in the Sensitive body"
    );
    assert!(
        tb.store
            .kv_get(&watermark_key(project))
            .await
            .unwrap()
            .is_some(),
        "the watermark moves"
    );
}

/// A hand edit during the model call is never overwritten: assemble and apply are the
/// two halves, and a body edited between them skips the apply — the user's edit stays.
#[tokio::test]
async fn a_hand_edit_during_the_call_is_not_overwritten() {
    let tb = Testbed::new();
    let project = tb.seed(ItemKind::Project, "The car").await;
    seed_child(&tb, project, "Order new brakes").await;
    let deps = tb.deps();
    // The context the night assembles before the model call.
    let item = tb.store.item(project).await.unwrap().unwrap();
    let ctx = assemble(&deps, &item, tb.clock.now()).await.unwrap();
    // The user rewrites the body while the model works.
    update(
        &tb,
        project,
        ItemPatch {
            body: Some("Owner rewrote the notes.".to_string()),
            ..ItemPatch::default()
        },
        RunKind::User,
    )
    .await;

    let outcome = refresh(&deps, &ctx, "The car: brakes ordered.", tb.clock.now())
        .await
        .unwrap();

    assert_eq!(outcome, Outcome::Skipped, "the moved body is skipped");
    assert_eq!(
        tb.item_titled("The car").await.body,
        "Owner rewrote the notes.",
        "the owner's edit stays"
    );
}

/// The check inside `refresh` that the pre-call skip mirrors: a summary built from a
/// `Sensitive` child must not land in a `Normal` project body — called
/// directly, the refresh is skipped and the body stays as it was.
#[tokio::test]
async fn a_sensitive_child_skips_the_refresh_of_a_normal_project() {
    let tb = Testbed::new();
    let project = tb.seed(ItemKind::Project, "The car").await;
    let mut draft = ItemDraft::new(ItemKind::Task, "Secret child");
    draft.sensitivity = Sensitivity::Sensitive;
    draft.project = Some(ItemRef::Existing(project));
    tb.seed_draft(draft).await;
    let deps = tb.deps();
    let item = tb.store.item(project).await.unwrap().unwrap();
    let ctx = assemble(&deps, &item, tb.clock.now()).await.unwrap();

    let outcome = refresh(
        &deps,
        &ctx,
        "The car: one child, details local.",
        tb.clock.now(),
    )
    .await
    .unwrap();

    assert_eq!(outcome, Outcome::Skipped, "the loosened refresh is skipped");
    assert!(
        tb.item_titled("The car").await.body.is_empty(),
        "local text does not land in a Normal body"
    );
}

/// R13's repair: an invalid reply gets one repair attempt; the corrected reply stores.
#[tokio::test]
async fn an_invalid_reply_gets_one_repair() {
    let tb = Testbed::new();
    let project = tb.seed(ItemKind::Project, "The car").await;
    seed_child(&tb, project, "Order new brakes").await;
    tb.models
        .answer(Role::Tidy, "I am sorry, but I cannot help with that.");
    tb.models
        .answer_json(Role::Tidy, reply("Brakes on the way."));

    let report = run_summaries(&tb, &Budget::new(20)).await;

    assert_eq!(report.refreshed, 1);
    assert_eq!(
        tb.models.requests_for(Role::Tidy).len(),
        2,
        "one repair attempt, then the valid reply"
    );
    assert!(
        tb.item_titled("The car")
            .await
            .body
            .contains("Brakes on the way."),
        "the corrected reply is applied"
    );
}

/// A reply that is still not valid after the repair: the project waits for the next
/// night — no refresh, and the watermark does not move (no attempt reached the store).
#[tokio::test]
async fn a_twice_invalid_reply_leaves_the_project_for_tonight() {
    let tb = Testbed::new();
    let project = tb.seed(ItemKind::Project, "The car").await;
    seed_child(&tb, project, "Order new brakes").await;
    tb.models.answer(Role::Tidy, "nope");
    tb.models.answer(Role::Tidy, "still nope");

    let report = run_summaries(&tb, &Budget::new(20)).await;

    assert_eq!(report.refreshed, 0);
    assert_eq!(tb.models.requests_for(Role::Tidy).len(), 2);
    assert!(tb.open_proposals().await.is_empty());
    assert!(
        tb.item_titled("The car").await.body.is_empty(),
        "the body is untouched"
    );
    assert!(
        tb.store
            .kv_get(&watermark_key(project))
            .await
            .unwrap()
            .is_none(),
        "the watermark moves only for attempts that reached the store"
    );
}

/// A real change after the first refresh re-summarises: the watermark moves with the
/// applied body, and a new child makes the project a candidate again.
#[tokio::test]
async fn a_real_change_after_the_first_refresh_re_summarises() {
    let tb = Testbed::new();
    let project = tb.seed(ItemKind::Project, "The car").await;
    seed_child(&tb, project, "Order new brakes").await;
    // The clock moves on before the run, so the child's creation stays behind the
    // watermark the run sets.
    tb.clock.advance(SignedDuration::from_secs(60));
    tb.models.answer_json(Role::Tidy, reply("First summary."));
    let report = run_summaries(&tb, &Budget::new(20)).await;
    assert_eq!(report.refreshed, 1, "the first refresh applies");
    assert!(
        tb.item_titled("The car")
            .await
            .body
            .contains("First summary.")
    );

    // A real change since the watermark — a new child.
    tb.clock.advance(SignedDuration::from_secs(60));
    seed_child(&tb, project, "Fix the brake light").await;
    tb.clock.advance(SignedDuration::from_secs(60));
    tb.models.answer_json(Role::Tidy, reply("Second summary."));
    let report = run_summaries(&tb, &Budget::new(20)).await;

    assert_eq!(report.refreshed, 1, "the new change refreshes again");
    let body = tb.item_titled("The car").await.body;
    assert!(
        body.contains("Second summary."),
        "the marked section is replaced: {body}"
    );
    assert!(
        !body.contains("First summary."),
        "the old summary is gone: {body}"
    );
}

/// Nothing changes after the first refresh, so the project is not even a candidate
/// and no call is spent.
#[tokio::test]
async fn no_change_after_the_first_refresh_gets_no_call() {
    let tb = Testbed::new();
    let project = tb.seed(ItemKind::Project, "The car").await;
    seed_child(&tb, project, "Order new brakes").await;
    tb.clock.advance(SignedDuration::from_secs(60));
    tb.models.answer_json(Role::Tidy, reply("First summary."));
    let report = run_summaries(&tb, &Budget::new(20)).await;
    assert_eq!(report.refreshed, 1);

    let report = run_summaries(&tb, &Budget::new(20)).await;

    assert_eq!(report.refreshed, 0);
    assert_eq!(
        tb.models.requests_for(Role::Tidy).len(),
        1,
        "no new call: nothing changed since the watermark"
    );
    assert!(tb.open_proposals().await.is_empty());
}

/// An old open summary card never freezes its project: the step marks it `Stale` as it
/// runs, and the project is refreshed by itself.
#[tokio::test]
async fn an_old_summary_card_is_marked_stale_and_the_project_refreshes() {
    let tb = Testbed::new();
    let project = tb.seed(ItemKind::Project, "The car").await;
    seed_child(&tb, project, "Order new brakes").await;
    tb.clock.advance(SignedDuration::from_secs(60));
    // An old summary proposal waits open — it is no longer offered as a card.
    let old = tb
        .store
        .add_proposal(
            NewProposal {
                kind: ProposalKind::ProjectSummary,
                summary: "An old summary card".to_string(),
                evidence: vec![project],
                change: ChangeSet::new(RunKind::Tidy, None),
                sensitivity: Sensitivity::Normal,
                source_run: None,
            },
            tb.clock.now(),
        )
        .await
        .unwrap();

    tb.models
        .answer_json(Role::Tidy, reply("Brakes on the way."));
    let report = run_summaries(&tb, &Budget::new(20)).await;

    assert_eq!(report.refreshed, 1, "the project is refreshed");
    assert!(
        tb.item_titled("The car")
            .await
            .body
            .contains("Brakes on the way.")
    );
    let proposal = tb.store.get_proposal(old.id).await.unwrap().unwrap();
    assert_eq!(
        proposal.state,
        ProposalState::Stale,
        "the old card ends Stale"
    );
}

/// A later change to the *same* child re-summarises: the watermark is the only gate —
/// a real change after it is a real candidate again.
#[tokio::test]
async fn a_later_change_to_the_same_child_re_summarises() {
    let tb = Testbed::new();
    let project = tb.seed(ItemKind::Project, "The car").await;
    let child = seed_child(&tb, project, "Order new brakes").await;
    tb.clock.advance(SignedDuration::from_secs(60));
    tb.models.answer_json(Role::Tidy, reply("First summary."));
    let report = run_summaries(&tb, &Budget::new(20)).await;
    assert_eq!(report.refreshed, 1, "the first refresh applies");

    // The same child changes again — a real change after the watermark.
    tb.clock.advance(SignedDuration::from_secs(60));
    rename(&tb, child, "Order new brakes v2").await;
    tb.clock.advance(SignedDuration::from_secs(60));
    tb.models.answer_json(Role::Tidy, reply("Second summary."));
    let report = run_summaries(&tb, &Budget::new(20)).await;

    assert_eq!(
        report.refreshed, 1,
        "the same child's new change refreshes again"
    );
    assert!(
        tb.item_titled("The car")
            .await
            .body
            .contains("Second summary.")
    );

    // No further change: no call — the watermark prevents a re-ask without one.
    let report = run_summaries(&tb, &Budget::new(20)).await;
    assert_eq!(report.refreshed, 0);
    assert_eq!(
        tb.models.requests_for(Role::Tidy).len(),
        2,
        "no re-ask without a real change"
    );
}

///  's budget half: two calls (the call plus the repair) are checked
/// before **every** project — with room for one project's repair only, the second waits.
#[tokio::test]
async fn a_project_waits_without_room_for_the_repair() {
    let tb = Testbed::new();
    let a = tb.seed(ItemKind::Project, "Project A").await;
    let ac = seed_child(&tb, a, "A child").await;
    rename(&tb, ac, "A child v2").await;
    let b = tb.seed(ItemKind::Project, "Project B").await;
    seed_child(&tb, b, "B child").await;
    // The budget through which the calls go, so the module sees them spent.
    let budget = Arc::new(Budget::new(2));
    let mut deps = tb.deps();
    deps.models = Arc::new(BudgetModels::new(tb.models.clone(), budget.clone()));
    tb.models.answer_json(Role::Tidy, reply("A summary."));
    tb.models.answer_json(Role::Tidy, reply("B summary."));

    let report = Summaries::new(deps)
        .run(&budget, dream::far_future())
        .await
        .unwrap();

    assert_eq!(
        report.refreshed, 1,
        "only the first project fits: call plus repair"
    );
    assert_eq!(tb.models.requests_for(Role::Tidy).len(), 1);
    assert!(
        tb.item_titled("Project A")
            .await
            .body
            .contains("A summary."),
        "A is refreshed"
    );
    assert!(
        tb.item_titled("Project B").await.body.is_empty(),
        "B waits for the next night"
    );
}

/// A closed child counts as a change: with the watermark
/// behind it, the project is proposed again.
#[tokio::test]
async fn a_closed_child_counts_as_a_change() {
    let tb = Testbed::new();
    let project = tb.seed(ItemKind::Project, "The car").await;
    let child = seed_child(&tb, project, "Order new brakes").await;
    tb.clock.advance(SignedDuration::from_secs(60));
    set_watermark(&tb, project, tb.clock.now()).await;
    // The child is closed — a qualifying change.
    update(
        &tb,
        child,
        ItemPatch {
            status: Some(ItemStatus::Done),
            ..ItemPatch::default()
        },
        RunKind::Tidy,
    )
    .await;
    tb.models
        .answer_json(Role::Tidy, reply("The brakes are ordered and done."));

    let report = run_summaries(&tb, &Budget::new(20)).await;

    assert_eq!(
        report.refreshed, 1,
        "a closed child re-summarises the project"
    );
    assert_eq!(tb.models.requests_for(Role::Tidy).len(), 1);
    assert!(
        tb.item_titled("The car")
            .await
            .body
            .contains("The brakes are ordered and done.")
    );
}

/// A child moving into a project counts — the project's composition
/// changed, so it is refreshed again (the move-in row is in the child's history, and the
/// child is in the project's children list).
#[tokio::test]
async fn a_child_moving_in_counts_as_a_change() {
    let tb = Testbed::new();
    let project = tb.seed(ItemKind::Project, "The car").await;
    seed_child(&tb, project, "Order new brakes").await;
    tb.clock.advance(SignedDuration::from_secs(60));
    tb.models.answer_json(Role::Tidy, reply("First summary."));
    let report = run_summaries(&tb, &Budget::new(20)).await;
    assert_eq!(report.refreshed, 1, "the first refresh applies");

    // A new child from outside moves in.
    let outsider = tb.seed(ItemKind::Task, "Fix the brake light").await;
    tb.clock.advance(SignedDuration::from_secs(60));
    update(
        &tb,
        outsider,
        ItemPatch {
            project: Some(Some(ItemRef::Existing(project))),
            ..ItemPatch::default()
        },
        RunKind::User,
    )
    .await;
    tb.clock.advance(SignedDuration::from_secs(60));
    tb.models.answer_json(Role::Tidy, reply("Second summary."));
    let report = run_summaries(&tb, &Budget::new(20)).await;

    assert_eq!(report.refreshed, 1, "the move-in re-summarises the project");
    assert!(
        tb.item_titled("The car")
            .await
            .body
            .contains("Second summary.")
    );
}

/// A child moving out of a project counts — the project lost a child.
/// The moved-out child is no longer in the project's children list, so its move is read
/// from the change log's before-image.
#[tokio::test]
async fn a_child_moving_out_counts_as_a_change() {
    let tb = Testbed::new();
    let project = tb.seed(ItemKind::Project, "The car").await;
    let child = seed_child(&tb, project, "Order new brakes").await;
    tb.clock.advance(SignedDuration::from_secs(60));
    tb.models.answer_json(Role::Tidy, reply("First summary."));
    let report = run_summaries(&tb, &Budget::new(20)).await;
    assert_eq!(report.refreshed, 1, "the first refresh applies");

    // The child moves out: its project is cleared.
    tb.clock.advance(SignedDuration::from_secs(60));
    update(
        &tb,
        child,
        ItemPatch {
            project: Some(None),
            ..ItemPatch::default()
        },
        RunKind::User,
    )
    .await;
    tb.clock.advance(SignedDuration::from_secs(60));
    tb.models.answer_json(Role::Tidy, reply("Second summary."));
    let report = run_summaries(&tb, &Budget::new(20)).await;

    assert_eq!(
        report.refreshed, 1,
        "the move-out re-summarises the project"
    );
    assert!(
        tb.item_titled("The car")
            .await
            .body
            .contains("Second summary.")
    );
}

/// Projects beyond the newest 50 are still scanned — the project list
/// is not cut by the project's own `updated_at`, which child changes do not bump. An
/// old quiet project with an active child is summarised.
#[tokio::test]
async fn an_old_project_with_an_active_child_is_summarised() {
    let tb = Testbed::new();
    // Sixty projects, seeded one second apart: the oldest sits last in the
    // newest-first list, beyond any 50-item cut.
    for i in 0..60 {
        tb.seed(ItemKind::Project, &format!("Project {i}")).await;
        tb.clock.advance(SignedDuration::from_secs(1));
    }
    // The old project's one active child.
    seed_child(
        &tb,
        tb.item_titled("Project 0").await.id,
        "Order new brakes",
    )
    .await;
    tb.clock.advance(SignedDuration::from_secs(60));
    tb.models
        .answer_json(Role::Tidy, reply("The old project: one child, brakes."));

    let report = run_summaries(&tb, &Budget::new(20)).await;

    assert_eq!(report.refreshed, 1, "the old project is summarised");
    assert_eq!(tb.models.requests_for(Role::Tidy).len(), 1);
    assert!(
        tb.item_titled("Project 0")
            .await
            .body
            .contains("The old project: one child, brakes.")
    );
}

/// A confirmed project is skipped before any model call: a model run never changes
/// a confirmed item, so the night spends nothing on it.
#[tokio::test]
async fn a_confirmed_project_makes_no_call() {
    let tb = Testbed::new();
    let project = tb.seed(ItemKind::Project, "The car").await;
    confirm(&tb, project).await;
    seed_child(&tb, project, "Order new brakes").await;

    let report = run_summaries(&tb, &Budget::new(20)).await;

    assert_eq!(report.refreshed, 0, "nothing is refreshed");
    assert_eq!(report.dropped, 0, "nothing was even attempted");
    assert!(
        tb.models.requests_for(Role::Tidy).is_empty(),
        "no model call for a confirmed project"
    );
    assert!(
        tb.item_titled("The car").await.body.is_empty(),
        "the body is untouched"
    );
}

/// The module's contract with the run: named `summaries`, and it needs two calls — the
/// call plus its repair.
#[test]
fn the_module_needs_two_calls() {
    let module = SummariesModule::new();
    let module: &dyn DreamModule = &module;
    assert_eq!(module.name(), "summaries");
    assert_eq!(module.min_calls(), 2);
}

/// End to end in the night: the gate wakes, the module runs, the report carries its
/// line, the body is refreshed and the watermark moved — no card.
#[tokio::test]
async fn the_summaries_module_runs_in_the_night() {
    let tb = dream::night().await;
    let project = tb.seed(ItemKind::Project, "The car").await;
    seed_child(&tb, project, "Order new brakes").await;
    // The capture that wakes the gate.
    tb.save_enriched_capture("the car needs new brakes").await;
    tb.models
        .answer_json(Role::Tidy, reply("Brakes on the way."));

    Dream::new(tb.deps(), dream::dream_settings())
        .with_modules(vec![Arc::new(SummariesModule::new())])
        .run(tb.clock.today())
        .await
        .unwrap();

    let report = tb.store.kv_get(TONIGHT).await.unwrap().expect("the report");
    assert_eq!(
        report["modules"],
        json!([
            {
                "name": "summaries",
                "status": "ran",
                "reason": "refreshed 1 project summary"
            }
        ])
    );
    assert!(tb.open_proposals().await.is_empty(), "no card is queued");
    assert!(
        tb.item_titled("The car")
            .await
            .body
            .contains("Brakes on the way.")
    );
    assert!(
        tb.store
            .kv_get(&watermark_key(project))
            .await
            .unwrap()
            .is_some()
    );
}

/// A model that changes knowledge while "thinking": it applies a change to the store at
/// the current clock time, then lets the clock run on — a change that lands during a
/// model call.
struct ChangingModel {
    store: Arc<MemoryStore>,
    clock: Arc<FakeClock>,
    project: ItemId,
}

#[async_trait]
impl Models for ChangingModel {
    async fn complete(&self, _request: ModelRequest) -> Result<ModelResponse, ModelError> {
        // The change lands mid-call: a new child of the project, at the clock's time.
        let mut draft = ItemDraft::new(ItemKind::Task, "Fix the brake light");
        draft.project = Some(ItemRef::Existing(self.project));
        let set = ChangeSet {
            run: RunKind::User,
            capture: None,
            ops: vec![ChangeOp::Create {
                draft,
                reason: "landed during the model call".to_string(),
            }],
            role: None,
            model: None,
        };
        self.store.apply(set, self.clock.now()).await.unwrap();
        // The call takes time: the store happens after the change.
        self.clock.advance(SignedDuration::from_secs(60));
        Ok(ModelResponse {
            text: reply("Second summary.").to_string(),
            provider: "changing".into(),
            model: "changing".into(),
            usage: Usage {
                input_tokens: None,
                output_tokens: None,
                cost: Cost::Free,
            },
        })
    }

    async fn status(&self) -> Vec<ProviderStatus> {
        vec![ProviderStatus {
            name: "changing".into(),
            up: true,
            trusted: false,
            detail: None,
        }]
    }
}

/// The watermark time is taken **before** `candidates`, so a change that
/// lands during a model call is after the watermark — the next night still sees it.
#[tokio::test]
async fn a_change_during_the_model_call_is_not_swallowed() {
    let tb = Testbed::new();
    let project = tb.seed(ItemKind::Project, "The car").await;
    let child = seed_child(&tb, project, "Order new brakes").await;
    tb.clock.advance(SignedDuration::from_secs(60));
    tb.models.answer_json(Role::Tidy, reply("First summary."));
    let report = run_summaries(&tb, &Budget::new(20)).await;
    assert_eq!(report.refreshed, 1, "the first refresh applies");

    // A real change before the second run…
    tb.clock.advance(SignedDuration::from_secs(60));
    rename(&tb, child, "Order new brakes v2").await;

    // …and one more during the model call: the custom model seeds a new child mid-call
    // and lets the clock run on.
    let deps = Deps {
        models: Arc::new(ChangingModel {
            store: tb.store.clone(),
            clock: tb.clock.clone(),
            project,
        }),
        ..tb.deps()
    };
    let report = Summaries::new(deps)
        .run(&Budget::new(20), dream::far_future())
        .await
        .unwrap();
    assert_eq!(report.refreshed, 1);

    // The next night sees the mid-call change: the watermark was taken before the
    // candidates read, so the change is after it and the project is a real candidate.
    tb.models.answer_json(Role::Tidy, reply("Third summary."));
    let report = run_summaries(&tb, &Budget::new(20)).await;
    assert_eq!(report.refreshed, 1, "the mid-call change refreshes again");
}

/// Moves-out are read from the change log by the before-image's project,
/// not by scanning the newest touched items — more than 500 unrelated touches after a
/// move cannot push it out of the read.
#[tokio::test]
async fn a_move_survives_more_than_500_unrelated_touches() {
    let tb = Testbed::new();
    let project = tb.seed(ItemKind::Project, "The car").await;
    let child = seed_child(&tb, project, "Order new brakes").await;
    tb.clock.advance(SignedDuration::from_secs(60));
    tb.models.answer_json(Role::Tidy, reply("First summary."));
    let report = run_summaries(&tb, &Budget::new(20)).await;
    assert_eq!(report.refreshed, 1, "the first refresh applies");

    // The child moves out.
    tb.clock.advance(SignedDuration::from_secs(60));
    update(
        &tb,
        child,
        ItemPatch {
            project: Some(None),
            ..ItemPatch::default()
        },
        RunKind::User,
    )
    .await;

    // More than 500 unrelated touches after the move: other items, renamed.
    for i in 0..501 {
        tb.clock.advance(SignedDuration::from_secs(1));
        let other = tb.seed(ItemKind::Task, &format!("Unrelated {i}")).await;
        update(
            &tb,
            other,
            ItemPatch {
                title: Some(format!("Unrelated {i} v2")),
                ..ItemPatch::default()
            },
            RunKind::Tidy,
        )
        .await;
    }
    tb.clock.advance(SignedDuration::from_secs(60));
    tb.models.answer_json(Role::Tidy, reply("Second summary."));
    let report = run_summaries(&tb, &Budget::new(20)).await;

    assert_eq!(report.refreshed, 1, "the move still counts");
    assert!(
        tb.item_titled("The car")
            .await
            .body
            .contains("Second summary.")
    );
}

/// `moves_since` returns only real moves. Ordinary edits on the
/// project's own children (before-image names the project, the child is still in it)
/// used to fill the bounded read and cut a real move off nightly. 500+ body edits on
/// the project's children before a move: the move still counts.
#[tokio::test]
async fn a_move_is_not_cut_off_by_500_edits_on_its_own_children() {
    let tb = Testbed::new();
    let project = tb.seed(ItemKind::Project, "The car").await;
    let child = seed_child(&tb, project, "Order new brakes").await;
    // 501 more children, seeded before the first summary so their creation does not
    // count as a change.
    let mut extras = Vec::new();
    for i in 0..501 {
        extras.push(seed_child(&tb, project, &format!("Extra {i}")).await);
    }
    tb.clock.advance(SignedDuration::from_secs(60));
    tb.models.answer_json(Role::Tidy, reply("First summary."));
    let report = run_summaries(&tb, &Budget::new(20)).await;
    assert_eq!(report.refreshed, 1, "the first refresh applies");

    // 500+ ordinary edits on the project's own children: body edits — rows the old
    // `moves_since` returned (the before-image names the project) that are not moves.
    tb.clock.advance(SignedDuration::from_secs(60));
    let mut all = vec![child];
    all.extend(extras);
    for c in all {
        update(
            &tb,
            c,
            ItemPatch {
                body: Some("touched".to_string()),
                ..ItemPatch::default()
            },
            RunKind::Tidy,
        )
        .await;
    }

    // The move: the child leaves the project.
    tb.clock.advance(SignedDuration::from_secs(60));
    update(
        &tb,
        child,
        ItemPatch {
            project: Some(None),
            ..ItemPatch::default()
        },
        RunKind::User,
    )
    .await;
    tb.clock.advance(SignedDuration::from_secs(60));
    tb.models.answer_json(Role::Tidy, reply("Second summary."));
    let report = run_summaries(&tb, &Budget::new(20)).await;

    assert_eq!(report.refreshed, 1, "the move still counts");
    assert!(
        tb.item_titled("The car")
            .await
            .body
            .contains("Second summary.")
    );
}

/// The batched child-change read counts the same rows the per-child
/// `item_history` loops counted: the project with a real change after the watermark is
/// the candidate, the project whose only touch was undone is not — an undone touch
/// counts as if it never happened. The watermark is inclusive (a change in the same
/// second as the watermark counts), and the children's creation rows stay behind it.
#[tokio::test]
async fn only_the_child_with_a_real_change_after_the_watermark_counts() {
    let tb = Testbed::new();
    let project = tb.seed(ItemKind::Project, "The car").await;
    let other = tb.seed(ItemKind::Project, "The van").await;
    let changed = seed_child(&tb, project, "Order new brakes").await;
    let untouched = seed_child(&tb, other, "Fix the brake light").await;
    // The watermark is a minute on: the children's creation rows stay behind it.
    tb.clock.advance(SignedDuration::from_secs(60));
    set_watermark(&tb, project, tb.clock.now()).await;
    set_watermark(&tb, other, tb.clock.now()).await;

    // A real change to the first child after the watermark.
    rename(&tb, changed, "Order new brakes v2").await;
    // A body-only touch to the other project's child, then undone: no qualifying row.
    update(
        &tb,
        untouched,
        ItemPatch {
            body: Some("reworded by the tidy pass".to_string()),
            ..ItemPatch::default()
        },
        RunKind::Tidy,
    )
    .await;
    let runs = tb.store.recent_runs(None, 5).await.unwrap();
    // Newest first: the touch's run is the newest one.
    tb.store
        .undo(UndoTarget::Run(runs[0].run), tb.clock.now())
        .await
        .unwrap();

    tb.models.answer_json(Role::Tidy, reply("Brakes ordered."));
    let report = run_summaries(&tb, &Budget::new(20)).await;

    assert_eq!(
        report.refreshed, 1,
        "only the really changed project is a candidate"
    );
    let requests = tb.models.requests_for(Role::Tidy);
    assert_eq!(requests.len(), 1);
    assert!(
        requests[0].user.contains("PROJECT: The car"),
        "the van waits: its only touch was undone"
    );
    assert!(
        tb.item_titled("The car")
            .await
            .body
            .contains("Brakes ordered.")
    );
    assert!(
        tb.item_titled("The van").await.body.is_empty(),
        "the untouched project is not refreshed"
    );
}
