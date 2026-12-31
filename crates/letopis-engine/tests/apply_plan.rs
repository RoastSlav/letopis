//! `letopis apply` against the in-memory store: a dry run writes nothing and prints the
//! lines, the apply makes one run whose changes match, `/undo` takes the whole plan back,
//! and a plan that fails validation writes nothing.

// Test code fails loudly on broken preconditions; R6's ban on unwrap/expect/panic is for
// library code (same reason as the testkit's crate-level allow).
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use common::Testbed;
use letopis_core::change::{
    ChangeOp, ChangeSet, CollectionRef, ItemDraft, ItemPatch, ItemRef, Relation, RunKind,
};
use letopis_core::chat::{CardAction, Command as ChatCommand};
use letopis_core::ids::ItemId;
use letopis_core::item::Sensitivity;
use letopis_core::item::{ItemKind, ItemStatus, Strength};
use letopis_core::job::JobKind;
use letopis_core::ports::{ChangeLogRead, Clock, ItemRead, JobQueue, KnowledgeWrite, LinkInfo};
use letopis_engine::apply_plan::ApplyPlan;
use letopis_engine::commands::Commands;
use letopis_engine::focus::waiting_met;
use letopis_engine::review::act;
use serde_json::json;

/// The plan text: the reason plus the ops.
fn plan_text(ops: serde_json::Value) -> String {
    json!({ "reason": "the grand reorganisation", "ops": ops }).to_string()
}

/// Seeds an item of `kind` titled `title` inside project `project` (as a user run).
async fn seed_in_project(tb: &Testbed, project: ItemId, kind: ItemKind, title: &str) -> ItemId {
    let mut draft = ItemDraft::new(kind, title);
    draft.project = Some(ItemRef::Existing(project));
    tb.seed_draft(draft).await
}

/// The number of runs in the store.
async fn run_count(tb: &Testbed) -> usize {
    tb.store.recent_runs(None, 1000).await.unwrap().len()
}

/// The fixture the plan works on: a project, a task in it, an intention, a note.
struct Fixture {
    project: ItemId,
    task: ItemId,
    intention: ItemId,
    note: ItemId,
}

async fn fixture(tb: &Testbed) -> Fixture {
    let project = tb.seed(ItemKind::Project, "AI server").await;
    let task = seed_in_project(tb, project, ItemKind::Task, "Build the NAS").await;
    let intention = tb.seed(ItemKind::Intention, "Learn Rust").await;
    let note = tb.seed(ItemKind::Note, "Old note").await;
    Fixture {
        project,
        task,
        intention,
        note,
    }
}

/// The plan's ops: create the new project, move the task into it, rename the old project,
/// refile the intention as a thing, remove the duplicate note.
fn reorg_ops(fx: &Fixture) -> String {
    plan_text(json!([
        { "op": "create", "key": "hub", "kind": "project", "title": "Smart Home" },
        { "op": "update", "id": fx.task, "project": { "new": "hub" } },
        { "op": "update", "id": fx.project, "title": "Local AI" },
        { "op": "update", "id": fx.intention, "kind": "thing", "status": "owned" },
        { "op": "remove", "id": fx.note, "reason": "duplicate of Build the NAS" },
    ]))
}

/// Dry run: one line per op in plain words with the current titles, nothing written,
/// no follow-up jobs queued.
#[tokio::test]
async fn dry_run_prints_the_lines_and_writes_nothing() {
    let tb = Testbed::new();
    let fx = fixture(&tb).await;
    let before = run_count(&tb).await;
    let planned = ApplyPlan::new(tb.deps())
        .review(&reorg_ops(&fx))
        .await
        .unwrap();
    assert_eq!(
        planned.lines,
        [
            "create project \"Smart Home\"",
            "move \"Build the NAS\": AI server → Smart Home",
            "rename project \"AI server\" → \"Local AI\"",
            "update \"Learn Rust\": kind intention → thing, status open → owned",
            "remove \"Old note\" (duplicate of Build the NAS)",
        ],
        "one plain-words line per op"
    );
    assert_eq!(run_count(&tb).await, before, "a dry run writes no run");
    assert!(
        !tb.store.seen("vault:now").await.unwrap(),
        "no vault job queued"
    );
    assert!(
        !tb.store.seen("embed").await.unwrap(),
        "no embed job queued"
    );
    let task = tb.store.item(fx.task).await.unwrap().unwrap();
    assert_eq!(task.project, Some(fx.project), "the task did not move");
    let project = tb.store.item(fx.project).await.unwrap().unwrap();
    assert_eq!(project.title, "AI server", "the project was not renamed");
    let note = tb.store.item(fx.note).await.unwrap().unwrap();
    assert_eq!(note.status, ItemStatus::Open, "the note was not removed");
}

/// Apply: one run of kind `user` whose changes match the ops, the items in their new
/// state, and the vault and embed jobs queued.
#[tokio::test]
async fn apply_makes_one_run_whose_changes_match() {
    let tb = Testbed::new();
    let fx = fixture(&tb).await;
    let before = run_count(&tb).await;
    let applied = ApplyPlan::new(tb.deps())
        .apply(&reorg_ops(&fx))
        .await
        .unwrap();
    assert_eq!(applied.lines.len(), 5);
    let runs = tb.store.recent_runs(None, 10).await.unwrap();
    assert_eq!(
        runs.len(),
        before + 1,
        "exactly one more run for the whole plan"
    );
    assert_eq!(runs[0].kind, RunKind::User);
    assert_eq!(runs[0].changes, 5, "one change row per op");
    let created = applied.run.created(0).expect("op 0 is a create");
    let smart_home = tb.store.item(created).await.unwrap().unwrap();
    assert_eq!(smart_home.kind, ItemKind::Project);
    assert_eq!(smart_home.title, "Smart Home");
    let task = tb.store.item(fx.task).await.unwrap().unwrap();
    assert_eq!(
        task.project,
        Some(created),
        "the task moved into the new project"
    );
    let project = tb.store.item(fx.project).await.unwrap().unwrap();
    assert_eq!(project.title, "Local AI", "the project was renamed");
    let intention = tb.store.item(fx.intention).await.unwrap().unwrap();
    assert_eq!(intention.kind, ItemKind::Thing);
    assert_eq!(intention.status, ItemStatus::Owned);
    let note = tb.store.item(fx.note).await.unwrap().unwrap();
    assert_eq!(
        note.status,
        ItemStatus::Removed,
        "removed is a status, not a delete"
    );
    assert!(
        tb.store.seen("vault:now").await.unwrap(),
        "the vault catch-up job is queued"
    );
    assert!(
        tb.store.seen("embed").await.unwrap(),
        "the embed job is queued"
    );
}

/// `/undo` through the commands path takes the whole plan back: the task is home, the
/// project is named as before, the intention is an intention again, the note is back,
/// and the created project is removed.
#[tokio::test]
async fn undo_through_the_commands_path_restores_everything() {
    let tb = Testbed::new();
    let fx = fixture(&tb).await;
    let applied = ApplyPlan::new(tb.deps())
        .apply(&reorg_ops(&fx))
        .await
        .unwrap();
    let created = applied.run.created(0).unwrap();
    let reply = Commands::new(tb.deps())
        .run(&ChatCommand {
            name: "undo".to_string(),
            options: Vec::new(),
        })
        .await
        .unwrap();
    assert!(reply.text.contains("Undone: 5 change(s)"), "{}", reply.text);
    let task = tb.store.item(fx.task).await.unwrap().unwrap();
    assert_eq!(
        task.project,
        Some(fx.project),
        "the task is back in its project"
    );
    let project = tb.store.item(fx.project).await.unwrap().unwrap();
    assert_eq!(project.title, "AI server", "the project keeps its name");
    let intention = tb.store.item(fx.intention).await.unwrap().unwrap();
    assert_eq!(intention.kind, ItemKind::Intention);
    assert_eq!(intention.status, ItemStatus::Open);
    let note = tb.store.item(fx.note).await.unwrap().unwrap();
    assert_eq!(note.status, ItemStatus::Open, "the removed note is back");
    let smart_home = tb.store.item(created).await.unwrap().unwrap();
    assert_eq!(
        smart_home.status,
        ItemStatus::Removed,
        "the created project is removed"
    );
}

/// A plan that fails validation writes nothing: an unknown id and an already-removed
/// item are both refused, naming the op's index.
#[tokio::test]
async fn a_plan_that_fails_validation_writes_nothing() {
    let tb = Testbed::new();
    let fx = fixture(&tb).await;
    let unknown = plan_text(json!([
        { "op": "update", "id": ItemId::new(), "title": "x" }
    ]));
    let err = ApplyPlan::new(tb.deps())
        .review(&unknown)
        .await
        .unwrap_err();
    assert!(
        err.to_string().contains("op 0") && err.to_string().contains("does not exist"),
        "{err}"
    );
    let err = ApplyPlan::new(tb.deps()).apply(&unknown).await.unwrap_err();
    assert!(err.to_string().contains("op 0"), "{err}");
    assert_eq!(
        run_count(&tb).await,
        4,
        "the four seed runs are all there is"
    );
    let task = tb.store.item(fx.task).await.unwrap().unwrap();
    assert_eq!(task.title, "Build the NAS", "nothing changed");

    // A remove of an already-removed item.
    tb.set_status(fx.note, ItemStatus::Removed).await;
    let before = run_count(&tb).await;
    let removed = plan_text(json!([
        { "op": "remove", "id": fx.note, "reason": "again" }
    ]));
    let err = ApplyPlan::new(tb.deps()).apply(&removed).await.unwrap_err();
    assert!(
        err.to_string().contains("op 0") && err.to_string().contains("already removed"),
        "{err}"
    );
    assert_eq!(
        run_count(&tb).await,
        before,
        "the refused plan wrote nothing"
    );
}

