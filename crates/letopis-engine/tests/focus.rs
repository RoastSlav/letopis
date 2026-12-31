//! Focus and ranking: the change log becomes a decayed signal, and the signal
//! ranks items for the morning message, the evening review and answers.

// Test code fails loudly on broken preconditions; R6's ban on unwrap/expect/panic is for
// library code (same reason as the testkit's crate-level allow).
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use common::Testbed;
use jiff::civil::Date;
use letopis_core::change::{
    ChangeOp, ChangeSet, ItemDraft, ItemPatch, ItemRef, RunKind, UndoTarget,
};
use letopis_core::ids::ItemId;
use letopis_core::item::{ItemKind, ItemStatus, Origin, Strength, Topic};
use letopis_core::ports::{Clock, ItemRead, KnowledgeWrite};
use letopis_engine::anchors::anchors_today;
use letopis_engine::focus::{FocusSignal, FocusSource, Reason, rank, waiting_met};
use letopis_testkit::fixtures;
use letopis_testkit::fixtures::date;

fn topic(name: &str) -> Topic {
    Topic::parse(name).unwrap()
}

/// Seeds an open task titled `title`, due `due` when given.
async fn seed_task(tb: &Testbed, title: &str, due: Option<Date>) -> ItemId {
    let mut draft = ItemDraft::new(ItemKind::Task, title);
    draft.due = due;
    tb.seed_draft(draft).await
}

/// An item touched today outranks one touched six days ago with the same topics.
#[tokio::test]
async fn touched_today_outranks_touched_six_days_ago() {
    // Arrange: both items, with the same topic, six days before the clock's default start.
    let tb = Testbed::new();
    tb.clock.set(fixtures::ts("2026-12-02T10:00:00Z"));
    let mut fresh = ItemDraft::new(ItemKind::Task, "Fix the welder pump");
    fresh.topics = vec![topic("car")];
    let mut older = ItemDraft::new(ItemKind::Task, "Oil the bike chain");
    older.topics = vec![topic("car")];
    let fresh = tb.seed_draft(fresh).await;
    let older = tb.seed_draft(older).await;
    // Act: today's filing run touches the fresh item.
    tb.clock.set(fixtures::ts("2026-12-08T10:00:00Z"));
    let deps = tb.deps();
    tb.store
        .apply(
            ChangeSet {
                run: RunKind::Filing,
                capture: None,
                ops: vec![ChangeOp::Update {
                    id: fresh,
                    patch: ItemPatch {
                        body: Some("The pump seal is on order.".to_string()),
                        ..ItemPatch::default()
                    },
                    reason: "the user followed up".to_string(),
                }],
                role: None,
                model: None,
            },
            deps.clock.now(),
        )
        .await
        .unwrap();
    let focus = FocusSignal::recent(&deps, deps.clock.now(), 7)
        .await
        .unwrap();
    let fresh_item = tb.store.item(fresh).await.unwrap().unwrap();
    let older_item = tb.store.item(older).await.unwrap().unwrap();
    // Assert: the six-day-old touch still counts, but far less (half-life two days).
    assert!(focus.score(&fresh_item) > focus.score(&older_item));
    assert!(focus.score(&older_item) > 0.0);
}

