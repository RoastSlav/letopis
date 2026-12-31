//! Undo through the in-memory store.

// Test code fails loudly on broken preconditions; R6's ban on unwrap/expect/panic is for
// library code (same reason as the testkit's crate-level allow).
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use common::Testbed;
use letopis_core::change::{ChangeOp, ChangeSet, ItemDraft, ItemPatch, RunKind, UndoTarget};
use letopis_core::error::StoreError;
use letopis_core::ids::{ChangeId, ItemId, RunId};
use letopis_core::item::{ItemKind, ItemStatus, Sensitivity};
use letopis_core::job::JobKind;
use letopis_core::ports::{ChangeLogRead, Clock, ItemRead, JobQueue, KnowledgeWrite};
use letopis_engine::deps::Deps;
use letopis_engine::undo::{Lowered, UndoOutcome, Undoer};
use letopis_testkit::{Hook, HookedStore};

/// Undo a run → the items are gone (removed) and the text counts the changes;
/// undoing it again → "already undone".
#[tokio::test]
async fn undo_a_run_removes_its_items_and_counts_them() {
    let tb = Testbed::new();
    let set = ChangeSet {
        run: RunKind::User,
        capture: None,
        ops: vec![
            ChangeOp::Create {
                draft: ItemDraft::new(ItemKind::Task, "Call Ivan"),
                reason: "test fixture".to_string(),
            },
            ChangeOp::Create {
                draft: ItemDraft::new(ItemKind::Note, "Ivan's number"),
                reason: "test fixture".to_string(),
            },
        ],
        role: None,
        model: None,
    };
    let run = tb.store.apply(set, tb.clock.now()).await.unwrap();

    let undoer = Undoer::new(tb.deps());
    let text = undoer.undo(UndoTarget::Run(run.run)).await.unwrap();

    assert!(text.contains("2 change(s)"), "{text}");
    assert!(text.contains("\"Call Ivan\""), "{text}");
    assert!(text.contains("\"Ivan's number\""), "{text}");
    for change in &run.changes {
        let item = tb
            .store
            .item(change.item.expect("a create touches an item"))
            .await
            .unwrap()
            .expect("items are never hard-deleted");
        assert_eq!(item.status, ItemStatus::Removed, "{}", item.title);
    }

    let again = undoer.undo(UndoTarget::Run(run.run)).await.unwrap();
    assert_eq!(again, "That was already undone.");
}

/// `apply` reports the undone rows as structure: one per change of the run,
/// with the ids the run's rows carry.
#[tokio::test]
async fn apply_returns_the_undone_records() {
    let tb = Testbed::new();
    let set = ChangeSet {
        run: RunKind::User,
        capture: None,
        ops: vec![ChangeOp::Create {
            draft: ItemDraft::new(ItemKind::Task, "Call Ivan"),
            reason: "test fixture".to_string(),
        }],
        role: None,
        model: None,
    };
    let run = tb.store.apply(set, tb.clock.now()).await.unwrap();

    let outcome = Undoer::new(tb.deps())
        .apply(UndoTarget::Run(run.run))
        .await
        .unwrap();

    match outcome {
        UndoOutcome::Undone(records, _) => {
            assert_eq!(records.len(), 1);
            let expected = run
                .changes
                .first()
                .expect("the run has a row")
                .change
                .expect("a create writes a row");
            assert_eq!(records[0].id, expected);
        }
        UndoOutcome::AlreadyUndone => panic!("the run was not undone yet"),
        UndoOutcome::Changed(_) => panic!("the redo was not refused"),
    }
    let item = tb
        .store
        .item(
            run.changes
                .first()
                .expect("the run has a row")
                .item
                .expect("a create touches an item"),
        )
        .await
        .unwrap()
        .expect("items are never hard-deleted");
    assert_eq!(item.status, ItemStatus::Removed);
}

