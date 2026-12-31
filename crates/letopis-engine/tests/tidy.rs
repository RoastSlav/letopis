//! The nightly tidy pass against the in-memory store, scripted models and a recording
//! chat.

// Test code fails loudly on broken preconditions; R6's ban on unwrap/expect/panic is for
// library code (same reason as the testkit's crate-level allow).
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use common::fakes::RecordingEmbedder;
use common::{Testbed, close_between_search_and_items};
use jiff::SignedDuration;
use letopis_core::change::{
    ChangeOp, ChangeSet, CollectionRef, ItemDraft, ItemPatch, ItemRef, Relation, RunKind,
    UndoTarget,
};
use letopis_core::chat::ButtonAction;
use letopis_core::ids::{CollectionId, ItemId, JobId};
use letopis_core::item::{ItemKind, ItemStatus, Provenance, Sensitivity, Strength, Topic};
use letopis_core::job::{Job, JobKind};
use letopis_core::model::Role;
use letopis_core::ports::{ChangeLogRead, Clock, ItemQuery, ItemRead, KnowledgeWrite};
use letopis_engine::prompt;
use letopis_engine::tidy::{Tidy, TidyPrompt};
use letopis_engine::worker::JobHandler;
use letopis_testkit::{Hook, HookedStore};
use serde_json::{Value, json};
use std::sync::Arc;

/// The tidy prompt (same file, included here for the snapshot).
const TEMPLATE: &str = include_str!("../prompts/tidy.md");

/// Renders the prompt for `parts`, as the step does.
fn render(parts: &TidyPrompt) -> String {
    let owned = parts.prompt_values();
    let values: Vec<(&str, &str)> = owned
        .iter()
        .map(|(name, value)| (*name, value.as_str()))
        .collect();
    prompt::render(TEMPLATE, &values)
}

/// A claimed-style `tidy` job; the payload is empty.
fn tidy_job() -> Job {
    Job {
        id: JobId::new(),
        kind: JobKind::tidy(),
        payload: json!({}),
        attempt: 1,
        max_attempts: 3,
        unique_key: None,
    }
}

/// Runs the tidy job and panics on failure.
async fn run_tidy(tb: &Testbed) {
    Tidy::new(tb.deps()).run(&tidy_job()).await.unwrap();
}

/// The messages the next morning would send for today: the tidy note rides in the
/// morning, never in a night message.
async fn morning_sent(tb: &Testbed) -> Vec<letopis_core::chat::Outbound> {
    letopis_engine::morning::Morning::new(tb.deps())
        .message(tb.clock.today())
        .await
        .unwrap()
        .into_iter()
        .collect()
}

/// The texts of [`morning_sent`].
async fn morning_texts(tb: &Testbed) -> Vec<String> {
    morning_sent(tb)
        .await
        .into_iter()
        .map(|message| message.text)
        .collect()
}

/// A tidy run stores its note for the morning and sends no chat message at night.
#[tokio::test]
async fn a_tidy_run_stores_a_note_and_sends_no_message() {
    let tb = Testbed::new();
    tb.seed(ItemKind::Note, "Car noise").await;
    tb.models.answer_json(
        Role::Tidy,
        tidy_reply(
            vec![refile(1, Some("task"), None, None, "it is a step")],
            vec![],
            vec![],
        ),
    );

    run_tidy(&tb).await;

    assert!(tb.chat.sent().is_empty(), "no night message");
    let key = format!("tidy:note:{}", tb.clock.today());
    let note = letopis_core::ports::KvStore::kv_get(&*tb.store, &key)
        .await
        .unwrap()
        .expect("the note is stored");
    assert_eq!(note["header"], "1 refiled");
    assert_eq!(note["more"], 0);
    assert_eq!(note["details"].as_array().map(Vec::len), Some(1));
    let runs = tb.store.recent_runs(Some(RunKind::Tidy), 10).await.unwrap();
    assert_eq!(note["run"], json!(runs[0].run.to_string()));
}

/// Seeds one item and moves the clock one second on, so the next seeded item is newer.
/// The shown list is newest first, so the numbers stay deterministic across seeds.
async fn seed_newer(tb: &Testbed, kind: ItemKind, title: &str) -> ItemId {
    let id = tb.seed(kind, title).await;
    tb.clock.advance(SignedDuration::from_secs(1));
    id
}

/// Seeds one item from a full draft (at the clock's time) and moves the clock one
/// second on, like [`seed_newer`].
async fn seed_draft_newer(tb: &Testbed, draft: ItemDraft) -> ItemId {
    let id = tb.seed_draft(draft).await;
    tb.clock.advance(SignedDuration::from_secs(1));
    id
}

/// One topic merge entry.
fn merge_topics(from: Vec<&str>, into: &str, why: &str) -> Value {
    json!({ "from": from, "into": into, "why": why })
}

/// One duplicate group entry.
fn duplicates(keep: usize, remove: Vec<usize>, why: &str) -> Value {
    json!({ "keep": keep, "remove": remove, "why": why })
}

/// One collection action entry.
fn collection(name: &str, existing: bool, add: Vec<usize>, why: &str) -> Value {
    json!({ "name": name, "existing": existing, "add": add, "why": why })
}

/// A whole tidy reply from its four lists.
fn tidy_reply_with(
    refile: Vec<Value>,
    merge_topics: Vec<Value>,
    duplicates: Vec<Value>,
    collections: Vec<Value>,
) -> Value {
    json!({
        "refile": refile,
        "merge_topics": merge_topics,
        "duplicates": duplicates,
        "collections": collections
    })
}

/// Creates a collection with `members` (a user run, as the fixture would) and returns its
/// id, so a test can add to an existing one.
async fn seed_collection(tb: &Testbed, name: &str, members: &[ItemId]) -> CollectionId {
    let mut ops = vec![ChangeOp::CreateCollection {
        name: name.to_string(),
        sensitivity: Sensitivity::Normal,
        reason: "test fixture".to_string(),
    }];
    ops.extend(members.iter().map(|item| ChangeOp::AddToCollection {
        collection: CollectionRef::New(0),
        item: ItemRef::Existing(*item),
        sensitivity: Sensitivity::Normal,
        reason: "test fixture".to_string(),
    }));
    tb.store
        .apply(
            ChangeSet {
                run: RunKind::User,
                capture: None,
                ops,
                role: None,
                model: None,
            },
            tb.clock.now(),
        )
        .await
        .unwrap();
    tb.store
        .collections()
        .await
        .unwrap()
        .into_iter()
        .find(|(collection, _)| collection.name == name)
        .map(|(collection, _)| collection.id)
        .expect("the collection is listed")
}