/// A project mentioned in yesterday's capture lifts an untouched open task in it.
#[tokio::test]
async fn project_touched_yesterday_lifts_an_untouched_task_in_it() {
    // Arrange: the project and its tasks are seeded outside the seven-day window.
    let tb = Testbed::new();
    tb.clock.set(fixtures::ts("2026-11-28T10:00:00Z"));
    let project = tb.seed(ItemKind::Project, "The car").await;
    let mut task = ItemDraft::new(ItemKind::Task, "Fix the brake");
    task.project = Some(ItemRef::Existing(project));
    let task = tb.seed_draft(task).await;
    let other = tb.seed(ItemKind::Task, "Water the plants").await;
    // Act: yesterday's filing run files a capture about the car into the project.
    tb.clock.set(fixtures::ts("2026-12-07T10:00:00Z"));
    let mut filed = ItemDraft::new(ItemKind::Task, "Check the brake fluid");
    filed.project = Some(ItemRef::Existing(project));
    filed.topics = vec![topic("car")];
    let deps = tb.deps();
    tb.store
        .apply(
            ChangeSet {
                run: RunKind::Filing,
                capture: None,
                ops: vec![ChangeOp::Create {
                    draft: filed,
                    reason: "the user mentioned the car".to_string(),
                }],
                role: None,
                model: None,
            },
            deps.clock.now(),
        )
        .await
        .unwrap();
    tb.clock.set(fixtures::ts("2026-12-08T10:00:00Z"));
    let focus = FocusSignal::recent(&deps, deps.clock.now(), 7)
        .await
        .unwrap();
    let task_item = tb.store.item(task).await.unwrap().unwrap();
    let other_item = tb.store.item(other).await.unwrap().unwrap();
    // Assert: the project's weight lifts the untouched task; one day old weighs ~0.71.
    assert!(focus.score(&task_item) > 0.5);
    assert_eq!(focus.score(&other_item), 0.0);
}

/// Closed items never rank; undo and import runs add no focus.
#[tokio::test]
async fn undo_and_import_runs_add_no_focus() {
    let tb = Testbed::new();
    let deps = tb.deps();
    let now = deps.clock.now();
    // An import run today creates an item: the import adds no focus. It starts
    // dormant, as imports do; a dormant item with no focus never ranks — the
    // hold-back applies to dormant items only.
    let mut imported = ItemDraft::new(ItemKind::Task, "Service the car");
    imported.origin = Origin::Imported;
    imported.dormant = true;
    let imported = tb
        .store
        .apply(
            ChangeSet {
                run: RunKind::Import,
                capture: None,
                ops: vec![ChangeOp::Create {
                    draft: imported,
                    reason: "imported from old history".to_string(),
                }],
                role: None,
                model: None,
            },
            now,
        )
        .await
        .unwrap()
        .created(0)
        .unwrap();
    // A user run today, undone right away: the undone change adds no focus either.
    let applied = tb
        .store
        .apply(
            ChangeSet {
                run: RunKind::User,
                capture: None,
                ops: vec![ChangeOp::Create {
                    draft: ItemDraft::new(ItemKind::Task, "Renew the insurance"),
                    reason: "test fixture".to_string(),
                }],
                role: None,
                model: None,
            },
            now,
        )
        .await
        .unwrap();
    let undone = applied.created(0).unwrap();
    tb.store
        .undo(UndoTarget::Run(applied.run), now)
        .await
        .unwrap();
    // A closed item with focus on its topic never ranks either (rank half of test 5).
    let mut closed = ItemDraft::new(ItemKind::Task, "Old chore");
    closed.topics = vec![topic("car")];
    closed.status = Some(ItemStatus::Done);
    let closed = tb.seed_filed(closed).await;
    let focus = FocusSignal::recent(&deps, now, 7).await.unwrap();
    let imported_item = tb.store.item(imported).await.unwrap().unwrap();
    let undone_item = tb.store.item(undone).await.unwrap().unwrap();
    let closed_item = tb.store.item(closed).await.unwrap().unwrap();
    assert_eq!(focus.score(&imported_item), 0.0);
    assert_eq!(focus.score(&undone_item), 0.0);
    assert!(focus.score(&closed_item) > 0.0);
    let ranked = rank(
        vec![closed_item, imported_item, undone_item],
        &focus,
        date("2026-12-08"),
        &[],
    );
    assert!(ranked.is_empty());
}

