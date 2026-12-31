//! `edit_item` against the in-memory store: the user's hand edit of one item is one
//! logged, undoable user run — the fields saved, the vault and embed queued, a met wait
//! riding the same run, a `Confirmed` item still editable, CRLF bodies stored as LF,
//! blank optional fields cleared — and the refusals: a stale base is a conflict, an
//! edit equal to the stored values changes nothing, removed and unknown items are
//! refused, and every field rule holds.

// Test code fails loudly on broken preconditions; R6's ban on unwrap/expect/panic is for
// library code (same reason as the testkit's crate-level allow).
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use common::Testbed;
use jiff::SignedDuration;
use jiff::civil::{Date, Time};
use letopis_core::change::{
    ChangeOp, ChangeSet, ItemDraft, ItemPatch, ItemRef, Relation, RunKind, UndoTarget,
};
use letopis_core::ids::ItemId;
use letopis_core::item::{Item, ItemKind, ItemStatus, Provenance, Sensitivity, Topic};
use letopis_core::job::JobKind;
use letopis_core::ports::{ChangeLogRead, Clock, ItemRead, JobQueue, KnowledgeWrite};
use letopis_engine::item_edit::{EditOutcome, ItemEdit, MAX_BODY_CHARS, edit_item, parse_topics};
use letopis_engine::undo::Undoer;
use letopis_testkit::{Hook, HookedStore};
use std::sync::Arc;

/// The number of runs in the store.
async fn run_count(tb: &Testbed) -> usize {
    tb.store.recent_runs(None, 1000).await.unwrap().len()
}

