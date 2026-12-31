//! The golden set: the **Add to tests** button on a correcting receipt, and
//! the case a press saves — the original capture, the recent conversation, the items
//! it refers to and the corrected result.

// Test code fails loudly on broken preconditions; R6's ban on unwrap/expect/panic is for
// library code (same reason as the testkit's crate-level allow).
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use common::{Testbed, process_job};
use jiff::SignedDuration;
use letopis_core::change::{ChangeOp, ChangeSet, ItemDraft, RunKind, UndoTarget};
use letopis_core::chat::{Button, ButtonAction};
use letopis_core::error::StoreError;
use letopis_core::golden::GoldenKind;
use letopis_core::ids::{CaptureId, RunId};
use letopis_core::item::{ItemKind, ItemStatus, Provenance, Sensitivity};
use letopis_core::model::Role;
use letopis_core::ports::{Clock, GoldenRepo, KnowledgeWrite, TurnRepo};
use letopis_core::turn::{Speaker, Turn};
use letopis_engine::golden;
use letopis_engine::process::ProcessCapture;
use letopis_engine::worker::JobHandler;
use letopis_testkit::filing::{FilingItem, FilingReply};
use letopis_testkit::{Hook, HookedStore};
use serde_json::{Value, json};
use std::sync::Arc;

/// A filing reply that creates one task for Ivan.
fn create_reply() -> Value {
    FilingReply::new("capture")
        .item(FilingItem::new("task", "Fix the welder pump").person("Ivan"))
        .build()
}

/// A filing reply that closes the numbered item.
fn done_reply(number: usize) -> Value {
    FilingReply::new("capture")
        .updates(json!([{
            "item": number, "status": "done", "title": null, "details": null,
            "price": null, "due": null
        }]))
        .build()
}

/// Whether a button is the "Add to tests" one.
fn is_add_golden(button: &Button) -> bool {
    matches!(button.action, ButtonAction::AddGolden { .. })
}

/// Files the first capture (the model creates the task), then files the user's
/// correction (the welder fix is done) and returns both capture ids and the run ids.
/// The correction's run is the one the receipt's buttons carry.
async fn file_then_correct(tb: &Testbed) -> (CaptureId, CaptureId, RunId) {
    tb.models.answer_json(Role::QuickPass, create_reply());
    let first = tb
        .save_enriched_capture("remind me to fix the welder pump")
        .await;
    tb.models.answer_json(Role::QuickPass, done_reply(1));
    let second = tb
        .save_enriched_capture("the welder pump fix is done")
        .await;
    let handler = ProcessCapture::new(tb.deps(), None);
    handler.run(&process_job(first, 1, 5)).await.unwrap();
    handler.run(&process_job(second, 1, 5)).await.unwrap();
    // The correction's run: the receipt's Undo button carries it.
    let receipts = tb.chat.sent();
    let correcting = receipts.last().expect("the correction's receipt went out");
    let ButtonAction::Undo(UndoTarget::Run(run)) = correcting
        .buttons
        .iter()
        .map(|b| b.action)
        .find(|a| matches!(a, ButtonAction::Undo(_)))
        .expect("the receipt has an Undo button")
    else {
        panic!("expected an undo action");
    };
    (first, second, run)
}

/// The first receipt has no button; the receipt of the filing run that
/// corrected the model-made item carries **Add to tests**, with the capture and the
/// run it would save.
#[tokio::test]
async fn the_first_receipt_has_no_button_the_correcting_one_does() {
    let tb = Testbed::new();
    let (first, second, run) = file_then_correct(&tb).await;
    let receipts = tb.chat.sent();
    assert_eq!(receipts.len(), 2, "one receipt per capture");
    assert!(
        !receipts[0].buttons.iter().any(is_add_golden),
        "the first receipt has no Add to tests: {:?}",
        receipts[0].buttons
    );
    let correcting = receipts.last().unwrap();
    assert!(
        correcting.buttons.iter().any(is_add_golden),
        "the correcting receipt offers Add to tests: {:?}",
        correcting.buttons
    );
    let ButtonAction::AddGolden {
        capture,
        run: button_run,
    } = correcting
        .buttons
        .iter()
        .find_map(|b| match &b.action {
            a @ ButtonAction::AddGolden { .. } => Some(*a),
            _ => None,
        })
        .expect("the button is there")
    else {
        unreachable!()
    };
    assert_eq!(capture, second, "the button carries the original capture");
    assert_eq!(button_run, run, "the button carries the correcting run");
    let _ = first;
}