/// A kind change away from `intention` clears the strength with it (tidy's rule): an
/// intention with a strength — as imported intentions carry — refiled as a thing applies,
/// and the item ends with no strength.
#[tokio::test]
async fn a_kind_change_off_intention_clears_the_strength() {
    let tb = Testbed::new();
    let mut draft = ItemDraft::new(ItemKind::Intention, "Roseberry Pi 5 8GB");
    draft.strength = Some(Strength::Someday);
    let pi = tb.seed_draft(draft).await;
    let plan = plan_text(json!([
        { "op": "update", "id": pi, "kind": "thing", "status": "owned" },
    ]));
    let applied = ApplyPlan::new(tb.deps()).apply(&plan).await.unwrap();
    assert_eq!(applied.lines.len(), 1);
    let item = tb.store.item(pi).await.unwrap().unwrap();
    assert_eq!(item.kind, ItemKind::Thing);
    assert_eq!(item.status, ItemStatus::Owned);
    assert_eq!(item.strength, None, "leaving intention clears the strength");
}

/// The dry run catches everything the apply would refuse: every update is applied to its
/// loaded item and validated, and all failing ops are reported — a note given the thing
/// status `owned` fails naming its op, the intention refiled as a thing (fix 1) passes,
/// and nothing is written.
#[tokio::test]
async fn dry_run_catches_every_refusal() {
    let tb = Testbed::new();
    let note = tb.seed(ItemKind::Note, "Old note").await;
    let task = tb.seed(ItemKind::Task, "Call Ivan").await;
    let mut draft = ItemDraft::new(ItemKind::Intention, "Roseberry Pi 5 8GB");
    draft.strength = Some(Strength::Someday);
    let pi = tb.seed_draft(draft).await;
    let bad = plan_text(json!([
        { "op": "update", "id": note, "status": "owned" },
        { "op": "update", "id": pi, "kind": "thing", "status": "owned" },
        { "op": "update", "id": task, "status": "achieved" },
    ]));
    let err = ApplyPlan::new(tb.deps()).review(&bad).await.unwrap_err();
    let text = err.to_string();
    assert!(
        text.contains("op 0") && text.contains("note can't be owned"),
        "{text}"
    );
    assert!(
        text.contains("op 2") && text.contains("task can't be achieved"),
        "{text}"
    );
    assert!(
        !text.contains("op 1"),
        "the intention refiled as a thing passes: {text}"
    );
    assert_eq!(run_count(&tb).await, 3, "the refused plan wrote nothing");
    // The `waits_for` case passes the dry run on its own.
    let ok = plan_text(json!([
        { "op": "update", "id": pi, "kind": "thing", "status": "owned" },
    ]));
    ApplyPlan::new(tb.deps()).review(&ok).await.unwrap();
}

/// A plan's `link` op — the dry-run line, the applied link, and `/undo`
/// removing it again.
#[tokio::test]
async fn a_link_op_links_two_items_and_undo_removes_it() {
    let tb = Testbed::new();
    let fx = fixture(&tb).await;
    let plan = plan_text(json!([
        {
            "op": "link",
            "from": { "id": fx.task },
            "to": { "id": fx.intention },
            "relation": "waits_for"
        },
    ]));

    let planned = ApplyPlan::new(tb.deps()).review(&plan).await.unwrap();
    assert_eq!(
        planned.lines,
        [
            "link \"Build the NAS\" waits for \"Learn Rust\"",
            "update \"Build the NAS\": waits on \"Learn Rust\"",
        ],
        "the dry-run line, plus the condition the link sets (fix-1)"
    );

    let applied = ApplyPlan::new(tb.deps()).apply(&plan).await.unwrap();
    assert_eq!(
        applied.run.changes.len(),
        2,
        "the link and the condition it sets (fix-1)"
    );
    let links = tb.store.links(fx.task).await.unwrap();
    assert!(
        links.contains(&LinkInfo {
            relation: Relation::WaitsFor,
            from: fx.task,
            to: fx.intention,
        }),
        "the link is there: {links:?}"
    );

    let reply = Commands::new(tb.deps())
        .run(&ChatCommand {
            name: "undo".to_string(),
            options: Vec::new(),
        })
        .await
        .unwrap();
    assert!(reply.text.contains("Undone: 2 change(s)"), "{}", reply.text);
    let links = tb.store.links(fx.task).await.unwrap();
    assert!(
        !links
            .iter()
            .any(|link| link.relation == Relation::WaitsFor && link.to == fx.intention),
        "undo removed the link: {links:?}"
    );
}

/// A plan `link` with `waits_for` sets the source's condition to the
/// target's title, so the wait is found and met like every other one: closing the
/// target records the met for the waiting source.
#[tokio::test]
async fn a_plan_waits_for_link_sets_the_condition_and_closing_meets_it() {
    let tb = Testbed::new();
    let fx = fixture(&tb).await;
    let plan = plan_text(json!([
        {
            "op": "link",
            "from": { "id": fx.task },
            "to": { "id": fx.intention },
            "relation": "waits_for"
        },
    ]));
    ApplyPlan::new(tb.deps()).apply(&plan).await.unwrap();
    let task = tb.store.item(fx.task).await.unwrap().unwrap();
    assert_eq!(
        task.waiting_on.as_deref(),
        Some("Learn Rust"),
        "the condition is the target's title"
    );

    // Closing the target records the met for the waiting source (the shared helper).
    act(&tb.deps(), fx.intention, CardAction::Done)
        .await
        .unwrap();
    let met = waiting_met(&tb.deps(), tb.clock.now(), 7).await.unwrap();
    assert!(
        met.contains(&fx.task),
        "the waiting source got the met record: {met:?}"
    );
}

/// The dry run shows the appended met record as `wait met: "X" was
/// waiting on "Y"`, not a bare `update "X"`.
#[tokio::test]
async fn the_dry_run_shows_the_appended_met_line() {
    let tb = Testbed::new();
    let fx = fixture(&tb).await;
    // A task waiting for the intention: condition and link, as the filing leaves them.
    let mut draft = ItemDraft::new(ItemKind::Task, "Finish the sofa move");
    draft.waiting_on = Some("Learn Rust".to_string());
    let task = tb.seed_draft(draft).await;
    tb.store
        .apply(
            ChangeSet {
                run: RunKind::User,
                capture: None,
                ops: vec![ChangeOp::Link {
                    from: ItemRef::Existing(task),
                    to: ItemRef::Existing(fx.intention),
                    relation: Relation::WaitsFor,
                    reason: "the task waits for the intention".to_string(),
                }],
                role: None,
                model: None,
            },
            tb.clock.now(),
        )
        .await
        .unwrap();

    // The plan closes the intention: the met rides the same run.
    let plan = plan_text(json!([
        { "op": "update", "id": fx.intention, "status": "achieved" },
    ]));
    let planned = ApplyPlan::new(tb.deps()).review(&plan).await.unwrap();
    assert_eq!(
        planned.lines,
        [
            "update \"Learn Rust\": status open → achieved",
            "wait met: \"Finish the sofa move\" was waiting on \"Learn Rust\"",
        ],
        "the met line names what it met"
    );
}

/// A plan that links a wait and closes the target in one plan
/// records nothing — the source never waited, so nothing ended for it: no condition, no
/// `wait met:` line, the link is stored and that is all.
#[tokio::test]
async fn a_plan_that_links_a_wait_and_closes_the_target_records_nothing() {
    let tb = Testbed::new();
    let fx = fixture(&tb).await;
    let plan = plan_text(json!([
        {
            "op": "link",
            "from": { "id": fx.task },
            "to": { "id": fx.intention },
            "relation": "waits_for"
        },
        { "op": "update", "id": fx.intention, "status": "achieved" },
    ]));
    let planned = ApplyPlan::new(tb.deps()).review(&plan).await.unwrap();
    assert_eq!(
        planned.lines,
        [
            "link \"Build the NAS\" waits for \"Learn Rust\"",
            "update \"Learn Rust\": status open → achieved",
        ],
        "the dry run shows exactly what the apply then does — no met line"
    );
    let applied = ApplyPlan::new(tb.deps()).apply(&plan).await.unwrap();
    assert_eq!(
        applied.lines, planned.lines,
        "the apply shows the same lines"
    );
    let task = tb.store.item(fx.task).await.unwrap().unwrap();
    assert_eq!(
        task.waiting_on, None,
        "the closed target gives no condition"
    );
    let links = tb.store.links(fx.task).await.unwrap();
    assert!(
        links.contains(&LinkInfo {
            relation: Relation::WaitsFor,
            from: fx.task,
            to: fx.intention,
        }),
        "the link is there: {links:?}"
    );
    let intention = tb.store.item(fx.intention).await.unwrap().unwrap();
    assert_eq!(intention.status, ItemStatus::Achieved, "the target closed");
}