/// `apply` answers an already-undone target with the `AlreadyUndone` outcome,
/// never an error: the conflict mapping has one owner.
#[tokio::test]
async fn apply_reports_already_undone_as_an_outcome_not_an_error() {
    let tb = Testbed::new();
    let set = ChangeSet {
        run: RunKind::User,
        capture: None,
        ops: vec![ChangeOp::Create {
            draft: ItemDraft::new(ItemKind::Note, "Ivan's number"),
            reason: "test fixture".to_string(),
        }],
        role: None,
        model: None,
    };
    let run = tb.store.apply(set, tb.clock.now()).await.unwrap();
    let undoer = Undoer::new(tb.deps());

    let first = undoer.apply(UndoTarget::Run(run.run)).await.unwrap();
    assert!(matches!(first, UndoOutcome::Undone(..)), "{first:?}");
    let second = undoer.apply(UndoTarget::Run(run.run)).await;
    assert!(
        matches!(second, Ok(UndoOutcome::AlreadyUndone)),
        "{second:?}"
    );
}

/// A refused redo says it changed since: the undo's own sentence, exactly,
/// and the item keeps the newer work.
#[tokio::test]
async fn a_refused_redo_says_it_changed_since() {
    let tb = Testbed::new();
    let set = ChangeSet {
        run: RunKind::User,
        capture: None,
        ops: vec![ChangeOp::Create {
            draft: ItemDraft::new(ItemKind::Task, "Call Ivan"),
            reason: "test fixture".to_string(),
        }],
        role: None,
        model: None,
    };
    let run = tb.store.apply(set, tb.clock.now()).await.unwrap();
    let item = run
        .changes
        .first()
        .expect("the run has a row")
        .item
        .expect("a create touches an item");
    let undoer = Undoer::new(tb.deps());
    undoer.undo(UndoTarget::Run(run.run)).await.unwrap();
    // The item is removed; a user update sets its status back to open.
    let touch = ChangeSet {
        run: RunKind::User,
        capture: None,
        ops: vec![ChangeOp::Update {
            id: item,
            patch: ItemPatch {
                status: Some(ItemStatus::Open),
                ..ItemPatch::default()
            },
            reason: "test fixture".to_string(),
        }],
        role: None,
        model: None,
    };
    let touched = tb.store.apply(touch, tb.clock.now()).await.unwrap();
    // Redo the undo run: refused — the sentence names the standing change that
    // blocks, the run to undo first, and nothing of the item's fields.
    let undo_run = tb
        .store
        .recent_runs(Some(RunKind::Undo), 5)
        .await
        .unwrap()
        .remove(0)
        .run;
    let text = undoer.undo(UndoTarget::Run(undo_run)).await.unwrap();
    let short = touched.run.to_string().chars().skip(28).collect::<String>();
    assert!(
        text.starts_with("Not undone: it was changed later (user run ")
            && text.ends_with("). Undo that change first."),
        "{text}"
    );
    assert!(
        text.contains(&short),
        "the sentence names the later run: {text}"
    );
    assert!(
        !text.contains("Call Ivan"),
        "no title in the sentence: {text}"
    );
    // The item keeps the newer work.
    assert_eq!(
        tb.store.item(item).await.unwrap().unwrap().status,
        ItemStatus::Open
    );
}