/// Pressing it stores a case with the original text and the corrected
/// fields; person and project are titles, never ids.
#[tokio::test]
async fn the_press_saves_a_case_with_the_original_text_and_corrected_fields() {
    let tb = Testbed::new();
    let (_first, second, run) = file_then_correct(&tb).await;
    let saved = golden::save_from_run(&tb.deps(), second, run)
        .await
        .unwrap();
    assert_eq!(
        saved,
        golden::SavedGolden::Saved { number: 1 },
        "a fresh press saves the first case as #1"
    );
    let cases = tb.store.golden_cases().await.unwrap();
    assert_eq!(cases.len(), 1);
    let case = &cases[0];
    assert_eq!(case.kind, GoldenKind::Filing);
    assert_eq!(
        case.capture_text, "the welder pump fix is done",
        "the original message, as it arrived"
    );
    assert_eq!(case.expected.len(), 1, "the corrected item");
    let expected = &case.expected[0];
    assert_eq!(expected.kind, Some(ItemKind::Task));
    assert_eq!(expected.title, "Fix the welder pump");
    assert_eq!(
        expected.status,
        Some(ItemStatus::Done),
        "the items' current state is the expected result"
    );
    assert_eq!(
        expected.person.as_deref(),
        Some("Ivan"),
        "the person is a title, never an id"
    );
    assert_eq!(expected.project, None);
    assert_eq!(expected.provenance, Provenance::Extracted);
    assert_eq!(
        case.items.len(),
        1,
        "the snapshot: the item the correction referred to"
    );
    assert_eq!(case.items[0].title, "Fix the welder pump");
    assert_eq!(
        case.items[0].status,
        ItemStatus::Open,
        "the snapshot is the item BEFORE the correction"
    );
    assert_eq!(case.sensitivity, Sensitivity::Normal);
    assert_eq!(case.answer_note, None);
}

/// A remove-only correction: the snapshot still carries the removed item (its
/// before image — what the message referred to); the expected result is empty
/// because the run created or updated nothing.
#[tokio::test]
async fn a_remove_only_correction_snapshots_the_removed_item() {
    let tb = Testbed::new();
    let now = tb.clock.now();
    let capture = tb.save_enriched_capture("it never arrived").await;
    let filing = |ops: Vec<ChangeOp>| ChangeSet {
        run: RunKind::Filing,
        capture: Some(capture),
        ops,
        role: Some("quick_pass".to_string()),
        model: Some("scripted".to_string()),
    };
    // An attributed filing run creates the note.
    let created = tb
        .store
        .apply(
            filing(vec![ChangeOp::Create {
                draft: ItemDraft::new(ItemKind::Note, "LG laptop order"),
                reason: "the owner said it".to_string(),
            }]),
            now,
        )
        .await
        .unwrap();
    let item = created.created(0).unwrap();
    // A second attributed filing run removes it — the user's correction.
    let removed = tb
        .store
        .apply(
            filing(vec![ChangeOp::Remove {
                id: item,
                reason: "it never arrived".to_string(),
            }]),
            now,
        )
        .await
        .unwrap();
    let saved = golden::save_from_run(&tb.deps(), capture, removed.run)
        .await
        .unwrap();
    assert_eq!(saved, golden::SavedGolden::Saved { number: 1 });
    let cases = tb.store.golden_cases().await.unwrap();
    assert_eq!(cases.len(), 1);
    let case = &cases[0];
    assert_eq!(case.items.len(), 1, "the removed item is in the snapshot");
    assert_eq!(case.items[0].title, "LG laptop order");
    assert_eq!(
        case.items[0].status,
        ItemStatus::Open,
        "the snapshot is the item as it was before the removal"
    );
    assert!(
        case.expected.is_empty(),
        "a remove-only run has no corrected result"
    );
}