/// Confirms an item (a User run sets the provenance, as the user's approval would).
async fn confirm(tb: &Testbed, id: ItemId) {
    let set = ChangeSet {
        run: RunKind::User,
        capture: None,
        ops: vec![ChangeOp::Update {
            id,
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
}

/// Sets an item's kind in a `User` run, as the user's card button or
/// `letopis apply` would.
async fn set_kind_by_user(tb: &Testbed, id: ItemId, kind: ItemKind) {
    let set = ChangeSet {
        run: RunKind::User,
        capture: None,
        ops: vec![ChangeOp::Update {
            id,
            patch: ItemPatch {
                kind: Some(kind),
                status: Some(kind.default_status()),
                ..ItemPatch::default()
            },
            reason: "the owner set the kind".to_string(),
        }],
        role: None,
        model: None,
    };
    tb.store.apply(set, tb.clock.now()).await.unwrap();
}

/// Links two items (a User run, as the filing step would).
async fn link(tb: &Testbed, from: ItemId, to: ItemId, relation: Relation) {
    let set = ChangeSet {
        run: RunKind::User,
        capture: None,
        ops: vec![ChangeOp::Link {
            from: ItemRef::Existing(from),
            to: ItemRef::Existing(to),
            relation,
            reason: "test fixture".to_string(),
        }],
        role: None,
        model: None,
    };
    tb.store.apply(set, tb.clock.now()).await.unwrap();
}

/// Scripts `reply` twice, runs the job and asserts it completed with nothing applied:
/// one repair attempt, then give up for the night — tidy is optional, it is not retried.
async fn refused_twice(tb: &Testbed, reply: Value) {
    tb.models.answer_json(Role::Tidy, reply.clone());
    tb.models.answer_json(Role::Tidy, reply);

    Tidy::new(tb.deps()).run(&tidy_job()).await.unwrap();

    let requests = tb.models.requests_for(Role::Tidy);
    assert_eq!(requests.len(), 2, "one repair attempt");
    assert!(
        requests[1].user.contains("Your reply was not valid"),
        "the repair explains itself"
    );
    let runs = tb.store.recent_runs(Some(RunKind::Tidy), 10).await.unwrap();
    assert!(runs.is_empty(), "nothing was applied");
    assert!(tb.chat.sent().is_empty(), "no message went out");
}

/// One refile entry: `null` fields leave the item alone.
fn refile(
    item: usize,
    kind: Option<&str>,
    project: Option<usize>,
    topics: Option<Vec<&str>>,
    why: &str,
) -> Value {
    json!({
        "item": item, "kind": kind, "project": project, "topics": topics, "why": why
    })
}

/// A whole tidy reply from its three lists.
fn tidy_reply(refile: Vec<Value>, merge_topics: Vec<Value>, duplicates: Vec<Value>) -> Value {
    json!({ "refile": refile, "merge_topics": merge_topics, "duplicates": duplicates })
}

/// A reply that changes nothing: the normal answer.
fn no_changes() -> Value {
    tidy_reply(Vec::new(), Vec::new(), Vec::new())
}

/// Test 7 (first half): the prompt snapshot for a fixed context, with a suspects section.
#[tokio::test]
async fn the_prompt_snapshot() {
    let parts = TidyPrompt {
        items: vec![
            "[1] task \"Order the pump\" (topics: car) — no answer yet".to_string(),
            "[2] note \"Car noise\" (confirmed, topics: car) — grinding when braking".to_string(),
        ],
        topics: vec!["car (2)".to_string(), "home-lab (1)".to_string()],
        collections: vec!["home-lab (2 members)".to_string()],
        suspects: vec![
            "[1] and [2] are both live task \"Order the pump\" that look like the same thing"
                .to_string(),
        ],
    };

    insta::assert_snapshot!(render(&parts));
}

/// The prompt carries the two rules the apply guards enforce: a thing stays a
/// thing, and a note that records how something is stays a note.
#[tokio::test]
async fn the_prompt_keeps_things_and_facts_as_they_are() {
    let rendered = render(&TidyPrompt::default());
    assert!(
        rendered.contains("a device, a tool, a possession"),
        "the prompt knows things: {rendered}"
    );
    assert!(
        rendered.contains("never change a thing's kind"),
        "the prompt keeps a thing's kind: {rendered}"
    );
    assert!(
        rendered.contains("stays a note"),
        "the prompt keeps facts as notes: {rendered}"
    );
}

/// Test 7 (second half): a `Sensitive` shown item pins the `Tidy` request to
/// `Sensitive` — including the repair request, which carries the same sensitivity.
#[tokio::test]
async fn a_sensitive_shown_item_makes_the_tidy_request_sensitive() {
    let tb = Testbed::new();
    tb.seed_item(ItemKind::Note, "Green server", Sensitivity::Sensitive)
        .await;
    // First reply invalid (unknown number), second one valid: both requests Sensitive.
    tb.models.answer_json(
        Role::Tidy,
        tidy_reply(vec![refile(9, None, None, None, "x")], vec![], vec![]),
    );
    tb.models.answer_json(Role::Tidy, no_changes());

    run_tidy(&tb).await;

    let requests = tb.models.requests_for(Role::Tidy);
    assert_eq!(requests.len(), 2, "one repair attempt");
    for request in &requests {
        assert_eq!(
            request.sensitivity,
            Sensitivity::Sensitive,
            "a shown Sensitive item pins the request (and its repair)"
        );
    }
}

/// A `Sensitive` project the shown items point to pins the request too: its
/// title rides in the prompt, so the request may not go out at `Normal`. The project
/// is older than the window and the search never finds it — only the folded level
/// carries it.
#[tokio::test]
async fn a_sensitive_project_title_makes_the_request_sensitive() {
    let tb = Testbed::new();
    // The project: Sensitive, seeded 25 hours ago — outside the tidy window, and
    // nothing in the recent item's text matches its title.
    let project = tb
        .seed_item(
            ItemKind::Project,
            "Green server build",
            Sensitivity::Sensitive,
        )
        .await;
    tb.clock.advance(SignedDuration::from_hours(25));
    // One recent Normal item inside it.
    let mut draft = ItemDraft::new(ItemKind::Note, "Home lab notes");
    draft.project = Some(ItemRef::Existing(project));
    tb.seed_draft(draft).await;
    tb.models.answer_json(Role::Tidy, no_changes());

    run_tidy(&tb).await;

    let requests = tb.models.requests_for(Role::Tidy);
    assert_eq!(requests.len(), 1, "one request");
    assert_eq!(
        requests[0].sensitivity,
        Sensitivity::Sensitive,
        "the project's title rides in the prompt, so the request is Sensitive"
    );
}

/// A refile (note → task, add project) applies as a `Tidy` run with a trace
/// message and an Undo button, and undoes as a whole.
#[tokio::test]
async fn a_refile_applies_as_a_tidy_run_and_undoes_as_a_whole() {
    let tb = Testbed::new();
    // Seeded oldest first, so "The car" (#1) is newer than "Car noise" (#2).
    seed_newer(&tb, ItemKind::Note, "Car noise").await;
    let project = seed_newer(&tb, ItemKind::Project, "The car").await;
    tb.models.answer_json(
        Role::Tidy,
        tidy_reply(
            vec![refile(
                2,
                Some("task"),
                Some(1),
                None,
                "it is a concrete step",
            )],
            vec![],
            vec![],
        ),
    );

    run_tidy(&tb).await;

    // The refile landed: the note is a task of the project.
    let car_noise = tb.item_titled("Car noise").await;
    assert_eq!(car_noise.kind, ItemKind::Task, "the kind was refiled");
    assert_eq!(car_noise.project, Some(project), "the project was set");
    assert_eq!(car_noise.status, ItemStatus::Open, "the status stayed live");

    // One Tidy run with the one operation.
    let runs = tb.store.recent_runs(Some(RunKind::Tidy), 10).await.unwrap();
    assert_eq!(runs.len(), 1, "one tidy run");
    assert_eq!(runs[0].changes, 1, "one operation");

    // One trace message with an Undo button for the whole run.
    let sent = morning_sent(&tb).await;
    assert_eq!(sent.len(), 1, "one message: {sent:?}");
    assert!(
        sent[0].text.contains("Overnight I tidied: 1 refiled"),
        "{}",
        sent[0].text
    );
    let ButtonAction::Undo(UndoTarget::Run(run)) = sent[0].buttons[0].action else {
        panic!("the message has an Undo button: {:?}", sent[0].buttons);
    };
    assert_eq!(run, runs[0].run, "the button undoes the tidy run");

    // Undoing the run restores the note.
    tb.store
        .undo(UndoTarget::Run(run), tb.clock.now())
        .await
        .unwrap();
    let restored = tb.item_titled("Car noise").await;
    assert_eq!(restored.kind, ItemKind::Note, "undo restores the kind");
    assert_eq!(restored.project, None, "undo restores the project");
}

/// A topic merge rewrites every item's topics; undo restores each one's own.
#[tokio::test]
async fn a_topic_merge_rewrites_every_item_and_undo_restores() {
    let tb = Testbed::new();
    let mut draft = ItemDraft::new(ItemKind::Task, "Fix the brake light");
    draft.topics = vec![Topic::parse("car-repair").unwrap()];
    seed_draft_newer(&tb, draft).await;
    let mut draft = ItemDraft::new(ItemKind::Task, "Oil the engine");
    draft.topics = vec![Topic::parse("car repairs").unwrap()];
    seed_draft_newer(&tb, draft).await;
    tb.models.answer_json(
        Role::Tidy,
        tidy_reply(
            vec![],
            vec![merge_topics(
                vec!["car-repair", "car repairs"],
                "car",
                "the same subject written two ways",
            )],
            vec![],
        ),
    );

    run_tidy(&tb).await;

    let car = Topic::parse("car").unwrap();
    assert_eq!(
        tb.item_titled("Fix the brake light").await.topics,
        vec![car.clone()],
        "the first spelling was rewritten"
    );
    assert_eq!(
        tb.item_titled("Oil the engine").await.topics,
        vec![car.clone()],
        "the second spelling was rewritten"
    );

    let runs = tb.store.recent_runs(Some(RunKind::Tidy), 10).await.unwrap();
    assert_eq!(runs.len(), 1, "one tidy run");
    assert_eq!(runs[0].changes, 2, "one log row per retagged item");

    let sent = morning_sent(&tb).await;
    assert_eq!(sent.len(), 1, "one message: {sent:?}");
    assert!(sent[0].text.contains("1 topic merged"), "{}", sent[0].text);
    let ButtonAction::Undo(UndoTarget::Run(run)) = sent[0].buttons[0].action else {
        panic!("the message has an Undo button: {:?}", sent[0].buttons);
    };

    tb.store
        .undo(UndoTarget::Run(run), tb.clock.now())
        .await
        .unwrap();
    assert_eq!(
        tb.item_titled("Fix the brake light").await.topics,
        vec![Topic::parse("car-repair").unwrap()],
        "undo restores the first item's topics"
    );
    assert_eq!(
        tb.item_titled("Oil the engine").await.topics,
        vec![Topic::parse("car-repairs").unwrap()],
        "undo restores the second item's topics"
    );
}

/// A topic merge is skipped when a `Confirmed` item carries one of the
/// topics — the batched read (one `list_items` over all `from` topics) finds
/// it just like the per-topic loop did: nothing is applied, no run, no trace.
#[tokio::test]
async fn a_topic_merge_is_skipped_when_a_confirmed_item_carries_it() {
    let tb = Testbed::new();
    let mut draft = ItemDraft::new(ItemKind::Task, "Fix the brake light");
    draft.topics = vec![Topic::parse("car-repair").unwrap()];
    let confirmed = seed_draft_newer(&tb, draft).await;
    confirm(&tb, confirmed).await;
    let mut draft = ItemDraft::new(ItemKind::Task, "Oil the engine");
    draft.topics = vec![Topic::parse("car repairs").unwrap()];
    seed_draft_newer(&tb, draft).await;
    tb.models.answer_json(
        Role::Tidy,
        tidy_reply(
            vec![],
            vec![merge_topics(
                vec!["car-repair", "car repairs"],
                "car",
                "the same subject written two ways",
            )],
            vec![],
        ),
    );

    run_tidy(&tb).await;

    assert_eq!(
        tb.item_titled("Fix the brake light").await.topics,
        vec![Topic::parse("car-repair").unwrap()],
        "the confirmed item keeps its topic"
    );
    assert_eq!(
        tb.item_titled("Oil the engine").await.topics,
        vec![Topic::parse("car repairs").unwrap()],
        "the other item keeps its topic too"
    );
    let runs = tb.store.recent_runs(Some(RunKind::Tidy), 10).await.unwrap();
    assert!(
        runs.is_empty(),
        "the skipped merge applies nothing: {runs:?}"
    );
    assert!(
        tb.chat.sent().is_empty(),
        "no trace message for nothing applied"
    );
}

/// A duplicate merge keeps one item, removes the other, appends the removed
/// body once under a `---` line, unions the topics and keeps the earliest `due`.
#[tokio::test]
async fn a_duplicate_merge_keeps_one_removes_the_other() {
    let tb = Testbed::new();
    let car = Topic::parse("car").unwrap();
    let waiting = Topic::parse("waiting").unwrap();
    // Seeded oldest first: "Order a pump" (#2) is the duplicate, "Order the pump" (#1) the keeper.
    let mut draft = ItemDraft::new(ItemKind::Task, "Order a pump");
    draft.body = "called the shop".to_string();
    draft.topics = vec![car.clone(), waiting.clone()];
    draft.due = Some("2026-12-10".parse().unwrap());
    seed_draft_newer(&tb, draft).await;
    let mut draft = ItemDraft::new(ItemKind::Task, "Order the pump");
    draft.body = "no answer yet".to_string();
    draft.topics = vec![car.clone()];
    draft.due = Some("2026-12-12".parse().unwrap());
    seed_draft_newer(&tb, draft).await;
    tb.models.answer_json(
        Role::Tidy,
        tidy_reply(
            vec![],
            vec![],
            vec![duplicates(1, vec![2], "the same pump filed twice")],
        ),
    );

    run_tidy(&tb).await;

    let kept = tb.item_titled("Order the pump").await;
    assert_eq!(
        kept.body, "no answer yet\n---\ncalled the shop",
        "the removed body was appended once"
    );
    assert_eq!(
        kept.topics,
        vec![car.clone(), waiting.clone()],
        "the topics were unioned"
    );
    assert_eq!(
        kept.due,
        Some("2026-12-10".parse().unwrap()),
        "the earliest due stays"
    );
    assert_eq!(
        tb.item_titled("Order a pump").await.status,
        ItemStatus::Removed,
        "the duplicate was removed"
    );

    let runs = tb.store.recent_runs(Some(RunKind::Tidy), 10).await.unwrap();
    assert_eq!(runs.len(), 1, "one tidy run");
    assert_eq!(runs[0].changes, 2, "one update and one remove");

    let sent = morning_sent(&tb).await;
    assert_eq!(sent.len(), 1, "one message: {sent:?}");
    assert!(
        sent[0].text.contains("1 duplicate merged"),
        "{}",
        sent[0].text
    );
    let ButtonAction::Undo(UndoTarget::Run(run)) = sent[0].buttons[0].action else {
        panic!("the message has an Undo button: {:?}", sent[0].buttons);
    };

    tb.store
        .undo(UndoTarget::Run(run), tb.clock.now())
        .await
        .unwrap();
    let restored = tb.item_titled("Order the pump").await;
    assert_eq!(restored.body, "no answer yet", "undo restores the body");
    assert_eq!(
        restored.topics,
        vec![car.clone()],
        "undo restores the topics"
    );
    assert_eq!(
        restored.due,
        Some("2026-12-12".parse().unwrap()),
        "undo restores the due"
    );
    assert_eq!(
        tb.item_titled("Order a pump").await.status,
        ItemStatus::Open,
        "undo brings the duplicate back"
    );
}

/// With: a duplicate group that mixes sensitivities is refused — the kept item's
/// body would carry Sensitive text into a Normal item. Refused twice, nothing applies.
#[tokio::test]
async fn a_duplicate_group_mixing_sensitivities_is_refused() {
    let tb = Testbed::new();
    // "Order a pump" (#2) is Normal, "Order the pump" (#1, newer) is Sensitive.
    seed_newer(&tb, ItemKind::Task, "Order a pump").await;
    tb.seed_item(ItemKind::Task, "Order the pump", Sensitivity::Sensitive)
        .await;

    refused_twice(
        &tb,
        tidy_reply(
            vec![],
            vec![],
            vec![duplicates(1, vec![2], "the same pump")],
        ),
    )
    .await;

    assert_eq!(
        tb.item_titled("Order a pump").await.status,
        ItemStatus::Open,
        "the Normal item was not touched"
    );
    assert_eq!(
        tb.item_titled("Order the pump").await.status,
        ItemStatus::Open,
        "the Sensitive item was not touched"
    );
}

/// A refile cannot change the kind of a closed item — its status would reset to
/// the new kind's default. Skipped and logged; nothing applies. The task is closed
/// after the search and before the items read (the hook below), so the prompt
/// carries it closed and the guard meets it closed — the window the live system
/// gives the guard.
#[tokio::test]
async fn a_refile_cannot_change_the_kind_of_a_closed_item() {
    let tb = Testbed::new();
    // The note is recent, so the task reaches the prompt beside it; the hook closes
    // it between the search and the items read.
    seed_newer(&tb, ItemKind::Note, "Pump research").await;
    let task = seed_newer(&tb, ItemKind::Task, "Order a pump").await;
    tb.models.answer_json(
        Role::Tidy,
        tidy_reply(
            vec![refile(1, Some("decision"), None, None, "it is a decision")],
            vec![],
            vec![],
        ),
    );

    let store =
        close_between_search_and_items(tb.store.clone(), task, ItemStatus::Done, tb.clock.now());
    let mut deps = tb.deps();
    deps.store = store;
    Tidy::new(deps).run(&tidy_job()).await.unwrap();

    let pump = tb.item_titled("Order a pump").await;
    assert_eq!(pump.kind, ItemKind::Task, "the kind was not changed");
    assert_eq!(pump.status, ItemStatus::Done, "the closed status stayed");
    let runs = tb.store.recent_runs(Some(RunKind::Tidy), 10).await.unwrap();
    assert!(runs.is_empty(), "nothing was applied");
    assert!(tb.chat.sent().is_empty(), "no message went out");
}

/// A duplicate group cannot mix open and closed items. Skipped and logged. The
/// duplicate is closed after the search and before the items read (the hook
/// below), so it reaches the prompt closed — the window the live system gives the
/// guard.
#[tokio::test]
async fn a_duplicate_group_cannot_mix_open_and_closed_items() {
    let tb = Testbed::new();
    let mut draft = ItemDraft::new(ItemKind::Task, "Order a pump");
    draft.body = "called the shop".to_string();
    seed_draft_newer(&tb, draft).await;
    let mut draft = ItemDraft::new(ItemKind::Task, "Order the pump");
    draft.body = "no answer yet".to_string();
    let closed = seed_draft_newer(&tb, draft).await;
    // #1 is the closed duplicate (newest), #2 the open keeper.
    tb.models.answer_json(
        Role::Tidy,
        tidy_reply(
            vec![],
            vec![],
            vec![duplicates(2, vec![1], "the same pump filed twice")],
        ),
    );

    let store =
        close_between_search_and_items(tb.store.clone(), closed, ItemStatus::Done, tb.clock.now());
    let mut deps = tb.deps();
    deps.store = store;
    Tidy::new(deps).run(&tidy_job()).await.unwrap();

    // The reply was valid (both numbers were shown), so exactly one call happened —
    // no repair — and the closed item really reached the prompt: without that, an
    // UnknownNumber refusal would pass this test for the wrong reason.
    let requests = tb.models.requests_for(Role::Tidy);
    assert_eq!(
        requests.len(),
        1,
        "one call: the group was skipped at apply time, not refused"
    );
    assert!(
        requests[0].user.contains("[1] task \"Order the pump\""),
        "the closed item was shown: {}",
        requests[0].user
    );

    assert_eq!(
        tb.item_titled("Order a pump").await.body,
        "called the shop",
        "the open item was not touched"
    );
    assert_eq!(
        tb.item_titled("Order the pump").await.status,
        ItemStatus::Done,
        "the closed item was not removed"
    );
    let runs = tb.store.recent_runs(Some(RunKind::Tidy), 10).await.unwrap();
    assert!(runs.is_empty(), "nothing was applied");
}

/// Merging duplicate projects re-points the items under the removed one at the
/// keeper, in the same run; undo restores the old pointer.
#[tokio::test]
async fn a_duplicate_project_merge_re_points_its_items() {
    let tb = Testbed::new();
    // Seeded oldest first (removed project, keeper, task); shown newest first, so the
    // task is #1, the keeper #2 and the removed project #3.
    let removed = seed_newer(&tb, ItemKind::Project, "The car").await;
    let keep = seed_newer(&tb, ItemKind::Project, "Car project").await;
    let mut draft = ItemDraft::new(ItemKind::Task, "Fix the brake light");
    draft.project = Some(ItemRef::Existing(removed));
    seed_draft_newer(&tb, draft).await;
    tb.models.answer_json(
        Role::Tidy,
        tidy_reply(
            vec![],
            vec![],
            vec![duplicates(2, vec![3], "the same project twice")],
        ),
    );

    run_tidy(&tb).await;

    assert_eq!(
        tb.item_titled("Fix the brake light").await.project,
        Some(keep),
        "the task now points at the keeper"
    );
    assert_eq!(
        tb.item_titled("The car").await.status,
        ItemStatus::Removed,
        "the duplicate project was removed"
    );

    let sent = morning_sent(&tb).await;
    assert_eq!(sent.len(), 1, "one message: {sent:?}");
    let ButtonAction::Undo(UndoTarget::Run(run)) = sent[0].buttons[0].action else {
        panic!("the message has an Undo button: {:?}", sent[0].buttons);
    };

    tb.store
        .undo(UndoTarget::Run(run), tb.clock.now())
        .await
        .unwrap();
    assert_eq!(
        tb.item_titled("Fix the brake light").await.project,
        Some(removed),
        "undo restores the old project"
    );
    assert_eq!(
        tb.item_titled("The car").await.status,
        ItemStatus::Open,
        "undo brings the duplicate project back"
    );
}

/// A confirmed item under a removed duplicate refuses the whole group — the
/// re-point could not change it.
#[tokio::test]
async fn a_confirmed_child_refuses_the_whole_duplicate_group() {
    let tb = Testbed::new();
    let removed = seed_newer(&tb, ItemKind::Project, "The car").await;
    seed_newer(&tb, ItemKind::Project, "Car project").await;
    let mut draft = ItemDraft::new(ItemKind::Task, "Fix the brake light");
    draft.project = Some(ItemRef::Existing(removed));
    let task = seed_draft_newer(&tb, draft).await;
    confirm(&tb, task).await;
    tb.models.answer_json(
        Role::Tidy,
        tidy_reply(
            vec![],
            vec![],
            vec![duplicates(2, vec![3], "the same project twice")],
        ),
    );

    run_tidy(&tb).await;

    assert_eq!(
        tb.item_titled("Fix the brake light").await.project,
        Some(removed),
        "the confirmed task was not re-pointed"
    );
    assert_eq!(
        tb.item_titled("The car").await.status,
        ItemStatus::Open,
        "and so the group was not applied at all"
    );
    let runs = tb.store.recent_runs(Some(RunKind::Tidy), 10).await.unwrap();
    assert!(runs.is_empty(), "nothing was applied");
}

/// The keeper's own project pointing at a removed duplicate is cleared, so it
/// does not dangle on a removed item; undo restores it. Nested projects: the duplicate
/// is the parent of the keeper.
#[tokio::test]
async fn a_keeper_pointing_at_a_removed_project_is_cleared() {
    let tb = Testbed::new();
    // Seeded oldest first; shown newest first: task #1, keeper #2, duplicate #3.
    let duplicate = seed_newer(&tb, ItemKind::Project, "Home lab").await;
    let mut draft = ItemDraft::new(ItemKind::Project, "Home lab servers");
    draft.project = Some(ItemRef::Existing(duplicate));
    let keep = seed_draft_newer(&tb, draft).await;
    let mut draft = ItemDraft::new(ItemKind::Task, "Fix the pump");
    draft.project = Some(ItemRef::Existing(keep));
    seed_draft_newer(&tb, draft).await;
    tb.models.answer_json(
        Role::Tidy,
        tidy_reply(
            vec![],
            vec![],
            vec![duplicates(2, vec![3], "the same lab project twice")],
        ),
    );

    run_tidy(&tb).await;

    assert_eq!(
        tb.item_titled("Home lab").await.status,
        ItemStatus::Removed,
        "the duplicate project was removed"
    );
    assert_eq!(
        tb.item_titled("Home lab servers").await.project,
        None,
        "the keeper's dangling project was cleared"
    );
    assert_eq!(
        tb.item_titled("Fix the pump").await.project,
        Some(keep),
        "the task still points at the keeper"
    );

    let sent = morning_sent(&tb).await;
    let ButtonAction::Undo(UndoTarget::Run(run)) = sent[0].buttons[0].action else {
        panic!("the message has an Undo button: {:?}", sent[0].buttons);
    };
    tb.store
        .undo(UndoTarget::Run(run), tb.clock.now())
        .await
        .unwrap();
    assert_eq!(
        tb.item_titled("Home lab servers").await.project,
        Some(duplicate),
        "undo restores the keeper's project"
    );
    assert_eq!(
        tb.item_titled("Home lab").await.status,
        ItemStatus::Open,
        "undo brings the duplicate project back"
    );
}

/// A child refiled with a new project in the same reply keeps its refiled
/// project — the child re-point must not overwrite it.
#[tokio::test]
async fn a_child_refiled_with_a_project_keeps_its_refiled_project() {
    let tb = Testbed::new();
    // Seeded oldest first; shown newest first: child #1, garage #2, keeper #3,
    // removed duplicate #4.
    let duplicate = seed_newer(&tb, ItemKind::Project, "The car").await;
    seed_newer(&tb, ItemKind::Project, "Car project").await;
    let garage = seed_newer(&tb, ItemKind::Project, "Garage").await;
    let mut draft = ItemDraft::new(ItemKind::Task, "Fix the brake light");
    draft.project = Some(ItemRef::Existing(duplicate));
    seed_draft_newer(&tb, draft).await;
    tb.models.answer_json(
        Role::Tidy,
        tidy_reply(
            // Refile the child to the garage...
            vec![refile(1, None, Some(2), None, "it belongs to the garage")],
            vec![],
            // ...and merge the car projects away.
            vec![duplicates(3, vec![4], "the same car project twice")],
        ),
    );

    run_tidy(&tb).await;

    assert_eq!(
        tb.item_titled("Fix the brake light").await.project,
        Some(garage),
        "the refiled project stayed; the re-point did not overwrite it"
    );
    assert_eq!(
        tb.item_titled("The car").await.status,
        ItemStatus::Removed,
        "the duplicate was removed"
    );
    assert_eq!(
        tb.item_titled("Car project").await.status,
        ItemStatus::Open,
        "the keeper survived"
    );
}

/// A refile cannot set a person, so a child refiled with a new project still
/// gets its person re-pointed off the removed duplicate person.
#[tokio::test]
async fn a_child_refiled_with_a_project_still_gets_its_person_re_pointed() {
    let tb = Testbed::new();
    // Seeded oldest first; shown newest first: child #1, garage #2, duplicate person
    // #3, keeper person #4.
    let keeper = seed_newer(&tb, ItemKind::Person, "Ivan").await;
    let duplicate = seed_newer(&tb, ItemKind::Person, "Ivan Petrov").await;
    let garage = seed_newer(&tb, ItemKind::Project, "Garage").await;
    let mut draft = ItemDraft::new(ItemKind::Task, "Call Ivan");
    draft.person = Some(ItemRef::Existing(duplicate));
    seed_draft_newer(&tb, draft).await;
    tb.models.answer_json(
        Role::Tidy,
        tidy_reply(
            // Refile the child to the garage...
            vec![refile(
                1,
                None,
                Some(2),
                None,
                "it belongs to the garage project",
            )],
            vec![],
            // ...and merge the two Ivans into one.
            vec![duplicates(4, vec![3], "the same person twice")],
        ),
    );

    run_tidy(&tb).await;

    let child = tb.item_titled("Call Ivan").await;
    assert_eq!(child.project, Some(garage), "the refiled project stayed");
    assert_eq!(
        child.person,
        Some(keeper),
        "the person was re-pointed off the removed duplicate"
    );
    assert_eq!(
        tb.item_titled("Ivan Petrov").await.status,
        ItemStatus::Removed,
        "the duplicate person was removed"
    );
    assert_eq!(
        tb.item_titled("Ivan").await.status,
        ItemStatus::Open,
        "the keeper person survived"
    );
}

/// An item cannot be refiled and sit in a duplicate group in the same reply —
/// the ops would overwrite each other. Refused, then the repair applies cleanly.
#[tokio::test]
async fn an_item_in_both_a_refile_and_a_duplicate_group_is_refused() {
    let tb = Testbed::new();
    // #2 "Order a pump" (oldest), #1 "Order the pump" (newer).
    seed_newer(&tb, ItemKind::Task, "Order a pump").await;
    seed_newer(&tb, ItemKind::Task, "Order the pump").await;
    // First reply: refile #2 and group it away at the same time.
    tb.models.answer_json(
        Role::Tidy,
        tidy_reply(
            vec![refile(2, Some("decision"), None, None, "it is a decision")],
            vec![],
            vec![duplicates(1, vec![2], "the same pump")],
        ),
    );
    // The repair: only the refile.
    tb.models.answer_json(
        Role::Tidy,
        tidy_reply(
            vec![refile(2, Some("decision"), None, None, "it is a decision")],
            vec![],
            vec![],
        ),
    );

    run_tidy(&tb).await;

    assert_eq!(
        tb.models.requests_for(Role::Tidy).len(),
        2,
        "one repair attempt"
    );
    assert_eq!(
        tb.item_titled("Order a pump").await.kind,
        ItemKind::Decision,
        "the refile applied"
    );
    assert_eq!(
        tb.item_titled("Order the pump").await.status,
        ItemStatus::Open,
        "the group was dropped with the bad reply"
    );
}

/// One item cannot be refiled twice in the same reply.
#[tokio::test]
async fn an_item_cannot_be_refiled_twice() {
    let tb = Testbed::new();
    seed_newer(&tb, ItemKind::Note, "Car noise").await;

    refused_twice(
        &tb,
        tidy_reply(
            vec![
                refile(1, Some("task"), None, None, "a step"),
                refile(1, Some("event"), None, None, "an event"),
            ],
            vec![],
            vec![],
        ),
    )
    .await;

    assert_eq!(
        tb.item_titled("Car noise").await.kind,
        ItemKind::Note,
        "nothing was applied"
    );
}

/// A refile cannot set its project to an item the same reply removes.
#[tokio::test]
async fn a_refile_cannot_point_at_a_project_the_same_reply_removes() {
    let tb = Testbed::new();
    // Seeded oldest first: removed project #3, keeper #2, note #1.
    seed_newer(&tb, ItemKind::Project, "The car").await;
    seed_newer(&tb, ItemKind::Project, "Car project").await;
    seed_newer(&tb, ItemKind::Note, "Car noise").await;

    refused_twice(
        &tb,
        tidy_reply(
            vec![refile(1, None, Some(3), None, "the car project")],
            vec![],
            vec![duplicates(2, vec![3], "the same project twice")],
        ),
    )
    .await;

    assert_eq!(
        tb.item_titled("Car noise").await.project,
        None,
        "nothing was applied"
    );
}

/// A duplicate group's topic union carries the same reply's topic merges, so a
/// merged-away topic cannot come back on the kept item.
#[tokio::test]
async fn a_duplicate_union_maps_topics_through_the_reply_merges() {
    let tb = Testbed::new();
    let mut draft = ItemDraft::new(ItemKind::Task, "Order a pump");
    draft.body = "called the shop".to_string();
    draft.topics = vec![Topic::parse("car-repairs").unwrap()];
    seed_draft_newer(&tb, draft).await;
    let mut draft = ItemDraft::new(ItemKind::Task, "Order the pump");
    draft.body = "no answer yet".to_string();
    draft.topics = vec![Topic::parse("car").unwrap()];
    seed_draft_newer(&tb, draft).await;
    tb.models.answer_json(
        Role::Tidy,
        tidy_reply(
            vec![],
            vec![merge_topics(vec!["car-repairs"], "car", "the same subject")],
            vec![duplicates(1, vec![2], "the same pump twice")],
        ),
    );

    run_tidy(&tb).await;

    assert_eq!(
        tb.item_titled("Order the pump").await.topics,
        vec![Topic::parse("car").unwrap()],
        "the union carried the merged-away topic through the merge"
    );
    assert_eq!(
        tb.item_titled("Order a pump").await.status,
        ItemStatus::Removed,
        "the duplicate was removed"
    );
    let live = tb.store.list_items(&ItemQuery::default()).await.unwrap();
    assert!(
        live.iter()
            .all(|item| !item.topics.iter().any(|t| t.as_str() == "car-repairs")),
        "no live item carries the merged-away topic"
    );
}

/// Refileing an intention with a strength to a task clears the strength — the
/// store would otherwise refuse the whole run with a validation error.
#[tokio::test]
async fn an_intention_refiled_to_task_loses_its_strength() {
    let tb = Testbed::new();
    let mut draft = ItemDraft::new(ItemKind::Intention, "Learn the guitar");
    draft.strength = Some(Strength::Planned);
    seed_draft_newer(&tb, draft).await;
    tb.models.answer_json(
        Role::Tidy,
        tidy_reply(
            vec![refile(
                1,
                Some("task"),
                None,
                None,
                "it is one concrete step now",
            )],
            vec![],
            vec![],
        ),
    );

    run_tidy(&tb).await;

    let learned = tb.item_titled("Learn the guitar").await;
    assert_eq!(learned.kind, ItemKind::Task, "the refile applied");
    assert_eq!(learned.strength, None, "the strength was cleared");
    let runs = tb.store.recent_runs(Some(RunKind::Tidy), 10).await.unwrap();
    assert_eq!(runs.len(), 1, "the run was recorded");
}

/// A thing stays a thing: a refile changing its kind is skipped and logged; the
/// rest of the reply is unaffected.
#[tokio::test]
async fn a_refile_cannot_change_a_thing_kind_and_the_rest_applies() {
    let tb = Testbed::new();
    // Seeded oldest first; shown newest first: #1 "Car noise" (note), #2 the Pi (thing).
    seed_newer(&tb, ItemKind::Thing, "Roseberry Pi 5 8GB").await;
    seed_newer(&tb, ItemKind::Note, "Car noise").await;
    tb.models.answer_json(
        Role::Tidy,
        tidy_reply(
            vec![
                refile(2, Some("note"), None, None, "it is just a note"),
                refile(1, Some("task"), None, None, "it is a concrete step"),
            ],
            vec![],
            vec![],
        ),
    );

    run_tidy(&tb).await;

    let pi = tb.item_titled("Roseberry Pi 5 8GB").await;
    assert_eq!(pi.kind, ItemKind::Thing, "the thing stays a thing");
    assert_eq!(
        tb.item_titled("Car noise").await.kind,
        ItemKind::Task,
        "the other refile applied"
    );
    let runs = tb.store.recent_runs(Some(RunKind::Tidy), 10).await.unwrap();
    assert_eq!(runs.len(), 1, "one tidy run");
    assert_eq!(runs[0].changes, 1, "only the note's refile is in the run");
}

/// A project refile of a thing applies — only its kind stands.
#[tokio::test]
async fn a_project_refile_of_a_thing_applies() {
    let tb = Testbed::new();
    // Seeded oldest first; shown newest first: #1 the Pi (thing), #2 "Home lab".
    let project = seed_newer(&tb, ItemKind::Project, "Home lab").await;
    seed_newer(&tb, ItemKind::Thing, "Roseberry Pi 5 8GB").await;
    tb.models.answer_json(
        Role::Tidy,
        tidy_reply(
            vec![refile(
                1,
                Some("task"),
                Some(2),
                None,
                "it belongs to the home lab",
            )],
            vec![],
            vec![],
        ),
    );

    run_tidy(&tb).await;

    let pi = tb.item_titled("Roseberry Pi 5 8GB").await;
    assert_eq!(pi.kind, ItemKind::Thing, "the thing stays a thing");
    assert_eq!(pi.project, Some(project), "the project was set");
}

/// Nothing is refiled *to* thing either: things come from the user saying they
/// have it, never from the tidy.
#[tokio::test]
async fn a_refile_to_thing_is_skipped() {
    let tb = Testbed::new();
    seed_newer(&tb, ItemKind::Note, "Car noise").await;
    tb.models.answer_json(
        Role::Tidy,
        tidy_reply(
            vec![refile(1, Some("thing"), None, None, "it is a thing")],
            vec![],
            vec![],
        ),
    );

    run_tidy(&tb).await;

    assert_eq!(
        tb.item_titled("Car noise").await.kind,
        ItemKind::Note,
        "nothing was refiled to thing"
    );
    let runs = tb.store.recent_runs(Some(RunKind::Tidy), 10).await.unwrap();
    assert!(runs.is_empty(), "nothing was applied");
}

/// An undone tidy change is never proposed again: the user's Undo is a no to that
/// exact refile, at any age — a different refile of the item still applies.
#[tokio::test]
async fn an_undone_tidy_change_is_never_proposed_again() {
    let tb = Testbed::new();
    seed_newer(&tb, ItemKind::Note, "Car noise").await;
    // Tidy refiles the note to a task...
    tb.models.answer_json(
        Role::Tidy,
        tidy_reply(
            vec![refile(1, Some("task"), None, None, "it is a step")],
            vec![],
            vec![],
        ),
    );
    run_tidy(&tb).await;
    assert_eq!(
        tb.item_titled("Car noise").await.kind,
        ItemKind::Task,
        "the refile applied"
    );
    // ...the user undoes it.
    let runs = tb.store.recent_runs(Some(RunKind::Tidy), 10).await.unwrap();
    tb.store
        .undo(UndoTarget::Run(runs[0].run), tb.clock.now())
        .await
        .unwrap();
    assert_eq!(
        tb.item_titled("Car noise").await.kind,
        ItemKind::Note,
        "undo restored the note"
    );
    // The next tidy proposes the identical refile again: skipped, nothing applied.
    tb.models.answer_json(
        Role::Tidy,
        tidy_reply(
            vec![refile(1, Some("task"), None, None, "it is a step")],
            vec![],
            vec![],
        ),
    );
    run_tidy(&tb).await;
    let runs = tb.store.recent_runs(Some(RunKind::Tidy), 10).await.unwrap();
    assert_eq!(runs.len(), 1, "the identical refile applied nothing");
    assert!(
        tb.chat.sent().is_empty(),
        "the night sends no message at all"
    );
    // A different refile of the item still applies.
    tb.models.answer_json(
        Role::Tidy,
        tidy_reply(
            vec![refile(1, Some("event"), None, None, "it happened")],
            vec![],
            vec![],
        ),
    );
    run_tidy(&tb).await;
    assert_eq!(
        tb.item_titled("Car noise").await.kind,
        ItemKind::Event,
        "a different refile applies"
    );
    let runs = tb.store.recent_runs(Some(RunKind::Tidy), 10).await.unwrap();
    assert_eq!(runs.len(), 2, "the different refile is one run");
}

/// The undone guard repeats only the *same* refile: a refile of an undone intention
/// to a third kind applies — the strength clear both refiles carry is not a repeat.
#[tokio::test]
async fn an_undone_refile_does_not_block_a_different_kind() {
    let tb = Testbed::new();
    let mut draft = ItemDraft::new(ItemKind::Intention, "Learn the guitar");
    draft.strength = Some(Strength::Someday);
    seed_draft_newer(&tb, draft).await;
    // Tidy refiles the intention to a task, and the user undoes it...
    tb.models.answer_json(
        Role::Tidy,
        tidy_reply(
            vec![refile(1, Some("task"), None, None, "a step")],
            vec![],
            vec![],
        ),
    );
    run_tidy(&tb).await;
    assert_eq!(
        tb.item_titled("Learn the guitar").await.kind,
        ItemKind::Task,
        "the refile applied"
    );
    let runs = tb.store.recent_runs(Some(RunKind::Tidy), 10).await.unwrap();
    tb.store
        .undo(UndoTarget::Run(runs[0].run), tb.clock.now())
        .await
        .unwrap();
    // ...a later refile to a third kind applies: the strength clear is not a repeat.
    tb.models.answer_json(
        Role::Tidy,
        tidy_reply(
            vec![refile(1, Some("note"), None, None, "just a note")],
            vec![],
            vec![],
        ),
    );
    run_tidy(&tb).await;
    assert_eq!(
        tb.item_titled("Learn the guitar").await.kind,
        ItemKind::Note,
        "the different refile applies"
    );
    let runs = tb.store.recent_runs(Some(RunKind::Tidy), 10).await.unwrap();
    assert_eq!(runs.len(), 2, "the new refile is one run");
}

/// The user-kind guard looks past undone records: the user set task, a tidy change
/// to note was undone — the user's task still stands against a tidy refile to a
/// third kind.
#[tokio::test]
async fn the_owner_kind_guard_looks_past_an_undone_tidy_change() {
    let tb = Testbed::new();
    let note = seed_newer(&tb, ItemKind::Note, "Car noise").await;
    // The user sets the kind in a User run...
    set_kind_by_user(&tb, note, ItemKind::Task).await;
    // ...a tidy run changes it to note (applied directly, as an earlier night would
    // leave it — the guards only read the history)...
    let tidy_run = tb
        .store
        .apply(
            ChangeSet {
                run: RunKind::Tidy,
                capture: None,
                ops: vec![ChangeOp::Update {
                    id: note,
                    patch: ItemPatch {
                        kind: Some(ItemKind::Note),
                        ..ItemPatch::default()
                    },
                    reason: "tidy refiled it".to_string(),
                }],
                role: None,
                model: None,
            },
            tb.clock.now(),
        )
        .await
        .unwrap();
    // ...and the user undoes that tidy change: the item is the user's task again.
    tb.store
        .undo(UndoTarget::Run(tidy_run.run), tb.clock.now())
        .await
        .unwrap();
    assert_eq!(
        tb.item_titled("Car noise").await.kind,
        ItemKind::Task,
        "undo restored the owner's kind"
    );
    // A tidy refile to a third kind: the user's kind stands, nothing applies.
    tb.models.answer_json(
        Role::Tidy,
        tidy_reply(
            vec![refile(1, Some("decision"), None, None, "a decision")],
            vec![],
            vec![],
        ),
    );
    run_tidy(&tb).await;
    assert_eq!(
        tb.item_titled("Car noise").await.kind,
        ItemKind::Task,
        "the owner's kind stands against the third kind"
    );
    let runs = tb.store.recent_runs(Some(RunKind::Tidy), 10).await.unwrap();
    assert_eq!(runs.len(), 1, "the undone tidy run is all there is");
}

/// A kind the user set stands: an item whose kind was last changed by a not-undone
/// `User` run keeps it against a tidy refile — the refile's topics still apply.
#[tokio::test]
async fn a_kind_set_by_the_owner_stands_against_a_tidy_refile() {
    let tb = Testbed::new();
    let note = seed_newer(&tb, ItemKind::Note, "Ticket to Ride").await;
    // The user sets the kind in a User run, as `letopis apply` would...
    set_kind_by_user(&tb, note, ItemKind::Event).await;
    // ...and tidy proposes the old refile back, plus topics.
    tb.models.answer_json(
        Role::Tidy,
        tidy_reply(
            vec![refile(
                1,
                Some("note"),
                None,
                Some(vec!["board-game"]),
                "back to a note",
            )],
            vec![],
            vec![],
        ),
    );

    run_tidy(&tb).await;

    let item = tb.item_titled("Ticket to Ride").await;
    assert_eq!(item.kind, ItemKind::Event, "the owner's kind stands");
    assert_eq!(
        item.topics,
        vec![Topic::parse("board-game").unwrap()],
        "the topics part of the refile applied"
    );
    let runs = tb.store.recent_runs(Some(RunKind::Tidy), 10).await.unwrap();
    assert_eq!(runs.len(), 1, "one tidy run for the topics");
    assert_eq!(runs[0].changes, 1, "only the topics changed");
}

/// A kind the user set, undone and redone, still stands: undo of the undo puts the
/// owner's change row back in effect, and the guard follows the log's in-effect rows —
/// the undo runs' mirror rows say nothing.
#[tokio::test]
async fn an_owner_kind_redone_still_stands() {
    let tb = Testbed::new();
    let note = seed_newer(&tb, ItemKind::Note, "Car noise").await;
    // The user sets the kind in a User run...
    set_kind_by_user(&tb, note, ItemKind::Event).await;
    // ...and undoes it. The undo run's id is not returned — it is on the log's
    // last row for the item.
    let user_run = tb
        .store
        .item_history(note)
        .await
        .unwrap()
        .last()
        .unwrap()
        .run;
    tb.store
        .undo(UndoTarget::Run(user_run), tb.clock.now())
        .await
        .unwrap();
    // ...and undoes that undo: the user's row is in effect again.
    let undo_run = tb
        .store
        .item_history(note)
        .await
        .unwrap()
        .last()
        .unwrap()
        .run;
    tb.store
        .undo(UndoTarget::Run(undo_run), tb.clock.now())
        .await
        .unwrap();
    assert_eq!(
        tb.item_titled("Car noise").await.kind,
        ItemKind::Event,
        "the redo restored the owner's kind"
    );
    // Tidy proposes the old kind: the user's kind stands.
    tb.models.answer_json(
        Role::Tidy,
        tidy_reply(
            vec![refile(1, Some("note"), None, None, "back to a note")],
            vec![],
            vec![],
        ),
    );
    run_tidy(&tb).await;
    assert_eq!(
        tb.item_titled("Car noise").await.kind,
        ItemKind::Event,
        "the redone owner kind stands against the refile"
    );
    let runs = tb.store.recent_runs(Some(RunKind::Tidy), 10).await.unwrap();
    assert!(runs.is_empty(), "the refile was refused, nothing applied");
}

/// A third undo takes the user's change down again: no kind change of the user is
/// in effect, and the refile to the kind the user wanted applies — the user's last
/// word was the undo.
#[tokio::test]
async fn an_owner_kind_undone_again_is_free() {
    let tb = Testbed::new();
    let note = seed_newer(&tb, ItemKind::Note, "Car noise").await;
    set_kind_by_user(&tb, note, ItemKind::Event).await;
    let user_run = tb
        .store
        .item_history(note)
        .await
        .unwrap()
        .last()
        .unwrap()
        .run;
    tb.store
        .undo(UndoTarget::Run(user_run), tb.clock.now())
        .await
        .unwrap();
    let undo_run = tb
        .store
        .item_history(note)
        .await
        .unwrap()
        .last()
        .unwrap()
        .run;
    tb.store
        .undo(UndoTarget::Run(undo_run), tb.clock.now())
        .await
        .unwrap();
    // A third undo: the user's row is undone again.
    tb.store
        .undo(UndoTarget::Run(user_run), tb.clock.now())
        .await
        .unwrap();
    assert_eq!(
        tb.item_titled("Car noise").await.kind,
        ItemKind::Note,
        "the third undo took the kind back"
    );
    // Tidy proposes the kind the user wanted: it applies now.
    tb.models.answer_json(
        Role::Tidy,
        tidy_reply(
            vec![refile(1, Some("event"), None, None, "an event")],
            vec![],
            vec![],
        ),
    );
    run_tidy(&tb).await;
    assert_eq!(
        tb.item_titled("Car noise").await.kind,
        ItemKind::Event,
        "the refile applies"
    );
    let runs = tb.store.recent_runs(Some(RunKind::Tidy), 10).await.unwrap();
    assert_eq!(runs.len(), 1, "the refile applied");
}

/// A refile cannot point its project at itself — the store would refuse the run.
#[tokio::test]
async fn a_refile_cannot_point_its_project_at_itself() {
    let tb = Testbed::new();
    seed_newer(&tb, ItemKind::Project, "The car").await;

    refused_twice(
        &tb,
        tidy_reply(vec![refile(1, None, Some(1), None, "x")], vec![], vec![]),
    )
    .await;

    assert_eq!(
        tb.item_titled("The car").await.project,
        None,
        "nothing was applied"
    );
}

/// A refile with an empty topics list changes nothing — it does not wipe the
/// item's topics.
#[tokio::test]
async fn an_empty_topics_list_changes_nothing() {
    let tb = Testbed::new();
    let mut draft = ItemDraft::new(ItemKind::Task, "Order a pump");
    draft.topics = vec![Topic::parse("car").unwrap()];
    seed_draft_newer(&tb, draft).await;
    tb.models.answer_json(
        Role::Tidy,
        tidy_reply(
            vec![refile(1, None, None, Some(vec![]), "clear the topics?")],
            vec![],
            vec![],
        ),
    );

    run_tidy(&tb).await;

    assert_eq!(
        tb.item_titled("Order a pump").await.topics,
        vec![Topic::parse("car").unwrap()],
        "the topics were not wiped"
    );
    let runs = tb.store.recent_runs(Some(RunKind::Tidy), 10).await.unwrap();
    assert!(runs.is_empty(), "the empty refile applied nothing");
}

/// Re-pointed links skip an item removed in the same group and a Confirmed
/// third party; the kept item gains only the link it may carry.
#[tokio::test]
async fn re_pointed_links_skip_removed_siblings_and_confirmed_items() {
    let tb = Testbed::new();
    // Seeded oldest first; shown newest first: K #1, R1 #2, R2 #3, N #4, C #5.
    let confirmed = tb.seed(ItemKind::Task, "Confirmed contact").await;
    confirm(&tb, confirmed).await;
    tb.clock.advance(SignedDuration::from_secs(1));
    let normal = seed_newer(&tb, ItemKind::Task, "Normal contact").await;
    let r2 = seed_newer(&tb, ItemKind::Task, "Order a pump").await;
    let r1 = seed_newer(&tb, ItemKind::Task, "Order the pump").await;
    let keep = seed_newer(&tb, ItemKind::Task, "Buy oil").await;
    // R1 links to its sibling R2 and to the confirmed contact; R2 to the normal one.
    link(&tb, r1, r2, Relation::About).await;
    link(&tb, r1, confirmed, Relation::For).await;
    link(&tb, r2, normal, Relation::About).await;
    tb.models.answer_json(
        Role::Tidy,
        tidy_reply(
            vec![],
            vec![],
            vec![duplicates(1, vec![2, 3], "the same pumps filed thrice")],
        ),
    );

    run_tidy(&tb).await;

    assert_eq!(
        tb.item_titled("Order the pump").await.status,
        ItemStatus::Removed,
        "R1 was removed"
    );
    assert_eq!(
        tb.item_titled("Order a pump").await.status,
        ItemStatus::Removed,
        "R2 was removed"
    );
    let kept_links = tb.store.links(keep).await.unwrap();
    assert_eq!(
        kept_links.len(),
        1,
        "only the normal third-party link was re-pointed: {kept_links:?}"
    );
    assert_eq!(kept_links[0].from, keep);
    assert_eq!(kept_links[0].to, normal);
    assert_eq!(kept_links[0].relation, Relation::About);
}

/// When the request is Normal, the topic list carries only topics used on Normal
/// items — a topic used only on Sensitive items must not reach a cloud model.
#[tokio::test]
async fn a_normal_request_lists_only_normal_topics() {
    let tb = Testbed::new();
    // The Sensitive item is older than 24 h, so it is not shown and does not pin the
    // request; its topic must still stay out of the list.
    let mut draft = ItemDraft::new(ItemKind::Note, "Green server");
    draft.topics = vec![Topic::parse("secret-lab").unwrap()];
    draft.sensitivity = Sensitivity::Sensitive;
    tb.seed_draft(draft).await;
    tb.clock.advance(SignedDuration::from_hours(25));
    let mut draft = ItemDraft::new(ItemKind::Note, "Home lab notes");
    draft.topics = vec![Topic::parse("home-lab").unwrap()];
    seed_draft_newer(&tb, draft).await;
    tb.models.answer_json(Role::Tidy, no_changes());

    run_tidy(&tb).await;

    let request = &tb.models.requests_for(Role::Tidy)[0];
    assert_eq!(
        request.sensitivity,
        Sensitivity::Normal,
        "no Sensitive item is shown"
    );
    assert!(
        request.user.contains("home-lab (1)"),
        "the Normal topic is listed: {}",
        request.user
    );
    assert!(
        !request.user.contains("secret-lab"),
        "the Sensitive-only topic is not listed"
    );
}

/// The topic rows need no read of every item: a `Normal` request filters the topic
/// list by the topics visible on live `Normal` items (one `topics_visible` read), so
/// the `list_items` log holds no default query, while the printed counts and the
/// order stay as before — the shared topic keeps its count over every live item.
#[tokio::test]
async fn the_topic_rows_need_no_read_of_every_item() {
    let tb = Testbed::new();
    // The Sensitive item is older than 24 h, so it is not shown and does not pin the
    // request; its own topic stays out of the list, but `car` sits on it and on a
    // Normal item, so its count is every live item with it (2), as before.
    let mut draft = ItemDraft::new(ItemKind::Note, "Green server");
    draft.topics = vec![
        Topic::parse("secret-lab").unwrap(),
        Topic::parse("car").unwrap(),
    ];
    draft.sensitivity = Sensitivity::Sensitive;
    tb.seed_draft(draft).await;
    tb.clock.advance(SignedDuration::from_hours(25));
    let mut draft = ItemDraft::new(ItemKind::Note, "Home lab notes");
    draft.topics = vec![
        Topic::parse("car").unwrap(),
        Topic::parse("home-lab").unwrap(),
    ];
    seed_draft_newer(&tb, draft).await;
    tb.models.answer_json(Role::Tidy, no_changes());

    let store = Arc::new(HookedStore::new(tb.store.clone(), |_| Hook::Pass));
    let mut deps = tb.deps();
    deps.store = store.clone();
    Tidy::new(deps).run(&tidy_job()).await.unwrap();

    let queries = store.item_queries();
    assert!(
        !queries.iter().any(|query| *query == ItemQuery::default()),
        "no read of every item for the topic rows: {queries:?}"
    );
    let request = &tb.models.requests_for(Role::Tidy)[0];
    assert_eq!(
        request.sensitivity,
        Sensitivity::Normal,
        "no Sensitive item is shown"
    );
    assert!(
        request.user.contains("car (2)"),
        "the shared topic keeps its count: {}",
        request.user
    );
    assert!(
        request.user.contains("home-lab (1)"),
        "the Normal topic is listed: {}",
        request.user
    );
    assert!(
        !request.user.contains("secret-lab"),
        "the Sensitive-only topic is not listed: {}",
        request.user
    );
}

/// A merged body cut at the 2000-char cap stays within it, char-safe (the cut
/// itself is logged).
#[tokio::test]
async fn a_merged_body_is_cut_at_the_cap() {
    let tb = Testbed::new();
    let mut draft = ItemDraft::new(ItemKind::Task, "Order a pump");
    draft.body = "a".repeat(1990);
    seed_draft_newer(&tb, draft).await;
    let mut draft = ItemDraft::new(ItemKind::Task, "Order the pump");
    draft.body = "b".repeat(100);
    seed_draft_newer(&tb, draft).await;
    tb.models.answer_json(
        Role::Tidy,
        tidy_reply(
            vec![],
            vec![],
            vec![duplicates(1, vec![2], "the same pump")],
        ),
    );

    run_tidy(&tb).await;

    let kept = tb.item_titled("Order the pump").await;
    assert_eq!(kept.body.chars().count(), 2000, "cut at the cap");
    assert!(
        kept.body.starts_with(&"b".repeat(100)),
        "the kept body comes first"
    );
    assert!(kept.body.contains("---"), "the append separator is there");
}

/// One Sensitive recent item does not turn the embeddings off for the others:
/// its own text never reaches the embedder, the Normal items' texts still do.
#[tokio::test]
async fn a_sensitive_recent_item_does_not_turn_off_vectors_for_the_others() {
    let tb = Testbed::new();
    let embedder = Arc::new(RecordingEmbedder::new("counting", vec![0.0, 1.0]));
    let mut deps = tb.deps();
    deps.embedder = Some(embedder.clone());
    // Both items are recent; their texts are unlike each other, so the recording
    // tells which text reached the embedder.
    tb.seed_item(
        ItemKind::Note,
        "Green server diagnostics",
        Sensitivity::Sensitive,
    )
    .await;
    seed_newer(&tb, ItemKind::Note, "Home lab notes").await;
    tb.models.answer_json(Role::Tidy, no_changes());

    Tidy::new(deps).run(&tidy_job()).await.unwrap();

    let texts = embedder.texts();
    assert!(
        texts.iter().any(|text| text.starts_with("Home lab notes")),
        "the Normal item's text was embedded: {texts:?}"
    );
    assert!(
        !texts.iter().any(|text| text.contains("Green server")),
        "the Sensitive item's text never reaches the embedder: {texts:?}"
    );
}

/// Control: with only Normal recent items, each similar-item search embeds
/// its query — the counter above really counts.
#[tokio::test]
async fn normal_searches_embed_their_query() {
    let tb = Testbed::new();
    let embedder = Arc::new(RecordingEmbedder::new("counting", vec![0.0, 1.0]));
    let mut deps = tb.deps();
    deps.embedder = Some(embedder.clone());
    seed_newer(&tb, ItemKind::Note, "Home lab notes").await;
    tb.models.answer_json(Role::Tidy, no_changes());

    Tidy::new(deps).run(&tidy_job()).await.unwrap();

    assert!(
        !embedder.calls().is_empty(),
        "the search embedded its query"
    );
}

/// Undoing a tidy run brings the removed duplicate back and drops the link
/// re-pointed onto the keeper.
#[tokio::test]
async fn undo_restores_the_duplicate_and_drops_re_pointed_links() {
    let tb = Testbed::new();
    // Seeded oldest first: third party #3, duplicate #2, keeper #1.
    let third = seed_newer(&tb, ItemKind::Task, "Call the plumber").await;
    let dup = seed_newer(&tb, ItemKind::Task, "Order a pump").await;
    let keep = seed_newer(&tb, ItemKind::Task, "Order the pump").await;
    link(&tb, dup, third, Relation::About).await;
    tb.models.answer_json(
        Role::Tidy,
        tidy_reply(
            vec![],
            vec![],
            vec![duplicates(1, vec![2], "the same pump")],
        ),
    );

    run_tidy(&tb).await;

    assert_eq!(
        tb.item_titled("Order a pump").await.status,
        ItemStatus::Removed,
        "the duplicate was removed"
    );
    let kept_links = tb.store.links(keep).await.unwrap();
    assert_eq!(
        kept_links.len(),
        1,
        "the link was re-pointed onto the keeper: {kept_links:?}"
    );
    assert_eq!(kept_links[0].to, third);

    let runs = tb.store.recent_runs(Some(RunKind::Tidy), 10).await.unwrap();
    tb.store
        .undo(UndoTarget::Run(runs[0].run), tb.clock.now())
        .await
        .unwrap();

    assert_eq!(
        tb.item_titled("Order a pump").await.status,
        ItemStatus::Open,
        "the duplicate came back"
    );
    assert!(
        tb.store.links(keep).await.unwrap().is_empty(),
        "the re-pointed link was dropped"
    );
}

/// An unknown number is refused, the repair attempt answers validly, and the
/// valid reply applies.
#[tokio::test]
async fn an_unknown_number_gets_one_repair_and_the_valid_reply_applies() {
    let tb = Testbed::new();
    seed_newer(&tb, ItemKind::Note, "Car noise").await;
    tb.models.answer_json(
        Role::Tidy,
        tidy_reply(vec![refile(9, None, None, None, "x")], vec![], vec![]),
    );
    tb.models.answer_json(
        Role::Tidy,
        tidy_reply(
            vec![refile(1, Some("task"), None, None, "it is a concrete step")],
            vec![],
            vec![],
        ),
    );

    run_tidy(&tb).await;

    let requests = tb.models.requests_for(Role::Tidy);
    assert_eq!(requests.len(), 2, "one repair attempt");
    assert!(
        requests[1].user.contains("Your reply was not valid"),
        "the repair explains itself"
    );
    assert_eq!(
        tb.item_titled("Car noise").await.kind,
        ItemKind::Task,
        "the repaired reply applied"
    );
}

/// A duplicate group whose `remove` contains its `keep` is invalid — twice
/// invalid means nothing applies and the job completes.
#[tokio::test]
async fn a_remove_that_contains_keep_is_refused_twice() {
    let tb = Testbed::new();
    seed_newer(&tb, ItemKind::Task, "Order a pump").await;

    refused_twice(
        &tb,
        tidy_reply(vec![], vec![], vec![duplicates(1, vec![1], "x")]),
    )
    .await;

    assert_eq!(
        tb.item_titled("Order a pump").await.status,
        ItemStatus::Open,
        "the item was not touched"
    );
}

/// A kind outside the fixed set is invalid — refused twice, nothing applied.
#[tokio::test]
async fn a_kind_outside_the_set_is_refused_twice() {
    let tb = Testbed::new();
    seed_newer(&tb, ItemKind::Note, "Car noise").await;

    refused_twice(
        &tb,
        tidy_reply(
            vec![refile(1, Some("todo"), None, None, "x")],
            vec![],
            vec![],
        ),
    )
    .await;

    assert_eq!(
        tb.item_titled("Car noise").await.kind,
        ItemKind::Note,
        "the item was not touched"
    );
}

/// A `project` that is not a shown project is invalid — refused twice.
#[tokio::test]
async fn a_project_that_is_not_a_project_is_refused_twice() {
    let tb = Testbed::new();
    seed_newer(&tb, ItemKind::Task, "Order a pump").await;
    seed_newer(&tb, ItemKind::Note, "Car noise").await;

    // #1 is "Car noise" (newest), #2 "Order a pump" — a task, not a project.
    refused_twice(
        &tb,
        tidy_reply(vec![refile(1, None, Some(2), None, "x")], vec![], vec![]),
    )
    .await;

    assert_eq!(
        tb.item_titled("Car noise").await.project,
        None,
        "the item was not touched"
    );
}

/// A refile of a `Confirmed` item is skipped and logged; the rest applies.
#[tokio::test]
async fn a_confirmed_item_is_skipped_and_the_rest_applies() {
    let tb = Testbed::new();
    seed_newer(&tb, ItemKind::Note, "Buy milk").await;
    let dentist = seed_newer(&tb, ItemKind::Task, "Call the dentist").await;
    // Confirming bumps the dentist to the newest item: #1 dentist, #2 milk.
    confirm(&tb, dentist).await;
    tb.models.answer_json(
        Role::Tidy,
        tidy_reply(
            vec![
                refile(1, None, None, Some(vec!["home"]), "a home topic"),
                refile(2, Some("task"), None, None, "make it a step"),
            ],
            vec![],
            vec![],
        ),
    );

    run_tidy(&tb).await;

    let dentist_item = tb.item_titled("Call the dentist").await;
    assert!(
        dentist_item.topics.is_empty(),
        "the confirmed item was not touched"
    );
    assert_eq!(
        dentist_item.provenance,
        Provenance::Confirmed,
        "and is still confirmed"
    );
    assert_eq!(
        tb.item_titled("Buy milk").await.kind,
        ItemKind::Task,
        "the other refile applied"
    );
    let runs = tb.store.recent_runs(Some(RunKind::Tidy), 10).await.unwrap();
    assert_eq!(
        runs[0].changes, 1,
        "only the unconfirmed refile is in the run"
    );
}

/// The nightly caps are enforced — 21 refiles is invalid, refused twice, and
/// nothing applies.
#[tokio::test]
async fn the_caps_are_enforced() {
    let tb = Testbed::new();
    seed_newer(&tb, ItemKind::Note, "Car noise").await;
    let over_cap: Vec<Value> = (0..21)
        .map(|_| refile(1, Some("task"), None, None, "x"))
        .collect();

    refused_twice(&tb, tidy_reply(over_cap, vec![], vec![])).await;

    assert_eq!(
        tb.item_titled("Car noise").await.kind,
        ItemKind::Note,
        "nothing was applied"
    );
}

/// The trace message lists the counts of everything applied, carries up to five
/// detail lines and an Undo button for the whole run.
#[tokio::test]
async fn the_trace_message_lists_the_counts_with_an_undo_button() {
    let tb = Testbed::new();
    // Seeded oldest first; the shown list is newest first, so:
    // #1 "Order the pump" (keeper), #2 "Order a pump" (duplicate),
    // #3 "Fix the brake light" (topic merge), #4 "Car noise" (refile).
    seed_newer(&tb, ItemKind::Note, "Car noise").await;
    let mut draft = ItemDraft::new(ItemKind::Task, "Fix the brake light");
    draft.topics = vec![Topic::parse("car-repair").unwrap()];
    seed_draft_newer(&tb, draft).await;
    let mut draft = ItemDraft::new(ItemKind::Task, "Order a pump");
    draft.body = "called the shop".to_string();
    seed_draft_newer(&tb, draft).await;
    let mut draft = ItemDraft::new(ItemKind::Task, "Order the pump");
    draft.body = "no answer yet".to_string();
    seed_draft_newer(&tb, draft).await;
    tb.models.answer_json(
        Role::Tidy,
        tidy_reply(
            vec![refile(4, Some("task"), None, None, "it is a concrete step")],
            vec![merge_topics(vec!["car-repair"], "car", "the same subject")],
            vec![duplicates(1, vec![2], "the same pump filed twice")],
        ),
    );

    run_tidy(&tb).await;

    let sent = morning_sent(&tb).await;
    assert_eq!(sent.len(), 1, "one message: {sent:?}");
    assert!(
        sent[0]
            .text
            .contains("Overnight I tidied: 1 refiled · 1 topic merged · 1 duplicate merged"),
        "{}",
        sent[0].text
    );
    assert!(
        sent[0].text.contains("refiled \"Car noise\" as task"),
        "the refile is a detail line: {}",
        sent[0].text
    );
    assert!(
        sent[0].text.contains("merged car-repair into car"),
        "the topic merge is a detail line: {}",
        sent[0].text
    );
    assert!(
        sent[0]
            .text
            .contains("merged \"Order a pump\" into \"Order the pump\""),
        "the duplicate merge is a detail line: {}",
        sent[0].text
    );

    let runs = tb.store.recent_runs(Some(RunKind::Tidy), 10).await.unwrap();
    let ButtonAction::Undo(UndoTarget::Run(run)) = sent[0].buttons[0].action else {
        panic!("the message has an Undo button: {:?}", sent[0].buttons);
    };
    assert_eq!(run, runs[0].run, "the button undoes the whole tidy run");
}

/// A night with nothing to fix — the model is asked, answers empty, and no
/// message goes out and no run is recorded.
#[tokio::test]
async fn nothing_to_do_sends_no_message() {
    let tb = Testbed::new();
    seed_newer(&tb, ItemKind::Note, "Car noise").await;
    tb.models.answer_json(Role::Tidy, no_changes());

    run_tidy(&tb).await;

    assert_eq!(tb.models.requests_for(Role::Tidy).len(), 1, "one call");
    assert!(tb.chat.sent().is_empty(), "no message went out");
    let runs = tb.store.recent_runs(Some(RunKind::Tidy), 10).await.unwrap();
    assert!(runs.is_empty(), "no run was recorded");
}

/// Test 6 (edge): nothing changed in the last 24 hours — the model is not even asked.
#[tokio::test]
async fn an_empty_store_makes_no_model_call() {
    let tb = Testbed::new();

    run_tidy(&tb).await;

    assert!(
        tb.models.requests_for(Role::Tidy).is_empty(),
        "no items, no call"
    );
    assert!(tb.chat.sent().is_empty(), "no message went out");
}

/// A reply creating "Home lab" with three items applies in the tidy run
/// (the trace counts the grouping), and undoing the run removes the collection and its
/// memberships as a whole.
#[tokio::test]
async fn a_new_collection_applies_in_the_tidy_run_and_undoes_as_a_whole() {
    let tb = Testbed::new();
    // Seeded oldest first: the shown list is newest first, so the numbers are 3, 2, 1.
    let pump = seed_newer(&tb, ItemKind::Task, "Order the pump").await;
    let brake = seed_newer(&tb, ItemKind::Task, "Fix the brake light").await;
    let plumber = seed_newer(&tb, ItemKind::Task, "Call the plumber").await;
    tb.models.answer_json(
        Role::Tidy,
        tidy_reply_with(
            vec![],
            vec![],
            vec![],
            vec![collection(
                "Home lab",
                false,
                vec![1, 2, 3],
                "they belong together",
            )],
        ),
    );

    run_tidy(&tb).await;

    let listed = tb.store.collections().await.unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].0.name, "Home lab");
    assert_eq!(listed[0].1, 3, "the count follows the membership");
    let mut members = tb.store.collection_items(listed[0].0.id).await.unwrap();
    members.sort();
    let mut expected = vec![pump, brake, plumber];
    expected.sort();
    assert_eq!(members, expected);
    assert_eq!(
        tb.store.collections_of(pump).await.unwrap().len(),
        1,
        "the item reads its collection back"
    );
    let sent = morning_texts(&tb).await;
    assert_eq!(sent.len(), 1, "one trace message");
    assert!(sent[0].contains("1 grouped"), "{}", sent[0]);
    assert!(sent[0].contains("Home lab"), "{}", sent[0]);

    // Undoing the run removes the collection and its memberships; the items stay.
    let runs = tb.store.recent_runs(Some(RunKind::Tidy), 10).await.unwrap();
    tb.store
        .undo(UndoTarget::Run(runs[0].run), tb.clock.now())
        .await
        .unwrap();
    assert!(
        tb.store.collections().await.unwrap().is_empty(),
        "the collection is gone"
    );
    assert!(
        tb.store.item(pump).await.unwrap().is_some(),
        "the item stays"
    );
}

/// A new collection with fewer than three members is refused — one repair
/// attempt, then the night moves on.
#[tokio::test]
async fn a_new_collection_with_fewer_than_three_members_is_refused() {
    let tb = Testbed::new();
    seed_newer(&tb, ItemKind::Task, "Order the pump").await;
    seed_newer(&tb, ItemKind::Task, "Fix the brake light").await;

    refused_twice(
        &tb,
        tidy_reply_with(
            vec![],
            vec![],
            vec![],
            vec![collection(
                "Home lab",
                false,
                vec![1, 2],
                "they belong together",
            )],
        ),
    )
    .await;
}

/// An unknown number in a collection action gets one repair, and the valid
/// reply applies.
#[tokio::test]
async fn an_unknown_collection_number_gets_one_repair_and_the_valid_reply_applies() {
    let tb = Testbed::new();
    seed_newer(&tb, ItemKind::Task, "Order the pump").await;
    seed_newer(&tb, ItemKind::Task, "Fix the brake light").await;
    seed_newer(&tb, ItemKind::Task, "Call the plumber").await;
    tb.models.answer_json(
        Role::Tidy,
        tidy_reply_with(
            vec![],
            vec![],
            vec![],
            vec![collection(
                "Home lab",
                false,
                vec![1, 2, 9],
                "they belong together",
            )],
        ),
    );
    tb.models.answer_json(
        Role::Tidy,
        tidy_reply_with(
            vec![],
            vec![],
            vec![],
            vec![collection(
                "Home lab",
                false,
                vec![1, 2, 3],
                "they belong together",
            )],
        ),
    );

    run_tidy(&tb).await;

    let requests = tb.models.requests_for(Role::Tidy);
    assert_eq!(requests.len(), 2, "one repair attempt");
    assert!(requests[1].user.contains("Your reply was not valid"));
    let listed = tb.store.collections().await.unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].1, 3, "the repaired reply applied");
}