/// A created source never waits — a `waits_for` link from a create to a
/// target the same set closes sets no condition on the draft, which would wait forever.
#[tokio::test]
async fn a_plan_that_links_a_wait_and_closes_the_target_a_created_source_never_waits() {
    let tb = Testbed::new();
    let fx = fixture(&tb).await;
    let plan = plan_text(json!([
        { "op": "create", "key": "chore", "kind": "task", "title": "Water the plants" },
        {
            "op": "link",
            "from": { "new": "chore" },
            "to": { "id": fx.intention },
            "relation": "waits_for"
        },
        { "op": "update", "id": fx.intention, "status": "achieved" },
    ]));
    let applied = ApplyPlan::new(tb.deps()).apply(&plan).await.unwrap();
    let created = applied.run.created(0).unwrap();
    let item = tb.store.item(created).await.unwrap().unwrap();
    assert_eq!(
        item.waiting_on, None,
        "the created source never waits for the closed target"
    );
}

/// A wait rewritten by the closing plan is kept — a stored waiter whose
/// condition the plan rewrites while it closes the target keeps the plan's words; no met
/// record wipes them, and none is shown.
#[tokio::test]
async fn a_wait_rewritten_by_the_closing_plan_is_kept() {
    let tb = Testbed::new();
    let fx = fixture(&tb).await;
    // A stored waiter on the intention: condition and link, as the filing leaves them.
    let mut draft = ItemDraft::new(ItemKind::Task, "Finish the sofa move");
    draft.waiting_on = Some("rent".to_string());
    let task = tb.seed_draft(draft).await;
    tb.store
        .apply(
            ChangeSet {
                run: RunKind::User,
                capture: None,
                ops: vec![ChangeOp::Link {
                    from: ItemRef::Existing(task),
                    to: ItemRef::Existing(fx.intention),
                    relation: Relation::WaitsFor,
                    reason: "the task waits for the intention".to_string(),
                }],
                role: None,
                model: None,
            },
            tb.clock.now(),
        )
        .await
        .unwrap();

    // One plan closes the target and rewrites the waiter's condition.
    let plan = plan_text(json!([
        { "op": "update", "id": fx.intention, "status": "achieved" },
        { "op": "update", "id": task, "waiting_on": "money" },
    ]));
    let planned = ApplyPlan::new(tb.deps()).review(&plan).await.unwrap();
    assert!(
        !planned
            .lines
            .iter()
            .any(|line| line.starts_with("wait met:")),
        "no met line — the plan's words stand: {:?}",
        planned.lines
    );
    ApplyPlan::new(tb.deps()).apply(&plan).await.unwrap();
    let item = tb.store.item(task).await.unwrap().unwrap();
    assert_eq!(
        item.waiting_on.as_deref(),
        Some("money"),
        "the rewritten condition is kept"
    );
}

/// The plan's own condition wins — a `waits_for` link over an item the
/// plan patches keeps the patch's value, and its null, never the target's title the
/// link would otherwise set.
#[tokio::test]
async fn a_plan_link_keeps_the_condition_the_plan_sets() {
    let tb = Testbed::new();
    let fx = fixture(&tb).await;
    // The plan sets a value: the link does not overwrite it.
    let value = plan_text(json!([
        { "op": "update", "id": fx.task, "waiting_on": "money" },
        {
            "op": "link",
            "from": { "id": fx.task },
            "to": { "id": fx.intention },
            "relation": "waits_for"
        },
    ]));
    ApplyPlan::new(tb.deps()).apply(&value).await.unwrap();
    let task = tb.store.item(fx.task).await.unwrap().unwrap();
    assert_eq!(
        task.waiting_on.as_deref(),
        Some("money"),
        "the plan's value stands, not the target's title"
    );
    // The plan clears a source that carries none: the link does not set the title.
    let fresh = tb.seed(ItemKind::Task, "Water the plants").await;
    let cleared = plan_text(json!([
        { "op": "update", "id": fresh, "waiting_on": null },
        {
            "op": "link",
            "from": { "id": fresh },
            "to": { "id": fx.intention },
            "relation": "waits_for"
        },
    ]));
    ApplyPlan::new(tb.deps()).apply(&cleared).await.unwrap();
    let item = tb.store.item(fresh).await.unwrap().unwrap();
    assert_eq!(
        item.waiting_on, None,
        "the plan's clear stands, not the target's title"
    );
}

/// A plan reason cannot pose as a met wait — the "waiting met: "
/// prefix belongs to the records the engine appends; an op's own reason on every kind
/// that carries one, and the plan's reason an op inherits, are all refused, naming the
/// op.
#[test]
fn a_plan_reason_cannot_pose_as_a_met_wait() {
    let item = ItemId::new();
    let other = ItemId::new();
    let reserved = "waiting met: rent";
    // An op's own reason, on each kind that carries one.
    for op in [
        json!({ "op": "remove", "id": item, "reason": reserved }),
        json!({ "op": "update", "id": item, "title": "Build the NAS server", "reason": reserved }),
        json!({
            "op": "remove_from_collection",
            "collection": "Home Furnishing",
            "item": item,
            "reason": reserved
        }),
        json!({
            "op": "set_sensitivity",
            "item": item,
            "sensitivity": "normal",
            "reason": reserved
        }),
        json!({
            "op": "link",
            "from": { "id": item },
            "to": { "id": other },
            "relation": "waits_for",
            "reason": reserved
        }),
    ] {
        let err =
            letopis_engine::apply_plan::parse_plan_named(&plan_text(json!([op]))).unwrap_err();
        assert!(
            err.to_string().contains("op 0") && err.to_string().contains("must not start with"),
            "{err}"
        );
    }
    // The plan's reason, inherited by an op without its own.
    let file_reason = json!({
        "reason": reserved,
        "ops": [
            { "op": "update", "id": item, "title": "Build the NAS server" },
        ],
    })
    .to_string();
    let err = letopis_engine::apply_plan::parse_plan_named(&file_reason).unwrap_err();
    assert!(
        err.to_string().contains("op 0") && err.to_string().contains("must not start with"),
        "{err}"
    );
    // A create carries the plan's reason — refused too.
    let create_file = json!({
        "reason": reserved,
        "ops": [
            { "op": "create", "key": "a", "kind": "note", "title": "T" },
        ],
    })
    .to_string();
    let err = letopis_engine::apply_plan::parse_plan_named(&create_file).unwrap_err();
    assert!(
        err.to_string().contains("op 0") && err.to_string().contains("must not start with"),
        "{err}"
    );
}

/// The set's own words on a linked source's condition stand — a plan that
/// patches the source and links it to a target it closes keeps the patch's value, no met
/// record; a null patch keeps the source clear.
#[tokio::test]
async fn a_linked_source_keeps_the_condition_the_set_patches() {
    let tb = Testbed::new();
    let fx = fixture(&tb).await;
    // A value: the record would name it and clear it; none is recorded.
    let value = plan_text(json!([
        { "op": "update", "id": fx.task, "waiting_on": "money" },
        {
            "op": "link",
            "from": { "id": fx.task },
            "to": { "id": fx.intention },
            "relation": "waits_for"
        },
        { "op": "update", "id": fx.intention, "status": "achieved" },
    ]));
    let planned = ApplyPlan::new(tb.deps()).review(&value).await.unwrap();
    assert!(
        !planned
            .lines
            .iter()
            .any(|line| line.starts_with("wait met:")),
        "no met line — the set's words stand: {:?}",
        planned.lines
    );
    ApplyPlan::new(tb.deps()).apply(&value).await.unwrap();
    let task = tb.store.item(fx.task).await.unwrap().unwrap();
    assert_eq!(
        task.waiting_on.as_deref(),
        Some("money"),
        "the patched condition stands"
    );
    // A clear: the source stays clear, no condition from the closed target.
    let fresh = tb.seed(ItemKind::Task, "Water the plants").await;
    let cleared = plan_text(json!([
        { "op": "update", "id": fresh, "waiting_on": null },
        {
            "op": "link",
            "from": { "id": fresh },
            "to": { "id": fx.intention },
            "relation": "waits_for"
        },
        { "op": "update", "id": fx.intention, "status": "achieved" },
    ]));
    ApplyPlan::new(tb.deps()).apply(&cleared).await.unwrap();
    let item = tb.store.item(fresh).await.unwrap().unwrap();
    assert_eq!(item.waiting_on, None, "the cleared condition stays cleared");
}