/// A second press finds the case keyed on the run instead of saving it twice.
#[tokio::test]
async fn a_second_press_finds_the_case_instead_of_saving_it_twice() {
    let tb = Testbed::new();
    let (_first, second, run) = file_then_correct(&tb).await;
    let first = golden::save_from_run(&tb.deps(), second, run)
        .await
        .unwrap();
    assert_eq!(first, golden::SavedGolden::Saved { number: 1 });
    let again = golden::save_from_run(&tb.deps(), second, run)
        .await
        .unwrap();
    assert_eq!(
        again,
        golden::SavedGolden::Already { number: 1 },
        "the second press finds the case"
    );
    assert_eq!(tb.store.golden_cases().await.unwrap().len(), 1);
}

/// When only some records of a correcting run were undone, the case is built from
/// the records that stand: the undone record is in neither the snapshot nor the
/// expected result.
#[tokio::test]
async fn a_partly_undone_correction_saves_only_what_stands() {
    let tb = Testbed::new();
    // Two renovation tasks, seeded as a user run.
    let walls = tb.seed(ItemKind::Task, "Repaint the walls").await;
    let floor = tb.seed(ItemKind::Task, "Lay the new floor").await;
    let capture = tb
        .save_enriched_capture("I mean only the balcony isn't done")
        .await;
    // One attributed filing run closes both.
    let now = tb.clock.now();
    let close = |id| ChangeOp::Update {
        id,
        patch: letopis_core::change::ItemPatch {
            status: Some(ItemStatus::Done),
            ..letopis_core::change::ItemPatch::default()
        },
        reason: "the owner says it is done".to_string(),
    };
    let applied = tb
        .store
        .apply(
            ChangeSet {
                run: RunKind::Filing,
                capture: Some(capture),
                ops: vec![close(walls), close(floor)],
                role: Some("quick_pass".to_string()),
                model: Some("scripted".to_string()),
            },
            now,
        )
        .await
        .unwrap();
    // The user undoes the second record only: the floor correction never stood.
    let second = applied.changes[1].change.expect("the update wrote a row");
    tb.store
        .undo(UndoTarget::Change(second), tb.clock.now())
        .await
        .unwrap();
    let saved = golden::save_from_run(&tb.deps(), capture, applied.run)
        .await
        .unwrap();
    assert_eq!(saved, golden::SavedGolden::Saved { number: 1 });
    let cases = tb.store.golden_cases().await.unwrap();
    assert_eq!(cases.len(), 1);
    let case = &cases[0];
    assert_eq!(
        case.expected.len(),
        1,
        "the undone update is not part of the expected result"
    );
    assert_eq!(case.expected[0].title, "Repaint the walls");
    assert_eq!(
        case.expected[0].status,
        Some(ItemStatus::Done),
        "the standing update is the item's current state"
    );
    assert_eq!(
        case.items.len(),
        1,
        "the undone record is not in the snapshot either"
    );
    assert_eq!(case.items[0].title, "Repaint the walls");
    assert_eq!(
        case.items[0].status,
        ItemStatus::Open,
        "the snapshot is the item before the standing correction"
    );
}

/// Undoing the correcting run before the press saves no case: every record of
/// the run is undone, so the correction never stood.
#[tokio::test]
async fn undoing_the_correction_before_the_press_saves_no_case() {
    let tb = Testbed::new();
    let (_first, second, run) = file_then_correct(&tb).await;
    tb.store
        .undo(UndoTarget::Run(run), tb.clock.now())
        .await
        .unwrap();
    let saved = golden::save_from_run(&tb.deps(), second, run)
        .await
        .unwrap();
    assert_eq!(saved, golden::SavedGolden::Undone);
    assert!(
        tb.store.golden_cases().await.unwrap().is_empty(),
        "no case is created for an undone correction"
    );
}