/// Adding to an existing collection applies; the trace counts the action
/// and names the collection.
#[tokio::test]
async fn adding_to_an_existing_collection_applies() {
    let tb = Testbed::new();
    let pump = seed_newer(&tb, ItemKind::Task, "Order the pump").await;
    seed_newer(&tb, ItemKind::Task, "Fix the brake light").await;
    seed_collection(&tb, "Home lab", &[pump]).await;

    tb.models.answer_json(
        Role::Tidy,
        tidy_reply_with(
            vec![],
            vec![],
            vec![],
            vec![collection("Home lab", true, vec![1], "it fits")],
        ),
    );

    run_tidy(&tb).await;

    let listed = tb.store.collections().await.unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].0.name, "Home lab");
    assert_eq!(listed[0].1, 2, "one member added to the existing one");
    let sent = morning_texts(&tb).await;
    assert_eq!(sent.len(), 1);
    assert!(sent[0].contains("1 grouped"), "{}", sent[0]);
    assert!(sent[0].contains("Home lab"), "{}", sent[0]);
}

/// A collection created on a Sensitive night keeps that level (sticky) and
/// never appears in a later Normal request — its name may carry private text.
#[tokio::test]
async fn a_collection_created_on_a_sensitive_night_stays_out_of_a_normal_request() {
    let tb = Testbed::new();
    // The Sensitive item pins the first request; the two Normal items are the new
    // collection's members. Shown newest first: brake #1, pump #2, server #3.
    tb.seed_item(ItemKind::Note, "Green server", Sensitivity::Sensitive)
        .await;
    seed_newer(&tb, ItemKind::Task, "Order the pump").await;
    seed_newer(&tb, ItemKind::Task, "Fix the brake light").await;
    tb.models.answer_json(
        Role::Tidy,
        tidy_reply_with(
            vec![],
            vec![],
            vec![],
            vec![collection("Secret lab", false, vec![1, 2, 3], "private")],
        ),
    );

    run_tidy(&tb).await;

    let listed = tb.store.collections().await.unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].0.name, "Secret lab");
    assert_eq!(
        listed[0].0.sensitivity,
        Sensitivity::Sensitive,
        "the collection starts at the request's level"
    );

    // A later Normal night: the collection is not shown to the model.
    tb.clock.advance(SignedDuration::from_hours(25));
    seed_newer(&tb, ItemKind::Task, "Call the plumber").await;
    tb.models.answer_json(Role::Tidy, no_changes());
    run_tidy(&tb).await;

    let requests = tb.models.requests_for(Role::Tidy);
    let night = requests.last().unwrap();
    assert_eq!(night.sensitivity, Sensitivity::Normal);
    assert!(
        !night.user.contains("Secret lab"),
        "the Sensitive collection name never reaches a Normal request"
    );
}