/// A stored condition stays when the set links the source to another
/// target it closes — closing that target ends only the wait that was about it; the
/// unrelated condition is not met and not cleared.
#[tokio::test]
async fn a_stored_condition_stays_when_the_set_links_and_closes_another_target() {
    let tb = Testbed::new();
    let fx = fixture(&tb).await;
    // The task waits on "money" from before; the link is to the intention, which the
    // same plan closes.
    let mut draft = ItemDraft::new(ItemKind::Task, "Finish the sofa move");
    draft.waiting_on = Some("money".to_string());
    let task = tb.seed_draft(draft).await;
    let plan = plan_text(json!([
        {
            "op": "link",
            "from": { "id": task },
            "to": { "id": fx.intention },
            "relation": "waits_for"
        },
        { "op": "update", "id": fx.intention, "status": "achieved" },
    ]));
    let planned = ApplyPlan::new(tb.deps()).review(&plan).await.unwrap();
    assert!(
        !planned
            .lines
            .iter()
            .any(|line| line.starts_with("wait met:")),
        "no met line — the closed target ends no other wait: {:?}",
        planned.lines
    );
    ApplyPlan::new(tb.deps()).apply(&plan).await.unwrap();
    let item = tb.store.item(task).await.unwrap().unwrap();
    assert_eq!(
        item.waiting_on.as_deref(),
        Some("money"),
        "the stored condition stays"
    );
}

/// Seeds a `WaitsFor` link from `from` to `to` (a user run), as the filing leaves it.
async fn seed_wait_link(tb: &Testbed, from: ItemId, to: ItemId) {
    tb.store
        .apply(
            ChangeSet {
                run: RunKind::User,
                capture: None,
                ops: vec![ChangeOp::Link {
                    from: ItemRef::Existing(from),
                    to: ItemRef::Existing(to),
                    relation: Relation::WaitsFor,
                    reason: "the item waits for the target".to_string(),
                }],
                role: None,
                model: None,
            },
            tb.clock.now(),
        )
        .await
        .unwrap();
}

/// Seeds a stored waiter: the task "Finish the sofa move" with condition `condition`,
/// linked to `target` — linked before any plan comes.
async fn seed_stored_waiter(tb: &Testbed, condition: &str, target: ItemId) -> ItemId {
    let mut draft = ItemDraft::new(ItemKind::Task, "Finish the sofa move");
    draft.waiting_on = Some(condition.to_string());
    let task = tb.seed_draft(draft).await;
    seed_wait_link(tb, task, target).await;
    task
}

/// Two links, one open and one closed target, in both orders — the
/// condition is the open target's title (the first open one), no met record, and the
/// wait is not cleared.
#[tokio::test]
async fn two_links_one_open_and_one_closed_keep_the_wait_in_both_orders() {
    let tb = Testbed::new();
    let open_target = tb.seed(ItemKind::Task, "Water the plants").await;
    let closed_target = tb.seed(ItemKind::Intention, "Learn Rust").await;
    // Order one: the open link comes first.
    let source_a = tb.seed(ItemKind::Task, "Finish the sofa move").await;
    let plan_a = plan_text(json!([
        {
            "op": "link",
            "from": { "id": source_a },
            "to": { "id": open_target },
            "relation": "waits_for"
        },
        {
            "op": "link",
            "from": { "id": source_a },
            "to": { "id": closed_target },
            "relation": "waits_for"
        },
        { "op": "update", "id": closed_target, "status": "achieved" },
    ]));
    let planned = ApplyPlan::new(tb.deps()).review(&plan_a).await.unwrap();
    assert!(
        !planned
            .lines
            .iter()
            .any(|line| line.starts_with("wait met:")),
        "no met line: {:?}",
        planned.lines
    );
    ApplyPlan::new(tb.deps()).apply(&plan_a).await.unwrap();
    let item = tb.store.item(source_a).await.unwrap().unwrap();
    assert_eq!(
        item.waiting_on.as_deref(),
        Some("Water the plants"),
        "the open target's title is the condition"
    );
    // Order two: the closed link comes first — the first open one still wins. Its own
    // closed target, so order one's waiter is not in the way.
    let closed_target_two = tb.seed(ItemKind::Intention, "Read more books").await;
    let source_b = tb.seed(ItemKind::Task, "Polish the bike").await;
    let plan_b = plan_text(json!([
        {
            "op": "link",
            "from": { "id": source_b },
            "to": { "id": closed_target_two },
            "relation": "waits_for"
        },
        {
            "op": "link",
            "from": { "id": source_b },
            "to": { "id": open_target },
            "relation": "waits_for"
        },
        { "op": "update", "id": closed_target_two, "status": "achieved" },
    ]));
    let planned = ApplyPlan::new(tb.deps()).review(&plan_b).await.unwrap();
    assert!(
        !planned
            .lines
            .iter()
            .any(|line| line.starts_with("wait met:")),
        "no met line: {:?}",
        planned.lines
    );
    ApplyPlan::new(tb.deps()).apply(&plan_b).await.unwrap();
    let item = tb.store.item(source_b).await.unwrap().unwrap();
    assert_eq!(
        item.waiting_on.as_deref(),
        Some("Water the plants"),
        "the first open target still wins"
    );
}

/// A created source follows the same rule — a condition only from an
/// open target: the closed link is skipped and the open one's title is the condition;
/// a created source that is not a task or an intention gets nothing.
#[tokio::test]
async fn a_created_source_waits_only_for_an_open_target() {
    let tb = Testbed::new();
    let closed_target = tb.seed(ItemKind::Intention, "Learn Rust").await;
    let open_target = tb.seed(ItemKind::Task, "Water the plants").await;
    // Closed first, open second: only the open one sets a condition.
    let plan = plan_text(json!([
        { "op": "create", "key": "chore", "kind": "task", "title": "Finish the sofa move" },
        {
            "op": "link",
            "from": { "new": "chore" },
            "to": { "id": closed_target },
            "relation": "waits_for"
        },
        {
            "op": "link",
            "from": { "new": "chore" },
            "to": { "id": open_target },
            "relation": "waits_for"
        },
        { "op": "update", "id": closed_target, "status": "achieved" },
    ]));
    let applied = ApplyPlan::new(tb.deps()).apply(&plan).await.unwrap();
    let created = applied.run.created(0).unwrap();
    let item = tb.store.item(created).await.unwrap().unwrap();
    assert_eq!(
        item.waiting_on.as_deref(),
        Some("Water the plants"),
        "only the open target sets a condition"
    );
    // A created note gets nothing.
    let note_plan = plan_text(json!([
        { "op": "create", "key": "memo", "kind": "note", "title": "Old note" },
        {
            "op": "link",
            "from": { "new": "memo" },
            "to": { "id": open_target },
            "relation": "waits_for"
        },
    ]));
    let applied = ApplyPlan::new(tb.deps()).apply(&note_plan).await.unwrap();
    let created_note = applied.run.created(0).unwrap();
    let note = tb.store.item(created_note).await.unwrap().unwrap();
    assert_eq!(note.waiting_on, None, "a created note gets no condition");
}

/// A source the same set reopens gets nothing from the target the
/// set closes — it never waited, so no record rides the run and no condition comes.
#[tokio::test]
async fn a_source_the_set_reopens_gets_no_record_when_the_target_closes() {
    let tb = Testbed::new();
    let mut draft = ItemDraft::new(ItemKind::Task, "Finish the sofa move");
    draft.status = Some(ItemStatus::Done);
    let source = tb.seed_draft(draft).await;
    let target = tb.seed(ItemKind::Intention, "Learn Rust").await;
    let plan = plan_text(json!([
        { "op": "update", "id": source, "status": "open" },
        {
            "op": "link",
            "from": { "id": source },
            "to": { "id": target },
            "relation": "waits_for"
        },
        { "op": "update", "id": target, "status": "achieved" },
    ]));
    let planned = ApplyPlan::new(tb.deps()).review(&plan).await.unwrap();
    assert!(
        !planned
            .lines
            .iter()
            .any(|line| line.starts_with("wait met:")),
        "no met line: {:?}",
        planned.lines
    );
    ApplyPlan::new(tb.deps()).apply(&plan).await.unwrap();
    let item = tb.store.item(source).await.unwrap().unwrap();
    assert_eq!(item.status, ItemStatus::Open, "the source was reopened");
    assert_eq!(item.waiting_on, None, "no condition from the closed target");
}

/// A source that is not a task or an intention gets nothing — no
/// condition from the link, no met record, even when the target closes.
#[tokio::test]
async fn a_note_source_gets_nothing() {
    let tb = Testbed::new();
    let note = tb.seed(ItemKind::Note, "Old note").await;
    let target = tb.seed(ItemKind::Intention, "Learn Rust").await;
    let plan = plan_text(json!([
        {
            "op": "link",
            "from": { "id": note },
            "to": { "id": target },
            "relation": "waits_for"
        },
        { "op": "update", "id": target, "status": "achieved" },
    ]));
    let planned = ApplyPlan::new(tb.deps()).review(&plan).await.unwrap();
    assert!(
        !planned
            .lines
            .iter()
            .any(|line| line.starts_with("wait met:")),
        "no met line: {:?}",
        planned.lines
    );
    ApplyPlan::new(tb.deps()).apply(&plan).await.unwrap();
    let item = tb.store.item(note).await.unwrap().unwrap();
    assert_eq!(item.waiting_on, None, "a note source gets no condition");
    // An open target too: no condition comes from the link either.
    let open_target = tb.seed(ItemKind::Task, "Water the plants").await;
    let open_plan = plan_text(json!([
        {
            "op": "link",
            "from": { "id": note },
            "to": { "id": open_target },
            "relation": "waits_for"
        },
    ]));
    ApplyPlan::new(tb.deps()).apply(&open_plan).await.unwrap();
    let item = tb.store.item(note).await.unwrap().unwrap();
    assert_eq!(
        item.waiting_on, None,
        "a note source gets no condition from an open target either"
    );
}