/// Golden cases are personal data: a `Sensitive` capture makes a `Sensitive` case.
#[tokio::test]
async fn a_sensitive_capture_makes_a_sensitive_case() {
    let tb = Testbed::new();
    tb.models.answer_json(Role::QuickPass, create_reply());
    let id = tb
        .save_capture_with("remind me to fix the welder pump", Sensitivity::Sensitive)
        .await;
    // File it through the quick pass so the run is attributed and the item exists.
    let outcome = letopis_engine::quick_pass::QuickPass::new(tb.deps())
        .file(id)
        .await
        .unwrap();
    let run = outcome.run.expect("the filing changed something").run;
    let saved = golden::save_from_run(&tb.deps(), id, run).await.unwrap();
    assert_eq!(saved, golden::SavedGolden::Saved { number: 1 });
    let cases = tb.store.golden_cases().await.unwrap();
    assert_eq!(cases[0].sensitivity, Sensitivity::Sensitive);
}

/// A `Sensitive` earlier message makes the whole case `Sensitive`: the sensitivity
/// folds the carried conversation turns' captures too, not just the
/// correcting capture and the items it touches.
#[tokio::test]
async fn a_sensitive_earlier_message_makes_a_sensitive_case() {
    let tb = Testbed::new();
    let earlier = tb
        .save_capture_with("my secret earlier message", Sensitivity::Sensitive)
        .await;
    // A turn before the correcting message, carrying the Sensitive capture.
    let before = tb
        .clock
        .now()
        .saturating_sub(SignedDuration::from_hours(1))
        .unwrap_or(tb.clock.now());
    tb.store
        .add_turn(&Turn {
            id: letopis_core::ids::TurnId::new(),
            channel: "dm".to_string(),
            speaker: Speaker::User,
            text: "my secret earlier message".to_string(),
            capture: Some(earlier),
            sensitivity: Default::default(),
            at: before,
        })
        .await
        .unwrap();
    // The correcting message an hour later, Normal.
    tb.clock.advance(SignedDuration::from_hours(1));
    let correcting = tb.save_enriched_capture("no, it's a task").await;
    // An item the correcting run updates: created a moment ago, then updated.
    let now = tb.clock.now();
    let created = tb
        .store
        .apply(
            ChangeSet {
                run: RunKind::Filing,
                capture: Some(correcting),
                ops: vec![ChangeOp::Create {
                    draft: ItemDraft::new(ItemKind::Task, "Fix the welder pump"),
                    reason: "filed".to_string(),
                }],
                role: Some("quick_pass".to_string()),
                model: Some("scripted".to_string()),
            },
            now,
        )
        .await
        .unwrap();
    let item = created.created(0).unwrap();
    let corrected = tb
        .store
        .apply(
            ChangeSet {
                run: RunKind::Filing,
                capture: Some(correcting),
                ops: vec![ChangeOp::Update {
                    id: item,
                    patch: letopis_core::change::ItemPatch {
                        status: Some(ItemStatus::Done),
                        ..letopis_core::change::ItemPatch::default()
                    },
                    reason: "the owner corrects it".to_string(),
                }],
                role: Some("quick_pass".to_string()),
                model: Some("scripted".to_string()),
            },
            now,
        )
        .await
        .unwrap();
    let saved = golden::save_from_run(&tb.deps(), correcting, corrected.run)
        .await
        .unwrap();
    assert_eq!(saved, golden::SavedGolden::Saved { number: 1 });
    let cases = tb.store.golden_cases().await.unwrap();
    assert_eq!(cases.len(), 1);
    assert_eq!(
        cases[0].sensitivity,
        Sensitivity::Sensitive,
        "the Sensitive earlier message folds into the case"
    );
}