/// Adding members on a stricter (Sensitive) night raises the collection's
/// sticky sensitivity; it is never lowered again.
#[tokio::test]
async fn adding_to_a_normal_collection_on_a_sensitive_night_raises_it() {
    let tb = Testbed::new();
    let pump = seed_newer(&tb, ItemKind::Task, "Order the pump").await;
    let home = seed_collection(&tb, "Home lab", &[pump]).await;
    // The Sensitive item pins the next request (and is the only item added).
    tb.seed_item(ItemKind::Note, "Green server", Sensitivity::Sensitive)
        .await;
    tb.models.answer_json(
        Role::Tidy,
        tidy_reply_with(
            vec![],
            vec![],
            vec![],
            vec![collection("Home lab", true, vec![1], "it fits")],
        ),
    );

    run_tidy(&tb).await;

    let listed = tb.store.collections().await.unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].0.id, home);
    assert_eq!(
        listed[0].0.sensitivity,
        Sensitivity::Sensitive,
        "a stricter run raised the sticky level"
    );
    assert_eq!(listed[0].1, 2, "the Sensitive item joined");
}

/// A "new" collection whose name matches a shown one (in another case) is
/// refused — one repair attempt, then the night moves on.
#[tokio::test]
async fn a_new_name_matching_a_shown_collection_is_refused() {
    let tb = Testbed::new();
    let pump = seed_newer(&tb, ItemKind::Task, "Order the pump").await;
    seed_collection(&tb, "Home lab", &[pump]).await;
    seed_newer(&tb, ItemKind::Task, "Fix the brake light").await;
    seed_newer(&tb, ItemKind::Task, "Call the plumber").await;

    refused_twice(
        &tb,
        tidy_reply_with(
            vec![],
            vec![],
            vec![],
            vec![collection("home LAB", false, vec![1, 2, 3], "new grouping")],
        ),
    )
    .await;
}