/// A 2023 imported item scores 0 with no related focus, and > 0 with
/// `OlderWithLink` once a capture today shares its topic.
#[tokio::test]
async fn an_imported_item_needs_focus_to_come_back() {
    let tb = Testbed::new();
    // An import run today creates the old item: the import itself adds no focus.
    let mut draft = ItemDraft::new(ItemKind::Task, "Service the car (2023)");
    draft.origin = Origin::Imported;
    draft.dormant = true;
    draft.topics = vec![topic("car")];
    let imported = tb
        .store
        .apply(
            ChangeSet {
                run: RunKind::Import,
                capture: None,
                ops: vec![ChangeOp::Create {
                    draft,
                    reason: "imported from old history".to_string(),
                }],
                role: None,
                model: None,
            },
            tb.clock.now(),
        )
        .await
        .unwrap()
        .created(0)
        .unwrap();
    let deps = tb.deps();
    let focus = FocusSignal::recent(&deps, deps.clock.now(), 7)
        .await
        .unwrap();
    let item = tb.store.item(imported).await.unwrap().unwrap();
    assert_eq!(focus.score(&item), 0.0);
    assert!(rank(vec![item], &focus, date("2026-12-08"), &[]).is_empty());
    // A capture today shares its topic: the old item comes back, with a stated reason.
    let mut capture_item = ItemDraft::new(ItemKind::Note, "The car makes a noise");
    capture_item.topics = vec![topic("car")];
    tb.store
        .apply(
            ChangeSet {
                run: RunKind::Filing,
                capture: None,
                ops: vec![ChangeOp::Create {
                    draft: capture_item,
                    reason: "the user mentioned the car".to_string(),
                }],
                role: None,
                model: None,
            },
            deps.clock.now(),
        )
        .await
        .unwrap();
    let focus = FocusSignal::recent(&deps, deps.clock.now(), 7)
        .await
        .unwrap();
    let item = tb.store.item(imported).await.unwrap().unwrap();
    assert!(focus.score(&item) > 0.0);
    let ranked = rank(vec![item], &focus, date("2026-12-08"), &[]);
    assert_eq!(ranked.len(), 1);
    assert!(ranked[0].reasons.contains(&Reason::OlderWithLink));
}

/// Due today and overdue beat focus-only items; reasons are set.
#[tokio::test]
async fn due_items_outrank_focus_only_items() {
    // Arrange: the seeds sit outside the seven-day window; the focus comes from a filing
    // three days ago.
    let tb = Testbed::new();
    tb.clock.set(fixtures::ts("2026-11-28T10:00:00Z"));
    let overdue = seed_task(&tb, "Fix the bike chain", Some(date("2026-12-05"))).await;
    let today = seed_task(&tb, "Try Cirrus1-HD", Some(date("2026-12-08"))).await;
    let soon = seed_task(&tb, "Book the dentist", Some(date("2026-12-10"))).await;
    let mut focus_only = ItemDraft::new(ItemKind::Task, "Read about the pump");
    focus_only.topics = vec![topic("car")];
    let focus_only = tb.seed_draft(focus_only).await;
    tb.clock.set(fixtures::ts("2026-12-05T10:00:00Z"));
    let mut capture_item = ItemDraft::new(ItemKind::Note, "The car makes a noise");
    capture_item.topics = vec![topic("car")];
    let deps = tb.deps();
    tb.store
        .apply(
            ChangeSet {
                run: RunKind::Filing,
                capture: None,
                ops: vec![ChangeOp::Create {
                    draft: capture_item,
                    reason: "the user mentioned the car".to_string(),
                }],
                role: None,
                model: None,
            },
            deps.clock.now(),
        )
        .await
        .unwrap();
    // Act: rank for today (2026-12-08).
    tb.clock.set(fixtures::ts("2026-12-08T10:00:00Z"));
    let focus = FocusSignal::recent(&deps, deps.clock.now(), 7)
        .await
        .unwrap();
    let overdue_item = tb.store.item(overdue).await.unwrap().unwrap();
    let today_item = tb.store.item(today).await.unwrap().unwrap();
    let soon_item = tb.store.item(soon).await.unwrap().unwrap();
    let focus_item = tb.store.item(focus_only).await.unwrap().unwrap();
    let ranked = rank(
        vec![focus_item, soon_item, today_item, overdue_item],
        &focus,
        date("2026-12-08"),
        &[],
    );
    // Assert: overdue first, then today, then due soon, then the focus-only item —
    // its focus comes from the car topic, touched on 2026-12-05.
    let ids: Vec<ItemId> = ranked.iter().map(|r| r.item.id).collect();
    assert_eq!(ids, vec![overdue, today, soon, focus_only]);
    assert_eq!(ranked[0].reasons, vec![Reason::Overdue { days: 3 }]);
    assert_eq!(ranked[1].reasons, vec![Reason::DueToday]);
    assert_eq!(ranked[2].reasons, vec![Reason::DueSoon { days: 2 }]);
    assert_eq!(
        ranked[3].reasons,
        vec![Reason::Focus {
            source: FocusSource::Topic(topic("car")),
            day: date("2026-12-05"),
        }]
    );
}