/// A refused undo carries the later change that blocks: the outcome names the
/// run whose standing change touched the field, and the item keeps the newer work.
#[tokio::test]
async fn a_refused_undo_names_the_later_change() {
    let tb = Testbed::new();
    let set = ChangeSet {
        run: RunKind::User,
        capture: None,
        ops: vec![ChangeOp::Create {
            draft: ItemDraft::new(ItemKind::Task, "Call Ivan"),
            reason: "test fixture".to_string(),
        }],
        role: None,
        model: None,
    };
    let run = tb.store.apply(set, tb.clock.now()).await.unwrap();
    let item = run
        .changes
        .first()
        .expect("the run has a row")
        .item
        .expect("a create touches an item");
    let undoer = Undoer::new(tb.deps());
    undoer.undo(UndoTarget::Run(run.run)).await.unwrap();
    tb.clock.advance(jiff::SignedDuration::from_hours(1));
    // A user update sets the status back to open while the undo stands.
    let touch = ChangeSet {
        run: RunKind::User,
        capture: None,
        ops: vec![ChangeOp::Update {
            id: item,
            patch: ItemPatch {
                status: Some(ItemStatus::Open),
                ..ItemPatch::default()
            },
            reason: "test fixture".to_string(),
        }],
        role: None,
        model: None,
    };
    let touched = tb.store.apply(touch, tb.clock.now()).await.unwrap();
    let undo_run = tb
        .store
        .recent_runs(Some(RunKind::Undo), 5)
        .await
        .unwrap()
        .remove(0)
        .run;
    let outcome = undoer.apply(UndoTarget::Run(undo_run)).await.unwrap();
    match outcome {
        UndoOutcome::Changed(later) => {
            let later = later.expect("the later change is named");
            assert_eq!(later.run, touched.run, "the standing change that blocks");
        }
        other => panic!("the undo was not refused: {other:?}"),
    }
    assert_eq!(
        tb.store.item(item).await.unwrap().unwrap().status,
        ItemStatus::Open,
        "the item keeps the newer work"
    );
}

/// A blocked undo's text: it names the run to undo first — the kind,
/// the last 8 hex of its id and its time in the config's zone — and `reply` says
/// the buttons may stay, so the chat keeps them. No title, no
/// field value.
#[tokio::test]
async fn a_blocked_undo_names_the_later_run() {
    let tb = Testbed::new();
    let set = ChangeSet {
        run: RunKind::User,
        capture: None,
        ops: vec![ChangeOp::Create {
            draft: ItemDraft::new(ItemKind::Task, "Call Ivan"),
            reason: "test fixture".to_string(),
        }],
        role: None,
        model: None,
    };
    let run = tb.store.apply(set, tb.clock.now()).await.unwrap();
    let item = run.changes.first().unwrap().item.unwrap();
    let undoer = Undoer::new(tb.deps());
    undoer.undo(UndoTarget::Run(run.run)).await.unwrap();
    tb.clock.advance(jiff::SignedDuration::from_hours(1));
    let touch = ChangeSet {
        run: RunKind::User,
        capture: None,
        ops: vec![ChangeOp::Update {
            id: item,
            patch: ItemPatch {
                status: Some(ItemStatus::Open),
                ..ItemPatch::default()
            },
            reason: "test fixture".to_string(),
        }],
        role: None,
        model: None,
    };
    let touched = tb.store.apply(touch, tb.clock.now()).await.unwrap();
    let undo_run = tb
        .store
        .recent_runs(Some(RunKind::Undo), 5)
        .await
        .unwrap()
        .remove(0)
        .run;
    let (text, pressed) = undoer.reply(UndoTarget::Run(undo_run)).await.unwrap();
    // The clock is an hour past its 12:00 Sofia start, so the later change is
    // at 13:00 in the config's zone.
    let short = touched.run.to_string().chars().skip(28).collect::<String>();
    assert_eq!(
        text,
        format!(
            "Not undone: it was changed later (user run {short}, 2026-12-08 13:00). Undo that change first."
        ),
        "{text}"
    );
    assert!(pressed, "a blocked undo keeps the buttons");
    assert!(
        !text.contains("Call Ivan"),
        "no title in the sentence: {text}"
    );
}