/// A "new" collection whose name clashes with a hidden one (Sensitive, so
/// a Normal night never shows it) is skipped — with its adds — and the rest of the reply
/// still applies instead of the whole night failing at the unique index.
#[tokio::test]
async fn a_new_name_clashing_with_a_hidden_collection_is_skipped_and_the_rest_applies() {
    let tb = Testbed::new();
    // An earlier Sensitive night: a Sensitive collection, hidden from the Normal night
    // below (its member falls out of the 24-hour window after the clock jumps).
    let server = tb
        .seed_item(ItemKind::Note, "Green server", Sensitivity::Sensitive)
        .await;
    tb.store
        .apply(
            ChangeSet {
                run: RunKind::User,
                capture: None,
                ops: vec![
                    ChangeOp::CreateCollection {
                        name: "Секретная папка".into(),
                        sensitivity: Sensitivity::Sensitive,
                        reason: "test fixture".into(),
                    },
                    ChangeOp::AddToCollection {
                        collection: CollectionRef::New(0),
                        item: ItemRef::Existing(server),
                        sensitivity: Sensitivity::Sensitive,
                        reason: "test fixture".into(),
                    },
                ],
                role: None,
                model: None,
            },
            tb.clock.now(),
        )
        .await
        .unwrap();
    tb.clock.advance(SignedDuration::from_hours(25));
    seed_newer(&tb, ItemKind::Task, "Order the pump").await;
    seed_newer(&tb, ItemKind::Task, "Fix the brake light").await;
    seed_newer(&tb, ItemKind::Task, "Call the plumber").await;
    // Shown newest first: plumber #1, brake #2, pump #3. The reply proposes the hidden
    // name in another case, plus a refile that must still apply.
    tb.models.answer_json(
        Role::Tidy,
        tidy_reply_with(
            vec![refile(2, Some("note"), None, None, "it is only a note")],
            vec![],
            vec![],
            vec![collection(
                "секретная папка",
                false,
                vec![1, 2, 3],
                "new grouping",
            )],
        ),
    );

    run_tidy(&tb).await;

    let listed = tb.store.collections().await.unwrap();
    assert_eq!(listed.len(), 1, "no second collection was created");
    assert_eq!(listed[0].0.name, "Секретная папка");
    assert_eq!(
        tb.item_titled("Fix the brake light").await.kind,
        ItemKind::Note,
        "the refile applied"
    );
    let sent = morning_texts(&tb).await;
    assert_eq!(sent.len(), 1);
    assert!(sent[0].contains("1 refiled"), "{}", sent[0]);
    assert!(!sent[0].contains("grouped"), "{}", sent[0]);
}