/// Strength sets the base score: promised beats planned beats someday, and a met
/// waiting-on condition adds more.
#[tokio::test]
async fn strength_and_waiting_met_add_their_bonuses() {
    // Arrange: all seeds sit outside the seven-day window, so focus is empty.
    let tb = Testbed::new();
    tb.clock.set(fixtures::ts("2026-11-28T10:00:00Z"));
    let mut promised = ItemDraft::new(ItemKind::Intention, "Send Ivan the photos");
    promised.strength = Some(Strength::Promised);
    let promised = tb.seed_draft(promised).await;
    let mut planned = ItemDraft::new(ItemKind::Intention, "Learn guitar");
    planned.strength = Some(Strength::Planned);
    let planned = tb.seed_draft(planned).await;
    let mut someday = ItemDraft::new(ItemKind::Intention, "Try Cirrus1-HD");
    someday.strength = Some(Strength::Someday);
    let someday = tb.seed_draft(someday).await;
    let mut waiting = ItemDraft::new(ItemKind::Task, "Order the pump seal");
    waiting.waiting_on = Some("the seal in stock".to_string());
    let waiting = tb.seed_draft(waiting).await;
    // Act: rank for today with the waiting item's condition met.
    tb.clock.set(fixtures::ts("2026-12-08T10:00:00Z"));
    let deps = tb.deps();
    let focus = FocusSignal::recent(&deps, deps.clock.now(), 7)
        .await
        .unwrap();
    let promised_item = tb.store.item(promised).await.unwrap().unwrap();
    let planned_item = tb.store.item(planned).await.unwrap().unwrap();
    let someday_item = tb.store.item(someday).await.unwrap().unwrap();
    let waiting_item = tb.store.item(waiting).await.unwrap().unwrap();
    let ranked = rank(
        vec![someday_item, planned_item, promised_item, waiting_item],
        &focus,
        date("2026-12-08"),
        &[waiting],
    );
    // Assert: met waiting-on beats promised beats planned beats someday.
    let ids: Vec<ItemId> = ranked.iter().map(|r| r.item.id).collect();
    assert_eq!(ids, vec![waiting, promised, planned, someday]);
    assert_eq!(ranked[0].reasons, vec![Reason::WaitingMet]);
    assert_eq!(ranked[1].reasons, vec![Reason::Promised]);
    assert!(ranked[2].reasons.is_empty());
    assert!(ranked[3].reasons.is_empty());
}