/// A source not live after the set gets nothing — the closed task is
/// linked to a target the set closes, and neither a condition nor a record comes.
#[tokio::test]
async fn a_source_not_live_after_the_set_gets_nothing() {
    let tb = Testbed::new();
    let mut draft = ItemDraft::new(ItemKind::Task, "Finish the sofa move");
    draft.status = Some(ItemStatus::Done);
    let source = tb.seed_draft(draft).await;
    let target = tb.seed(ItemKind::Intention, "Learn Rust").await;
    let plan = plan_text(json!([
        {
            "op": "link",
            "from": { "id": source },
            "to": { "id": target },
            "relation": "waits_for"
        },
        { "op": "update", "id": target, "status": "achieved" },
    ]));
    let planned = ApplyPlan::new(tb.deps()).review(&plan).await.unwrap();
    assert!(
        !planned
            .lines
            .iter()
            .any(|line| line.starts_with("wait met:")),
        "no met line: {:?}",
        planned.lines
    );
    ApplyPlan::new(tb.deps()).apply(&plan).await.unwrap();
    let item = tb.store.item(source).await.unwrap().unwrap();
    assert_eq!(item.waiting_on, None, "a closed source gets no condition");
    // An open target too: the source is not live after the set, so no condition comes.
    let open_target = tb.seed(ItemKind::Task, "Water the plants").await;
    let open_plan = plan_text(json!([
        {
            "op": "link",
            "from": { "id": source },
            "to": { "id": open_target },
            "relation": "waits_for"
        },
    ]));
    ApplyPlan::new(tb.deps()).apply(&open_plan).await.unwrap();
    let item = tb.store.item(source).await.unwrap().unwrap();
    assert_eq!(
        item.waiting_on, None,
        "a closed source gets no condition from an open target either"
    );
}

/// A source the set closes gets nothing — no condition from the link, no
/// met record.
#[tokio::test]
async fn a_source_the_set_closes_gets_nothing() {
    let tb = Testbed::new();
    let source = tb.seed(ItemKind::Task, "Finish the sofa move").await;
    let target = tb.seed(ItemKind::Task, "Water the plants").await;
    let plan = plan_text(json!([
        { "op": "update", "id": source, "status": "done" },
        {
            "op": "link",
            "from": { "id": source },
            "to": { "id": target },
            "relation": "waits_for"
        },
    ]));
    let planned = ApplyPlan::new(tb.deps()).review(&plan).await.unwrap();
    assert!(
        !planned
            .lines
            .iter()
            .any(|line| line.starts_with("wait met:")),
        "no met line: {:?}",
        planned.lines
    );
    ApplyPlan::new(tb.deps()).apply(&plan).await.unwrap();
    let item = tb.store.item(source).await.unwrap().unwrap();
    assert_eq!(
        item.waiting_on, None,
        "a source the set closes gets no condition"
    );
    // A source the set removes likewise gets nothing.
    let removed = tb.seed(ItemKind::Task, "Polish the bike").await;
    let open_target = tb.seed(ItemKind::Task, "Order new tyres").await;
    let remove_plan = plan_text(json!([
        { "op": "remove", "id": removed, "reason": "a duplicate of the sofa move" },
        {
            "op": "link",
            "from": { "id": removed },
            "to": { "id": open_target },
            "relation": "waits_for"
        },
    ]));
    ApplyPlan::new(tb.deps()).apply(&remove_plan).await.unwrap();
    let item = tb.store.item(removed).await.unwrap().unwrap();
    assert_eq!(item.waiting_on, None, "a removed source gets no condition");
}

/// A stored waiter the set clears records nothing — the set's words
/// stand, the condition stays clear.
#[tokio::test]
async fn a_stored_waiter_cleared_by_the_set_records_nothing() {
    let tb = Testbed::new();
    let intention = tb.seed(ItemKind::Intention, "Learn Rust").await;
    let task = seed_stored_waiter(&tb, "rent", intention).await;
    let plan = plan_text(json!([
        { "op": "update", "id": task, "waiting_on": null },
        { "op": "update", "id": intention, "status": "achieved" },
    ]));
    let planned = ApplyPlan::new(tb.deps()).review(&plan).await.unwrap();
    assert!(
        !planned
            .lines
            .iter()
            .any(|line| line.starts_with("wait met:")),
        "no met line — the set's words stand: {:?}",
        planned.lines
    );
    ApplyPlan::new(tb.deps()).apply(&plan).await.unwrap();
    let item = tb.store.item(task).await.unwrap().unwrap();
    assert_eq!(item.waiting_on, None, "the condition stays clear");
}

/// A stored waiter patched to the value it already has is still recorded
/// — the patch restates the condition, the met stands.
#[tokio::test]
async fn a_stored_waiter_patched_to_its_own_condition_is_still_recorded() {
    let tb = Testbed::new();
    let intention = tb.seed(ItemKind::Intention, "Learn Rust").await;
    let task = seed_stored_waiter(&tb, "rent", intention).await;
    let plan = plan_text(json!([
        { "op": "update", "id": task, "waiting_on": "rent" },
        { "op": "update", "id": intention, "status": "achieved" },
    ]));
    let planned = ApplyPlan::new(tb.deps()).review(&plan).await.unwrap();
    assert!(
        planned
            .lines
            .contains(&"wait met: \"Finish the sofa move\" was waiting on \"rent\"".to_string()),
        "the met stands: {:?}",
        planned.lines
    );
    ApplyPlan::new(tb.deps()).apply(&plan).await.unwrap();
    let item = tb.store.item(task).await.unwrap().unwrap();
    assert_eq!(item.waiting_on, None, "the record cleared the condition");
}

/// Two patches on one stored waiter — the last wins: the last patch
/// restates the stored condition, so the met stands and the condition is cleared.
#[tokio::test]
async fn the_last_patch_on_a_stored_waiter_wins() {
    let tb = Testbed::new();
    let intention = tb.seed(ItemKind::Intention, "Learn Rust").await;
    let task = seed_stored_waiter(&tb, "rent", intention).await;
    let plan = plan_text(json!([
        { "op": "update", "id": task, "waiting_on": "money" },
        { "op": "update", "id": task, "waiting_on": "rent" },
        { "op": "update", "id": intention, "status": "achieved" },
    ]));
    let planned = ApplyPlan::new(tb.deps()).review(&plan).await.unwrap();
    assert!(
        planned
            .lines
            .contains(&"wait met: \"Finish the sofa move\" was waiting on \"rent\"".to_string()),
        "the last patch wins: {:?}",
        planned.lines
    );
    ApplyPlan::new(tb.deps()).apply(&plan).await.unwrap();
    let item = tb.store.item(task).await.unwrap().unwrap();
    assert_eq!(item.waiting_on, None, "the record cleared the condition");
}

/// The level of a title — a condition taken from a
/// `Sensitive` target's title raises the `Normal` source in the same change; a `Normal`
/// target raises nothing.
#[tokio::test]
async fn a_sensitive_target_raises_the_source_and_a_normal_one_raises_nothing() {
    let tb = Testbed::new();
    let secret = tb
        .seed_item(ItemKind::Intention, "Mini PC", Sensitivity::Sensitive)
        .await;
    let source = tb.seed(ItemKind::Task, "Finish the sofa move").await;
    let plan = plan_text(json!([
        {
            "op": "link",
            "from": { "id": source },
            "to": { "id": secret },
            "relation": "waits_for"
        },
    ]));
    ApplyPlan::new(tb.deps()).apply(&plan).await.unwrap();
    let item = tb.store.item(source).await.unwrap().unwrap();
    assert_eq!(
        item.waiting_on.as_deref(),
        Some("Mini PC"),
        "the condition is the title"
    );
    assert_eq!(
        item.sensitivity,
        Sensitivity::Sensitive,
        "the sensitive title raised the source"
    );
    // A Normal target raises nothing.
    let plain = tb.seed(ItemKind::Intention, "Read more books").await;
    let plain_source = tb.seed(ItemKind::Task, "Polish the bike").await;
    let plain_plan = plan_text(json!([
        {
            "op": "link",
            "from": { "id": plain_source },
            "to": { "id": plain },
            "relation": "waits_for"
        },
    ]));
    ApplyPlan::new(tb.deps()).apply(&plain_plan).await.unwrap();
    let item = tb.store.item(plain_source).await.unwrap().unwrap();
    assert_eq!(
        item.waiting_on.as_deref(),
        Some("Read more books"),
        "the condition is the title"
    );
    assert_eq!(
        item.sensitivity,
        Sensitivity::Normal,
        "a normal title raises nothing"
    );
}