/// `existing: true` with a name no shown collection has is a validation
/// error — one repair attempt (which may fix the flag or the name), then the night moves
/// on; nothing is applied.
#[tokio::test]
async fn an_existing_flag_on_an_unknown_name_is_refused_twice() {
    let tb = Testbed::new();
    seed_newer(&tb, ItemKind::Task, "Order the pump").await;
    seed_newer(&tb, ItemKind::Task, "Fix the brake light").await;
    seed_newer(&tb, ItemKind::Task, "Call the plumber").await;

    refused_twice(
        &tb,
        tidy_reply_with(
            vec![],
            vec![],
            vec![],
            vec![collection("Home lab", true, vec![1, 2, 3], "it fits")],
        ),
    )
    .await;
}

/// A removed duplicate listed in a collection of the same reply is
/// refused — the decision is to refuse (not skip), so the repair attempt can drop the
/// clash instead of silently losing one of the two actions.
#[tokio::test]
async fn a_removed_duplicate_listed_in_a_collection_is_refused() {
    let tb = Testbed::new();
    // Shown newest first: plumber #1, brake #2, pump #3.
    seed_newer(&tb, ItemKind::Task, "Order the pump").await;
    seed_newer(&tb, ItemKind::Task, "Fix the brake light").await;
    seed_newer(&tb, ItemKind::Task, "Call the plumber").await;

    refused_twice(
        &tb,
        tidy_reply_with(
            vec![],
            vec![],
            vec![duplicates(1, vec![2], "the same errand")],
            vec![collection("Home lab", false, vec![1, 2], "grouping them")],
        ),
    )
    .await;
}