/// An undo that takes an item off the sensitive mark says so: the mark
/// is never dropped silently — the text ends with the count, and `apply` carries
/// it as structure.
#[tokio::test]
async fn an_undo_that_lowers_sensitivity_says_so() {
    /// The setup: a note, then a run that raises its mark. Nothing newer stands
    /// on the item, so undoing the raise takes the mark back.
    async fn raised(tb: &Testbed) -> (RunId, ItemId) {
        let set = ChangeSet {
            run: RunKind::User,
            capture: None,
            ops: vec![ChangeOp::Create {
                draft: ItemDraft::new(ItemKind::Note, "Private note"),
                reason: "test fixture".to_string(),
            }],
            role: None,
            model: None,
        };
        let run = tb.store.apply(set, tb.clock.now()).await.unwrap();
        let item = run.changes.first().unwrap().item.unwrap();
        let raise = ChangeSet {
            run: RunKind::User,
            capture: None,
            ops: vec![ChangeOp::Update {
                id: item,
                patch: ItemPatch {
                    sensitivity: Some(Sensitivity::Sensitive),
                    ..ItemPatch::default()
                },
                reason: "test fixture".to_string(),
            }],
            role: None,
            model: None,
        };
        let raised = tb.store.apply(raise, tb.clock.now()).await.unwrap();
        assert_eq!(
            tb.store.item(item).await.unwrap().unwrap().sensitivity,
            Sensitivity::Sensitive
        );
        (raised.run, item)
    }

    let tb = Testbed::new();
    let (run, item) = raised(&tb).await;
    let (text, pressed) = Undoer::new(tb.deps())
        .reply(UndoTarget::Run(run))
        .await
        .unwrap();
    assert!(
        text.ends_with(" No longer marked sensitive: 1 item(s)."),
        "{text}"
    );
    assert!(!pressed, "the undo went through");
    assert_eq!(
        tb.store.item(item).await.unwrap().unwrap().sensitivity,
        Sensitivity::Normal,
        "the undo lowered the mark"
    );

    // The same undo as structure: the rows it restored and the one mark.
    let tb = Testbed::new();
    let (run, _item) = raised(&tb).await;
    match Undoer::new(tb.deps())
        .apply(UndoTarget::Run(run))
        .await
        .unwrap()
    {
        UndoOutcome::Undone(records, count) => {
            assert_eq!(records.len(), 1);
            assert_eq!(count, Lowered::Count(1), "one item lost its mark");
        }
        other => panic!("{other:?}"),
    }

    // An undo that leaves the mark alone says nothing: a status
    // change on an item that stays Sensitive, and an undo over a Normal item.
    let tb = Testbed::new();
    let (_run, item) = raised(&tb).await;
    let status = ChangeSet {
        run: RunKind::User,
        capture: None,
        ops: vec![ChangeOp::Update {
            id: item,
            patch: ItemPatch {
                status: Some(ItemStatus::Done),
                ..ItemPatch::default()
            },
            reason: "test fixture".to_string(),
        }],
        role: None,
        model: None,
    };
    let changed = tb.store.apply(status, tb.clock.now()).await.unwrap();
    let (text, _) = Undoer::new(tb.deps())
        .reply(UndoTarget::Run(changed.run))
        .await
        .unwrap();
    assert!(
        !text.contains("No longer marked sensitive"),
        "the mark stays: {text}"
    );
    assert_eq!(
        tb.store.item(item).await.unwrap().unwrap().sensitivity,
        Sensitivity::Sensitive
    );

    let tb = Testbed::new();
    let set = ChangeSet {
        run: RunKind::User,
        capture: None,
        ops: vec![ChangeOp::Create {
            draft: ItemDraft::new(ItemKind::Note, "Plain note"),
            reason: "test fixture".to_string(),
        }],
        role: None,
        model: None,
    };
    let plain = tb.store.apply(set, tb.clock.now()).await.unwrap();
    let (text, _) = Undoer::new(tb.deps())
        .reply(UndoTarget::Run(plain.run))
        .await
        .unwrap();
    assert!(
        !text.contains("No longer marked sensitive"),
        "a Normal item has no mark to lose: {text}"
    );
}

/// How many jobs of `kind` the queue holds at the clock's now.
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