/// The level after the set — the set raises the target to
/// `Sensitive`, so the source the link words is raised in the same run.
#[tokio::test]
async fn the_set_raising_the_target_raises_the_source() {
    let tb = Testbed::new();
    let target = tb.seed(ItemKind::Intention, "Learn Rust").await;
    let source = tb.seed(ItemKind::Task, "Finish the sofa move").await;
    let plan = plan_text(json!([
        { "op": "set_sensitivity", "item": target, "sensitivity": "sensitive" },
        {
            "op": "link",
            "from": { "id": source },
            "to": { "id": target },
            "relation": "waits_for"
        },
    ]));
    ApplyPlan::new(tb.deps()).apply(&plan).await.unwrap();
    let item = tb.store.item(source).await.unwrap().unwrap();
    assert_eq!(
        item.sensitivity,
        Sensitivity::Sensitive,
        "the target's level after the set is Sensitive — the source rises with it"
    );
    assert_eq!(item.waiting_on.as_deref(), Some("Learn Rust"));
}

/// The set lowers a `Sensitive` source while its condition
/// comes from a `Sensitive` target — the source's level after the set is `Normal`, so
/// the raise stands and it stays `Sensitive`.
#[tokio::test]
async fn the_set_lowering_a_sensitive_source_leaves_it_raised_by_its_sensitive_target() {
    let tb = Testbed::new();
    let target = tb
        .seed_item(ItemKind::Intention, "Mini PC", Sensitivity::Sensitive)
        .await;
    let source = tb
        .seed_item(
            ItemKind::Task,
            "Finish the sofa move",
            Sensitivity::Sensitive,
        )
        .await;
    let plan = plan_text(json!([
        { "op": "set_sensitivity", "item": source, "sensitivity": "normal" },
        {
            "op": "link",
            "from": { "id": source },
            "to": { "id": target },
            "relation": "waits_for"
        },
    ]));
    ApplyPlan::new(tb.deps()).apply(&plan).await.unwrap();
    let item = tb.store.item(source).await.unwrap().unwrap();
    assert_eq!(
        item.sensitivity,
        Sensitivity::Sensitive,
        "the sensitive condition keeps the source Sensitive"
    );
}

/// A draft source is raised by a stored `Sensitive` target —
/// the created item carries the level and the condition.
#[tokio::test]
async fn a_draft_source_is_raised_by_a_stored_sensitive_target() {
    let tb = Testbed::new();
    let target = tb
        .seed_item(ItemKind::Intention, "Mini PC", Sensitivity::Sensitive)
        .await;
    let plan = plan_text(json!([
        { "op": "create", "key": "chore", "kind": "task", "title": "Finish the sofa move" },
        {
            "op": "link",
            "from": { "new": "chore" },
            "to": { "id": target },
            "relation": "waits_for"
        },
    ]));
    let applied = ApplyPlan::new(tb.deps()).apply(&plan).await.unwrap();
    let created = applied.run.created(0).unwrap();
    let item = tb.store.item(created).await.unwrap().unwrap();
    assert_eq!(
        item.sensitivity,
        Sensitivity::Sensitive,
        "the draft source rises with the sensitive target"
    );
    assert_eq!(item.waiting_on.as_deref(), Some("Mini PC"));
}

/// A target created `Sensitive` in the same set — the
/// source it words rises with the draft's level.
#[tokio::test]
async fn a_new_sensitive_target_raises_a_new_source() {
    let tb = Testbed::new();
    let mut target = ItemDraft::new(ItemKind::Intention, "Mini PC");
    target.sensitivity = Sensitivity::Sensitive;
    let source = ItemDraft::new(ItemKind::Task, "Finish the sofa move");
    let set = ChangeSet {
        run: RunKind::User,
        capture: None,
        ops: vec![
            ChangeOp::Create {
                draft: target,
                reason: "the mini PC".to_string(),
            },
            ChangeOp::Create {
                draft: source,
                reason: "the move".to_string(),
            },
            ChangeOp::Link {
                from: ItemRef::New(1),
                to: ItemRef::New(0),
                relation: Relation::WaitsFor,
                reason: "the move waits for the mini PC".to_string(),
            },
        ],
        role: None,
        model: None,
    };
    let applied = ApplyPlan::new(tb.deps()).apply_set(set).await.unwrap();
    let created = applied.run.created(1).unwrap();
    let item = tb.store.item(created).await.unwrap().unwrap();
    assert_eq!(
        item.sensitivity,
        Sensitivity::Sensitive,
        "the new sensitive target raises the new source"
    );
    assert_eq!(item.waiting_on.as_deref(), Some("Mini PC"));
}

/// An already done target the set sets to done again or
/// removes — nothing ends in this run, so a stored waiter on it is not met and keeps
/// its condition.
#[tokio::test]
async fn an_already_done_target_the_set_re_closes_or_removes_meets_no_stored_waiter() {
    let tb = Testbed::new();
    let done = tb.seed(ItemKind::Intention, "Learn Rust").await;
    tb.set_status(done, ItemStatus::Achieved).await;
    let task = seed_stored_waiter(&tb, "rent", done).await;
    // Done again: nothing ended now.
    let again = plan_text(json!([
        { "op": "update", "id": done, "status": "achieved" },
    ]));
    let planned = ApplyPlan::new(tb.deps()).review(&again).await.unwrap();
    assert!(
        !planned
            .lines
            .iter()
            .any(|line| line.starts_with("wait met:")),
        "no met line: {:?}",
        planned.lines
    );
    ApplyPlan::new(tb.deps()).apply(&again).await.unwrap();
    let item = tb.store.item(task).await.unwrap().unwrap();
    assert_eq!(
        item.waiting_on.as_deref(),
        Some("rent"),
        "the stored condition stays"
    );
    // Removed: still nothing ended now — it was already closed.
    let removed = tb.seed(ItemKind::Intention, "Read more books").await;
    tb.set_status(removed, ItemStatus::Dropped).await;
    let waiter = seed_stored_waiter(&tb, "time", removed).await;
    let remove_plan = plan_text(json!([
        { "op": "remove", "id": removed, "reason": "a duplicate" },
    ]));
    let planned = ApplyPlan::new(tb.deps())
        .review(&remove_plan)
        .await
        .unwrap();
    assert!(
        !planned
            .lines
            .iter()
            .any(|line| line.starts_with("wait met:")),
        "no met line: {:?}",
        planned.lines
    );
    ApplyPlan::new(tb.deps()).apply(&remove_plan).await.unwrap();
    let item = tb.store.item(waiter).await.unwrap().unwrap();
    assert_eq!(
        item.waiting_on.as_deref(),
        Some("time"),
        "the stored condition stays"
    );
}

/// A stored waiter whose target is closed and reopened in
/// the set — live after the set, so nothing ended now and it is not met.
#[tokio::test]
async fn a_stored_waiter_whose_target_is_closed_and_reopened_in_the_set_is_not_met() {
    let tb = Testbed::new();
    let target = tb.seed(ItemKind::Intention, "Learn Rust").await;
    let task = seed_stored_waiter(&tb, "rent", target).await;
    let plan = plan_text(json!([
        { "op": "update", "id": target, "status": "achieved" },
        { "op": "update", "id": target, "status": "open" },
    ]));
    let planned = ApplyPlan::new(tb.deps()).review(&plan).await.unwrap();
    assert!(
        !planned
            .lines
            .iter()
            .any(|line| line.starts_with("wait met:")),
        "no met line: {:?}",
        planned.lines
    );
    ApplyPlan::new(tb.deps()).apply(&plan).await.unwrap();
    let item = tb.store.item(task).await.unwrap().unwrap();
    assert_eq!(item.waiting_on.as_deref(), Some("rent"), "not met");
    let target = tb.store.item(target).await.unwrap().unwrap();
    assert_eq!(target.status, ItemStatus::Open, "the reopen stands");
}

/// A link to a target created with status done — not live
/// after the set, so the source gets no condition.
#[tokio::test]
async fn a_link_to_a_target_created_with_status_done_sets_no_condition() {
    let tb = Testbed::new();
    let mut target = ItemDraft::new(ItemKind::Intention, "Learn Rust");
    target.status = Some(ItemStatus::Achieved);
    let source = ItemDraft::new(ItemKind::Task, "Finish the sofa move");
    let set = ChangeSet {
        run: RunKind::User,
        capture: None,
        ops: vec![
            ChangeOp::Create {
                draft: target,
                reason: "learned".to_string(),
            },
            ChangeOp::Create {
                draft: source,
                reason: "the move".to_string(),
            },
            ChangeOp::Link {
                from: ItemRef::New(1),
                to: ItemRef::New(0),
                relation: Relation::WaitsFor,
                reason: "the move waits for it no more".to_string(),
            },
        ],
        role: None,
        model: None,
    };
    let applied = ApplyPlan::new(tb.deps()).apply_set(set).await.unwrap();
    let created = applied.run.created(1).unwrap();
    let item = tb.store.item(created).await.unwrap().unwrap();
    assert_eq!(item.waiting_on, None, "the done target sets no condition");
}