/// `anchors_today`: overdue first, dormant excluded.
#[tokio::test]
async fn anchors_today_puts_overdue_first_and_skips_dormant() {
    // Arrange: overdue and today items, plus what must not anchor.
    let tb = Testbed::new();
    let overdue = seed_task(&tb, "Fix the bike chain", Some(date("2026-12-05"))).await;
    let today = seed_task(&tb, "Try Cirrus1-HD", Some(date("2026-12-08"))).await;
    let mut intention = ItemDraft::new(ItemKind::Intention, "Learn guitar");
    intention.due = Some(date("2026-12-04"));
    let intention = tb.seed_draft(intention).await;
    // The event shares today's due date; by title it sorts before "Try Cirrus1-HD".
    let mut event = ItemDraft::new(ItemKind::Event, "Dentist visit");
    event.due = Some(date("2026-12-08"));
    let event = tb.seed_draft(event).await;
    let future = seed_task(&tb, "Book the dentist", Some(date("2026-12-09"))).await;
    let mut dormant = ItemDraft::new(ItemKind::Task, "Service the car");
    dormant.due = Some(date("2026-12-05"));
    dormant.dormant = true;
    let dormant = tb.seed_draft(dormant).await;
    let mut done = ItemDraft::new(ItemKind::Task, "Old chore");
    done.due = Some(date("2026-12-01"));
    done.status = Some(ItemStatus::Done);
    let done = tb.seed_draft(done).await;
    let undated = seed_task(&tb, "Water the plants", None).await;
    // Act: today is 2026-12-08.
    let deps = tb.deps();
    let anchors = anchors_today(&deps, date("2026-12-08")).await.unwrap();
    // Assert: earliest due first (overdue before today), ties by title; the rest stay out.
    let ids: Vec<ItemId> = anchors.iter().map(|a| a.id).collect();
    assert_eq!(ids, vec![intention, overdue, event, today]);
    for gone in [future, dormant, done, undated] {
        assert!(!ids.contains(&gone));
    }
}

/// Records a met waiting-on condition the way the quick pass does: an update that
/// sets the item's dormant flag to itself, carrying the `waiting met` reason.
async fn record_met(tb: &Testbed, id: ItemId, condition: &str) {
    tb.store
        .apply(
            ChangeSet {
                run: RunKind::Filing,
                capture: None,
                ops: vec![ChangeOp::Update {
                    id,
                    patch: ItemPatch {
                        dormant: Some(false),
                        ..ItemPatch::default()
                    },
                    reason: format!("waiting met: {condition}"),
                }],
                role: None,
                model: None,
            },
            tb.clock.now(),
        )
        .await
        .unwrap();
}

/// A condition met 2 days ago ranks up ([`Reason::WaitingMet`]); one met
/// 10 days ago does not.
#[tokio::test]
async fn waiting_met_reads_the_seven_day_window() {
    // Arrange: two waiting intentions, met at different times.
    let tb = Testbed::new();
    tb.clock.set(fixtures::ts("2026-11-28T10:00:00Z"));
    let mut fresh_draft = ItemDraft::new(ItemKind::Intention, "New lens");
    fresh_draft.waiting_on = Some("money / bonus".to_string());
    let fresh = tb.seed_draft(fresh_draft).await;
    let mut stale_draft = ItemDraft::new(ItemKind::Intention, "Winter coat");
    stale_draft.waiting_on = Some("a sale".to_string());
    let stale = tb.seed_draft(stale_draft).await;
    // The stale condition was met 10 days before 2026-12-08.
    record_met(&tb, stale, "a sale").await;
    // The fresh condition was met 2 days before it.
    tb.clock.set(fixtures::ts("2026-12-06T10:00:00Z"));
    record_met(&tb, fresh, "money / bonus").await;
    // Act: rank for 2026-12-08.
    tb.clock.set(fixtures::ts("2026-12-08T10:00:00Z"));
    let deps = tb.deps();
    let met = waiting_met(&deps, deps.clock.now(), 7).await.unwrap();
    let focus = FocusSignal::recent(&deps, deps.clock.now(), 7)
        .await
        .unwrap();
    let fresh_item = tb.store.item(fresh).await.unwrap().unwrap();
    let stale_item = tb.store.item(stale).await.unwrap().unwrap();
    let ranked = rank(
        vec![stale_item, fresh_item],
        &focus,
        date("2026-12-08"),
        &met,
    );
    // Assert: only the recent meeting counts.
    assert_eq!(
        met,
        vec![fresh],
        "only the 2-day-old meeting is in the window"
    );
    assert_eq!(ranked[0].item.id, fresh);
    assert!(ranked[0].reasons.contains(&Reason::WaitingMet));
    assert!(!ranked[1].reasons.contains(&Reason::WaitingMet));
}