/// A successful undo queues the embed job: the vectors of the items it
/// restored are stale, and the undo is the one place that queues it — a refused
/// undo writes nothing, so nothing is queued.
#[tokio::test]
async fn an_undo_queues_the_embed_job() {
    let tb = Testbed::new();
    let set = ChangeSet {
        run: RunKind::User,
        capture: None,
        ops: vec![ChangeOp::Create {
            draft: ItemDraft::new(ItemKind::Note, "Ivan's number"),
            reason: "test fixture".to_string(),
        }],
        role: None,
        model: None,
    };
    let run = tb.store.apply(set, tb.clock.now()).await.unwrap();
    assert_eq!(
        queued_count(&tb, JobKind::embed()).await,
        0,
        "nothing queued yet"
    );

    Undoer::new(tb.deps())
        .undo(UndoTarget::Run(run.run))
        .await
        .unwrap();
    assert_eq!(
        queued_count(&tb, JobKind::embed()).await,
        1,
        "the undo queued it"
    );

    // A refused undo queues nothing: a fresh testbed, so the only
    // undo that ever runs here is the refused one — the first testbed's pending
    // job would hide a second under the queue's unique key.
    let tb = Testbed::new();
    let set = ChangeSet {
        run: RunKind::User,
        capture: None,
        ops: vec![ChangeOp::Create {
            draft: ItemDraft::new(ItemKind::Note, "Ivan's number"),
            reason: "test fixture".to_string(),
        }],
        role: None,
        model: None,
    };
    let run = tb.store.apply(set, tb.clock.now()).await.unwrap();
    let item = run.changes.first().unwrap().item.unwrap();
    let row = run
        .changes
        .first()
        .unwrap()
        .change
        .expect("a create writes a row");
    tb.clock.advance(jiff::SignedDuration::from_hours(1));
    let touch = ChangeSet {
        run: RunKind::User,
        capture: None,
        ops: vec![ChangeOp::Update {
            id: item,
            patch: ItemPatch {
                status: Some(ItemStatus::Done),
                ..ItemPatch::default()
            },
            reason: "test fixture".to_string(),
        }],
        role: None,
        model: None,
    };
    tb.store.apply(touch, tb.clock.now()).await.unwrap();
    // Undo that one change: the standing update blocks it, nothing is written.
    let (text, pressed) = Undoer::new(tb.deps())
        .reply(UndoTarget::Change(row))
        .await
        .unwrap();
    assert!(pressed, "the undo is refused");
    assert!(text.starts_with("Not undone:"), "{text}");
    assert_eq!(
        queued_count(&tb, JobKind::embed()).await,
        0,
        "a refused undo queues nothing"
    );
}

/// A testbed with one item raised to sensitive by a run, and a store whose `name`
/// read fails: the undo of that run is committed, and every read after it fails.
async fn raised_with_a_failing_read(name: &'static str) -> (Testbed, Deps, RunId) {
    let tb = Testbed::new();
    let set = ChangeSet {
        run: RunKind::User,
        capture: None,
        ops: vec![ChangeOp::Create {
            draft: ItemDraft::new(ItemKind::Note, "Private note"),
            reason: "test fixture".to_string(),
        }],
        role: None,
        model: None,
    };
    let run = tb.store.apply(set, tb.clock.now()).await.unwrap();
    let item = run.changes.first().unwrap().item.unwrap();
    let raise = ChangeSet {
        run: RunKind::User,
        capture: None,
        ops: vec![ChangeOp::Update {
            id: item,
            patch: ItemPatch {
                sensitivity: Some(Sensitivity::Sensitive),
                ..ItemPatch::default()
            },
            reason: "test fixture".to_string(),
        }],
        role: None,
        model: None,
    };
    let raised = tb.store.apply(raise, tb.clock.now()).await.unwrap();
    let mut deps = tb.deps();
    deps.store = std::sync::Arc::new(HookedStore::new(tb.store.clone(), move |called| {
        if called == name {
            Hook::Fail(StoreError::Backend("down in this test".into()))
        } else {
            Hook::Pass
        }
    }));
    (tb, deps, raised.run)
}