/// A target already closed before the set gives nothing —
/// nothing ends in this run, so the link starts no condition and no record rides on it.
#[tokio::test]
async fn an_already_done_target_gives_no_condition_and_no_record() {
    let tb = Testbed::new();
    let done = tb.seed(ItemKind::Intention, "Learn Rust").await;
    tb.set_status(done, ItemStatus::Achieved).await;
    let source = tb.seed(ItemKind::Task, "Finish the sofa move").await;
    let plan = plan_text(json!([
        {
            "op": "link",
            "from": { "id": source },
            "to": { "id": done },
            "relation": "waits_for"
        },
    ]));
    let planned = ApplyPlan::new(tb.deps()).review(&plan).await.unwrap();
    assert!(
        !planned
            .lines
            .iter()
            .any(|line| line.starts_with("wait met:")),
        "no met line: {:?}",
        planned.lines
    );
    ApplyPlan::new(tb.deps()).apply(&plan).await.unwrap();
    let item = tb.store.item(source).await.unwrap().unwrap();
    assert_eq!(
        item.waiting_on, None,
        "an already-done target starts no condition"
    );
}

/// A target the set closes and reopens is live after the
/// set — the link sets the condition from its title, and nothing ends, so no record.
#[tokio::test]
async fn a_target_the_set_closes_and_reopens_stays_open_and_sets_the_condition() {
    let tb = Testbed::new();
    let target = tb.seed(ItemKind::Intention, "Learn Rust").await;
    let source = tb.seed(ItemKind::Task, "Finish the sofa move").await;
    let plan = plan_text(json!([
        { "op": "update", "id": target, "status": "achieved" },
        { "op": "update", "id": target, "status": "open" },
        {
            "op": "link",
            "from": { "id": source },
            "to": { "id": target },
            "relation": "waits_for"
        },
    ]));
    let planned = ApplyPlan::new(tb.deps()).review(&plan).await.unwrap();
    assert!(
        !planned
            .lines
            .iter()
            .any(|line| line.starts_with("wait met:")),
        "no met line: {:?}",
        planned.lines
    );
    ApplyPlan::new(tb.deps()).apply(&plan).await.unwrap();
    let item = tb.store.item(source).await.unwrap().unwrap();
    assert_eq!(
        item.waiting_on.as_deref(),
        Some("Learn Rust"),
        "the reopened target is open after the set — its title is the condition"
    );
    let target = tb.store.item(target).await.unwrap().unwrap();
    assert_eq!(target.status, ItemStatus::Open, "the reopen stands");
}

/// A created source the set takes to a dead status is not
/// live after the set — its draft gets no condition.
#[tokio::test]
async fn a_created_source_with_status_done_gets_no_condition() {
    let tb = Testbed::new();
    let open_target = tb.seed(ItemKind::Task, "Water the plants").await;
    let plan = plan_text(json!([
        {
            "op": "create",
            "key": "chore",
            "kind": "task",
            "title": "Finish the sofa move",
            "status": "done"
        },
        {
            "op": "link",
            "from": { "new": "chore" },
            "to": { "id": open_target },
            "relation": "waits_for"
        },
    ]));
    let applied = ApplyPlan::new(tb.deps()).apply(&plan).await.unwrap();
    let created = applied.run.created(0).unwrap();
    let item = tb.store.item(created).await.unwrap().unwrap();
    assert_eq!(
        item.waiting_on, None,
        "a created source done by the set is not live — no condition"
    );
    assert_eq!(item.status, ItemStatus::Done, "the status stands");
}

/// Two open targets — the first one in op order sets the
/// condition, the second does not overwrite it.
#[tokio::test]
async fn two_open_targets_the_first_one_sets_the_condition() {
    let tb = Testbed::new();
    let first = tb.seed(ItemKind::Intention, "Learn Rust").await;
    let second = tb.seed(ItemKind::Task, "Water the plants").await;
    let source = tb.seed(ItemKind::Task, "Finish the sofa move").await;
    let plan = plan_text(json!([
        {
            "op": "link",
            "from": { "id": source },
            "to": { "id": first },
            "relation": "waits_for"
        },
        {
            "op": "link",
            "from": { "id": source },
            "to": { "id": second },
            "relation": "waits_for"
        },
    ]));
    ApplyPlan::new(tb.deps()).apply(&plan).await.unwrap();
    let item = tb.store.item(source).await.unwrap().unwrap();
    assert_eq!(
        item.waiting_on.as_deref(),
        Some("Learn Rust"),
        "the first open target wins"
    );
}

/// A removed source linked to a target the set closes gets
/// nothing — not live after the set, no condition and no record.
#[tokio::test]
async fn a_removed_source_linked_to_a_closed_target_gets_nothing() {
    let tb = Testbed::new();
    let source = tb.seed(ItemKind::Task, "Polish the bike").await;
    let target = tb.seed(ItemKind::Task, "Water the plants").await;
    let plan = plan_text(json!([
        { "op": "remove", "id": source, "reason": "a duplicate" },
        { "op": "update", "id": target, "status": "done" },
        {
            "op": "link",
            "from": { "id": source },
            "to": { "id": target },
            "relation": "waits_for"
        },
    ]));
    let planned = ApplyPlan::new(tb.deps()).review(&plan).await.unwrap();
    assert!(
        !planned
            .lines
            .iter()
            .any(|line| line.starts_with("wait met:")),
        "no met line: {:?}",
        planned.lines
    );
    ApplyPlan::new(tb.deps()).apply(&plan).await.unwrap();
    let item = tb.store.item(source).await.unwrap().unwrap();
    assert_eq!(item.waiting_on, None, "a removed source gets no condition");
    let target = tb.store.item(target).await.unwrap().unwrap();
    assert_eq!(target.status, ItemStatus::Done, "the target closed");
}

/// Two links from one source to targets the set closes record
/// nothing — the source never waited; both links are stored.
#[tokio::test]
async fn two_links_to_targets_the_set_closes_record_nothing() {
    let tb = Testbed::new();
    let first = tb.seed(ItemKind::Task, "Water the plants").await;
    let second = tb.seed(ItemKind::Intention, "Learn Rust").await;
    let source = tb.seed(ItemKind::Task, "Finish the sofa move").await;
    let plan = plan_text(json!([
        {
            "op": "link",
            "from": { "id": source },
            "to": { "id": first },
            "relation": "waits_for"
        },
        {
            "op": "link",
            "from": { "id": source },
            "to": { "id": second },
            "relation": "waits_for"
        },
        { "op": "update", "id": first, "status": "done" },
        { "op": "update", "id": second, "status": "achieved" },
    ]));
    let planned = ApplyPlan::new(tb.deps()).review(&plan).await.unwrap();
    assert!(
        !planned
            .lines
            .iter()
            .any(|line| line.starts_with("wait met:")),
        "no met line: {:?}",
        planned.lines
    );
    ApplyPlan::new(tb.deps()).apply(&plan).await.unwrap();
    let item = tb.store.item(source).await.unwrap().unwrap();
    assert_eq!(
        item.waiting_on, None,
        "the closed targets give no condition"
    );
    let links = tb.store.links(source).await.unwrap();
    assert_eq!(
        links
            .iter()
            .filter(|link| link.relation == Relation::WaitsFor)
            .count(),
        2,
        "both links are stored: {links:?}"
    );
}

/// A link that restates a stored waiter's link changes nothing for
/// it — the stored waiter is met when its target ends now, with its stored condition.
#[tokio::test]
async fn a_restated_link_changes_nothing_for_a_stored_waiter() {
    let tb = Testbed::new();
    let intention = tb.seed(ItemKind::Intention, "Learn Rust").await;
    let task = seed_stored_waiter(&tb, "rent", intention).await;
    let plan = plan_text(json!([
        {
            "op": "link",
            "from": { "id": task },
            "to": { "id": intention },
            "relation": "waits_for"
        },
        { "op": "update", "id": intention, "status": "achieved" },
    ]));
    let planned = ApplyPlan::new(tb.deps()).review(&plan).await.unwrap();
    assert!(
        planned
            .lines
            .contains(&"wait met: \"Finish the sofa move\" was waiting on \"rent\"".to_string()),
        "the stored waiter is met: {:?}",
        planned.lines
    );
    ApplyPlan::new(tb.deps()).apply(&plan).await.unwrap();
    let item = tb.store.item(task).await.unwrap().unwrap();
    assert_eq!(item.waiting_on, None, "the record cleared the condition");
}

/// Creates a collection with `members` as a user run.
async fn seed_collection(tb: &Testbed, name: &str, members: &[ItemId]) {
    let mut ops = vec![ChangeOp::CreateCollection {
        name: name.to_string(),
        sensitivity: Sensitivity::Normal,
        reason: "fixture".to_string(),
    }];
    ops.extend(members.iter().map(|item| ChangeOp::AddToCollection {
        collection: CollectionRef::New(0),
        item: ItemRef::Existing(*item),
        sensitivity: Sensitivity::Normal,
        reason: "fixture".to_string(),
    }));
    let set = ChangeSet {
        run: RunKind::User,
        capture: None,
        ops,
        role: None,
        model: None,
    };
    tb.store.apply(set, tb.clock.now()).await.unwrap();
}