/// The focus reason names its strongest source and the day it was
/// touched. An item whose project got the only change carries the project's
/// sentence; a plain item touched itself carries its own.
#[tokio::test]
async fn the_focus_reason_names_its_strongest_source() {
    // Arrange: the project and the task sit outside the seven-day window; the
    // only change is a filing inside the project — the task itself is never
    // touched until the second act.
    let tb = Testbed::new();
    tb.clock.set(fixtures::ts("2026-11-28T10:00:00Z"));
    let project = tb.seed(ItemKind::Project, "The car").await;
    let mut task = ItemDraft::new(ItemKind::Task, "Fix the brake");
    task.project = Some(ItemRef::Existing(project));
    let task = tb.seed_draft(task).await;
    // Act 1: yesterday a filing files another task into the project — the
    // project's only touch, and the task's only focus.
    tb.clock.set(fixtures::ts("2026-12-07T10:00:00Z"));
    let deps = tb.deps();
    let mut filed = ItemDraft::new(ItemKind::Task, "Check the brake fluid");
    filed.project = Some(ItemRef::Existing(project));
    tb.store
        .apply(
            ChangeSet {
                run: RunKind::Filing,
                capture: None,
                ops: vec![ChangeOp::Create {
                    draft: filed,
                    reason: "the user mentioned the car".to_string(),
                }],
                role: None,
                model: None,
            },
            deps.clock.now(),
        )
        .await
        .unwrap();
    // Assert 1: the task ranks with the project — the day it was touched.
    tb.clock.set(fixtures::ts("2026-12-08T10:00:00Z"));
    let focus = FocusSignal::recent(&deps, deps.clock.now(), 7)
        .await
        .unwrap();
    let task_item = tb.store.item(task).await.unwrap().unwrap();
    let ranked = rank(vec![task_item], &focus, date("2026-12-08"), &[]);
    assert_eq!(
        ranked[0].reasons,
        vec![Reason::Focus {
            source: FocusSource::Project,
            day: date("2026-12-07"),
        }],
        "the project's sentence, with the day"
    );
    // Act 2: a plain task — no project, no topics — updated today: its own touch
    // is the only focus it has.
    let plain = tb.seed(ItemKind::Task, "Water the plants").await;
    tb.store
        .apply(
            ChangeSet {
                run: RunKind::Filing,
                capture: None,
                ops: vec![ChangeOp::Update {
                    id: plain,
                    patch: ItemPatch {
                        body: Some("Done for now.".to_string()),
                        ..ItemPatch::default()
                    },
                    reason: "the user followed up".to_string(),
                }],
                role: None,
                model: None,
            },
            deps.clock.now(),
        )
        .await
        .unwrap();
    let focus = FocusSignal::recent(&deps, deps.clock.now(), 7)
        .await
        .unwrap();
    let plain_item = tb.store.item(plain).await.unwrap().unwrap();
    let ranked = rank(vec![plain_item], &focus, date("2026-12-08"), &[]);
    // Assert 2: the item's own touch, with today's day.
    assert_eq!(
        ranked[0].reasons,
        vec![Reason::Focus {
            source: FocusSource::Item,
            day: date("2026-12-08"),
        }],
        "the item's own touch is the focus"
    );
}