/// Tidy never flips its own change within 7 days. Night 1 refiles a
/// note as an intention; a day later the model proposes the flip back — refused, the
/// item stays an intention and no second run is made.
#[tokio::test]
async fn tidy_never_flips_its_own_change_within_seven_days() {
    let tb = Testbed::new();
    seed_newer(&tb, ItemKind::Note, "Deal note").await;
    // Night 1: the note is refiled as an intention.
    tb.models.answer_json(
        Role::Tidy,
        tidy_reply(
            vec![refile(1, Some("intention"), None, None, "it is a want")],
            vec![],
            vec![],
        ),
    );
    run_tidy(&tb).await;
    let deal = tb.item_titled("Deal note").await;
    assert_eq!(deal.kind, ItemKind::Intention, "night 1 refiled it");

    // A day later: the model proposes the flip back — refused.
    tb.clock.advance(SignedDuration::from_hours(23));
    tb.models.answer_json(
        Role::Tidy,
        tidy_reply(
            vec![refile(1, Some("note"), None, None, "back to a note")],
            vec![],
            vec![],
        ),
    );
    run_tidy(&tb).await;

    let deal = tb.item_titled("Deal note").await;
    assert_eq!(
        deal.kind,
        ItemKind::Intention,
        "the flip back was refused: the item stands as an intention"
    );
    let runs = tb.store.recent_runs(Some(RunKind::Tidy), 10).await.unwrap();
    assert_eq!(runs.len(), 1, "only night 1's run stands");
    // Both nights' replies were valid (one request each, no repair): the flip was
    // refused by the guard, not by an unknown number.
    assert_eq!(
        tb.models.requests_for(Role::Tidy).len(),
        2,
        "one valid request per night"
    );
}

/// Past the 7-day window the flip is allowed — the guard is a safety
/// net, not a permanent lock. The item is touched (a user run) so it is back in the
/// 24-hour window; night 1's tidy run is now older than the window.
#[tokio::test]
async fn past_seven_days_a_refile_may_change_its_mind() {
    let tb = Testbed::new();
    let deal = seed_newer(&tb, ItemKind::Note, "Deal note").await;
    tb.models.answer_json(
        Role::Tidy,
        tidy_reply(
            vec![refile(1, Some("intention"), None, None, "it is a want")],
            vec![],
            vec![],
        ),
    );
    run_tidy(&tb).await;
    // Eight days on, a user touch brings the item back into tidy's 24-hour window.
    tb.clock.advance(SignedDuration::from_hours(24 * 8));
    tb.set_status(deal, ItemStatus::Open).await;
    // Night 2: the flip back is now allowed — night 1's run is older than the window.
    tb.models.answer_json(
        Role::Tidy,
        tidy_reply(
            vec![refile(1, Some("note"), None, None, "back to a note")],
            vec![],
            vec![],
        ),
    );
    run_tidy(&tb).await;

    let deal = tb.item_titled("Deal note").await;
    assert_eq!(
        deal.kind,
        ItemKind::Note,
        "past the window the flip is allowed"
    );
    let runs = tb.store.recent_runs(Some(RunKind::Tidy), 10).await.unwrap();
    assert_eq!(runs.len(), 2, "both nights' runs stand");
}

/// The flip-flop guard compares a field only when the new refile sets
/// it. Night 1 sets a project on a project-less note; night 2 changes only its kind —
/// the guard must not read the untouched project as a false flip and refuse it.
#[tokio::test]
async fn a_kind_only_refile_after_a_project_refile_is_applied() {
    let tb = Testbed::new();
    // Seeded oldest first; shown newest first: the note stays #1 on both nights, the
    // project #2 (the note's refile on night 1 only makes it newer).
    seed_newer(&tb, ItemKind::Project, "The car").await;
    seed_newer(&tb, ItemKind::Note, "Deal note").await;
    // Night 1: set a project on the project-less note.
    tb.models.answer_json(
        Role::Tidy,
        tidy_reply(
            vec![refile(1, None, Some(2), None, "it belongs to the car")],
            vec![],
            vec![],
        ),
    );
    run_tidy(&tb).await;
    assert!(
        tb.item_titled("Deal note").await.project.is_some(),
        "night 1 set the project"
    );

    // A day later, night 2: change only the kind — the project is untouched.
    tb.clock.advance(SignedDuration::from_hours(23));
    tb.models.answer_json(
        Role::Tidy,
        tidy_reply(
            vec![refile(1, Some("task"), None, None, "it is a task")],
            vec![],
            vec![],
        ),
    );
    run_tidy(&tb).await;

    let deal = tb.item_titled("Deal note").await;
    assert_eq!(
        deal.kind,
        ItemKind::Task,
        "the kind-only refile was applied, not refused as a false flip"
    );
    assert!(deal.project.is_some(), "the project from night 1 stands");
    let runs = tb.store.recent_runs(Some(RunKind::Tidy), 10).await.unwrap();
    assert_eq!(runs.len(), 2, "both nights' runs were applied");
}

/// Two items that differ by a number are not duplicates — the merge is
/// refused in code, both items stay.
#[tokio::test]
async fn a_duplicate_merge_is_refused_when_the_numbers_differ() {
    let tb = Testbed::new();
    // Seeded oldest first, so "Buy 3 sensors" (#1, newest) is the keeper and
    // "Buy 2 sensors" (#2) the removed.
    seed_newer(&tb, ItemKind::Task, "Buy 2 sensors").await;
    seed_newer(&tb, ItemKind::Task, "Buy 3 sensors").await;
    tb.models.answer_json(
        Role::Tidy,
        tidy_reply(
            vec![],
            vec![],
            vec![duplicates(1, vec![2], "both are sensor buys")],
        ),
    );

    run_tidy(&tb).await;

    assert_ne!(
        tb.item_titled("Buy 2 sensors").await.status,
        ItemStatus::Removed,
        "the 2-sensor item was not merged into the 3-sensor one"
    );
    assert_ne!(
        tb.item_titled("Buy 3 sensors").await.status,
        ItemStatus::Removed,
        "the keeper stands"
    );
    let runs = tb.store.recent_runs(Some(RunKind::Tidy), 10).await.unwrap();
    assert!(runs.is_empty(), "no tidy run was applied");
}