/// A `remove_from_collection` op parses into `RemoveFromCollection` with the
/// item and the reason; an unknown field is refused.
#[tokio::test]
async fn a_remove_from_collection_op_parses() {
    let item = ItemId::new();
    let plan = plan_text(json!([
        { "op": "remove_from_collection", "collection": "Home Furnishing",
          "item": item, "reason": "the project holds it" },
    ]));
    let set = letopis_engine::apply_plan::parse_plan_named(&plan)
        .unwrap()
        .0;
    assert_eq!(set.ops.len(), 1);
    assert!(matches!(
        &set.ops[0],
        ChangeOp::RemoveFromCollection { item: got, reason, .. }
            if *got == item && reason == "the project holds it"
    ));

    let bad = plan_text(json!([
        { "op": "remove_from_collection", "collection": "X", "item": item,
          "reason": "r", "extra": 1 },
    ]));
    assert!(letopis_engine::apply_plan::parse_plan_named(&bad).is_err());
}

/// The plan removes a member by the collection's folded name, shows a line, and
/// `/undo` puts the membership back; an unknown name or a non-member is a plan error.
#[tokio::test]
async fn a_plan_removes_a_collection_member_and_undo_restores_it() {
    let tb = Testbed::new();
    let fx = fixture(&tb).await;
    seed_collection(&tb, "Home Furnishing", &[fx.task, fx.note]).await;
    let plan = plan_text(json!([
        { "op": "remove_from_collection", "collection": " home furnishing ",
          "item": fx.task, "reason": "the project holds it" },
    ]));

    let planned = ApplyPlan::new(tb.deps()).review(&plan).await.unwrap();
    assert_eq!(planned.lines.len(), 1);
    assert!(
        planned.lines[0].contains("Build the NAS") && planned.lines[0].contains("Home Furnishing"),
        "{:?}",
        planned.lines
    );
    let collection = tb.store.collections().await.unwrap()[0].0.id;
    assert_eq!(
        tb.store.collection_items(collection).await.unwrap().len(),
        2,
        "the dry run wrote nothing"
    );

    ApplyPlan::new(tb.deps()).apply(&plan).await.unwrap();
    assert_eq!(
        tb.store.collection_items(collection).await.unwrap(),
        vec![fx.note]
    );
    assert!(tb.store.item(fx.task).await.unwrap().is_some());

    Commands::new(tb.deps())
        .run(&ChatCommand {
            name: "undo".to_string(),
            options: Vec::new(),
        })
        .await
        .unwrap();
    let mut members = tb.store.collection_items(collection).await.unwrap();
    members.sort();
    let mut expected = vec![fx.task, fx.note];
    expected.sort();
    assert_eq!(members, expected, "undo restored the membership");

    let unknown = plan_text(json!([
        { "op": "remove_from_collection", "collection": "Nope",
          "item": fx.task, "reason": "r" },
    ]));
    let error = ApplyPlan::new(tb.deps())
        .review(&unknown)
        .await
        .unwrap_err()
        .to_string();
    assert!(error.contains("Nope"), "{error}");
}

/// Seeds a `Sensitive` note titled `title`.
async fn seed_sensitive(tb: &Testbed, title: &str) -> ItemId {
    let mut draft = ItemDraft::new(ItemKind::Note, title);
    draft.sensitivity = Sensitivity::Sensitive;
    tb.seed_draft(draft).await
}

/// A `set_sensitivity` op lowers a Sensitive item in one User run, the dry run
/// shows it, a value the item already has is a logged no-op, and `/undo` restores
/// `Sensitive`.
#[tokio::test]
async fn set_sensitivity_lowers_an_item_in_one_undoable_run() {
    let tb = Testbed::new();
    let secret = seed_sensitive(&tb, "Blood pressure").await;
    let plain = tb.seed(ItemKind::Note, "Bike tyres").await;
    let plan = plan_text(json!([
        { "op": "set_sensitivity", "item": secret, "sensitivity": "normal",
          "reason": "not private after all" },
        { "op": "set_sensitivity", "item": plain, "sensitivity": "normal" },
    ]));

    let planned = ApplyPlan::new(tb.deps()).review(&plan).await.unwrap();
    assert_eq!(
        planned.lines,
        [
            "update \"Blood pressure\": sensitivity sensitive → normal",
            "update \"Bike tyres\": sensitivity normal → normal",
        ]
    );
    assert_eq!(
        tb.store.item(secret).await.unwrap().unwrap().sensitivity,
        Sensitivity::Sensitive,
        "the dry run wrote nothing"
    );

    let before = run_count(&tb).await;
    let applied = ApplyPlan::new(tb.deps()).apply(&plan).await.unwrap();
    assert_eq!(run_count(&tb).await, before + 1, "one run for the plan");
    assert_eq!(applied.run.changes.len(), 2);
    let runs = tb.store.recent_runs(None, 1).await.unwrap();
    assert_eq!(runs[0].kind, RunKind::User);
    assert_eq!(
        tb.store.item(secret).await.unwrap().unwrap().sensitivity,
        Sensitivity::Normal
    );

    Commands::new(tb.deps())
        .run(&ChatCommand {
            name: "undo".to_string(),
            options: Vec::new(),
        })
        .await
        .unwrap();
    assert_eq!(
        tb.store.item(secret).await.unwrap().unwrap().sensitivity,
        Sensitivity::Sensitive,
        "undo restored the level"
    );
}

/// An unknown sensitivity value is a plan error that names the op's index, and
/// the user can raise too.
#[tokio::test]
async fn set_sensitivity_refuses_an_unknown_value_and_can_raise() {
    let tb = Testbed::new();
    let plain = tb.seed(ItemKind::Note, "Bike tyres").await;
    let bad = plan_text(json!([
        { "op": "set_sensitivity", "item": plain, "sensitivity": "sensitive" },
        { "op": "set_sensitivity", "item": plain, "sensitivity": "secret" },
    ]));
    let err = ApplyPlan::new(tb.deps()).review(&bad).await.unwrap_err();
    assert!(err.to_string().contains("op 1"), "{err}");

    let good = plan_text(json!([
        { "op": "set_sensitivity", "item": plain, "sensitivity": "sensitive" },
    ]));
    ApplyPlan::new(tb.deps()).apply(&good).await.unwrap();
    assert_eq!(
        tb.store.item(plain).await.unwrap().unwrap().sensitivity,
        Sensitivity::Sensitive
    );
}

/// The unfinished jobs of one kind due at the clock's time.
async fn queued_count(tb: &Testbed, kind: JobKind) -> u32 {
    tb.store
        .due_counts(tb.clock.now())
        .await
        .unwrap()
        .into_iter()
        .find(|(queued, _)| *queued == kind)
        .map(|(_, count)| count)
        .unwrap_or(0)
}

/// A hand-built one-op `Update` set applies as one `RunKind::User` run —
/// shown in `recent_runs`, the item renamed — and the queue holds one `export_vault` and
/// one `embed` job, exactly as a plan apply queues them.
#[tokio::test]
async fn apply_set_applies_validates_and_queues_vault_and_embed() {
    let tb = Testbed::new();
    let item = tb.seed(ItemKind::Task, "Build the NAS").await;
    let before = run_count(&tb).await;
    let set = ChangeSet {
        run: RunKind::User,
        capture: None,
        ops: vec![ChangeOp::Update {
            id: item,
            patch: ItemPatch {
                title: Some("Build the NAS server".to_string()),
                ..ItemPatch::default()
            },
            reason: "the owner renamed it".to_string(),
        }],
        role: None,
        model: None,
    };
    let applied = ApplyPlan::new(tb.deps()).apply_set(set).await.unwrap();
    assert_eq!(applied.lines.len(), 1);
    let runs = tb.store.recent_runs(None, 10).await.unwrap();
    assert_eq!(runs.len(), before + 1, "exactly one more run");
    assert_eq!(runs[0].kind, RunKind::User);
    assert_eq!(runs[0].changes, 1, "one change row for the one op");
    assert_eq!(
        tb.store.item(item).await.unwrap().unwrap().title,
        "Build the NAS server",
        "the item was renamed"
    );
    assert_eq!(queued_count(&tb, JobKind::export_vault()).await, 1);
    assert_eq!(queued_count(&tb, JobKind::embed()).await, 1);
    assert!(tb.store.seen("vault:now").await.unwrap());
    assert!(tb.store.seen("embed").await.unwrap());
}

/// A set the store's field rules refuse (`EngineError::Invalid`) is
/// refused before anything is written: no new run, no jobs queued.
#[tokio::test]
async fn apply_set_refuses_an_invalid_set_and_writes_nothing() {
    let tb = Testbed::new();
    let note = tb.seed(ItemKind::Note, "Old note").await;
    let before = run_count(&tb).await;
    let set = ChangeSet {
        run: RunKind::User,
        capture: None,
        ops: vec![ChangeOp::Update {
            id: note,
            patch: ItemPatch {
                status: Some(ItemStatus::Happened),
                ..ItemPatch::default()
            },
            reason: "a status the note kind refuses".to_string(),
        }],
        role: None,
        model: None,
    };
    let err = ApplyPlan::new(tb.deps()).apply_set(set).await.unwrap_err();
    assert!(err.to_string().contains("note can't be happened"), "{err}");
    assert_eq!(run_count(&tb).await, before, "no new run");
    assert!(!tb.store.seen("vault:now").await.unwrap());
    assert!(!tb.store.seen("embed").await.unwrap());
}