/// The case carries its context: the recent conversation (the turns before the
/// message, raw, oldest first) rides along.
#[tokio::test]
async fn the_case_carries_the_recent_conversation() {
    let tb = Testbed::new();
    tb.models.answer_json(Role::QuickPass, create_reply());
    let id = tb
        .save_enriched_capture("remind me to fix the welder pump")
        .await;
    let outcome = letopis_engine::quick_pass::QuickPass::new(tb.deps())
        .file(id)
        .await
        .unwrap();
    let run = outcome.run.expect("the filing changed something").run;
    // Two turns before the capture: the conversation it came with.
    let before = tb
        .clock
        .now()
        .saturating_sub(SignedDuration::from_hours(1))
        .unwrap_or(tb.clock.now());
    for (i, speaker) in [Speaker::Bayun, Speaker::User].into_iter().enumerate() {
        tb.store
            .add_turn(&Turn {
                id: letopis_core::ids::TurnId::new(),
                channel: "dm".to_string(),
                speaker,
                text: format!("turn {i}"),
                capture: None,
                sensitivity: Default::default(),
                at: before,
            })
            .await
            .unwrap();
    }
    let _saved = golden::save_from_run(&tb.deps(), id, run).await.unwrap();
    let cases = tb.store.golden_cases().await.unwrap();
    assert_eq!(cases[0].conversation.len(), 2);
    assert_eq!(cases[0].conversation[0].speaker, Speaker::Bayun);
    assert_eq!(cases[0].conversation[0].text, "turn 0");
    assert_eq!(cases[0].conversation[1].speaker, Speaker::User);
    assert_eq!(cases[0].conversation[1].text, "turn 1");
}

/// The correction check itself: a change to an item a model run touched within 7
/// days is a correction; the same change when the model's last touch is older than
/// the window, or to an item a user run created, is not.
#[tokio::test]
async fn the_correction_window_and_the_model_run_rule() {
    let tb = Testbed::new();
    let filing_set = |ops: Vec<ChangeOp>| ChangeSet {
        run: RunKind::Filing,
        capture: None,
        ops,
        role: Some("quick_pass".to_string()),
        model: Some("scripted".to_string()),
    };
    let create = |title: &str| {
        vec![ChangeOp::Create {
            draft: ItemDraft::new(ItemKind::Task, title),
            reason: "filed".to_string(),
        }]
    };
    let rename = |id: letopis_core::ids::ItemId, title: &str| {
        vec![ChangeOp::Update {
            id,
            patch: letopis_core::change::ItemPatch {
                title: Some(title.to_string()),
                ..letopis_core::change::ItemPatch::default()
            },
            reason: "the owner corrects it".to_string(),
        }]
    };
    let now = tb.clock.now();
    // A task the model files now, and one it files now that stays untouched.
    let fresh = tb
        .store
        .apply(filing_set(create("Fix the welder pump")), now)
        .await
        .unwrap()
        .created(0)
        .unwrap();
    let old = tb
        .store
        .apply(filing_set(create("Call the dentist")), now)
        .await
        .unwrap()
        .created(0)
        .unwrap();
    // A change two days after the create: within the window, a correction.
    let two_days = now
        .saturating_add(SignedDuration::from_hours(48))
        .unwrap_or(now);
    let applied = tb
        .store
        .apply(
            filing_set(rename(fresh, "Fix the welder pump (again)")),
            two_days,
        )
        .await
        .unwrap();
    assert!(
        golden::corrects_model_item(&tb.deps(), &applied)
            .await
            .unwrap(),
        "a change within the window corrects a model-made item"
    );
    // A change nine days after the create: the model's last touch is older than the
    // window, so it is not a correction.
    let nine_days = now
        .saturating_add(SignedDuration::from_hours(24 * 9))
        .unwrap_or(now);
    let applied = tb
        .store
        .apply(
            filing_set(rename(old, "Call the dentist tomorrow")),
            nine_days,
        )
        .await
        .unwrap();
    assert!(
        !golden::corrects_model_item(&tb.deps(), &applied)
            .await
            .unwrap(),
        "nine days after the create is past the window"
    );
    // A change to an item a user run created: never a correction.
    let user_item = tb.seed(ItemKind::Task, "Water the plants").await;
    let applied = tb
        .store
        .apply(
            filing_set(rename(user_item, "Water the plants tonight")),
            nine_days,
        )
        .await
        .unwrap();
    assert!(
        !golden::corrects_model_item(&tb.deps(), &applied)
            .await
            .unwrap(),
        "a user-made item is not a model-made item"
    );
}