/// The item as the store holds it.
async fn load(tb: &Testbed, id: ItemId) -> Item {
    tb.store.item(id).await.unwrap().expect("the item exists")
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

/// The fields the user changed save as one user run — the stored item
/// has the new values, the provenance is `Confirmed`, `updated_at` advanced.
#[tokio::test]
async fn saves_fields_as_one_user_run() {
    let tb = Testbed::new();
    let id = tb.seed(ItemKind::Task, "Build the NAS").await;
    let base = load(&tb, id).await.updated_at;
    tb.clock.advance(SignedDuration::from_hours(1));
    let before = run_count(&tb).await;
    let edit = ItemEdit {
        title: Some("Build the NAS server".to_string()),
        body: Some("With the 4TB disks.".to_string()),
        status: Some(ItemStatus::Done),
        due: Some(Some("2026-12-25".parse::<Date>().unwrap())),
        topics: Some(vec![Topic::parse("home-lab").unwrap()]),
        ..ItemEdit::default()
    };
    let outcome = edit_item(&tb.deps(), id, base, edit).await.unwrap();
    let EditOutcome::Saved { run, lines } = outcome else {
        panic!("the edit saved: {outcome:?}");
    };
    assert_eq!(lines.len(), 1, "one plain-words line for the one op");
    let runs = tb.store.recent_runs(None, 10).await.unwrap();
    assert_eq!(runs.len(), before + 1, "exactly one more run");
    assert_eq!(runs[0].kind, RunKind::User);
    assert_eq!(run.run, runs[0].run);
    assert_eq!(run.changes.len(), 1, "one change row for the one op");
    let stored = load(&tb, id).await;
    assert_eq!(stored.title, "Build the NAS server");
    assert_eq!(stored.body, "With the 4TB disks.");
    assert_eq!(stored.status, ItemStatus::Done);
    assert_eq!(stored.due, Some("2026-12-25".parse::<Date>().unwrap()));
    assert_eq!(stored.topics, vec![Topic::parse("home-lab").unwrap()]);
    assert_eq!(stored.provenance, Provenance::Confirmed);
    assert!(stored.updated_at > base, "updated_at advanced");
}

/// The edit is undoable: one `/undo` of the run restores every field of the seeded item
/// (the store sets `updated_at` to the undo time, the only bookkeeping it keeps).
#[tokio::test]
async fn undo_restores_every_field() {
    let tb = Testbed::new();
    let mut draft = ItemDraft::new(ItemKind::Task, "Build the NAS");
    draft.body = "Original body".to_string();
    draft.due = Some("2026-12-20".parse::<Date>().unwrap());
    draft.waiting_on = Some("money".to_string());
    draft.topics = vec![Topic::parse("home-lab").unwrap()];
    let id = tb.seed_draft(draft).await;
    let seeded = load(&tb, id).await;
    let base = seeded.updated_at;
    let edit = ItemEdit {
        title: Some("Renamed".to_string()),
        body: Some("New body".to_string()),
        status: Some(ItemStatus::Done),
        due: Some(Some("2026-12-25".parse::<Date>().unwrap())),
        waiting_on: Some(None),
        topics: Some(vec![]),
        ..ItemEdit::default()
    };
    let outcome = edit_item(&tb.deps(), id, base, edit).await.unwrap();
    let EditOutcome::Saved { run, .. } = outcome else {
        panic!("the edit saved: {outcome:?}");
    };
    Undoer::new(tb.deps())
        .apply(UndoTarget::Run(run.run))
        .await
        .unwrap();
    let mut restored = load(&tb, id).await;
    restored.updated_at = seeded.updated_at;
    assert_eq!(restored, seeded, "undo restored every field");
}

/// The save queues the vault export (key `vault:now`) and the embed job, one each.
#[tokio::test]
async fn queues_the_vault_export_and_the_embed() {
    let tb = Testbed::new();
    let id = tb.seed(ItemKind::Note, "Old note").await;
    let base = load(&tb, id).await.updated_at;
    let edit = ItemEdit {
        title: Some("Old note, renamed".to_string()),
        ..ItemEdit::default()
    };
    let outcome = edit_item(&tb.deps(), id, base, edit).await.unwrap();
    assert!(matches!(outcome, EditOutcome::Saved { .. }), "{outcome:?}");
    assert!(
        tb.store.seen("vault:now").await.unwrap(),
        "vault job queued"
    );
    assert!(tb.store.seen("embed").await.unwrap(), "embed job queued");
    assert_eq!(queued_count(&tb, JobKind::export_vault()).await, 1);
    assert_eq!(queued_count(&tb, JobKind::embed()).await, 1);
}

/// Closing a task meets the wait of every live item waiting for it, in the same run
/// (the shared `waits::record_met` helper).
#[tokio::test]
async fn closing_a_task_meets_a_wait() {
    let tb = Testbed::new();
    let closed = tb.seed(ItemKind::Task, "Finish the move").await;
    let mut draft = ItemDraft::new(ItemKind::Task, "Monitor the server");
    draft.waiting_on = Some("Finish the move".to_string());
    let waiting = tb.seed_draft(draft).await;
    let link = ChangeSet {
        run: RunKind::User,
        capture: None,
        ops: vec![ChangeOp::Link {
            from: ItemRef::Existing(waiting),
            to: ItemRef::Existing(closed),
            relation: Relation::WaitsFor,
            reason: "the task waits for the move".to_string(),
        }],
        role: None,
        model: None,
    };
    tb.store.apply(link, tb.clock.now()).await.unwrap();
    let base = load(&tb, closed).await.updated_at;
    let edit = ItemEdit {
        status: Some(ItemStatus::Done),
        ..ItemEdit::default()
    };
    let outcome = edit_item(&tb.deps(), closed, base, edit).await.unwrap();
    let EditOutcome::Saved { run, .. } = outcome else {
        panic!("the edit saved: {outcome:?}");
    };
    assert_eq!(
        run.changes.len(),
        2,
        "the close and the met record ride the same run"
    );
    assert_eq!(
        load(&tb, waiting).await.waiting_on,
        None,
        "the met record cleared the condition"
    );
}

/// A `Confirmed` item stays editable by the user: the model runs refuse it
/// (`refuse_confirmed`), a user run does not.
#[tokio::test]
async fn a_confirmed_item_stays_editable_by_the_owner() {
    let tb = Testbed::new();
    let mut draft = ItemDraft::new(ItemKind::Note, "Confirmed note");
    draft.provenance = Provenance::Confirmed;
    let id = tb.seed_draft(draft).await;
    let base = load(&tb, id).await.updated_at;
    let edit = ItemEdit {
        title: Some("Confirmed note, fixed".to_string()),
        ..ItemEdit::default()
    };
    let outcome = edit_item(&tb.deps(), id, base, edit).await.unwrap();
    assert!(matches!(outcome, EditOutcome::Saved { .. }), "{outcome:?}");
    let stored = load(&tb, id).await;
    assert_eq!(stored.title, "Confirmed note, fixed");
    assert_eq!(stored.provenance, Provenance::Confirmed);
    assert_eq!(
        tb.store.recent_runs(None, 1).await.unwrap()[0].kind,
        RunKind::User
    );
}

/// Browsers send CRLF: the body the editor sent is stored with LF line endings.
#[tokio::test]
async fn crlf_in_the_body_is_stored_as_lf() {
    let tb = Testbed::new();
    let id = tb
        .seed_with_body(ItemKind::Note, "Notes", "one\r\ntwo\rthree")
        .await;
    let base = load(&tb, id).await.updated_at;
    let edit = ItemEdit {
        body: Some("one\r\ntwo\rthree".to_string()),
        ..ItemEdit::default()
    };
    let outcome = edit_item(&tb.deps(), id, base, edit).await.unwrap();
    assert!(matches!(outcome, EditOutcome::Saved { .. }), "{outcome:?}");
    assert_eq!(load(&tb, id).await.body, "one\ntwo\nthree");
}

/// Optional text fields are trimmed; a blank one clears the field.
#[tokio::test]
async fn optional_text_fields_clear_when_blank() {
    let tb = Testbed::new();
    let mut draft = ItemDraft::new(ItemKind::Task, "Buy a desk");
    draft.waiting_on = Some("money".to_string());
    draft.url = Some("https://example.com/desk".to_string());
    let id = tb.seed_draft(draft).await;
    let base = load(&tb, id).await.updated_at;
    let edit = ItemEdit {
        waiting_on: Some(Some("  ".to_string())),
        url: Some(Some("   ".to_string())),
        ..ItemEdit::default()
    };
    let outcome = edit_item(&tb.deps(), id, base, edit).await.unwrap();
    assert!(matches!(outcome, EditOutcome::Saved { .. }), "{outcome:?}");
    let stored = load(&tb, id).await;
    assert_eq!(stored.waiting_on, None, "the blank condition cleared");
    assert_eq!(stored.url, None, "the blank link cleared");
}

/// A base the item has moved past is a conflict — the outcome holds the
/// stored item as it is now, and nothing is written, queued or logged.
#[tokio::test]
async fn a_stale_base_returns_conflict_and_writes_nothing() {
    let tb = Testbed::new();
    let id = tb.seed(ItemKind::Note, "Old note").await;
    let base = load(&tb, id).await.updated_at;
    tb.clock.advance(SignedDuration::from_secs(300));
    let theirs = ChangeSet {
        run: RunKind::User,
        capture: None,
        ops: vec![ChangeOp::Update {
            id,
            patch: ItemPatch {
                title: Some("Someone else's title".to_string()),
                ..ItemPatch::default()
            },
            reason: "theirs".to_string(),
        }],
        role: None,
        model: None,
    };
    tb.store.apply(theirs, tb.clock.now()).await.unwrap();
    let before = run_count(&tb).await;
    let edit = ItemEdit {
        title: Some("Mine".to_string()),
        ..ItemEdit::default()
    };
    let outcome = edit_item(&tb.deps(), id, base, edit).await.unwrap();
    let EditOutcome::Conflict(stored) = outcome else {
        panic!("the stale base conflicted: {outcome:?}");
    };
    assert_eq!(
        stored.title, "Someone else's title",
        "the conflict holds the newer item"
    );
    assert_eq!(
        load(&tb, id).await.title,
        "Someone else's title",
        "nothing changed"
    );
    assert_eq!(run_count(&tb).await, before, "no new run");
    assert!(
        !tb.store.seen("vault:now").await.unwrap(),
        "no vault job queued"
    );
}

/// An edit equal to the stored values changes nothing — no run, no jobs.
#[tokio::test]
async fn an_edit_equal_to_the_stored_values_is_unchanged() {
    let tb = Testbed::new();
    let mut draft = ItemDraft::new(ItemKind::Task, "Build the NAS");
    draft.body = "The body".to_string();
    draft.due = Some("2026-12-25".parse::<Date>().unwrap());
    draft.topics = vec![Topic::parse("home-lab").unwrap()];
    let id = tb.seed_draft(draft).await;
    let base = load(&tb, id).await.updated_at;
    let item = load(&tb, id).await;
    let edit = ItemEdit {
        title: Some(item.title.clone()),
        body: Some(item.body.clone()),
        status: Some(item.status),
        due: Some(item.due),
        due_time: Some(item.due_time),
        waiting_on: Some(item.waiting_on.clone()),
        url: Some(item.url.clone()),
        price: Some(item.price.clone()),
        topics: Some(item.topics.clone()),
        sensitivity: Some(item.sensitivity),
    };
    let outcome = edit_item(&tb.deps(), id, base, edit).await.unwrap();
    assert_eq!(outcome, EditOutcome::Unchanged);
    assert_eq!(run_count(&tb).await, 1, "no new run");
    assert!(!tb.store.seen("vault:now").await.unwrap());
    assert!(!tb.store.seen("embed").await.unwrap());
}

/// A removed item cannot be edited.
#[tokio::test]
async fn a_removed_item_cannot_be_edited() {
    let tb = Testbed::new();
    let id = tb.seed(ItemKind::Note, "Old note").await;
    tb.set_status(id, ItemStatus::Removed).await;
    let base = load(&tb, id).await.updated_at;
    let before = run_count(&tb).await;
    let err = edit_item(&tb.deps(), id, base, ItemEdit::default())
        .await
        .unwrap_err();
    assert!(err.to_string().contains("that item is removed"), "{err}");
    assert_eq!(run_count(&tb).await, before, "no new run");
}

/// An id the store does not know is invalid.
#[tokio::test]
async fn an_unknown_id_is_invalid() {
    let tb = Testbed::new();
    let err = edit_item(
        &tb.deps(),
        ItemId::new(),
        tb.clock.now(),
        ItemEdit::default(),
    )
    .await
    .unwrap_err();
    assert!(err.to_string().contains("no item"), "{err}");
}

/// A status the kind refuses is invalid and writes nothing.
#[tokio::test]
async fn a_status_the_kind_refuses_is_invalid_and_writes_nothing() {
    let tb = Testbed::new();
    let id = tb.seed(ItemKind::Note, "Old note").await;
    let base = load(&tb, id).await.updated_at;
    let before = run_count(&tb).await;
    let edit = ItemEdit {
        status: Some(ItemStatus::Happened),
        ..ItemEdit::default()
    };
    let err = edit_item(&tb.deps(), id, base, edit).await.unwrap_err();
    assert!(err.to_string().contains("note can't be happened"), "{err}");
    assert_eq!(run_count(&tb).await, before, "no new run");
    assert!(!tb.store.seen("vault:now").await.unwrap());
}

/// A blank title is invalid.
#[tokio::test]
async fn a_blank_title_is_invalid() {
    let tb = Testbed::new();
    let id = tb.seed(ItemKind::Note, "Old note").await;
    let base = load(&tb, id).await.updated_at;
    let edit = ItemEdit {
        title: Some("   ".to_string()),
        ..ItemEdit::default()
    };
    let err = edit_item(&tb.deps(), id, base, edit).await.unwrap_err();
    assert!(err.to_string().contains("is empty"), "{err}");
    assert_eq!(run_count(&tb).await, 1, "no new run");
}

/// A title over [`MAX_TITLE_CHARS`] is invalid.
#[tokio::test]
async fn a_title_over_120_is_invalid() {
    let tb = Testbed::new();
    let id = tb.seed(ItemKind::Note, "Old note").await;
    let base = load(&tb, id).await.updated_at;
    let edit = ItemEdit {
        title: Some("x".repeat(121)),
        ..ItemEdit::default()
    };
    let err = edit_item(&tb.deps(), id, base, edit).await.unwrap_err();
    assert!(err.to_string().contains("longer than 120"), "{err}");
    assert_eq!(run_count(&tb).await, 1, "no new run");
}

/// A body over the cap is invalid — but an old long body that the edit
/// leaves alone never blocks other edits.
#[tokio::test]
async fn a_body_over_the_cap_is_invalid_but_an_old_long_body_does_not_block_other_edits() {
    let tb = Testbed::new();
    let long = "x".repeat(MAX_BODY_CHARS + 1);
    let id = tb
        .seed_with_body(ItemKind::Note, "Old long note", &long)
        .await;
    let base = load(&tb, id).await.updated_at;
    let edit = ItemEdit {
        title: Some("Renamed".to_string()),
        ..ItemEdit::default()
    };
    let outcome = edit_item(&tb.deps(), id, base, edit).await.unwrap();
    assert!(
        matches!(outcome, EditOutcome::Saved { .. }),
        "the old long body does not block a title edit: {outcome:?}"
    );
    let base = load(&tb, id).await.updated_at;
    let edit = ItemEdit {
        body: Some("y".repeat(MAX_BODY_CHARS + 1)),
        ..ItemEdit::default()
    };
    let err = edit_item(&tb.deps(), id, base, edit).await.unwrap_err();
    assert!(
        err.to_string()
            .contains("the body is longer than 20000 characters"),
        "{err}"
    );
    assert_eq!(run_count(&tb).await, 2, "only the first edit ran");
}

/// A time of day needs its anchor date.
#[tokio::test]
async fn a_time_of_day_needs_a_date() {
    let tb = Testbed::new();
    let id = tb.seed(ItemKind::Task, "Call Ivan").await;
    let base = load(&tb, id).await.updated_at;
    let edit = ItemEdit {
        due_time: Some(Some("10:00".parse::<Time>().unwrap())),
        ..ItemEdit::default()
    };
    let err = edit_item(&tb.deps(), id, base, edit).await.unwrap_err();
    assert!(
        err.to_string().contains("a time of day needs a date"),
        "{err}"
    );
    assert_eq!(run_count(&tb).await, 1, "no new run");
}

/// The user sees the reason only — the `op 0: ` prefix the plan path
/// adds is stripped.
#[tokio::test]
async fn invalid_text_has_no_op_prefix() {
    let tb = Testbed::new();
    let id = tb.seed(ItemKind::Note, "Old note").await;
    let base = load(&tb, id).await.updated_at;
    let edit = ItemEdit {
        title: Some("  ".to_string()),
        ..ItemEdit::default()
    };
    let err = edit_item(&tb.deps(), id, base, edit).await.unwrap_err();
    let text = err.to_string();
    assert!(
        !text.contains("op 0"),
        "the owner sees the reason only: {text}"
    );
    assert!(text.contains("is empty"), "{text}");
}

/// Two editors posting the same base — the process-wide lock gives one
/// `Saved` and one `Conflict`, and exactly one new run. The store's `apply` yields
/// before it writes, so without the lock both edits have read the same
/// base by the time either write lands — the lock is what makes the second a conflict.
#[tokio::test]
async fn two_edits_with_one_base_give_one_saved_and_one_conflict() {
    let tb = Testbed::new();
    let id = tb.seed(ItemKind::Note, "Shared note").await;
    let base = load(&tb, id).await.updated_at;
    tb.clock.advance(SignedDuration::from_secs(300));
    let before = run_count(&tb).await;
    let mut deps = tb.deps();
    deps.store = Arc::new(HookedStore::new(tb.store.clone(), |name| match name {
        "apply" => Hook::Run(Box::pin(async {
            tokio::task::yield_now().await;
        })),
        _ => Hook::Pass,
    }));
    let (first, second) = tokio::join!(
        edit_item(
            &deps,
            id,
            base,
            ItemEdit {
                title: Some("First".to_string()),
                ..ItemEdit::default()
            },
        ),
        edit_item(
            &deps,
            id,
            base,
            ItemEdit {
                title: Some("Second".to_string()),
                ..ItemEdit::default()
            },
        ),
    );
    let outcomes = [first.unwrap(), second.unwrap()];
    let saved = outcomes
        .iter()
        .filter(|outcome| matches!(outcome, EditOutcome::Saved { .. }))
        .count();
    let conflict = outcomes
        .iter()
        .filter(|outcome| matches!(outcome, EditOutcome::Conflict(_)))
        .count();
    assert_eq!((saved, conflict), (1, 1), "one saved, one conflicted");
    assert_eq!(run_count(&tb).await, before + 1, "exactly one new run");
}

/// Lowering sensitivity is a user run, undoable, and leaves provenance
/// alone (like the plan op).
#[tokio::test]
async fn lowering_sensitivity_is_a_user_run_and_undoable() {
    let tb = Testbed::new();
    let id = tb
        .seed_item(ItemKind::Note, "Blood pressure", Sensitivity::Sensitive)
        .await;
    let seeded = load(&tb, id).await;
    let base = seeded.updated_at;
    let edit = ItemEdit {
        sensitivity: Some(Sensitivity::Normal),
        ..ItemEdit::default()
    };
    let outcome = edit_item(&tb.deps(), id, base, edit).await.unwrap();
    let EditOutcome::Saved { run, .. } = outcome else {
        panic!("the edit saved: {outcome:?}");
    };
    let stored = load(&tb, id).await;
    assert_eq!(stored.sensitivity, Sensitivity::Normal);
    assert_eq!(
        stored.provenance, seeded.provenance,
        "the sensitivity-only edit left provenance alone"
    );
    assert_eq!(
        tb.store.recent_runs(None, 1).await.unwrap()[0].kind,
        RunKind::User
    );
    Undoer::new(tb.deps())
        .apply(UndoTarget::Run(run.run))
        .await
        .unwrap();
    assert_eq!(
        load(&tb, id).await.sensitivity,
        Sensitivity::Sensitive,
        "undo restored the level"
    );
}

/// The user may raise sensitivity too.
#[tokio::test]
async fn raising_sensitivity_works_too() {
    let tb = Testbed::new();
    let id = tb.seed(ItemKind::Note, "Bike tyres").await;
    let base = load(&tb, id).await.updated_at;
    let edit = ItemEdit {
        sensitivity: Some(Sensitivity::Sensitive),
        ..ItemEdit::default()
    };
    let outcome = edit_item(&tb.deps(), id, base, edit).await.unwrap();
    assert!(matches!(outcome, EditOutcome::Saved { .. }), "{outcome:?}");
    assert_eq!(load(&tb, id).await.sensitivity, Sensitivity::Sensitive);
}

/// A sensitivity-only edit never sets the provenance to `Confirmed` —
/// the item stays as the filing left it.
#[tokio::test]
async fn a_sensitivity_only_edit_does_not_touch_provenance() {
    let tb = Testbed::new();
    let id = tb.seed(ItemKind::Note, "Bike tyres").await;
    let base = load(&tb, id).await.updated_at;
    let edit = ItemEdit {
        sensitivity: Some(Sensitivity::Sensitive),
        ..ItemEdit::default()
    };
    let outcome = edit_item(&tb.deps(), id, base, edit).await.unwrap();
    assert!(matches!(outcome, EditOutcome::Saved { .. }), "{outcome:?}");
    assert_eq!(load(&tb, id).await.provenance, Provenance::Extracted);
}

/// `parse_topics` normalizes each part and drops duplicates keeping order.
#[test]
fn parse_topics_normalizes_and_dedupes() {
    assert_eq!(
        parse_topics("Home Lab, wifi").unwrap(),
        vec![
            Topic::parse("home-lab").unwrap(),
            Topic::parse("wifi").unwrap()
        ]
    );
    assert_eq!(
        parse_topics("home-lab, Home Lab, wifi").unwrap(),
        vec![
            Topic::parse("home-lab").unwrap(),
            Topic::parse("wifi").unwrap()
        ]
    );
}

/// More than [`MAX_TOPICS`] topics, a part with no letters, and the empty
/// string.
#[test]
fn parse_topics_caps_and_refuses() {
    assert!(
        parse_topics("a, b, c, d").is_err(),
        "four topics is too many"
    );
    assert!(parse_topics("--").is_err(), "a part with no letters");
    assert_eq!(parse_topics("").unwrap(), Vec::new());
}