/// A committed undo is never reported as failed: whatever read
/// after it fails, the answer says the undo went through, the titles are left out
/// and the count says it could not be checked — and the embed job is queued.
#[tokio::test]
async fn an_undo_whose_read_after_it_fails_still_says_undone() {
    for name in ["items_by_id", "recent_runs", "run_changes"] {
        let (tb, deps, run) = raised_with_a_failing_read(name).await;
        let (text, pressed) = Undoer::new(deps).reply(UndoTarget::Run(run)).await.unwrap();
        assert!(!pressed, "{name}: the undo went through");
        assert!(text.starts_with("Undone: 1 change(s)"), "{name}: {text}");
        if name == "items_by_id" {
            assert!(
                !text.contains("Private note"),
                "{name}: the titles are left out: {text}"
            );
        } else {
            assert!(
                text.contains("\"Private note\""),
                "{name}: the titles read fine: {text}"
            );
        }
        assert!(
            text.ends_with(" Could not check whether an item lost its sensitive mark."),
            "{name}: {text}"
        );
        assert_eq!(
            queued_count(&tb, JobKind::embed()).await,
            1,
            "{name}: the embed job is queued"
        );
    }
}

/// The same committed undo as structure: the outcome is
/// [`UndoOutcome::Undone`] with [`Lowered::Unknown`], never an error and never a
/// silent 0.
#[tokio::test]
async fn an_undo_whose_read_after_it_fails_reports_unknown() {
    let (tb, deps, run) = raised_with_a_failing_read("items_by_id").await;
    match Undoer::new(deps).apply(UndoTarget::Run(run)).await.unwrap() {
        UndoOutcome::Undone(_, count) => assert_eq!(count, Lowered::Unknown),
        other => panic!("{other:?}"),
    }
    assert_eq!(queued_count(&tb, JobKind::embed()).await, 1);
}

/// The count takes only this undo's rows: another undo lands
/// between this one and the read — a newer undo run of its own, over an item that
/// keeps its mark — and the count is still this undo's, not that one's.
#[tokio::test]
async fn the_count_takes_only_this_undos_rows() {
    let tb = Testbed::new();
    // A: raised, and this undo takes the mark back.
    let create = |title: &str| ChangeOp::Create {
        draft: ItemDraft::new(ItemKind::Note, title),
        reason: "test fixture".to_string(),
    };
    let raise = |id: ItemId| ChangeOp::Update {
        id,
        patch: ItemPatch {
            sensitivity: Some(Sensitivity::Sensitive),
            ..ItemPatch::default()
        },
        reason: "test fixture".to_string(),
    };
    let a = tb
        .store
        .apply(
            ChangeSet {
                run: RunKind::User,
                capture: None,
                ops: vec![create("A note")],
                role: None,
                model: None,
            },
            tb.clock.now(),
        )
        .await
        .unwrap()
        .created(0)
        .unwrap();
    let a_raise = tb
        .store
        .apply(
            ChangeSet {
                run: RunKind::User,
                capture: None,
                ops: vec![raise(a)],
                role: None,
                model: None,
            },
            tb.clock.now(),
        )
        .await
        .unwrap()
        .run;
    // B: raised, then its status changed — undoing that keeps the mark.
    let b = tb
        .store
        .apply(
            ChangeSet {
                run: RunKind::User,
                capture: None,
                ops: vec![create("B note")],
                role: None,
                model: None,
            },
            tb.clock.now(),
        )
        .await
        .unwrap()
        .created(0)
        .unwrap();
    tb.store
        .apply(
            ChangeSet {
                run: RunKind::User,
                capture: None,
                ops: vec![raise(b)],
                role: None,
                model: None,
            },
            tb.clock.now(),
        )
        .await
        .unwrap();
    let b_status = tb
        .store
        .apply(
            ChangeSet {
                run: RunKind::User,
                capture: None,
                ops: vec![ChangeOp::Update {
                    id: b,
                    patch: ItemPatch {
                        status: Some(ItemStatus::Done),
                        ..ItemPatch::default()
                    },
                    reason: "test fixture".to_string(),
                }],
                role: None,
                model: None,
            },
            tb.clock.now(),
        )
        .await
        .unwrap()
        .run;

    // The read of this undo's rows is where the other undo lands.
    let inner = tb.store.clone();
    let at = tb.clock.now() + jiff::SignedDuration::from_hours(1);
    let calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let mut deps = tb.deps();
    deps.store = std::sync::Arc::new(HookedStore::new(tb.store.clone(), move |name| {
        if name == "recent_runs" && calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 0 {
            let inner = inner.clone();
            return Hook::Run(Box::pin(async move {
                inner
                    .undo(UndoTarget::Run(b_status), at)
                    .await
                    .expect("the other undo lands");
            }));
        }
        Hook::Pass
    }));

    let (text, pressed) = Undoer::new(deps)
        .reply(UndoTarget::Run(a_raise))
        .await
        .unwrap();
    assert!(!pressed);
    assert!(
        text.ends_with(" No longer marked sensitive: 1 item(s)."),
        "the count is this undo's: {text}"
    );
    assert_eq!(
        tb.store.item(a).await.unwrap().unwrap().sensitivity,
        Sensitivity::Normal,
        "this undo took A's mark"
    );
    assert_eq!(
        tb.store.item(b).await.unwrap().unwrap().sensitivity,
        Sensitivity::Sensitive,
        "the other undo left B's mark"
    );
}