/// The correction check reads in one batch: with `item_history` refused by the
/// hook — the per-item read is down — the check still decides, because the one
/// batched `item_changes` read has its own hook: a model change one day before
/// corrects, one eight days before does not. Without the batch, every history
/// read fails and the check errors.
#[tokio::test]
async fn the_correction_check_uses_one_batched_read() {
    let tb = Testbed::new();
    let store = Arc::new(HookedStore::new(tb.store.clone(), |name| {
        if name == "item_history" {
            Hook::Fail(StoreError::Backend(
                "item_history is down in this test".into(),
            ))
        } else {
            Hook::Pass
        }
    }));
    let mut deps = tb.deps();
    deps.store = store;
    let filing_set = |ops: Vec<ChangeOp>| ChangeSet {
        run: RunKind::Filing,
        capture: None,
        ops,
        role: Some("quick_pass".to_string()),
        model: Some("scripted".to_string()),
    };
    let create = |title: &str| {
        vec![ChangeOp::Create {
            draft: ItemDraft::new(ItemKind::Task, title),
            reason: "filed".to_string(),
        }]
    };
    let rename = |id: letopis_core::ids::ItemId, title: &str| {
        vec![ChangeOp::Update {
            id,
            patch: letopis_core::change::ItemPatch {
                title: Some(title.to_string()),
                ..letopis_core::change::ItemPatch::default()
            },
            reason: "the owner corrects it".to_string(),
        }]
    };
    let now = tb.clock.now();
    // Two tasks the model files now; one is corrected a day later, the other eight.
    let fresh = tb
        .store
        .apply(filing_set(create("Fix the welder pump")), now)
        .await
        .unwrap()
        .created(0)
        .unwrap();
    let old = tb
        .store
        .apply(filing_set(create("Call the dentist")), now)
        .await
        .unwrap()
        .created(0)
        .unwrap();
    let one_day = now
        .saturating_add(SignedDuration::from_hours(24))
        .unwrap_or(now);
    let applied = tb
        .store
        .apply(
            filing_set(rename(fresh, "Fix the welder pump (again)")),
            one_day,
        )
        .await
        .unwrap();
    assert!(
        golden::corrects_model_item(&deps, &applied).await.unwrap(),
        "a model change one day before corrects"
    );
    let eight_days = now
        .saturating_add(SignedDuration::from_hours(24 * 8))
        .unwrap_or(now);
    let applied = tb
        .store
        .apply(
            filing_set(rename(old, "Call the dentist tomorrow")),
            eight_days,
        )
        .await
        .unwrap();
    assert!(
        !golden::corrects_model_item(&deps, &applied).await.unwrap(),
        "a model change eight days before is past the window"
    );
}