/// Applies one run of `kind` that updates `id`'s body.
async fn update_in_run(tb: &Testbed, kind: RunKind, id: ItemId) {
    tb.store
        .apply(
            ChangeSet {
                run: kind,
                capture: None,
                ops: vec![ChangeOp::Update {
                    id,
                    patch: ItemPatch {
                        body: Some("Rewritten.".to_string()),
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
        .unwrap();
}

/// Only filing and check runs carry the user's words. A tidy, page or user run
/// (a proposal accept) and a project-summary update add no weight; filing and check do.
#[tokio::test]
async fn only_filing_and_check_runs_add_focus() {
    let tb = Testbed::new();
    tb.clock.set(fixtures::ts("2026-12-07T10:00:00Z"));
    let project = tb.seed(ItemKind::Project, "Home Furnishing").await;
    let mut ids = Vec::new();
    for title in ["tidy", "page", "user", "filing", "check"] {
        ids.push(tb.seed(ItemKind::Task, title).await);
    }
    tb.clock.set(fixtures::ts("2026-12-08T10:00:00Z"));
    // Touch each item in a run of its kind; the project summary is rewritten by a tidy run.
    for (id, kind) in ids.iter().zip([
        RunKind::Tidy,
        RunKind::Page,
        RunKind::User,
        RunKind::Filing,
        RunKind::Check,
    ]) {
        update_in_run(&tb, kind, *id).await;
    }
    update_in_run(&tb, RunKind::Tidy, project).await;
    let deps = tb.deps();
    let focus = FocusSignal::recent(&deps, deps.clock.now(), 7)
        .await
        .unwrap();
    for (n, expect) in [false, false, false, true, true].into_iter().enumerate() {
        let item = tb.store.item(ids[n]).await.unwrap().unwrap();
        assert_eq!(focus.score(&item) > 0.0, expect, "run kind of item {n}");
    }
    // The project's own tidy rewrite adds nothing to the project item itself.
    let project_item = tb.store.item(project).await.unwrap().unwrap();
    assert_eq!(focus.score(&project_item), 0.0);
}

/// A tidy run touching Home Furnishing's items and its
/// project yesterday, with no captures, leaves zero focus on all of them.
#[tokio::test]
async fn a_tidy_night_with_no_captures_gives_no_focus() {
    let tb = Testbed::new();
    tb.clock.set(fixtures::ts("2026-12-01T10:00:00Z"));
    let project = tb.seed(ItemKind::Project, "Home Furnishing").await;
    let mut draft = ItemDraft::new(ItemKind::Task, "Buy a strip light");
    draft.project = Some(ItemRef::Existing(project));
    draft.topics = vec![topic("home-furnishing")];
    let task = tb.seed_draft(draft).await;
    tb.clock.set(fixtures::ts("2026-12-07T23:00:00Z"));
    update_in_run(&tb, RunKind::Tidy, task).await;
    update_in_run(&tb, RunKind::Tidy, project).await;
    tb.clock.set(fixtures::ts("2026-12-08T10:00:00Z"));
    let deps = tb.deps();
    let focus = FocusSignal::recent(&deps, deps.clock.now(), 7)
        .await
        .unwrap();
    for id in [task, project] {
        let item = tb.store.item(id).await.unwrap().unwrap();
        assert_eq!(focus.score(&item), 0.0);
        assert_eq!(focus.strongest(&item), None);
    }
}

/// `item_touched` is the day the item's own entry was last touched by the user's
/// words, not its project's or topic's.
#[tokio::test]
async fn item_touched_is_the_items_own_day() {
    let tb = Testbed::new();
    tb.clock.set(fixtures::ts("2026-12-01T10:00:00Z"));
    let project = tb.seed(ItemKind::Project, "The car").await;
    let mut draft = ItemDraft::new(ItemKind::Task, "Fix the brake");
    draft.project = Some(ItemRef::Existing(project));
    let sibling = tb.seed_draft(draft).await;
    tb.clock.set(fixtures::ts("2026-12-05T10:00:00Z"));
    let mut draft = ItemDraft::new(ItemKind::Task, "Change the oil");
    draft.project = Some(ItemRef::Existing(project));
    let touched = tb.seed_filed(draft).await;
    tb.clock.set(fixtures::ts("2026-12-07T10:00:00Z"));
    update_in_run(&tb, RunKind::Check, touched).await;
    let deps = tb.deps();
    let focus = FocusSignal::recent(&deps, deps.clock.now(), 7)
        .await
        .unwrap();
    assert_eq!(focus.item_touched(touched), Some(date("2026-12-07")));
    assert_eq!(
        focus.item_touched(sibling),
        None,
        "the project's weight is not its own touch"
    );
    assert_eq!(focus.item_touched(project), None);
}