/// The count ignores an earlier undo of the same change:
/// change the status of a Sensitive item, undo it, redo it, lower the mark with
/// the user's action, then undo the status change again — the earlier undo's rows
/// name the same change too, and the count comes from this undo's run alone, so
/// nothing is said. The same for the redo step itself.
#[tokio::test]
async fn the_count_ignores_an_earlier_undo_of_the_same_change() {
    /// The setup: a Sensitive note whose status one run changes, that run undone
    /// and then redone, and the mark lowered by the user. Returns the note, the
    /// status change's row and the redo's row.
    async fn scenario(tb: &Testbed) -> (ItemId, ChangeId, ChangeId) {
        let create = ChangeSet {
            run: RunKind::User,
            capture: None,
            ops: vec![ChangeOp::Create {
                draft: ItemDraft::new(ItemKind::Note, "Secret note"),
                reason: "test fixture".to_string(),
            }],
            role: None,
            model: None,
        };
        let created = tb.store.apply(create, tb.clock.now()).await.unwrap();
        let item = created.changes.first().unwrap().item.unwrap();
        let raise = ChangeSet {
            run: RunKind::User,
            capture: None,
            ops: vec![ChangeOp::Update {
                id: item,
                patch: ItemPatch {
                    sensitivity: Some(Sensitivity::Sensitive),
                    ..ItemPatch::default()
                },
                reason: "test fixture".to_string(),
            }],
            role: None,
            model: None,
        };
        tb.store.apply(raise, tb.clock.now()).await.unwrap();
        let status = ChangeSet {
            run: RunKind::User,
            capture: None,
            ops: vec![ChangeOp::Update {
                id: item,
                patch: ItemPatch {
                    status: Some(ItemStatus::Done),
                    ..ItemPatch::default()
                },
                reason: "test fixture".to_string(),
            }],
            role: None,
            model: None,
        };
        let changed = tb.store.apply(status, tb.clock.now()).await.unwrap();
        let status_row = changed.changes.first().unwrap().change.unwrap();
        // Undo the status change, then redo it.
        Undoer::new(tb.deps())
            .undo(UndoTarget::Change(status_row))
            .await
            .unwrap();
        let undo_run = tb
            .store
            .recent_runs(Some(RunKind::Undo), 5)
            .await
            .unwrap()
            .remove(0)
            .run;
        let undo_row = tb.store.run_changes(undo_run).await.unwrap().remove(0).id;
        Undoer::new(tb.deps())
            .undo(UndoTarget::Change(undo_row))
            .await
            .unwrap();
        let redo_run = tb
            .store
            .recent_runs(Some(RunKind::Undo), 5)
            .await
            .unwrap()
            .remove(0)
            .run;
        let redo_row = tb.store.run_changes(redo_run).await.unwrap().remove(0).id;
        // The user lowers the mark; the status change stands over it.
        let lower = ChangeSet {
            run: RunKind::User,
            capture: None,
            ops: vec![ChangeOp::Update {
                id: item,
                patch: ItemPatch {
                    sensitivity: Some(Sensitivity::Normal),
                    ..ItemPatch::default()
                },
                reason: "test fixture".to_string(),
            }],
            role: None,
            model: None,
        };
        tb.store.apply(lower, tb.clock.now()).await.unwrap();
        assert_eq!(
            tb.store.item(item).await.unwrap().unwrap().sensitivity,
            Sensitivity::Normal
        );
        (item, status_row, redo_row)
    }

    for redo in [false, true] {
        let tb = Testbed::new();
        let (_item, status_row, redo_row) = scenario(&tb).await;
        let target = if redo {
            UndoTarget::Change(redo_row)
        } else {
            UndoTarget::Change(status_row)
        };
        let (text, pressed) = Undoer::new(tb.deps()).reply(target).await.unwrap();
        assert!(!pressed, "the undo went through");
        assert!(text.starts_with("Undone:"), "{text}");
        assert!(
            !text.contains("No longer marked sensitive"),
            "redo={redo}: the earlier undo's rows are not counted: {text}"
        );
    }
}