/// The per-item filter and the window's border: the batched read carries rows of
/// several items, and each record is judged by **its own** item's previous change —
/// a run updating item A and item B must not judge A by B's rows — and a model change
/// exactly seven days before counts while one microsecond more does not, both sides
/// as the old per-item `item_history` rule had them.
#[tokio::test]
async fn the_per_item_filter_and_the_window_border_are_pinned() {
    let tb = Testbed::new();
    let filing_set = |ops: Vec<ChangeOp>| ChangeSet {
        run: RunKind::Filing,
        capture: None,
        ops,
        role: Some("quick_pass".to_string()),
        model: Some("scripted".to_string()),
    };
    let create = |title: &str| {
        vec![ChangeOp::Create {
            draft: ItemDraft::new(ItemKind::Task, title),
            reason: "filed".to_string(),
        }]
    };
    let rename = |id: letopis_core::ids::ItemId, title: &str| ChangeOp::Update {
        id,
        patch: letopis_core::change::ItemPatch {
            title: Some(title.to_string()),
            ..letopis_core::change::ItemPatch::default()
        },
        reason: "the owner corrects it".to_string(),
    };
    let now = tb.clock.now();
    // A filing run creates item A; a user run an hour later creates item B.
    let a = tb
        .store
        .apply(filing_set(create("Fix the welder pump")), now)
        .await
        .unwrap()
        .created(0)
        .unwrap();
    tb.clock.advance(SignedDuration::from_hours(1));
    let b = tb.seed(ItemKind::Task, "Call the dentist").await;
    // One run an hour later updates both: A is judged by A's own filing row an
    // hour before, never by B's user row — without the per-item filter both records
    // would find B's user row and the check would say false.
    let applied = tb
        .store
        .apply(
            filing_set(vec![
                rename(a, "Fix the welder pump (again)"),
                rename(b, "Call the dentist (again)"),
            ]),
            tb.clock.now(),
        )
        .await
        .unwrap();
    assert!(
        golden::corrects_model_item(&tb.deps(), &applied)
            .await
            .unwrap(),
        "each record is judged by its own item's previous change"
    );
    // The border: a model change exactly seven days before counts…
    let base = tb.clock.now();
    let c = tb
        .store
        .apply(filing_set(create("Water the plants")), base)
        .await
        .unwrap()
        .created(0)
        .unwrap();
    let exact_at = base
        .saturating_add(SignedDuration::from_hours(24 * 7))
        .unwrap_or(base);
    let applied = tb
        .store
        .apply(
            filing_set(vec![rename(c, "Water the plants tonight")]),
            exact_at,
        )
        .await
        .unwrap();
    assert!(
        golden::corrects_model_item(&tb.deps(), &applied)
            .await
            .unwrap(),
        "a model change exactly seven days before counts"
    );
    // …and one microsecond more does not.
    let past_at = exact_at
        .saturating_add(SignedDuration::from_micros(1))
        .unwrap_or(exact_at);
    let d = tb
        .store
        .apply(filing_set(create("Pay the invoice")), base)
        .await
        .unwrap()
        .created(0)
        .unwrap();
    let applied = tb
        .store
        .apply(
            filing_set(vec![rename(d, "Pay the invoice tomorrow")]),
            past_at,
        )
        .await
        .unwrap();
    assert!(
        !golden::corrects_model_item(&tb.deps(), &applied)
            .await
            .unwrap(),
        "a microsecond past the window does not count"
    );
}

/// A `Sensitive` turn with no capture (Bayun's reply, a Hermes turn) makes the case
/// `Sensitive`: the sensitivity folds the carried turns directly.
#[tokio::test]
async fn a_sensitive_turn_without_a_capture_makes_a_sensitive_case() {
    let tb = Testbed::new();
    tb.models.answer_json(Role::QuickPass, create_reply());
    let id = tb
        .save_enriched_capture("remind me to fix the welder pump")
        .await;
    let outcome = letopis_engine::quick_pass::QuickPass::new(tb.deps())
        .file(id)
        .await
        .unwrap();
    let run = outcome.run.expect("the filing changed something").run;
    let before = tb
        .clock
        .now()
        .saturating_sub(SignedDuration::from_hours(1))
        .unwrap_or(tb.clock.now());
    tb.store
        .add_turn(&Turn {
            id: letopis_core::ids::TurnId::new(),
            channel: "dm".to_string(),
            speaker: Speaker::Bayun,
            text: "an answer built from a sensitive item".to_string(),
            capture: None,
            sensitivity: Sensitivity::Sensitive,
            at: before,
        })
        .await
        .unwrap();
    golden::save_from_run(&tb.deps(), id, run).await.unwrap();
    let cases = tb.store.golden_cases().await.unwrap();
    assert_eq!(cases[0].sensitivity, Sensitivity::Sensitive);
}