/// Negation is the model's judgement, not the code's (the user rule: no hard-coded
/// word lists). The code keeps only the language-neutral digit check, so
/// a negation difference alone does not block a merge the model proposed — the tidy
/// prompt tells the model not to propose it, and any merge that lands is logged and
/// undoable.
#[tokio::test]
async fn a_negation_difference_alone_does_not_block_a_merge() {
    let tb = Testbed::new();
    seed_newer(&tb, ItemKind::Task, "Buy the sensor").await;
    seed_newer(&tb, ItemKind::Task, "Don't buy the sensor").await;
    tb.models.answer_json(
        Role::Tidy,
        tidy_reply(
            vec![],
            vec![],
            vec![duplicates(1, vec![2], "both are about the sensor")],
        ),
    );

    run_tidy(&tb).await;

    // Seeded oldest first: "Buy the sensor" is the older (#2, removed), "Don't buy the
    // sensor" the newer (#1, kept). Neither title carries a digit, so the digit check
    // passes and the model's merge stands.
    assert_eq!(
        tb.item_titled("Buy the sensor").await.status,
        ItemStatus::Removed,
        "the code checks digits only, so the model's merge stands"
    );
    assert_eq!(
        tb.item_titled("Don't buy the sensor").await.status,
        ItemStatus::Open,
        "the keeper stands"
    );
    let runs = tb.store.recent_runs(Some(RunKind::Tidy), 10).await.unwrap();
    assert_eq!(runs.len(), 1, "the merge applied");
}

/// The code's digit check is not over-strict — two items that
/// agree on their numbers still merge.
#[tokio::test]
async fn a_duplicate_merge_stands_when_the_numbers_agree() {
    let tb = Testbed::new();
    seed_newer(&tb, ItemKind::Task, "Order 2 pumps").await;
    seed_newer(&tb, ItemKind::Task, "Get 2 pumps").await;
    tb.models.answer_json(
        Role::Tidy,
        tidy_reply(
            vec![],
            vec![],
            vec![duplicates(1, vec![2], "the same pump order twice")],
        ),
    );

    run_tidy(&tb).await;

    assert_eq!(
        tb.item_titled("Order 2 pumps").await.status,
        ItemStatus::Removed,
        "the true duplicate was merged"
    );
    assert_eq!(
        tb.item_titled("Get 2 pumps").await.status,
        ItemStatus::Open,
        "the keeper stands"
    );
    let runs = tb.store.recent_runs(Some(RunKind::Tidy), 10).await.unwrap();
    assert_eq!(runs.len(), 1, "the merge applied");
}

/// One differing member drops only that member, not the whole group.
/// "Get 3 pumps" differs from the keeper "Get 2 pumps" by a number, so it stays live;
/// the agreeing "Order 2 pumps" still merges into the keeper, and the drop is noted in
/// the trace message — not only in the log.
#[tokio::test]
async fn one_differing_duplicate_member_drops_only_itself() {
    let tb = Testbed::new();
    // Seeded oldest first; the shown list is newest first, so:
    // #1 "Get 2 pumps" (keeper), #2 "Get 3 pumps" (differs), #3 "Order 2 pumps" (agrees).
    seed_newer(&tb, ItemKind::Task, "Order 2 pumps").await;
    seed_newer(&tb, ItemKind::Task, "Get 3 pumps").await;
    seed_newer(&tb, ItemKind::Task, "Get 2 pumps").await;
    tb.models.answer_json(
        Role::Tidy,
        tidy_reply(
            vec![],
            vec![],
            vec![duplicates(1, vec![2, 3], "the same pump order twice")],
        ),
    );

    run_tidy(&tb).await;

    assert_eq!(
        tb.item_titled("Get 3 pumps").await.status,
        ItemStatus::Open,
        "the differing member was dropped on its own, not merged"
    );
    assert_eq!(
        tb.item_titled("Order 2 pumps").await.status,
        ItemStatus::Removed,
        "the agreeing member still merged"
    );
    assert_eq!(
        tb.item_titled("Get 2 pumps").await.status,
        ItemStatus::Open,
        "the keeper stands"
    );
    let sent = morning_sent(&tb).await;
    assert_eq!(sent.len(), 1, "one trace message: {sent:?}");
    assert!(
        sent[0].text.contains("kept \"Get 3 pumps\" apart"),
        "the drop is noted in the trace, not only the log: {}",
        sent[0].text
    );
    let runs = tb.store.recent_runs(Some(RunKind::Tidy), 10).await.unwrap();
    assert_eq!(runs.len(), 1, "the agreeing merge applied");
}

/// The tidy prompt says so — items differing by a number, a named
/// thing, a negation or a condition are never merged.
#[test]
fn the_tidy_prompt_keeps_real_differences_apart() {
    let prompt = render(&TidyPrompt {
        items: vec!["[1] task \"Buy 2 sensors\"".to_string()],
        topics: Vec::new(),
        collections: Vec::new(),
        suspects: Vec::new(),
    });
    assert!(
        prompt.contains("differ by a number, a named thing, a negation or a condition"),
        "the difference rule is in the prompt: {prompt}"
    );
    assert!(
        prompt.contains("are never merged"),
        "differences are never merged: {prompt}"
    );
}

/// Seeds a task filed in `project` and moves the clock on.
async fn seed_in_project(tb: &Testbed, project: ItemId, title: &str) -> ItemId {
    let mut draft = ItemDraft::new(ItemKind::Task, title);
    draft.project = Some(ItemRef::Existing(project));
    seed_draft_newer(tb, draft).await
}

/// A new "Home Furnishing" collection of items that already sit in the
/// "Home Furnishing" project is refused, and nothing is applied.
#[tokio::test]
async fn a_new_collection_named_after_a_project_is_refused() {
    let tb = Testbed::new();
    let project = seed_newer(&tb, ItemKind::Project, "Home Furnishing").await;
    seed_in_project(&tb, project, "Buy a sofa").await;
    seed_in_project(&tb, project, "Buy a lamp").await;
    seed_in_project(&tb, project, "Buy a shelf").await;
    tb.models.answer_json(
        Role::Tidy,
        tidy_reply_with(
            vec![],
            vec![],
            vec![],
            vec![collection("Home Furnishing", false, vec![1, 2, 3], "theme")],
        ),
    );

    run_tidy(&tb).await;

    assert!(tb.store.collections().await.unwrap().is_empty());
    assert!(morning_texts(&tb).await.is_empty(), "nothing was applied");
}

/// A collection whose members all sit in one project is a copy of it, whatever its name.
#[tokio::test]
async fn a_collection_of_one_projects_items_is_refused() {
    let tb = Testbed::new();
    let project = seed_newer(&tb, ItemKind::Project, "Home Furnishing").await;
    seed_in_project(&tb, project, "Buy a sofa").await;
    seed_in_project(&tb, project, "Buy a lamp").await;
    seed_in_project(&tb, project, "Buy a shelf").await;
    tb.models.answer_json(
        Role::Tidy,
        tidy_reply_with(
            vec![],
            vec![],
            vec![],
            vec![collection("Living room", false, vec![1, 2, 3], "theme")],
        ),
    );

    run_tidy(&tb).await;

    assert!(tb.store.collections().await.unwrap().is_empty());
}

/// Adding the project item itself plus its two items to a new collection named like the
/// project is refused.
#[tokio::test]
async fn a_collection_holding_the_project_item_and_its_items_is_refused() {
    let tb = Testbed::new();
    let project = seed_newer(&tb, ItemKind::Project, "kavl.zz").await;
    seed_in_project(&tb, project, "Check the site").await;
    seed_in_project(&tb, project, "Renew the domain").await;
    // Shown newest first: renew #1, check #2, the project #3.
    tb.models.answer_json(
        Role::Tidy,
        tidy_reply_with(
            vec![],
            vec![],
            vec![],
            vec![collection("kavl.zz", false, vec![1, 2, 3], "same site")],
        ),
    );

    run_tidy(&tb).await;

    assert!(tb.store.collections().await.unwrap().is_empty());
}

/// Adding to an existing collection named like a project is refused too (the name rule).
#[tokio::test]
async fn adding_to_an_existing_collection_named_after_a_project_is_refused() {
    let tb = Testbed::new();
    let project = seed_newer(&tb, ItemKind::Project, "Home Furnishing").await;
    let first = seed_newer(&tb, ItemKind::Task, "Buy a sofa").await;
    seed_collection(&tb, "Home Furnishing", &[first]).await;
    seed_in_project(&tb, project, "Buy a lamp").await;
    tb.models.answer_json(
        Role::Tidy,
        tidy_reply_with(
            vec![],
            vec![],
            vec![],
            vec![collection("Home Furnishing", true, vec![1], "theme")],
        ),
    );

    run_tidy(&tb).await;

    let listed = tb.store.collections().await.unwrap();
    assert_eq!(listed[0].1, 1, "no member was added");
}

/// Items from two projects plus a loose one make a real collection: applied as before.
#[tokio::test]
async fn a_collection_across_projects_applies() {
    let tb = Testbed::new();
    let home = seed_newer(&tb, ItemKind::Project, "Home").await;
    let car = seed_newer(&tb, ItemKind::Project, "Car").await;
    seed_in_project(&tb, home, "Buy a drill").await;
    seed_in_project(&tb, car, "Buy a wrench").await;
    seed_newer(&tb, ItemKind::Task, "Buy a hammer").await;
    // Shown newest first: hammer #1, wrench #2, drill #3.
    tb.models.answer_json(
        Role::Tidy,
        tidy_reply_with(
            vec![],
            vec![],
            vec![],
            vec![collection("Tools to buy", false, vec![1, 2, 3], "theme")],
        ),
    );

    run_tidy(&tb).await;

    let listed = tb.store.collections().await.unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].1, 3);
}

/// A refused copy leaves a detail line in the note of a night that did apply something,
/// and does not count as a grouping.
#[tokio::test]
async fn a_refused_copy_is_reported_but_not_counted() {
    let tb = Testbed::new();
    let project = seed_newer(&tb, ItemKind::Project, "Home Furnishing").await;
    seed_in_project(&tb, project, "Buy a sofa").await;
    seed_in_project(&tb, project, "Buy a lamp").await;
    seed_newer(&tb, ItemKind::Note, "Car noise").await;
    // Shown newest first: the note #1, lamp #2, sofa #3, the project #4.
    tb.models.answer_json(
        Role::Tidy,
        tidy_reply_with(
            vec![refile(1, Some("task"), None, None, "it is a step")],
            vec![],
            vec![],
            vec![collection("Home Furnishing", false, vec![2, 3, 4], "theme")],
        ),
    );

    run_tidy(&tb).await;

    let sent = morning_texts(&tb).await;
    assert_eq!(sent.len(), 1);
    assert!(
        sent[0].contains("skipped a collection that copies the project Home Furnishing"),
        "{}",
        sent[0]
    );
    assert!(!sent[0].contains("grouped"), "{}", sent[0]);
}

/// A collection with no live member is not listed to the model, so it is not refilled;
/// one with a member still is.
#[tokio::test]
async fn an_empty_collection_stays_out_of_the_prompt() {
    let tb = Testbed::new();
    let pump = seed_newer(&tb, ItemKind::Task, "Order the pump").await;
    seed_collection(&tb, "Emptied lab", &[]).await;
    seed_collection(&tb, "Full lab", &[pump]).await;
    tb.models.answer_json(Role::Tidy, no_changes());

    run_tidy(&tb).await;

    let requests = tb.models.requests_for(Role::Tidy);
    let night = requests.last().unwrap();
    assert!(
        !night.user.contains("Emptied lab"),
        "an empty collection is not shown"
    );
    assert!(night.user.contains("Full lab"), "a filled one is");
}

/// One item of project A added to an existing collection that spans projects A and B
/// is a real grouping, not a copy: it applies.
#[tokio::test]
async fn adding_to_a_collection_that_spans_projects_applies() {
    let tb = Testbed::new();
    let a = seed_newer(&tb, ItemKind::Project, "Alpha").await;
    let b = seed_newer(&tb, ItemKind::Project, "Beta").await;
    let a1 = seed_in_project(&tb, a, "Alpha one").await;
    let b1 = seed_in_project(&tb, b, "Beta one").await;
    seed_collection(&tb, "Mixed", &[a1, b1]).await;
    seed_in_project(&tb, a, "Alpha two").await;
    tb.models.answer_json(
        Role::Tidy,
        tidy_reply_with(
            vec![],
            vec![],
            vec![],
            vec![collection("Mixed", true, vec![1], "fits")],
        ),
    );

    run_tidy(&tb).await;

    let listed = tb.store.collections().await.unwrap();
    assert_eq!(listed[0].1, 3, "the item was added");
}

/// An existing collection whose members are all in project A stays a copy: another A
/// item is refused.
#[tokio::test]
async fn adding_to_a_one_project_collection_is_refused() {
    let tb = Testbed::new();
    let a = seed_newer(&tb, ItemKind::Project, "Alpha").await;
    let a1 = seed_in_project(&tb, a, "Alpha one").await;
    let a2 = seed_in_project(&tb, a, "Alpha two").await;
    seed_collection(&tb, "Stuff", &[a1, a2]).await;
    seed_in_project(&tb, a, "Alpha three").await;
    tb.models.answer_json(
        Role::Tidy,
        tidy_reply_with(
            vec![],
            vec![],
            vec![],
            vec![collection("Stuff", true, vec![1], "fits")],
        ),
    );

    run_tidy(&tb).await;

    let listed = tb.store.collections().await.unwrap();
    assert_eq!(listed[0].1, 2, "nothing was added");
}