/// No undo run in the window holds a row of this undo:
/// five later undos land between it and the read, so the count is
/// [`Lowered::Unknown`] — never a silent 0.
#[tokio::test]
async fn the_count_is_unknown_when_no_run_in_the_window_matches() {
    let tb = Testbed::new();
    let create = |title: &str| ChangeOp::Create {
        draft: ItemDraft::new(ItemKind::Note, title),
        reason: "test fixture".to_string(),
    };
    let ours = tb
        .store
        .apply(
            ChangeSet {
                run: RunKind::User,
                capture: None,
                ops: vec![create("ours")],
                role: None,
                model: None,
            },
            tb.clock.now(),
        )
        .await
        .unwrap();
    let mut others = Vec::new();
    for index in 0..5 {
        others.push(
            tb.store
                .apply(
                    ChangeSet {
                        run: RunKind::User,
                        capture: None,
                        ops: vec![create(&format!("other {index}"))],
                        role: None,
                        model: None,
                    },
                    tb.clock.now(),
                )
                .await
                .unwrap()
                .run,
        );
    }
    // The read of this undo's rows is where the five later undos land.
    let inner = tb.store.clone();
    let clock = tb.clock.clone();
    let calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let mut deps = tb.deps();
    deps.store = std::sync::Arc::new(HookedStore::new(tb.store.clone(), move |name| {
        if name == "recent_runs" && calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 0 {
            let inner = inner.clone();
            let others = others.clone();
            let clock = clock.clone();
            return Hook::Run(Box::pin(async move {
                for run in others {
                    inner
                        .undo(UndoTarget::Run(run), clock.now())
                        .await
                        .expect("the later undo lands");
                }
            }));
        }
        Hook::Pass
    }));
    match Undoer::new(deps)
        .apply(UndoTarget::Run(ours.run))
        .await
        .unwrap()
    {
        UndoOutcome::Undone(_, count) => assert_eq!(count, Lowered::Unknown),
        other => panic!("{other:?}"),
    }
}

/// The follow-up sentence is the filing undo's: a filing with no follow-up
/// runs — nothing else of the capture's — undoes without it.
#[tokio::test]
async fn a_filing_undo_without_follow_ups_does_not_say_so() {
    let tb = Testbed::new();
    let capture = tb.save_capture_with("pay rent", Sensitivity::Normal).await;
    let set = ChangeSet {
        run: RunKind::Filing,
        capture: Some(capture),
        ops: vec![ChangeOp::Create {
            draft: ItemDraft::new(ItemKind::Task, "Pay rent"),
            reason: "test fixture".to_string(),
        }],
        role: None,
        model: None,
    };
    let run = tb.store.apply(set, tb.clock.now()).await.unwrap();
    let (text, pressed) = Undoer::new(tb.deps())
        .reply(UndoTarget::Filing(run.run))
        .await
        .unwrap();
    assert!(!pressed, "the undo went through");
    assert!(text.starts_with("Undone:"), "{text}");
    assert!(!text.contains("follow-up"), "no follow-up sentence: {text}");
}
