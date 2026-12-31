//! The evening review: picking the cards, sending them,
//! and acting on the answers. No Discord — the testkit fakes and a recording chat only.

// Test code fails loudly on broken preconditions; R6's ban on unwrap/expect/panic is for
// library code (same reason as the testkit's crate-level allow).
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use common::Testbed;
use jiff::SignedDuration;
use jiff::civil::Date;
use letopis_core::attention::AskSurface;
use letopis_core::change::{
    ChangeOp, ChangeSet, ItemDraft, ItemRef, Relation, RunKind, UndoTarget,
};
use letopis_core::chat::{ButtonAction, CardAction, ChannelRef, MessageRef};
use letopis_core::error::StoreError;
use letopis_core::ids::ItemId;
use letopis_core::item::{ItemKind, ItemStatus, Origin, Strength};
use letopis_core::pages::ME_OWNER_KEY;
use letopis_core::ports::{Clock, ItemRead, KnowledgeWrite, KvStore, ReviewRepo};
use letopis_engine::attention;
use letopis_engine::error::EngineError;
use letopis_engine::focus::FocusSignal;
use letopis_engine::review::{CardReply, EveningReview, act, pick};
use letopis_testkit::fixtures;
use letopis_testkit::fixtures::date;
use letopis_testkit::{Hook, HookedStore};
use serde_json::json;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

/// The fake clock's day before its default (2026-12-08): items created on the review's
/// local day are not candidates, so the tests that want a card seed their
/// items a day earlier and put the clock back.
const YESTERDAY: &str = "2026-12-07T10:00:00Z";
/// Three days before the fake clock's default day: a touch that old is a follow-up
/// (two to seven days).
const THREE_DAYS_AGO: &str = "2026-12-05T10:00:00Z";
/// The fake clock's default day.
const TODAY: &str = "2026-12-08T10:00:00Z";

/// Seeds an open task titled `title`, due `due`.
async fn seed_task_due(tb: &Testbed, title: &str, due: Date) -> ItemId {
    let mut draft = ItemDraft::new(ItemKind::Task, title);
    draft.due = Some(due);
    tb.seed_filed(draft).await
}

/// Seeds an open intention titled `title` with the given strength.
async fn seed_intention(tb: &Testbed, title: &str, strength: Strength) -> ItemId {
    let mut draft = ItemDraft::new(ItemKind::Intention, title);
    draft.strength = Some(strength);
    tb.seed_filed(draft).await
}

/// Seeds an old imported, dormant task on `topic` through an Import run.
async fn seed_imported(tb: &Testbed, title: &str, topic: &str) -> ItemId {
    let mut draft = ItemDraft::new(ItemKind::Task, title);
    draft.origin = Origin::Imported;
    draft.dormant = true;
    draft.topics = vec![fixtures::topic(topic)];
    let set = ChangeSet {
        run: RunKind::Import,
        capture: None,
        ops: vec![ChangeOp::Create {
            draft,
            reason: "imported from old history".to_string(),
        }],
        role: None,
        model: None,
    };
    tb.store
        .apply(set, tb.clock.now())
        .await
        .unwrap()
        .created(0)
        .unwrap()
}

/// Seeds an old imported, dormant task titled `title`, due `due`, on `topic`.
async fn seed_imported_due(tb: &Testbed, title: &str, due: Date, topic: &str) -> ItemId {
    let mut draft = ItemDraft::new(ItemKind::Task, title);
    draft.origin = Origin::Imported;
    draft.dormant = true;
    draft.due = Some(due);
    draft.topics = vec![fixtures::topic(topic)];
    let set = ChangeSet {
        run: RunKind::Import,
        capture: None,
        ops: vec![ChangeOp::Create {
            draft,
            reason: "imported from old history".to_string(),
        }],
        role: None,
        model: None,
    };
    tb.store
        .apply(set, tb.clock.now())
        .await
        .unwrap()
        .created(0)
        .unwrap()
}

/// Files a note on `topic` as a Filing run at the clock's time — recent focus.
async fn file_note(tb: &Testbed, title: &str, topic: &str) {
    let mut draft = ItemDraft::new(ItemKind::Note, title);
    draft.topics = vec![fixtures::topic(topic)];
    let set = ChangeSet {
        run: RunKind::Filing,
        capture: None,
        ops: vec![ChangeOp::Create {
            draft,
            reason: "the user mentioned it".to_string(),
        }],
        role: None,
        model: None,
    };
    tb.store.apply(set, tb.clock.now()).await.unwrap();
}

/// Seeds an open task titled `title`, due `due`, on `topic`.
async fn seed_task_topic(tb: &Testbed, title: &str, due: Option<Date>, topic: &str) -> ItemId {
    let mut draft = ItemDraft::new(ItemKind::Task, title);
    draft.due = due;
    draft.topics = vec![fixtures::topic(topic)];
    tb.seed_filed(draft).await
}

/// Once the cards went out, a `mark_shown` failure is logged and the run
/// completes — a retry would send every card again. A store whose `mark_shown` always
/// fails; everything else delegates to the inner memory store.
#[tokio::test]
async fn a_mark_shown_failure_after_sending_completes() {
    // Arrange: three worth asking — seeded yesterday, so they are not created on the
    // review's local day — and a store whose `mark_shown` fails.
    let tb = Testbed::new();
    tb.clock.set(fixtures::ts(YESTERDAY));
    let first = seed_intention(&tb, "Send Ivan the photos", Strength::Promised).await;
    let second = seed_intention(&tb, "Book the dentist", Strength::Promised).await;
    let third = seed_task_due(&tb, "Fix the bike chain", date("2026-12-05")).await;
    tb.clock.set(fixtures::ts(TODAY));
    let store = Arc::new(HookedStore::new(tb.store.clone(), |name| {
        if name == "mark_shown" {
            Hook::Fail(StoreError::Backend(
                "mark_shown is down in this test".into(),
            ))
        } else {
            Hook::Pass
        }
    }));
    let mut deps = tb.deps();
    deps.store = store;
    let now = deps.clock.now();
    // Act: the evening review sends.
    let sent = EveningReview::new(deps).send(now).await.unwrap();
    // Assert: the cards went out once and the run completed; the failing write landed
    // nowhere, which is the price the review accepts (one item may be asked again).
    assert_eq!(sent, 3, "the cards went out");
    assert_eq!(tb.chat.sent().len(), 1, "the cards are one message");
    let states = tb
        .store
        .review_states(&[first, second, third])
        .await
        .unwrap();
    for state in states {
        assert_eq!(state.shown, 0, "the failing mark_shown wrote nothing");
    }
}

/// A follow-up first, then the promised item; a dormant older item never comes in, even
/// with a filing on its topic today (no older-item slot).
#[tokio::test]
async fn picks_follow_ups_then_promised_and_never_an_old_item() {
    // Arrange: the follow-up is filed three days ago, the promised one outside the window.
    let tb = Testbed::new();
    tb.clock.set(fixtures::ts("2026-11-28T10:00:00Z"));
    let promised = seed_intention(&tb, "Send Ivan the photos", Strength::Promised).await;
    let old1 = seed_imported(&tb, "Service the car (2023)", "car").await;
    let old2 = seed_imported(&tb, "Oil the bike chain (2023)", "car").await;
    tb.clock.set(fixtures::ts(THREE_DAYS_AGO));
    let loop_task = seed_task_topic(&tb, "Fix the brake", None, "car").await;
    // Today: a filing on the car topic would have lifted both old items before.
    tb.clock.set(fixtures::ts("2026-12-08T10:00:00Z"));
    file_note(&tb, "The car makes a noise", "car").await;
    // Act.
    let deps = tb.deps();
    let cards = pick(&deps, deps.clock.now()).await.unwrap();
    // Assert: the follow-up, then the promised item, and no older item.
    let ids: Vec<ItemId> = cards.iter().map(|c| c.item).collect();
    assert_eq!(ids, vec![loop_task, promised], "no old item: {ids:?}");
    assert!(!ids.contains(&old1) && !ids.contains(&old2));
}
/// Snoozed, background and due-today items are never picked.
#[tokio::test]
async fn snoozed_background_and_due_today_are_never_picked() {
    // Arrange: three worth asking (seeded yesterday, so they carry focus but are not
    // created on the review's local day) and three that must stay out:
    // snoozed past now, backgrounded, and due today (the morning had those).
    let tb = Testbed::new();
    let now = tb.clock.now();
    tb.clock.set(fixtures::ts(YESTERDAY));
    let first = seed_intention(&tb, "Send Ivan the photos", Strength::Promised).await;
    let second = seed_intention(&tb, "Book the dentist", Strength::Promised).await;
    let third = seed_task_due(&tb, "Fix the bike chain", date("2026-12-05")).await;
    let snoozed = seed_intention(&tb, "Learn guitar", Strength::Promised).await;
    let backgrounded = seed_intention(&tb, "Try Cirrus1-HD", Strength::Promised).await;
    tb.clock.set(fixtures::ts(TODAY));
    let tomorrow = now
        .checked_add(SignedDuration::from_hours(24))
        .expect("a day later");
    tb.store.snooze(snoozed, tomorrow, now).await.unwrap();
    tb.store
        .set_background(backgrounded, true, now)
        .await
        .unwrap();
    let due_today = seed_task_due(&tb, "Try Cirrus1-HD today", date("2026-12-08")).await;
    // Act.
    let deps = tb.deps();
    let cards = pick(&deps, now).await.unwrap();
    // Assert.
    let ids: Vec<ItemId> = cards.iter().map(|c| c.item).collect();
    for id in [first, second, third] {
        assert!(ids.contains(&id), "{id} is worth asking");
    }
    for id in [snoozed, backgrounded, due_today] {
        assert!(!ids.contains(&id), "{id} stays out of the review");
    }
}

/// Under three candidates the evening is quiet — nothing is sent.
#[tokio::test]
async fn under_three_candidates_sends_nothing() {
    // Arrange: only two are worth asking (seeded yesterday).
    let tb = Testbed::new();
    tb.clock.set(fixtures::ts(YESTERDAY));
    seed_intention(&tb, "Send Ivan the photos", Strength::Promised).await;
    seed_intention(&tb, "Book the dentist", Strength::Promised).await;
    tb.clock.set(fixtures::ts(TODAY));
    let deps = tb.deps();
    let now = deps.clock.now();
    // Act.
    let cards = pick(&deps, now).await.unwrap();
    let sent = EveningReview::new(deps).send(now).await.unwrap();
    // Assert: a quiet evening (no wall of cards).
    assert_eq!(
        cards.len(),
        2,
        "two are worth asking, but below the minimum"
    );
    assert_eq!(sent, 0, "nothing goes out");
    assert!(tb.chat.sent().is_empty(), "the chat got nothing");
}

/// Cards are marked shown, as one message, to the user's channel.
#[tokio::test]
async fn cards_are_marked_shown() {
    // Arrange: three worth asking (seeded yesterday).
    let tb = Testbed::new();
    tb.clock.set(fixtures::ts(YESTERDAY));
    let first = seed_intention(&tb, "Send Ivan the photos", Strength::Promised).await;
    let second = seed_intention(&tb, "Book the dentist", Strength::Promised).await;
    let third = seed_task_due(&tb, "Fix the bike chain", date("2026-12-05")).await;
    tb.clock.set(fixtures::ts(TODAY));
    let deps = tb.deps();
    let now = deps.clock.now();
    // Act.
    let sent = EveningReview::new(deps).send(now).await.unwrap();
    // Assert: one message with the three answer buttons per card, to the home channel.
    assert_eq!(sent, 3, "three cards went out");
    let messages = tb.chat.sent();
    assert_eq!(messages.len(), 1, "the cards are one message");
    assert_eq!(messages[0].channel.0, "dm", "to the owner's channel");
    assert_eq!(
        messages[0].buttons.len(),
        9,
        "each card carries the three buttons"
    );
    // And every card is marked shown.
    let states = tb
        .store
        .review_states(&[first, second, third])
        .await
        .unwrap();
    for state in states {
        assert_eq!(state.shown, 1, "shown once");
        assert_eq!(state.last_shown, Some(now), "with the send time");
    }
}

/// Done on a task makes it `done` and the run is undoable; on an intention it is
/// `achieved`.
#[tokio::test]
async fn done_closes_a_task_and_an_achievement_undoably() {
    // Arrange.
    let tb = Testbed::new();
    let task = tb.seed(ItemKind::Task, "Call the dentist").await;
    let intention = seed_intention(&tb, "Learn guitar", Strength::Planned).await;
    let deps = tb.deps();
    // Act.
    let task_reply = act(&deps, task, CardAction::Done).await.unwrap();
    let intention_reply = act(&deps, intention, CardAction::Done).await.unwrap();
    // Assert: the task is done, the intention achieved.
    assert_eq!(
        tb.store.item(task).await.unwrap().unwrap().status,
        ItemStatus::Done
    );
    assert_eq!(
        tb.store.item(intention).await.unwrap().unwrap().status,
        ItemStatus::Achieved
    );
    assert_eq!(task_reply.text, "Done: Call the dentist.");
    assert_eq!(intention_reply.text, "Done: Learn guitar.");
    // The reply carries the run's undo, and undoing it reopens the task.
    let ButtonAction::Undo(UndoTarget::Run(run)) = task_reply.buttons[0].action else {
        panic!("the Done reply offers the run's undo");
    };
    deps.store
        .undo(UndoTarget::Run(run), deps.clock.now())
        .await
        .unwrap();
    assert_eq!(
        tb.store.item(task).await.unwrap().unwrap().status,
        ItemStatus::Open,
        "undo reopens the task"
    );
}

/// Not now on a recent planned intention lowers it to `someday` and counts one
/// skip; on a 2023 import it goes to the background instead.
#[tokio::test]
async fn not_now_fades_a_recent_intention_and_backgrounds_an_old_import() {
    // Arrange: a recent planned intention and an old imported task.
    let tb = Testbed::new();
    let recent = seed_intention(&tb, "Learn guitar", Strength::Planned).await;
    tb.clock.set(fixtures::ts("2023-06-01T10:00:00Z"));
    let old = seed_imported(&tb, "Service the car", "car").await;
    tb.clock.set(fixtures::ts("2026-12-08T10:00:00Z"));
    let deps = tb.deps();
    // Act.
    let recent_reply = act(&deps, recent, CardAction::NotNow).await.unwrap();
    let old_reply = act(&deps, old, CardAction::NotNow).await.unwrap();
    // Assert: the recent intention steps down to someday, one skip.
    assert_eq!(
        tb.store.item(recent).await.unwrap().unwrap().strength,
        Some(Strength::Someday)
    );
    assert_eq!(recent_reply.text, "OK, not now.");
    let state = tb.store.review_states(&[recent]).await.unwrap().remove(0);
    assert_eq!(state.skips, 1, "one skip counted");
    // The old import goes to the background for good.
    assert!(
        old_reply.text.contains("background"),
        "says so: {}",
        old_reply.text
    );
    let state = tb.store.review_states(&[old]).await.unwrap().remove(0);
    assert!(state.background, "the old item is backgrounded");
}

/// The 4th skip asks "Move this to someday, or drop it?" and changes nothing.
#[tokio::test]
async fn the_fourth_skip_asks_and_changes_nothing() {
    // Arrange: a promised intention, skipped three times (it fades to someday).
    let tb = Testbed::new();
    let intention = seed_intention(&tb, "Learn guitar", Strength::Promised).await;
    let deps = tb.deps();
    for _ in 0..3 {
        act(&deps, intention, CardAction::NotNow).await.unwrap();
    }
    // Act: the 4th skip.
    let reply = act(&deps, intention, CardAction::NotNow).await.unwrap();
    // Assert: the gentle fade asks, with its two choices.
    assert_eq!(reply.text, "Move this to someday, or drop it?");
    let actions: Vec<CardAction> = reply
        .buttons
        .iter()
        .map(|button| match button.action {
            ButtonAction::Card { action, .. } => action,
            _ => panic!("the question carries card buttons"),
        })
        .collect();
    assert_eq!(actions, vec![CardAction::Someday, CardAction::Drop]);
    // Nothing changed on its own: still someday, still open, four skips counted.
    let item = tb.store.item(intention).await.unwrap().unwrap();
    assert_eq!(item.strength, Some(Strength::Someday));
    assert_eq!(item.status, ItemStatus::Open);
    let state = tb
        .store
        .review_states(&[intention])
        .await
        .unwrap()
        .remove(0);
    assert_eq!(state.skips, 4);
}

/// Not doing it on a promised item asks for confirmation first; the confirmed
/// action drops it. A non-promised item drops straight away.
#[tokio::test]
async fn drop_asks_on_a_promised_item_and_drops_otherwise() {
    // Arrange.
    let tb = Testbed::new();
    let promised = seed_intention(&tb, "Send Ivan the photos", Strength::Promised).await;
    let planned = seed_intention(&tb, "Learn guitar", Strength::Planned).await;
    let deps = tb.deps();
    // Act: Not doing it on the promised item asks first.
    let reply = act(&deps, promised, CardAction::Drop).await.unwrap();
    // Assert: not dropped yet; it asks, with one confirm button.
    assert_eq!(
        tb.store.item(promised).await.unwrap().unwrap().status,
        ItemStatus::Open,
        "the promised item is not dropped before confirming"
    );
    assert!(reply.text.contains("promised"), "asks: {}", reply.text);
    assert_eq!(reply.buttons.len(), 1, "one confirm button");
    let ButtonAction::Card {
        action: CardAction::DropConfirmed,
        ..
    } = reply.buttons[0].action
    else {
        panic!("the button confirms the drop");
    };
    // Act: confirmed → dropped.
    let confirmed = act(&deps, promised, CardAction::DropConfirmed)
        .await
        .unwrap();
    // Assert.
    assert_eq!(
        tb.store.item(promised).await.unwrap().unwrap().status,
        ItemStatus::Dropped
    );
    assert_eq!(confirmed.text, "Dropped: Send Ivan the photos.");
    // A non-promised item drops straight away, no question.
    let direct = act(&deps, planned, CardAction::Drop).await.unwrap();
    assert_eq!(
        tb.store.item(planned).await.unwrap().unwrap().status,
        ItemStatus::Dropped
    );
    assert!(
        direct.text.starts_with("Dropped:"),
        "a planned item drops straight away: {}",
        direct.text
    );
}

/// Seeds the user's Person item `name` and points the `me:owner` marker at it.
async fn seed_owner(tb: &Testbed, name: &str) -> ItemId {
    let owner = tb.seed(ItemKind::Person, name).await;
    tb.store
        .kv_set(ME_OWNER_KEY, &json!({ "item": owner }))
        .await
        .unwrap();
    owner
}

/// Seeds one open task whose `person` field is `person` and that has no link.
async fn seed_task_for(tb: &Testbed, title: &str, person: ItemId) -> ItemId {
    let mut draft = ItemDraft::new(ItemKind::Task, title);
    draft.person = Some(ItemRef::Existing(person));
    tb.seed_draft(draft).await
}

/// Links `from` to `to` with `relation` (a user run).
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

/// The drop question: the text says the task is for someone and nothing
/// about who, and the one button confirms the drop.
fn assert_drop_ask(reply: &CardReply) {
    assert!(
        reply.text.contains("is for someone"),
        "asks: {}",
        reply.text
    );
    assert!(
        !reply.text.contains("Ivan"),
        "the question says nothing about who it is for: {}",
        reply.text
    );
    assert_eq!(reply.buttons.len(), 1, "one confirm button");
    let ButtonAction::Card {
        action: CardAction::DropConfirmed,
        ..
    } = reply.buttons[0].action
    else {
        panic!("the button confirms the drop");
    };
}

/// A task made for someone — the `person` field set, no link — asks before
/// dropping, like a promised item does; the confirm button drops it.
#[tokio::test]
async fn dropping_a_task_for_a_person_asks_first() {
    // Arrange: a task for Ivan, who is not the user.
    let tb = Testbed::new();
    seed_owner(&tb, "Azhar").await;
    let ivan = tb.seed(ItemKind::Person, "Ivan Petrov").await;
    let task = seed_task_for(&tb, "Fix the bike chain", ivan).await;
    let deps = tb.deps();
    // Act: Not doing it.
    let reply = act(&deps, task, CardAction::Drop).await.unwrap();
    // Assert: not dropped yet; it asks, with one confirm button.
    assert_eq!(
        tb.store.item(task).await.unwrap().unwrap().status,
        ItemStatus::Open,
        "the task is not dropped before confirming"
    );
    assert_drop_ask(&reply);
    // Act: confirmed → dropped.
    let confirmed = act(&deps, task, CardAction::DropConfirmed).await.unwrap();
    // Assert.
    assert_eq!(
        tb.store.item(task).await.unwrap().unwrap().status,
        ItemStatus::Dropped
    );
    assert_eq!(confirmed.text, "Dropped: Fix the bike chain.");
}

/// A task for the user's own item, or with no person at all, drops at once.
#[tokio::test]
async fn a_task_for_the_owner_or_without_a_person_drops_at_once() {
    let tb = Testbed::new();
    let owner = seed_owner(&tb, "Azhar").await;
    let for_owner = seed_task_for(&tb, "Call the bank", owner).await;
    let plain = tb.seed(ItemKind::Task, "Water the plants").await;
    let deps = tb.deps();
    for (task, title) in [(for_owner, "Call the bank"), (plain, "Water the plants")] {
        let reply = act(&deps, task, CardAction::Drop).await.unwrap();
        assert_eq!(
            tb.store.item(task).await.unwrap().unwrap().status,
            ItemStatus::Dropped,
            "{title} drops at once"
        );
        assert!(
            reply.text.starts_with("Dropped:"),
            "{title} drops straight away: {}",
            reply.text
        );
    }
}

/// A `For` link from the task to a Person item asks too: the link alone,
/// with no `person` field.
#[tokio::test]
async fn a_for_link_to_a_person_asks() {
    let tb = Testbed::new();
    seed_owner(&tb, "Azhar").await;
    let ivan = tb.seed(ItemKind::Person, "Ivan Petrov").await;
    let task = tb.seed(ItemKind::Task, "Send the photos").await;
    link(&tb, task, ivan, Relation::For).await;
    let deps = tb.deps();
    let reply = act(&deps, task, CardAction::Drop).await.unwrap();
    assert_eq!(
        tb.store.item(task).await.unwrap().unwrap().status,
        ItemStatus::Open,
        "the task is not dropped before confirming"
    );
    assert_drop_ask(&reply);
}

/// A link of another relation to a person does not ask: the task is about
/// the person, not for them — it drops at once.
#[tokio::test]
async fn a_link_of_another_relation_to_a_person_drops_at_once() {
    let tb = Testbed::new();
    let ivan = tb.seed(ItemKind::Person, "Ivan Petrov").await;
    let task = tb.seed(ItemKind::Task, "Fix the bike chain").await;
    link(&tb, task, ivan, Relation::About).await;
    let deps = tb.deps();
    let reply = act(&deps, task, CardAction::Drop).await.unwrap();
    assert_eq!(
        tb.store.item(task).await.unwrap().unwrap().status,
        ItemStatus::Dropped
    );
    assert!(
        reply.text.starts_with("Dropped:"),
        "an about link drops straight away: {}",
        reply.text
    );
}

/// A link **to** the task from elsewhere does not ask: the `For` link comes
/// **from** a Person who is not the user into the task; the task itself is for
/// nobody. Taking the other end of such a link would ask, which this test catches.
#[tokio::test]
async fn a_link_to_the_task_from_elsewhere_drops_at_once() {
    let tb = Testbed::new();
    seed_owner(&tb, "Azhar").await;
    let ivan = tb.seed(ItemKind::Person, "Ivan Petrov").await;
    let task = tb.seed(ItemKind::Task, "Fix the bike chain").await;
    link(&tb, ivan, task, Relation::For).await;
    let deps = tb.deps();
    let reply = act(&deps, task, CardAction::Drop).await.unwrap();
    assert_eq!(
        tb.store.item(task).await.unwrap().unwrap().status,
        ItemStatus::Dropped
    );
    assert!(
        reply.text.starts_with("Dropped:"),
        "a link into the task drops straight away: {}",
        reply.text
    );
}

/// A target that is not a person does not ask: the task's `person` field is
/// a project and its `For` link points at another project.
#[tokio::test]
async fn a_task_for_a_project_drops_at_once() {
    let tb = Testbed::new();
    let lab = tb.seed(ItemKind::Project, "Home lab").await;
    let shelf = tb.seed(ItemKind::Project, "Shelf build").await;
    let task = seed_task_for(&tb, "Buy the rack", lab).await;
    link(&tb, task, shelf, Relation::For).await;
    let deps = tb.deps();
    let reply = act(&deps, task, CardAction::Drop).await.unwrap();
    assert_eq!(
        tb.store.item(task).await.unwrap().unwrap().status,
        ItemStatus::Dropped
    );
    assert!(
        reply.text.starts_with("Dropped:"),
        "a project target drops straight away: {}",
        reply.text
    );
}

/// The user by link does not ask: the task's `For` link points at the
/// owner's own Person item.
#[tokio::test]
async fn a_task_for_the_owner_by_link_drops_at_once() {
    let tb = Testbed::new();
    let owner = seed_owner(&tb, "Azhar").await;
    let task = tb.seed(ItemKind::Task, "Review the draft").await;
    link(&tb, task, owner, Relation::For).await;
    let deps = tb.deps();
    let reply = act(&deps, task, CardAction::Drop).await.unwrap();
    assert_eq!(
        tb.store.item(task).await.unwrap().unwrap().status,
        ItemStatus::Dropped
    );
    assert!(
        reply.text.starts_with("Dropped:"),
        "the owner by link drops straight away: {}",
        reply.text
    );
}

/// No owner known, a task with any person asks (the safe side): the marker
/// is absent, so the person cannot be shown to be the user's.
#[tokio::test]
async fn a_task_for_a_person_when_the_owner_is_unknown_asks() {
    let tb = Testbed::new();
    let ivan = tb.seed(ItemKind::Person, "Ivan Petrov").await;
    let task = seed_task_for(&tb, "Fix the bike chain", ivan).await;
    let deps = tb.deps();
    let reply = act(&deps, task, CardAction::Drop).await.unwrap();
    assert_eq!(
        tb.store.item(task).await.unwrap().unwrap().status,
        ItemStatus::Open,
        "the task is not dropped before confirming"
    );
    assert_drop_ask(&reply);
}

/// An archived or merged person item is still a person: the target's status
/// does not change the ask — a merged-away duplicate (Removed) still asks.
#[tokio::test]
async fn a_merged_person_item_is_still_a_person() {
    let tb = Testbed::new();
    let ivan = tb.seed(ItemKind::Person, "Ivan Petrov").await;
    tb.set_status(ivan, ItemStatus::Removed).await;
    let task = seed_task_for(&tb, "Fix the bike chain", ivan).await;
    let deps = tb.deps();
    let reply = act(&deps, task, CardAction::Drop).await.unwrap();
    assert_eq!(
        tb.store.item(task).await.unwrap().unwrap().status,
        ItemStatus::Open,
        "a merged person still asks"
    );
    assert_drop_ask(&reply);
}

/// A failed read of the user is an error of the press, never a silent drop: the kv read behind `owner_item` is down.
#[tokio::test]
async fn a_failed_owner_read_is_an_error_of_the_press() {
    let tb = Testbed::new();
    let ivan = tb.seed(ItemKind::Person, "Ivan Petrov").await;
    let task = seed_task_for(&tb, "Fix the bike chain", ivan).await;
    let store = Arc::new(HookedStore::new(tb.store.clone(), |name| {
        if name == "kv_get" {
            Hook::Fail(StoreError::Backend(
                "the kv store is down in this test".into(),
            ))
        } else {
            Hook::Pass
        }
    }));
    let mut deps = tb.deps();
    deps.store = store;
    let error = act(&deps, task, CardAction::Drop).await.unwrap_err();
    assert!(matches!(error, EngineError::Store(_)), "{error}");
    assert_eq!(
        tb.store.item(task).await.unwrap().unwrap().status,
        ItemStatus::Open,
        "a failed owner read drops nothing"
    );
}

/// A failed read of the links is an error of the press, never a silent drop: the `links` read is down.
#[tokio::test]
async fn a_failed_links_read_is_an_error_of_the_press() {
    let tb = Testbed::new();
    let ivan = tb.seed(ItemKind::Person, "Ivan Petrov").await;
    let task = seed_task_for(&tb, "Fix the bike chain", ivan).await;
    let store = Arc::new(HookedStore::new(tb.store.clone(), |name| {
        if name == "links" {
            Hook::Fail(StoreError::Backend(
                "the links read is down in this test".into(),
            ))
        } else {
            Hook::Pass
        }
    }));
    let mut deps = tb.deps();
    deps.store = store;
    let error = act(&deps, task, CardAction::Drop).await.unwrap_err();
    assert!(matches!(error, EngineError::Store(_)), "{error}");
    assert_eq!(
        tb.store.item(task).await.unwrap().unwrap().status,
        ItemStatus::Open,
        "a failed links read drops nothing"
    );
}

/// A failed read of the person is an error of the press, never a silent drop: the item read of the `person` target is down — the task's own read
/// (the first) goes through, the second does not.
#[tokio::test]
async fn a_failed_person_read_is_an_error_of_the_press() {
    let tb = Testbed::new();
    let ivan = tb.seed(ItemKind::Person, "Ivan Petrov").await;
    let task = seed_task_for(&tb, "Fix the bike chain", ivan).await;
    let calls = Arc::new(AtomicUsize::new(0));
    let counter = calls.clone();
    let store = Arc::new(HookedStore::new(tb.store.clone(), move |name| {
        if name == "item" && counter.fetch_add(1, Ordering::SeqCst) == 1 {
            Hook::Fail(StoreError::Backend(
                "the person read is down in this test".into(),
            ))
        } else {
            Hook::Pass
        }
    }));
    let mut deps = tb.deps();
    deps.store = store;
    let error = act(&deps, task, CardAction::Drop).await.unwrap_err();
    assert!(matches!(error, EngineError::Store(_)), "{error}");
    assert_eq!(
        tb.store.item(task).await.unwrap().unwrap().status,
        ItemStatus::Open,
        "a failed person read drops nothing"
    );
}

/// "Someday" on a task has no strength to lower, so it moves the task to the
/// background for good — the review never asks about it again. An intention keeps
/// the strength behaviour and is not backgrounded.
#[tokio::test]
async fn someday_on_a_task_moves_it_to_the_background() {
    // Arrange: three tasks and an intention worth asking (seeded yesterday, so they
    // carry focus — keeps items created on the review's local day out).
    let tb = Testbed::new();
    tb.clock.set(fixtures::ts(THREE_DAYS_AGO));
    let task = tb
        .seed_filed(ItemDraft::new(ItemKind::Task, "Call the dentist"))
        .await;
    let other1 = tb
        .seed_filed(ItemDraft::new(ItemKind::Task, "Fix the bike chain"))
        .await;
    let other2 = tb
        .seed_filed(ItemDraft::new(ItemKind::Task, "Water the plants"))
        .await;
    let intention = seed_intention(&tb, "Learn guitar", Strength::Promised).await;
    tb.clock.set(fixtures::ts(TODAY));
    let deps = tb.deps();
    // Act: "Move to someday" on the task.
    let reply = act(&deps, task, CardAction::Someday).await.unwrap();
    // Assert: the reply is as before, and the task is in the background.
    assert_eq!(reply.text, "OK, I'll keep it as a someday.");
    let state = tb.store.review_states(&[task]).await.unwrap().remove(0);
    assert!(
        state.background,
        "a task has no strength: it goes to the background"
    );
    // The next review does not ask about it again; the others still are.
    let cards = pick(&deps, deps.clock.now()).await.unwrap();
    let ids: Vec<ItemId> = cards.iter().map(|c| c.item).collect();
    assert!(
        !ids.contains(&task),
        "the backgrounded task is not picked again"
    );
    for id in [other1, other2, intention] {
        assert!(ids.contains(&id), "{id} is still worth asking");
    }
    // An intention keeps the old behaviour: strength someday, not backgrounded.
    act(&deps, intention, CardAction::Someday).await.unwrap();
    assert_eq!(
        tb.store.item(intention).await.unwrap().unwrap().strength,
        Some(Strength::Someday)
    );
    let state = tb
        .store
        .review_states(&[intention])
        .await
        .unwrap()
        .remove(0);
    assert!(!state.background, "an intention is not backgrounded");
}

/// A review answer does not feed the focus signal back — the answered item
/// does not come back with `Reason::Focus` — and a someday intention stops being asked
/// about at all.
#[tokio::test]
async fn a_review_answer_does_not_refocus_and_someday_stops_asking() {
    // Arrange: a promised intention seeded outside the seven-day focus window — only
    // an answer's weight could bring it back — and two planned intentions seeded at
    // the clock's time (so each carries the creation focus weight of 1.0).
    let tb = Testbed::new();
    tb.clock.set(fixtures::ts("2026-11-28T10:00:00Z"));
    let promised = seed_intention(&tb, "Send Ivan the photos", Strength::Promised).await;
    tb.clock.set(fixtures::ts("2026-12-08T10:00:00Z"));
    let now = tb.clock.now();
    let answered = seed_intention(&tb, "Learn guitar", Strength::Planned).await;
    let faded = seed_intention(&tb, "Try Cirrus1-HD", Strength::Planned).await;
    let deps = tb.deps();
    let before = FocusSignal::recent(&deps, now, 7).await.unwrap();
    assert_eq!(
        before.score(&tb.store.item(answered).await.unwrap().unwrap()),
        1.0,
        "the seed's create gives the item focus weight"
    );
    // Act: Not now on the promised one (it stays non-someday: promised steps down to
    // planned), Not now on the first planned one (it steps down to someday), Someday
    // on the second.
    act(&deps, promised, CardAction::NotNow).await.unwrap();
    act(&deps, answered, CardAction::NotNow).await.unwrap();
    act(&deps, faded, CardAction::Someday).await.unwrap();
    // Assert 1: the answers added no focus weight — the seeded items keep the seed's
    // weight, and the promised one, outside the window, keeps zero.
    let after = FocusSignal::recent(&deps, now, 7).await.unwrap();
    for id in [answered, faded] {
        assert_eq!(
            after.score(&tb.store.item(id).await.unwrap().unwrap()),
            1.0,
            "the review answer must not feed the focus signal"
        );
    }
    assert_eq!(
        after.score(&tb.store.item(promised).await.unwrap().unwrap()),
        0.0,
        "the answer adds no focus to the promised one either"
    );
    // Assert 2: a day later none is picked — the answered and the faded ones are
    // someday, and the promised one has no focus and no strength bonus left, so no
    // reason brings it back.
    tb.clock.advance(SignedDuration::from_hours(24));
    let cards = pick(&deps, deps.clock.now()).await.unwrap();
    let ids: Vec<ItemId> = cards.iter().map(|c| c.item).collect();
    assert!(
        !ids.contains(&answered),
        "the answered item does not come back: {ids:?}"
    );
    assert!(
        !ids.contains(&faded),
        "a someday intention is not asked about: {ids:?}"
    );
    assert!(
        !ids.contains(&promised),
        "the answered promised intention does not come back by focus: {ids:?}"
    );
}

/// Not now fades strength but does not confirm — the item keeps its
/// provenance and stays in the quick pass's WAITING ON section.
#[tokio::test]
async fn not_now_leaves_provenance_and_waiting_on_alone() {
    // Arrange: an intention waiting on a condition.
    let tb = Testbed::new();
    let mut draft = ItemDraft::new(ItemKind::Intention, "New lens");
    draft.strength = Some(Strength::Planned);
    draft.waiting_on = Some("money / bonus".to_string());
    let id = tb.seed_draft(draft).await;
    let deps = tb.deps();
    let before = tb.store.item(id).await.unwrap().unwrap();
    // Act: Not now on the waiting-on intention.
    act(&deps, id, CardAction::NotNow).await.unwrap();
    // Assert: the strength steps down, the provenance does not move — fading is not
    // approval, and `Confirmed` would hide the item from WAITING ON for good.
    let after = tb.store.item(id).await.unwrap().unwrap();
    assert_eq!(after.strength, Some(Strength::Someday));
    assert_eq!(
        after.provenance, before.provenance,
        "fading is not approval"
    );
    // And the quick pass still shows the item in its WAITING ON section.
    let capture = tb.load(tb.save_enriched_capture("any message").await).await;
    let ctx = letopis_engine::context::assemble(&deps, &capture)
        .await
        .unwrap();
    assert!(
        ctx.waiting.iter().any(|waiting| waiting.id == id),
        "the item still appears in the WAITING ON section"
    );
}

/// Two old dormant tasks, both overdue, on a hot topic never become cards (the
/// older-item slot is gone; they come back when the user mentions them).
#[tokio::test]
async fn dormant_items_never_come_in_even_overdue_on_a_hot_topic() {
    // Arrange: the seeds sit outside the window; today's filing on the topic lifts them.
    let tb = Testbed::new();
    tb.clock.set(fixtures::ts("2026-11-28T10:00:00Z"));
    let old1 = seed_imported_due(&tb, "Service the car (2023)", date("2026-12-01"), "car").await;
    let old2 = seed_imported_due(&tb, "Oil the bike chain (2023)", date("2026-12-02"), "car").await;
    tb.clock.set(fixtures::ts("2026-12-08T10:00:00Z"));
    file_note(&tb, "The car makes a noise", "car").await;
    // Act.
    let deps = tb.deps();
    let cards = pick(&deps, deps.clock.now()).await.unwrap();
    // Assert.
    let ids: Vec<ItemId> = cards.iter().map(|c| c.item).collect();
    assert!(!ids.contains(&old1) && !ids.contains(&old2), "{ids:?}");
}

/// An awake imported item is a normal item: overdue, it gets its card, while dormant ones
/// stay out.
#[tokio::test]
async fn an_awake_imported_item_is_a_normal_card_and_dormant_ones_stay_out() {
    // Arrange: an awake imported task, overdue, and two dormant imported tasks, overdue
    // on the car topic that today's filing touches.
    let tb = Testbed::new();
    tb.clock.set(fixtures::ts("2026-11-28T10:00:00Z"));
    let mut awake = ItemDraft::new(ItemKind::Task, "Service the car (2023)");
    awake.origin = Origin::Imported;
    awake.dormant = false;
    awake.due = Some(date("2026-12-01"));
    let awake = tb.seed_draft(awake).await;
    let dormant1 =
        seed_imported_due(&tb, "Oil the bike chain (2023)", date("2026-12-02"), "car").await;
    let dormant2 = seed_imported_due(&tb, "True the wheel (2023)", date("2026-12-03"), "car").await;
    tb.clock.set(fixtures::ts("2026-12-08T10:00:00Z"));
    file_note(&tb, "The car makes a noise", "car").await;
    // Act.
    let deps = tb.deps();
    let cards = pick(&deps, deps.clock.now()).await.unwrap();
    // Assert.
    let ids: Vec<ItemId> = cards.iter().map(|c| c.item).collect();
    assert!(
        ids.contains(&awake),
        "the awake item is a normal card: {ids:?}"
    );
    assert!(
        !ids.contains(&dormant1) && !ids.contains(&dormant2),
        "{ids:?}"
    );
}

/// A review card carries its source — the item's link when it has one,
/// so a question about the card can be answered later.
#[tokio::test]
async fn a_review_card_carries_its_link() {
    let tb = Testbed::new();
    tb.clock.set(fixtures::ts(THREE_DAYS_AGO));
    let mut draft = ItemDraft::new(ItemKind::Task, "Fix the sensor");
    draft.url = Some("https://shop.example/sensor".to_string());
    let with_url = tb.seed_filed(draft).await;
    seed_intention(&tb, "Book the dentist", Strength::Planned).await;
    seed_intention(&tb, "Send Ivan the photos", Strength::Planned).await;
    tb.clock.set(fixtures::ts(TODAY));
    let deps = tb.deps();
    let cards = pick(&deps, deps.clock.now()).await.unwrap();
    let card = cards
        .iter()
        .find(|card| card.item == with_url)
        .expect("the card is picked");
    assert!(
        card.text.contains("https://shop.example/sensor"),
        "the card carries its link: {}",
        card.text
    );
}

/// An item asked in the last three days and not answered is not asked again —
/// until the window passes.
#[tokio::test]
async fn an_unanswered_ask_keeps_the_item_out_for_three_days() {
    let tb = Testbed::new();
    tb.clock.set(fixtures::ts(YESTERDAY));
    let asked = seed_intention(&tb, "Send Ivan the photos", Strength::Promised).await;
    let other = seed_intention(&tb, "Book the dentist", Strength::Promised).await;
    tb.clock.set(fixtures::ts(TODAY));
    let deps = tb.deps();
    // Act 1: an ask on the item, today, unanswered.
    attention::record_ask(&deps, AskSurface::Review, Some(asked), None, None)
        .await
        .unwrap();
    let cards = pick(&deps, deps.clock.now()).await.unwrap();
    let ids: Vec<ItemId> = cards.iter().map(|c| c.item).collect();
    assert!(
        !ids.contains(&asked),
        "asked and unanswered: not picked again: {ids:?}"
    );
    assert!(ids.contains(&other), "the unasked one still is: {ids:?}");
    // Act 2: four days later the window has passed.
    tb.clock.advance(SignedDuration::from_hours(24 * 4));
    let cards = pick(&deps, deps.clock.now()).await.unwrap();
    let ids: Vec<ItemId> = cards.iter().map(|c| c.item).collect();
    assert!(ids.contains(&asked), "the window passed: {ids:?}");
}

/// A "Not now" answer keeps the item out for seven days — until the window
/// passes.
#[tokio::test]
async fn a_not_now_answer_keeps_the_item_out_for_seven_days() {
    let tb = Testbed::new();
    tb.clock.set(fixtures::ts(YESTERDAY));
    let asked = seed_intention(&tb, "Send Ivan the photos", Strength::Promised).await;
    let other = seed_intention(&tb, "Book the dentist", Strength::Promised).await;
    tb.clock.set(fixtures::ts(TODAY));
    let deps = tb.deps();
    attention::record_ask(&deps, AskSurface::Review, Some(asked), None, None)
        .await
        .unwrap();
    attention::record_answer(&deps, AskSurface::Review, Some(asked), None, "notnow")
        .await
        .unwrap();
    let cards = pick(&deps, deps.clock.now()).await.unwrap();
    let ids: Vec<ItemId> = cards.iter().map(|c| c.item).collect();
    assert!(
        !ids.contains(&asked),
        "answered Not now: not picked again: {ids:?}"
    );
    assert!(ids.contains(&other), "the unasked one still is: {ids:?}");
    // Eight days later: outside the window.
    tb.clock.advance(SignedDuration::from_hours(24 * 8));
    let cards = pick(&deps, deps.clock.now()).await.unwrap();
    let ids: Vec<ItemId> = cards.iter().map(|c| c.item).collect();
    assert!(ids.contains(&asked), "the window passed: {ids:?}");
}

/// The block lifts when something new happened since the ask — the item
/// became overdue. Both an unanswered ask and a "Not now" answer lift it.
#[tokio::test]
async fn becoming_overdue_lifts_the_block() {
    let tb = Testbed::new();
    let deps = tb.deps();
    // Two days ago: due tomorrow (due soon then). Asked — one answered "Not now",
    // one left unanswered.
    tb.clock.set(fixtures::ts("2026-12-06T10:00:00Z"));
    let mut draft = ItemDraft::new(ItemKind::Task, "Fix the bike chain");
    draft.due = Some(date("2026-12-07"));
    let answered = tb.seed_draft(draft.clone()).await;
    let unanswered = tb.seed_draft(draft).await;
    attention::record_ask(&deps, AskSurface::Review, Some(answered), None, None)
        .await
        .unwrap();
    attention::record_answer(&deps, AskSurface::Review, Some(answered), None, "notnow")
        .await
        .unwrap();
    attention::record_ask(&deps, AskSurface::Review, Some(unanswered), None, None)
        .await
        .unwrap();
    // Today the due date is past: overdue now, due soon then — the block lifts.
    tb.clock.set(fixtures::ts(TODAY));
    let cards = pick(&deps, deps.clock.now()).await.unwrap();
    let ids: Vec<ItemId> = cards.iter().map(|c| c.item).collect();
    assert!(
        ids.contains(&answered),
        "overdue since a Not now: picked: {ids:?}"
    );
    assert!(
        ids.contains(&unanswered),
        "overdue since an unanswered ask: picked: {ids:?}"
    );
}

/// The block lifts when the item's wait was met since the ask — the change
/// log's met record, after it.
#[tokio::test]
async fn a_met_wait_lifts_the_block() {
    let tb = Testbed::new();
    let deps = tb.deps();
    // Two days ago: an intention waiting on a condition, asked and answered "Not now".
    tb.clock.set(fixtures::ts("2026-12-06T10:00:00Z"));
    let mut draft = ItemDraft::new(ItemKind::Intention, "New lens");
    draft.strength = Some(Strength::Planned);
    draft.waiting_on = Some("money / bonus".to_string());
    let item = tb.seed_filed(draft).await;
    attention::record_ask(&deps, AskSurface::Review, Some(item), None, None)
        .await
        .unwrap();
    attention::record_answer(&deps, AskSurface::Review, Some(item), None, "notnow")
        .await
        .unwrap();
    // Today: the wait is met — a change-log row with the waiting-met reason.
    tb.clock.set(fixtures::ts(TODAY));
    let set = ChangeSet {
        run: RunKind::User,
        capture: None,
        ops: vec![ChangeOp::Update {
            id: item,
            patch: letopis_core::change::ItemPatch {
                waiting_on: Some(None),
                ..Default::default()
            },
            reason: format!(
                "{}money / bonus arrived",
                letopis_engine::focus::WAITING_MET_REASON
            ),
        }],
        role: None,
        model: None,
    };
    tb.store.apply(set, tb.clock.now()).await.unwrap();
    let cards = pick(&deps, deps.clock.now()).await.unwrap();
    let ids: Vec<ItemId> = cards.iter().map(|c| c.item).collect();
    assert!(ids.contains(&item), "the met wait lifts the block: {ids:?}");
}

/// An item created on the review's local day is not a candidate — the morning
/// and the day's work already spoke of it.
#[tokio::test]
async fn items_created_on_the_review_day_are_not_candidates() {
    let tb = Testbed::new();
    tb.clock.set(fixtures::ts(YESTERDAY));
    let yesterday = seed_intention(&tb, "Book the dentist", Strength::Promised).await;
    tb.clock.set(fixtures::ts(TODAY));
    let today = seed_intention(&tb, "Send Ivan the photos", Strength::Promised).await;
    let deps = tb.deps();
    let cards = pick(&deps, deps.clock.now()).await.unwrap();
    let ids: Vec<ItemId> = cards.iter().map(|c| c.item).collect();
    assert!(
        !ids.contains(&today),
        "created on the review's local day: {ids:?}"
    );
    assert!(ids.contains(&yesterday), "created yesterday: {ids:?}");
}

/// at most two cards from the same project per evening.
#[tokio::test]
async fn at_most_two_cards_from_the_same_project() {
    let tb = Testbed::new();
    tb.clock.set(fixtures::ts(THREE_DAYS_AGO));
    let project = tb.seed(ItemKind::Project, "The car").await;
    let mut in_project = Vec::new();
    for n in 1..=3 {
        let mut draft = ItemDraft::new(ItemKind::Task, format!("Car task {n}"));
        draft.project = Some(letopis_core::change::ItemRef::Existing(project));
        in_project.push(tb.seed_filed(draft).await);
    }
    let outside = tb
        .seed_filed(ItemDraft::new(ItemKind::Task, "Water the plants"))
        .await;
    tb.clock.set(fixtures::ts(TODAY));
    let deps = tb.deps();
    let cards = pick(&deps, deps.clock.now()).await.unwrap();
    let mut from_project = 0;
    for card in &cards {
        let item = tb
            .store
            .item(card.item)
            .await
            .unwrap()
            .expect("the card's item");
        if item.project == Some(project) {
            from_project += 1;
        }
    }
    assert_eq!(
        from_project,
        2,
        "at most two cards from the same project: {:?}",
        cards.iter().map(|c| c.item).collect::<Vec<_>>()
    );
    assert!(
        cards.iter().any(|card| card.item == outside),
        "the one outside the project still goes out"
    );
}

/// The evening's budget is what is left of the day's asking budget after the
/// other surfaces — never more than the review's own five.
#[tokio::test]
async fn the_review_takes_what_is_left_of_the_day() {
    // Four proposal asks today: the review's room is 8 − 4 = 4.
    let tb = Testbed::new();
    tb.clock.set(fixtures::ts(YESTERDAY));
    for n in 1..=6 {
        seed_intention(&tb, &format!("Intention {n}"), Strength::Promised).await;
    }
    tb.clock.set(fixtures::ts(TODAY));
    let deps = tb.deps();
    for _ in 0..4 {
        attention::record_ask(&deps, AskSurface::Proposal, None, None, None)
            .await
            .unwrap();
    }
    let cards = pick(&deps, deps.clock.now()).await.unwrap();
    assert_eq!(cards.len(), 4, "what is left of the day's 8");
    // Nothing else used the day: the review's five, and never more.
    let tb = Testbed::new();
    tb.clock.set(fixtures::ts(YESTERDAY));
    for n in 1..=6 {
        seed_intention(&tb, &format!("Intention {n}"), Strength::Promised).await;
    }
    tb.clock.set(fixtures::ts(TODAY));
    let deps = tb.deps();
    let cards = pick(&deps, deps.clock.now()).await.unwrap();
    assert_eq!(cards.len(), 5, "never more than the review's five");
}

/// The cards that go out are asks on the ledger, and a button press answers
/// them — the same ledger the review reads to keep off what was asked.
#[tokio::test]
async fn sending_records_asks_and_pressing_answers_them() {
    let tb = Testbed::new();
    tb.clock.set(fixtures::ts(YESTERDAY));
    let first = seed_intention(&tb, "Send Ivan the photos", Strength::Promised).await;
    // Two more worth asking, so three cards go out (the quiet-evening minimum).
    seed_intention(&tb, "Book the dentist", Strength::Promised).await;
    seed_task_due(&tb, "Fix the bike chain", date("2026-12-05")).await;
    tb.clock.set(fixtures::ts(TODAY));
    let deps = tb.deps();
    let sent = EveningReview::new(deps.clone())
        .send(deps.clock.now())
        .await
        .unwrap();
    assert_eq!(sent, 3, "three cards went out");
    assert_eq!(
        attention::asks_today(&deps, std::slice::from_ref(&AskSurface::Review))
            .await
            .unwrap(),
        3,
        "the cards are asks on the ledger"
    );
    // Act: Done on the first card.
    act(&deps, first, CardAction::Done).await.unwrap();
    // Assert: the press answered the ask with the button's name.
    let asked = attention::recently_asked(&deps, Some(first), None, 7)
        .await
        .unwrap();
    assert_eq!(asked.len(), 1, "the card's ask");
    assert_eq!(asked[0].answer.as_deref(), Some("done"));
    assert!(asked[0].answered_at.is_some(), "the press is stamped");
    // The three went out tonight: unanswered, they are not asked again — the same
    // cards do not come back night after night (the simulation's problem 2).
    let cards = pick(&deps, deps.clock.now()).await.unwrap();
    assert!(
        cards.is_empty(),
        "asked tonight and unanswered: none asked again: {:?}",
        cards.iter().map(|c| c.item).collect::<Vec<_>>()
    );
}

/// The block lifts when the item became due soon since the ask —
/// its due state is stronger today than on the ask's day.
#[tokio::test]
async fn becoming_due_soon_lifts_the_block() {
    let tb = Testbed::new();
    let deps = tb.deps();
    // Two days ago: the item was asked and answered "Not now"; its due date was
    // more than three days out then — no due state.
    tb.clock.set(fixtures::ts("2026-12-06T10:00:00Z"));
    let mut draft = ItemDraft::new(ItemKind::Task, "Fix the bike chain");
    draft.due = Some(date("2026-12-10"));
    let item = tb.seed_filed(draft).await;
    attention::record_ask(&deps, AskSurface::Review, Some(item), None, None)
        .await
        .unwrap();
    attention::record_answer(&deps, AskSurface::Review, Some(item), None, "notnow")
        .await
        .unwrap();
    // Today: the due date is two days out — due soon now, nothing then.
    tb.clock.set(fixtures::ts(TODAY));
    let cards = pick(&deps, deps.clock.now()).await.unwrap();
    let ids: Vec<ItemId> = cards.iter().map(|c| c.item).collect();
    assert!(
        ids.contains(&item),
        "due soon since the ask: picked: {ids:?}"
    );
}

/// Done and Not doing it end the blocking — the item's status
/// closes it and its ask is answered, so the review never asks again; the
/// asked-and-open one stays blocked.
#[tokio::test]
async fn done_and_drop_end_the_blocking() {
    let tb = Testbed::new();
    let deps = tb.deps();
    tb.clock.set(fixtures::ts(YESTERDAY));
    let done_item = seed_intention(&tb, "Learn guitar", Strength::Promised).await;
    // Not promised: "Not doing it" drops it at once, no confirmation step.
    let dropped_item = seed_intention(&tb, "Book the dentist", Strength::Planned).await;
    let open_item = seed_intention(&tb, "Send Ivan the photos", Strength::Promised).await;
    tb.clock.set(fixtures::ts(TODAY));
    for item in [done_item, dropped_item, open_item] {
        attention::record_ask(&deps, AskSurface::Review, Some(item), None, None)
            .await
            .unwrap();
    }
    // Act: Done on one, Not doing it on another; the third stays open.
    act(&deps, done_item, CardAction::Done).await.unwrap();
    act(&deps, dropped_item, CardAction::Drop).await.unwrap();
    // Assert: the drop really dropped — the blocking ended by the status, not by
    // a confirmation left hanging.
    assert_eq!(
        tb.store.item(dropped_item).await.unwrap().unwrap().status,
        ItemStatus::Dropped,
        "Not doing it dropped it"
    );
    // And none of the three is a card — the closed ones are not candidates, the
    // open one is blocked.
    let cards = pick(&deps, deps.clock.now()).await.unwrap();
    assert!(
        cards.is_empty(),
        "the closed ones are not candidates and the open one is blocked: {:?}",
        cards.iter().map(|c| c.item).collect::<Vec<_>>()
    );
    for (item, answer) in [(done_item, "done"), (dropped_item, "drop")] {
        let asks = attention::recently_asked(&deps, Some(item), None, 7)
            .await
            .unwrap();
        assert_eq!(
            asks[0].answer.as_deref(),
            Some(answer),
            "the ask is answered {answer:?}"
        );
    }
}

/// A ledger failure is logged, never fails the button — the
/// action goes through even when the answer cannot be recorded.
#[tokio::test]
async fn a_failing_ledger_write_still_performs_the_action() {
    let tb = Testbed::new();
    let deps = tb.deps();
    let item = tb.seed(ItemKind::Task, "Call the dentist").await;
    // Arrange: the card's ask is on the ledger, so the press has an answer to
    // record — without it `record_answer` finds nothing and the fault never fires.
    attention::record_ask(&deps, AskSurface::Review, Some(item), None, None)
        .await
        .unwrap();
    let calls = Arc::new(AtomicUsize::new(0));
    let counter = calls.clone();
    let store = Arc::new(HookedStore::new(tb.store.clone(), move |name| {
        if name == "record_answer" {
            counter.fetch_add(1, Ordering::SeqCst);
            Hook::Fail(StoreError::Backend(
                "record_answer is down in this test".into(),
            ))
        } else {
            Hook::Pass
        }
    }));
    let mut deps = tb.deps();
    deps.store = store;
    // Act: Done on the item.
    let reply = act(&deps, item, CardAction::Done).await.unwrap();
    // Assert: the ledger write was attempted (once) and failed, the item is done
    // and the reply is the usual one — the ledger's failure changed nothing the
    // owner sees.
    assert_eq!(
        calls.load(Ordering::SeqCst),
        1,
        "the answer write was attempted"
    );
    assert_eq!(
        tb.store.item(item).await.unwrap().unwrap().status,
        ItemStatus::Done
    );
    assert_eq!(reply.text, "Done: Call the dentist.");
}

/// Only the review's own actions answer a Review ask — the nudge
/// receipt's Wake and Background leave the open review ask untouched, and the
/// review's Done answers it.
#[tokio::test]
async fn a_nudge_press_leaves_the_review_ask_open() {
    let tb = Testbed::new();
    let deps = tb.deps();
    tb.clock.set(fixtures::ts(YESTERDAY));
    let item = seed_intention(&tb, "Learn guitar", Strength::Promised).await;
    tb.clock.set(fixtures::ts(TODAY));
    attention::record_ask(&deps, AskSurface::Review, Some(item), None, None)
        .await
        .unwrap();
    // Act: the nudge receipt's buttons.
    act(&deps, item, CardAction::Wake).await.unwrap();
    act(&deps, item, CardAction::Background).await.unwrap();
    // Assert: the review ask is still open — the nudge answered nothing.
    let asks = attention::recently_asked(&deps, Some(item), None, 7)
        .await
        .unwrap();
    assert_eq!(asks.len(), 1, "the card's ask");
    assert_eq!(asks[0].answer, None, "the nudge press answered nothing");
    assert_eq!(asks[0].answered_at, None, "and stamped nothing");
    // The review's own action still answers it.
    act(&deps, item, CardAction::Done).await.unwrap();
    let asks = attention::recently_asked(&deps, Some(item), None, 7)
        .await
        .unwrap();
    assert_eq!(asks[0].answer.as_deref(), Some("done"));
}

/// The gentle fade's question is an ask of its own — recorded as a
/// `Fade` ask when it goes out — and its buttons answer the `Fade` ask, not the
/// review card's.
#[tokio::test]
async fn the_fade_question_is_a_fade_ask_and_its_buttons_answer_it() {
    let tb = Testbed::new();
    let deps = tb.deps();
    // An item worth asking, asked tonight (the review card's ask).
    tb.clock.set(fixtures::ts(YESTERDAY));
    let item = seed_intention(&tb, "Learn guitar", Strength::Promised).await;
    tb.clock.set(fixtures::ts(TODAY));
    attention::record_ask(&deps, AskSurface::Review, Some(item), None, None)
        .await
        .unwrap();
    // Act: the fourth "Not now" asks the gentle fade's question.
    for _ in 0..3 {
        act(&deps, item, CardAction::NotNow).await.unwrap();
    }
    let reply = act(&deps, item, CardAction::NotNow).await.unwrap();
    assert_eq!(reply.text, "Move this to someday, or drop it?");
    // Assert: the question is on the ledger as a `Fade` ask; the review ask was
    // answered by the first "Not now".
    let asks = attention::recently_asked(&deps, Some(item), None, 7)
        .await
        .unwrap();
    let fade_asks: Vec<_> = asks
        .iter()
        .filter(|ask| ask.surface == AskSurface::Fade)
        .collect();
    assert_eq!(fade_asks.len(), 1, "the question is a Fade ask");
    let review_ask = asks
        .iter()
        .find(|ask| ask.surface == AskSurface::Review)
        .expect("the review card's ask");
    assert_eq!(
        review_ask.answer.as_deref(),
        Some("notnow"),
        "the press answered the review card"
    );
    // Act: "Move to someday" answers the `Fade` ask, not the review one.
    act(&deps, item, CardAction::Someday).await.unwrap();
    let asks = attention::recently_asked(&deps, Some(item), None, 7)
        .await
        .unwrap();
    let fade_ask = asks
        .iter()
        .find(|ask| ask.surface == AskSurface::Fade)
        .expect("the question's ask");
    assert_eq!(fade_ask.answer.as_deref(), Some("someday"));
    assert!(fade_ask.answered_at.is_some(), "the press is stamped");
}

/// The drop confirmation is an ask of its own; "Yes, drop it"
/// answers it — and the review card's "Not doing it" answered the review card.
#[tokio::test]
async fn the_drop_confirmation_is_a_fade_ask_and_confirms_it() {
    let tb = Testbed::new();
    let deps = tb.deps();
    tb.clock.set(fixtures::ts(YESTERDAY));
    let item = seed_intention(&tb, "Send Ivan the photos", Strength::Promised).await;
    tb.clock.set(fixtures::ts(TODAY));
    attention::record_ask(&deps, AskSurface::Review, Some(item), None, None)
        .await
        .unwrap();
    // Act: "Not doing it" on the promised item asks once to confirm.
    let reply = act(&deps, item, CardAction::Drop).await.unwrap();
    assert!(reply.text.contains("promised"), "asks: {}", reply.text);
    // Assert: the review card's ask was answered by the press ("drop"); the
    // confirmation is a `Fade` ask of its own.
    let asks = attention::recently_asked(&deps, Some(item), None, 7)
        .await
        .unwrap();
    let review_ask = asks
        .iter()
        .find(|ask| ask.surface == AskSurface::Review)
        .expect("the review card's ask");
    assert_eq!(review_ask.answer.as_deref(), Some("drop"));
    let fade_asks: Vec<_> = asks
        .iter()
        .filter(|ask| ask.surface == AskSurface::Fade)
        .collect();
    assert_eq!(fade_asks.len(), 1, "the confirmation is a Fade ask");
    // Act: "Yes, drop it" answers the `Fade` ask and drops the item.
    act(&deps, item, CardAction::DropConfirmed).await.unwrap();
    let asks = attention::recently_asked(&deps, Some(item), None, 7)
        .await
        .unwrap();
    let fade_ask = asks
        .iter()
        .find(|ask| ask.surface == AskSurface::Fade)
        .expect("the confirmation's ask");
    assert_eq!(fade_ask.answer.as_deref(), Some("drop-confirmed"));
    assert_eq!(
        tb.store.item(item).await.unwrap().unwrap().status,
        ItemStatus::Dropped
    );
}

/// A sibling gets no card. Today's filing into the project touches the project,
/// but its other, untouched task is not asked about.
#[tokio::test]
async fn a_task_whose_project_was_touched_gets_no_card() {
    // Arrange: the project and the task are seeded outside the seven-day focus window;
    // today's filing files another task into the project.
    let tb = Testbed::new();
    tb.clock.set(fixtures::ts("2026-12-04T10:00:00Z"));
    let project = tb.seed(ItemKind::Project, "The car").await;
    let mut draft = ItemDraft::new(ItemKind::Task, "Fix the brake");
    draft.project = Some(letopis_core::change::ItemRef::Existing(project));
    let task = tb.seed_draft(draft).await;
    tb.clock.set(fixtures::ts(TODAY));
    let deps = tb.deps();
    let mut filed = ItemDraft::new(ItemKind::Task, "Check the brake fluid");
    filed.project = Some(letopis_core::change::ItemRef::Existing(project));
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
    // Act.
    let cards = pick(&deps, deps.clock.now()).await.unwrap();
    // Assert: no card for the sibling (the filed task was created today: not a candidate).
    assert!(
        !cards.iter().any(|card| card.item == task),
        "a sibling is never a card: {cards:?}"
    );
    assert!(cards.is_empty(), "{cards:?}");
}

/// A touch more than six days ago names its date — a bare weekday that
/// far back could read as today.
#[tokio::test]
async fn an_older_touch_names_its_date() {
    let tb = Testbed::new();
    tb.clock.set(fixtures::ts("2026-12-01T10:00:00Z"));
    let task = tb
        .seed_filed(ItemDraft::new(ItemKind::Task, "Water the plants"))
        .await;
    tb.clock.set(fixtures::ts(TODAY));
    let deps = tb.deps();
    // Act: a plain task touched exactly seven days ago — the edge of the focus window.
    let cards = pick(&deps, deps.clock.now()).await.unwrap();
    // Assert: the date, not "on Tue" (which is also today's weekday).
    let card = cards
        .iter()
        .find(|card| card.item == task)
        .expect("the card is picked");
    assert!(
        card.text.contains("you said this on Tue 1 Dec"),
        "the older touch names its date: {}",
        card.text
    );
}

/// silence is an answer — three unanswered asks stop the review from
/// asking about the subject for thirty days; after the stop, it may ask again.
#[tokio::test]
async fn three_unanswered_asks_stop_the_review_for_thirty_days() {
    // Arrange: the items are seeded outside the focus window; three unanswered
    // asks go out a day apart, the third today.
    let tb = Testbed::new();
    tb.clock.set(fixtures::ts("2026-12-05T10:00:00Z"));
    let asked = seed_intention(&tb, "Send Ivan the photos", Strength::Promised).await;
    let other = seed_intention(&tb, "Book the dentist", Strength::Promised).await;
    tb.clock.set(fixtures::ts("2026-12-06T10:00:00Z"));
    attention::record_ask(&tb.deps(), AskSurface::Review, Some(asked), None, None)
        .await
        .unwrap();
    tb.clock.set(fixtures::ts("2026-12-07T10:00:00Z"));
    attention::record_ask(&tb.deps(), AskSurface::Review, Some(asked), None, None)
        .await
        .unwrap();
    tb.clock.set(fixtures::ts(TODAY));
    let deps = tb.deps();
    attention::record_ask(&deps, AskSurface::Review, Some(asked), None, None)
        .await
        .unwrap();
    // Act 1: tonight — the stop runs (the third ask is today, thirty days from it).
    let cards = pick(&deps, deps.clock.now()).await.unwrap();
    let ids: Vec<ItemId> = cards.iter().map(|c| c.item).collect();
    assert!(
        !ids.contains(&asked),
        "three unanswered asks: not picked: {ids:?}"
    );
    assert!(ids.contains(&other), "the unasked one still is: {ids:?}");
    // Act 2: twenty days on — the stop still runs.
    tb.clock.advance(SignedDuration::from_hours(24 * 20));
    let cards = pick(&deps, deps.clock.now()).await.unwrap();
    let ids: Vec<ItemId> = cards.iter().map(|c| c.item).collect();
    assert!(!ids.contains(&asked), "the stop still runs: {ids:?}");
    // Act 3: thirty-one days after the third ask — the stop ended.
    tb.clock.advance(SignedDuration::from_hours(24 * 11));
    let cards = pick(&deps, deps.clock.now()).await.unwrap();
    let ids: Vec<ItemId> = cards.iter().map(|c| c.item).collect();
    assert!(ids.contains(&asked), "the stop ended: {ids:?}");
}

/// An answer resets the silence run — only the unanswered Review asks
/// after the newest answer count. a1 ignored, a2 answered "Not now", a3 and a4
/// ignored: two asks, no stop; a fifth ignored ask makes three and stops.
#[tokio::test]
async fn an_answer_resets_the_silence_count() {
    let tb = Testbed::new();
    tb.clock.set(fixtures::ts("2026-12-05T10:00:00Z"));
    let asked = seed_intention(&tb, "Send Ivan the photos", Strength::Promised).await;
    let other = seed_intention(&tb, "Book the dentist", Strength::Promised).await;
    let deps = tb.deps();
    // a1 ignored, a2 answered "Not now", a3 and a4 ignored.
    tb.clock.set(fixtures::ts("2026-12-06T10:00:00Z"));
    attention::record_ask(&deps, AskSurface::Review, Some(asked), None, None)
        .await
        .unwrap();
    tb.clock.set(fixtures::ts("2026-12-07T10:00:00Z"));
    attention::record_ask(&deps, AskSurface::Review, Some(asked), None, None)
        .await
        .unwrap();
    attention::record_answer(&deps, AskSurface::Review, Some(asked), None, "notnow")
        .await
        .unwrap();
    tb.clock.set(fixtures::ts(TODAY));
    attention::record_ask(&deps, AskSurface::Review, Some(asked), None, None)
        .await
        .unwrap();
    attention::record_ask(&deps, AskSurface::Review, Some(asked), None, None)
        .await
        .unwrap();
    // Act 1: two asks since the answer — still asked once both block windows passed.
    tb.clock.set(fixtures::ts("2026-12-23T10:00:00Z"));
    let cards = pick(&deps, deps.clock.now()).await.unwrap();
    let ids: Vec<ItemId> = cards.iter().map(|card| card.item).collect();
    assert!(
        ids.contains(&asked),
        "two asks since the answer do not stop: {ids:?}"
    );
    // Act 2: a fifth ignored ask — three since the answer — stopped.
    attention::record_ask(&deps, AskSurface::Review, Some(asked), None, None)
        .await
        .unwrap();
    tb.clock.advance(SignedDuration::from_hours(24 * 5));
    let cards = pick(&deps, deps.clock.now()).await.unwrap();
    let ids: Vec<ItemId> = cards.iter().map(|card| card.item).collect();
    assert!(!ids.contains(&asked), "the run of three stops: {ids:?}");
    assert!(ids.contains(&other), "the unstopped one still is: {ids:?}");
}

/// A stop ends after thirty days and its asks stop counting — three new
/// ignored asks start a second stop at once, not when the first stop's asks age out.
#[tokio::test]
async fn a_second_stop_starts_after_the_first_ends() {
    let tb = Testbed::new();
    tb.clock.set(fixtures::ts("2026-12-05T10:00:00Z"));
    let asked = seed_intention(&tb, "Send Ivan the photos", Strength::Promised).await;
    let _other = seed_intention(&tb, "Book the dentist", Strength::Promised).await;
    let deps = tb.deps();
    // The first stop: three ignored asks, the third on 2026-12-08 at 10:00.
    tb.clock.set(fixtures::ts("2026-12-06T10:00:00Z"));
    attention::record_ask(&deps, AskSurface::Review, Some(asked), None, None)
        .await
        .unwrap();
    tb.clock.set(fixtures::ts("2026-12-07T10:00:00Z"));
    attention::record_ask(&deps, AskSurface::Review, Some(asked), None, None)
        .await
        .unwrap();
    tb.clock.set(fixtures::ts(TODAY));
    attention::record_ask(&deps, AskSurface::Review, Some(asked), None, None)
        .await
        .unwrap();
    let cards = pick(&deps, deps.clock.now()).await.unwrap();
    let ids: Vec<ItemId> = cards.iter().map(|card| card.item).collect();
    assert!(!ids.contains(&asked), "the first stop runs: {ids:?}");
    // Act 1: thirty days after the third ask the stop has ended; the item comes back.
    tb.clock.set(fixtures::ts("2027-01-07T10:00:00Z"));
    let cards = pick(&deps, deps.clock.now()).await.unwrap();
    let ids: Vec<ItemId> = cards.iter().map(|card| card.item).collect();
    assert!(ids.contains(&asked), "the first stop ended: {ids:?}");
    // Act 2: three new ignored asks the same day — a second stop at once.
    for _ in 0..3 {
        attention::record_ask(&deps, AskSurface::Review, Some(asked), None, None)
            .await
            .unwrap();
    }
    tb.clock.advance(SignedDuration::from_hours(24 * 5));
    let cards = pick(&deps, deps.clock.now()).await.unwrap();
    let ids: Vec<ItemId> = cards.iter().map(|card| card.item).collect();
    assert!(!ids.contains(&asked), "the second stop runs: {ids:?}");
    // Act 3: thirty days after the new third ask the second stop ended too.
    tb.clock.advance(SignedDuration::from_hours(24 * 26));
    let cards = pick(&deps, deps.clock.now()).await.unwrap();
    let ids: Vec<ItemId> = cards.iter().map(|card| card.item).collect();
    assert!(ids.contains(&asked), "the second stop ended: {ids:?}");
}

/// Only Review asks count toward silence — an ignored fade follow-up
/// does not. An answer on any surface still resets the run.
#[tokio::test]
async fn a_fade_ask_does_not_count_toward_silence() {
    let tb = Testbed::new();
    tb.clock.set(fixtures::ts("2026-12-01T10:00:00Z"));
    let asked = seed_intention(&tb, "Send Ivan the photos", Strength::Promised).await;
    let other = seed_intention(&tb, "Book the dentist", Strength::Promised).await;
    let deps = tb.deps();
    // "Not now" on the review card, then an ignored fade question, then two ignored
    // review cards.
    attention::record_ask(&deps, AskSurface::Review, Some(asked), None, None)
        .await
        .unwrap();
    attention::record_answer(&deps, AskSurface::Review, Some(asked), None, "notnow")
        .await
        .unwrap();
    tb.clock.set(fixtures::ts("2026-12-08T10:00:00Z"));
    attention::record_ask(&deps, AskSurface::Fade, Some(asked), None, None)
        .await
        .unwrap();
    tb.clock.set(fixtures::ts("2026-12-09T10:00:00Z"));
    attention::record_ask(&deps, AskSurface::Review, Some(asked), None, None)
        .await
        .unwrap();
    tb.clock.set(fixtures::ts("2026-12-10T10:00:00Z"));
    attention::record_ask(&deps, AskSurface::Review, Some(asked), None, None)
        .await
        .unwrap();
    // Act: four days later the unanswered blocks have passed; the fade never counted,
    // so the review still asks.
    tb.clock.set(fixtures::ts("2026-12-14T10:00:00Z"));
    let cards = pick(&deps, deps.clock.now()).await.unwrap();
    let ids: Vec<ItemId> = cards.iter().map(|card| card.item).collect();
    assert!(ids.contains(&asked), "the fade ask does not count: {ids:?}");
    assert!(ids.contains(&other), "the unasked one is asked: {ids:?}");
}

/// An answer on any surface resets the silence run — a fade answer is
/// an answer, even though an unanswered fade ask never counts.
#[tokio::test]
async fn an_answer_on_another_surface_resets_the_count() {
    let tb = Testbed::new();
    tb.clock.set(fixtures::ts("2026-12-01T10:00:00Z"));
    let asked = seed_intention(&tb, "Send Ivan the photos", Strength::Promised).await;
    let _other = seed_intention(&tb, "Book the dentist", Strength::Promised).await;
    let deps = tb.deps();
    // a1 ignored on the review, then a2 on the fade surface answered "someday", then
    // a3 and a4 ignored on the review.
    attention::record_ask(&deps, AskSurface::Review, Some(asked), None, None)
        .await
        .unwrap();
    tb.clock.set(fixtures::ts("2026-12-02T10:00:00Z"));
    attention::record_ask(&deps, AskSurface::Fade, Some(asked), None, None)
        .await
        .unwrap();
    attention::record_answer(&deps, AskSurface::Fade, Some(asked), None, "someday")
        .await
        .unwrap();
    tb.clock.set(fixtures::ts("2026-12-03T10:00:00Z"));
    attention::record_ask(&deps, AskSurface::Review, Some(asked), None, None)
        .await
        .unwrap();
    tb.clock.set(fixtures::ts("2026-12-04T10:00:00Z"));
    attention::record_ask(&deps, AskSurface::Review, Some(asked), None, None)
        .await
        .unwrap();
    // Act: four days after the last ask the fade answer has cleared a1, so the run is
    // only a3 and a4 — the review still asks.
    tb.clock.set(fixtures::ts("2026-12-08T10:00:00Z"));
    let cards = pick(&deps, deps.clock.now()).await.unwrap();
    // Assert: no stop.
    let ids: Vec<ItemId> = cards.iter().map(|card| card.item).collect();
    assert!(
        ids.contains(&asked),
        "the fade answer reset the run: {ids:?}"
    );
}

/// The run's own age limit keeps a stop from vanishing at the
/// scan edge. d0, d14 and d29 start a stop on d29 — d0 is only 29 days older than the
/// ask that completes the run. The stop holds through its last active day, d58, when
/// d0 is still inside the sixty-day scan; once it ends, one new ask on d62 does not
/// turn the stale d14/d29 asks into a second stop.
#[tokio::test]
async fn a_stop_holds_to_its_end_and_does_not_restart_from_stale_asks() {
    let tb = Testbed::new();
    tb.clock.set(fixtures::ts("2026-11-01T10:00:00Z"));
    let asked = seed_intention(&tb, "Send Ivan the photos", Strength::Promised).await;
    let deps = tb.deps();
    // d0, d14, d29.
    attention::record_ask(&deps, AskSurface::Review, Some(asked), None, None)
        .await
        .unwrap();
    tb.clock.advance(SignedDuration::from_hours(24 * 14));
    attention::record_ask(&deps, AskSurface::Review, Some(asked), None, None)
        .await
        .unwrap();
    tb.clock.advance(SignedDuration::from_hours(24 * 15));
    attention::record_ask(&deps, AskSurface::Review, Some(asked), None, None)
        .await
        .unwrap();
    // Every active day of the stop, d29 through d58: the review stays off the item.
    for day in 0..30 {
        let cards = pick(&deps, deps.clock.now()).await.unwrap();
        let ids: Vec<ItemId> = cards.iter().map(|card| card.item).collect();
        assert!(
            !ids.contains(&asked),
            "the stop holds on its day {day}: {ids:?}"
        );
        tb.clock.advance(SignedDuration::from_hours(24));
    }
    // d59: the stop ended; the review may ask again.
    let cards = pick(&deps, deps.clock.now()).await.unwrap();
    let ids: Vec<ItemId> = cards.iter().map(|card| card.item).collect();
    assert!(ids.contains(&asked), "the stop ended on d59: {ids:?}");
    // d62: the d0 ask has left the sixty-day scan and one new ask goes out. The stale
    // d14/d29 asks are more than thirty days older than it and do not count — no
    // second stop. Past the unanswered block, the review asks again.
    tb.clock.advance(SignedDuration::from_hours(24 * 3));
    attention::record_ask(&deps, AskSurface::Review, Some(asked), None, None)
        .await
        .unwrap();
    tb.clock.advance(SignedDuration::from_hours(24 * 4));
    let cards = pick(&deps, deps.clock.now()).await.unwrap();
    let ids: Vec<ItemId> = cards.iter().map(|card| card.item).collect();
    assert!(
        ids.contains(&asked),
        "the stale asks start no second stop: {ids:?}"
    );
}

/// Answering the third ask itself — pressing Not now on that card
/// — turns the ask into an answer and lifts the stop. Other answers inside a stop do
/// not.
#[tokio::test]
async fn answering_the_third_ask_lifts_the_stop() {
    let tb = Testbed::new();
    tb.clock.set(fixtures::ts("2026-12-01T10:00:00Z"));
    let asked = seed_intention(&tb, "Send Ivan the photos", Strength::Promised).await;
    let deps = tb.deps();
    // Three ignored review cards, the third on 2026-12-08: a stop to 2027-01-07.
    for day in [
        "2026-12-06T10:00:00Z",
        "2026-12-07T10:00:00Z",
        "2026-12-08T10:00:00Z",
    ] {
        tb.clock.set(fixtures::ts(day));
        attention::record_ask(&deps, AskSurface::Review, Some(asked), None, None)
            .await
            .unwrap();
    }
    let cards = pick(&deps, deps.clock.now()).await.unwrap();
    let ids: Vec<ItemId> = cards.iter().map(|card| card.item).collect();
    assert!(!ids.contains(&asked), "the stop runs: {ids:?}");
    // The user presses Not now on the third card the next morning.
    tb.clock.set(fixtures::ts("2026-12-09T10:00:00Z"));
    attention::record_answer(&deps, AskSurface::Review, Some(asked), None, "notnow")
        .await
        .unwrap();
    // The not-now block keeps it off for seven days; after that the stop is gone —
    // otherwise it would run to 2027-01-07.
    tb.clock.set(fixtures::ts("2026-12-17T10:00:00Z"));
    let cards = pick(&deps, deps.clock.now()).await.unwrap();
    let ids: Vec<ItemId> = cards.iter().map(|card| card.item).collect();
    assert!(
        ids.contains(&asked),
        "the third ask's answer lifted the stop: {ids:?}"
    );
}

/// Seeds a past open event (scheduled) due `due`.
async fn seed_past_event(tb: &Testbed, title: &str, due: Date) -> ItemId {
    let mut draft = ItemDraft::new(ItemKind::Event, title);
    draft.due = Some(due);
    tb.seed_draft(draft).await
}

/// A past open event is carded once with the three buttons.
#[tokio::test]
async fn a_past_open_event_is_carded_once_with_three_buttons() {
    // Arrange: an event whose day has passed.
    let tb = Testbed::new();
    tb.clock.set(fixtures::ts(YESTERDAY));
    let mut draft = ItemDraft::new(ItemKind::Event, "Landlord meeting");
    draft.due = Some(date("2026-12-05"));
    draft.due_time = Some("10:00".parse().unwrap());
    let event = tb.seed_draft(draft).await;
    tb.clock.set(fixtures::ts(TODAY));

    // Act: pick the review.
    let cards = pick(&tb.deps(), tb.clock.now()).await.unwrap();

    // Assert: one event card with the three buttons and the reason.
    let card = cards
        .iter()
        .find(|card| card.item == event)
        .expect("past event should be carded");
    assert!(card.text.contains("Landlord meeting"), "{}", card.text);
    assert!(
        card.text.contains("it was on Sat 5 Dec 10:00"),
        "{}",
        card.text
    );
    assert_eq!(card.buttons.len(), 3);
    assert!(matches!(
        card.buttons[0].action,
        ButtonAction::Card {
            action: CardAction::Happened,
            ..
        }
    ));
    assert_eq!(card.buttons[0].label, "It happened");
    assert!(matches!(
        card.buttons[1].action,
        ButtonAction::Card {
            action: CardAction::DidNotHappen,
            ..
        }
    ));
    assert_eq!(card.buttons[1].label, "Didn't happen");
    assert!(matches!(
        card.buttons[2].action,
        ButtonAction::Card {
            action: CardAction::Moved,
            ..
        }
    ));
    assert_eq!(card.buttons[2].label, "Moved");

    // Act: send the review (records the ask) and pick again.
    let review = EveningReview::new(tb.deps());
    let sent = review.send(tb.clock.now()).await.unwrap();
    assert!(sent >= 1);
    let again = pick(&tb.deps(), tb.clock.now()).await.unwrap();

    // Assert: asked once — it is not carded again.
    assert!(
        !again.iter().any(|card| card.item == event),
        "event should not be carded again"
    );
}

/// It happened marks the event Happened.
#[tokio::test]
async fn it_happened_marks_the_event_happened() {
    let tb = Testbed::new();
    tb.clock.set(fixtures::ts(YESTERDAY));
    let event = seed_past_event(&tb, "Landlord meeting", date("2026-12-05")).await;
    tb.clock.set(fixtures::ts(TODAY));

    // Send so the Event ask exists on the ledger.
    let review = EveningReview::new(tb.deps());
    review.send(tb.clock.now()).await.unwrap();

    let reply = act(&tb.deps(), event, CardAction::Happened).await.unwrap();
    assert!(reply.text.contains("Happened"));
    let item = tb.store.item(event).await.unwrap().unwrap();
    assert_eq!(item.status, ItemStatus::Happened);

    // The answer is recorded on the Event surface.
    let asks = attention::recently_asked(&tb.deps(), Some(event), None, 30)
        .await
        .unwrap();
    let ask = asks
        .iter()
        .find(|ask| ask.surface == AskSurface::Event)
        .expect("event ask");
    assert_eq!(ask.answer.as_deref(), Some("happened"));
}

/// Didn't happen marks the event Cancelled.
#[tokio::test]
async fn did_not_happen_marks_the_event_cancelled() {
    let tb = Testbed::new();
    tb.clock.set(fixtures::ts(YESTERDAY));
    let event = seed_past_event(&tb, "Landlord meeting", date("2026-12-05")).await;
    tb.clock.set(fixtures::ts(TODAY));

    let review = EveningReview::new(tb.deps());
    review.send(tb.clock.now()).await.unwrap();

    let reply = act(&tb.deps(), event, CardAction::DidNotHappen)
        .await
        .unwrap();
    assert!(reply.text.contains("Didn't happen"));
    let item = tb.store.item(event).await.unwrap().unwrap();
    assert_eq!(item.status, ItemStatus::Cancelled);

    let asks = attention::recently_asked(&tb.deps(), Some(event), None, 30)
        .await
        .unwrap();
    let ask = asks
        .iter()
        .find(|ask| ask.surface == AskSurface::Event)
        .expect("event ask");
    assert_eq!(ask.answer.as_deref(), Some("did-not-happen"));
}

/// Moved asks for the new date and changes nothing.
#[tokio::test]
async fn moved_asks_for_new_date_and_changes_nothing() {
    let tb = Testbed::new();
    tb.clock.set(fixtures::ts(YESTERDAY));
    let event = seed_past_event(&tb, "Landlord meeting", date("2026-12-05")).await;
    tb.clock.set(fixtures::ts(TODAY));
    let before = tb.store.item(event).await.unwrap().unwrap();

    let review = EveningReview::new(tb.deps());
    review.send(tb.clock.now()).await.unwrap();

    let reply = act(&tb.deps(), event, CardAction::Moved).await.unwrap();
    assert_eq!(reply.text, "Tell me the new date.");
    assert!(reply.buttons.is_empty());

    let after = tb.store.item(event).await.unwrap().unwrap();
    assert_eq!(after.status, before.status);
    assert_eq!(after.due, before.due);
    assert_eq!(after.due_time, before.due_time);

    let asks = attention::recently_asked(&tb.deps(), Some(event), None, 30)
        .await
        .unwrap();
    let ask = asks
        .iter()
        .find(|ask| ask.surface == AskSurface::Event)
        .expect("event ask");
    assert_eq!(ask.answer.as_deref(), Some("moved"));
}

/// Undo after It happened restores the event to Scheduled (fix).
#[tokio::test]
async fn undo_after_it_happened_restores_scheduled() {
    let tb = Testbed::new();
    tb.clock.set(fixtures::ts(YESTERDAY));
    let event = seed_past_event(&tb, "Landlord meeting", date("2026-12-05")).await;
    tb.clock.set(fixtures::ts(TODAY));
    let review = EveningReview::new(tb.deps());
    review.send(tb.clock.now()).await.unwrap();

    let reply = act(&tb.deps(), event, CardAction::Happened).await.unwrap();
    let ButtonAction::Undo(UndoTarget::Run(run)) = reply.buttons[0].action else {
        panic!("expected undo button");
    };
    tb.store
        .undo(UndoTarget::Run(run), tb.clock.now())
        .await
        .unwrap();

    let item = tb.store.item(event).await.unwrap().unwrap();
    assert_eq!(item.status, ItemStatus::Scheduled);
}

/// Undo after Didn't happen restores the event to Scheduled (fix).
#[tokio::test]
async fn undo_after_did_not_happen_restores_scheduled() {
    let tb = Testbed::new();
    tb.clock.set(fixtures::ts(YESTERDAY));
    let event = seed_past_event(&tb, "Landlord meeting", date("2026-12-05")).await;
    tb.clock.set(fixtures::ts(TODAY));
    let review = EveningReview::new(tb.deps());
    review.send(tb.clock.now()).await.unwrap();

    let reply = act(&tb.deps(), event, CardAction::DidNotHappen)
        .await
        .unwrap();
    let ButtonAction::Undo(UndoTarget::Run(run)) = reply.buttons[0].action else {
        panic!("expected undo button");
    };
    tb.store
        .undo(UndoTarget::Run(run), tb.clock.now())
        .await
        .unwrap();

    let item = tb.store.item(event).await.unwrap().unwrap();
    assert_eq!(item.status, ItemStatus::Scheduled);
}

/// 6 past events + 3 review candidates: 3 event cards and the review cards that fit.
#[tokio::test]
async fn event_cards_take_at_most_three_and_leave_room_for_review() {
    let tb = Testbed::new();
    tb.clock.set(fixtures::ts(YESTERDAY));
    for day in [1, 2, 3, 4, 5, 6] {
        let mut draft = ItemDraft::new(ItemKind::Event, format!("Event {day}"));
        draft.due = Some(date(&format!("2026-12-0{day}")));
        tb.seed_draft(draft).await;
    }
    for n in 1..=3 {
        let mut draft = ItemDraft::new(ItemKind::Task, format!("Task {n}"));
        draft.due = Some(date("2026-12-01"));
        tb.seed_draft(draft).await;
    }
    tb.clock.set(fixtures::ts(TODAY));

    let cards = pick(&tb.deps(), tb.clock.now()).await.unwrap();
    let event_count = cards
        .iter()
        .filter(|c| c.surface == AskSurface::Event)
        .count();
    let review_count = cards
        .iter()
        .filter(|c| c.surface == AskSurface::Review)
        .count();
    assert_eq!(event_count, 3, "at most 3 event cards");
    assert_eq!(review_count, 2, "review cards fill remaining room");
    assert_eq!(cards.len(), 5);
}

/// A single event card plus one review candidate: only the event card goes out.
#[tokio::test]
async fn a_lonely_review_card_does_not_ride_an_event_card() {
    let tb = Testbed::new();
    tb.clock.set(fixtures::ts(YESTERDAY));
    let mut event = ItemDraft::new(ItemKind::Event, "Landlord meeting");
    event.due = Some(date("2026-12-05"));
    tb.seed_draft(event).await;
    let mut task = ItemDraft::new(ItemKind::Task, "Pay rent");
    task.due = Some(date("2026-12-01"));
    tb.seed_draft(task).await;
    tb.clock.set(fixtures::ts(TODAY));

    let review = EveningReview::new(tb.deps());
    let sent = review.send(tb.clock.now()).await.unwrap();
    assert_eq!(sent, 1, "only the event card goes out");

    let asks = letopis_core::ports::AttentionRepo::asks_since(
        &*tb.store,
        fixtures::ts("2026-12-01T00:00:00Z"),
    )
    .await
    .unwrap();
    let event_asks = asks
        .iter()
        .filter(|a| a.surface == AskSurface::Event)
        .count();
    let review_asks = asks
        .iter()
        .filter(|a| a.surface == AskSurface::Review)
        .count();
    assert_eq!(event_asks, 1);
    assert_eq!(review_asks, 0, "review card was not sent/asked");
}

/// Moved then rescheduled: asked once per event day, so the new day is carded again once.
#[tokio::test]
async fn moved_event_is_asked_again_after_its_new_day_passes() {
    let tb = Testbed::new();
    tb.clock.set(fixtures::ts(YESTERDAY));
    let event = seed_past_event(&tb, "Landlord meeting", date("2026-12-05")).await;
    tb.clock.set(fixtures::ts(TODAY));

    // First time: carded, owner presses Moved.
    let review = EveningReview::new(tb.deps());
    let sent = review.send(tb.clock.now()).await.unwrap();
    assert_eq!(sent, 1);
    let reply = act(&tb.deps(), event, CardAction::Moved).await.unwrap();
    assert_eq!(reply.text, "Tell me the new date.");

    // Owner moves it to Jan 5 (a new day).
    let set = ChangeSet {
        run: RunKind::User,
        capture: None,
        ops: vec![ChangeOp::Update {
            id: event,
            patch: letopis_core::change::ItemPatch {
                due: Some(Some(date("2027-01-05"))),
                ..letopis_core::change::ItemPatch::default()
            },
            reason: "moved to january 5".to_string(),
        }],
        role: None,
        model: None,
    };
    tb.store.apply(set, tb.clock.now()).await.unwrap();

    // After the new day passes, it is carded again.
    tb.clock.set(fixtures::ts("2027-01-06T10:00:00Z"));
    let cards = pick(&tb.deps(), tb.clock.now()).await.unwrap();
    let card = cards
        .iter()
        .find(|c| c.item == event)
        .expect("moved event should be carded again after new day");
    assert_eq!(card.surface, AskSurface::Event);

    // And only once for that new day.
    let sent = review.send(tb.clock.now()).await.unwrap();
    assert!(sent >= 1);
    let again = pick(&tb.deps(), tb.clock.now()).await.unwrap();
    assert!(
        !again.iter().any(|c| c.item == event),
        "event should not be carded again for the same new day"
    );
}

/// Applies one run of `kind` that updates `id`'s body, at the clock's time.
async fn touch_in_run(tb: &Testbed, kind: RunKind, id: ItemId) {
    let set = ChangeSet {
        run: kind,
        capture: None,
        ops: vec![ChangeOp::Update {
            id,
            patch: letopis_core::change::ItemPatch {
                body: Some("More detail.".to_string()),
                ..Default::default()
            },
            reason: "test fixture".to_string(),
        }],
        role: None,
        model: None,
    };
    tb.store.apply(set, tb.clock.now()).await.unwrap();
}

/// The ids of tonight's picked cards.
async fn picked(tb: &Testbed) -> Vec<ItemId> {
    let deps = tb.deps();
    pick(&deps, deps.clock.now())
        .await
        .unwrap()
        .iter()
        .map(|card| card.item)
        .collect()
}

/// The live car case: one filing creates the insurance task in The car, which has
/// five other open tasks. No card on days 0-1; on day 2 only the insurance task — never a
/// sibling.
#[tokio::test]
async fn the_live_car_case_asks_only_about_the_insurance_task() {
    // Arrange: five older car tasks nobody touched, then the filing on day 0.
    let tb = Testbed::new();
    tb.clock.set(fixtures::ts("2026-11-20T10:00:00Z"));
    let project = tb.seed(ItemKind::Project, "The car").await;
    let mut siblings = Vec::new();
    for title in [
        "Replace wiper arm",
        "Replace worn floormat",
        "Replace rear wipers",
        "Fix the radio",
        "Change the oil",
    ] {
        let mut draft = ItemDraft::new(ItemKind::Task, title);
        draft.project = Some(letopis_core::change::ItemRef::Existing(project));
        siblings.push(tb.seed_draft(draft).await);
    }
    tb.clock.set(fixtures::ts("2026-12-01T10:00:00Z"));
    let mut draft = ItemDraft::new(
        ItemKind::Task,
        "Remove front roofbar and left mirror for warranty photos",
    );
    draft.project = Some(letopis_core::change::ItemRef::Existing(project));
    let insurance = tb.seed_filed(draft).await;
    // Act and assert: day 0 and day 1 are quiet.
    assert!(picked(&tb).await.is_empty(), "day 0");
    tb.clock.set(fixtures::ts("2026-12-02T19:00:00Z"));
    assert!(picked(&tb).await.is_empty(), "day 1");
    // Day 2: only the insurance task.
    tb.clock.set(fixtures::ts("2026-12-03T19:00:00Z"));
    assert_eq!(picked(&tb).await, vec![insurance], "day 2");
}

/// A follow-up needs the user's own touch two to seven days ago — today,
/// yesterday and eight days ago are not.
#[tokio::test]
async fn only_a_touch_two_to_seven_days_ago_is_a_follow_up() {
    let tb = Testbed::new();
    let mut want = Vec::new();
    let mut skip = Vec::new();
    for (days, title) in [(0, "today"), (1, "yesterday"), (8, "eight days ago")] {
        tb.clock
            .set(fixtures::ts("2026-12-08T10:00:00Z") - SignedDuration::from_hours(24 * days));
        skip.push(tb.seed_filed(ItemDraft::new(ItemKind::Task, title)).await);
    }
    for (days, title) in [(2, "two days ago"), (7, "seven days ago")] {
        tb.clock
            .set(fixtures::ts("2026-12-08T10:00:00Z") - SignedDuration::from_hours(24 * days));
        want.push(tb.seed_filed(ItemDraft::new(ItemKind::Task, title)).await);
    }
    tb.clock.set(fixtures::ts(TODAY));
    let ids = picked(&tb).await;
    // Newest touch first.
    assert_eq!(ids, want, "the follow-ups only: {ids:?}");
}

/// A promised intention, an overdue task, a task due in two days and a task whose
/// wait was met all come in with no touch at all.
#[tokio::test]
async fn real_reasons_need_no_touch() {
    let tb = Testbed::new();
    tb.clock.set(fixtures::ts("2026-11-20T10:00:00Z"));
    let promised = seed_intention_user(&tb, "Send Ivan the photos", Strength::Promised).await;
    let overdue = tb
        .seed_draft({
            let mut draft = ItemDraft::new(ItemKind::Task, "Fix the bike chain");
            draft.due = Some(date("2026-12-01"));
            draft
        })
        .await;
    let soon = tb
        .seed_draft({
            let mut draft = ItemDraft::new(ItemKind::Task, "Book the MOT");
            draft.due = Some(date("2026-12-10"));
            draft
        })
        .await;
    let mut waiting = ItemDraft::new(ItemKind::Intention, "New lens");
    waiting.waiting_on = Some("money / bonus".to_string());
    let waiting = tb.seed_draft(waiting).await;
    let nothing = tb.seed(ItemKind::Task, "Water the plants").await;
    tb.clock.set(fixtures::ts(TODAY));
    let set = ChangeSet {
        run: RunKind::User,
        capture: None,
        ops: vec![ChangeOp::Update {
            id: waiting,
            patch: letopis_core::change::ItemPatch {
                waiting_on: Some(None),
                ..Default::default()
            },
            reason: format!(
                "{}the bonus arrived",
                letopis_engine::focus::WAITING_MET_REASON
            ),
        }],
        role: None,
        model: None,
    };
    tb.store.apply(set, tb.clock.now()).await.unwrap();
    let ids = picked(&tb).await;
    for id in [promised, overdue, soon, waiting] {
        assert!(ids.contains(&id), "{id} has a real reason: {ids:?}");
    }
    assert!(!ids.contains(&nothing), "no reason, no card: {ids:?}");
}

/// Seeds an open intention as a plain user run (no owner words, so no focus).
async fn seed_intention_user(tb: &Testbed, title: &str, strength: Strength) -> ItemId {
    let mut draft = ItemDraft::new(ItemKind::Intention, title);
    draft.strength = Some(strength);
    tb.seed_draft(draft).await
}

/// The 12-17 replay: the night's tidy touched Home Furnishing and its items
/// yesterday and the user said nothing for two days — no Home Furnishing card.
#[tokio::test]
async fn a_tidy_night_does_not_bring_the_project_back() {
    let tb = Testbed::new();
    tb.clock.set(fixtures::ts("2026-12-01T10:00:00Z"));
    let project = tb
        .seed_filed(ItemDraft::new(ItemKind::Project, "Home Furnishing"))
        .await;
    let mut tasks = Vec::new();
    for title in ["Buy strip lights", "Hang the panels", "Order the shelf"] {
        let mut draft = ItemDraft::new(ItemKind::Task, title);
        draft.project = Some(letopis_core::change::ItemRef::Existing(project));
        draft.topics = vec![fixtures::topic("home-furnishing")];
        tasks.push(tb.seed_filed(draft).await);
    }
    // 12-16 night: the tidy edits the items and rewrites the project summary.
    tb.clock.set(fixtures::ts("2026-12-16T23:00:00Z"));
    for id in tasks.iter().chain([&project]) {
        touch_in_run(&tb, RunKind::Tidy, *id).await;
    }
    tb.clock.set(fixtures::ts("2026-12-17T19:00:00Z"));
    assert!(picked(&tb).await.is_empty(), "no Home Furnishing card");
}

/// A follow-up card's second line says what the user did — "you said this on
/// <weekday>" — and no project, topic or person phrase reaches a card.
#[tokio::test]
async fn a_follow_up_card_says_you_said_this() {
    let tb = Testbed::new();
    tb.clock.set(fixtures::ts(THREE_DAYS_AGO));
    let task = tb
        .seed_filed(ItemDraft::new(ItemKind::Task, "Water the plants"))
        .await;
    tb.clock.set(fixtures::ts(TODAY));
    let deps = tb.deps();
    let cards = pick(&deps, deps.clock.now()).await.unwrap();
    let card = cards.iter().find(|card| card.item == task).unwrap();
    assert_eq!(card.text.lines().nth(1), Some("you said this on Sat"));
    assert!(!card.text.contains("you talked about"), "{}", card.text);
}

/// four cards are one message — a title, four numbered entries each with a
/// small why line, twelve numbered buttons in four rows of three, and four asks that
/// share the message's id.
#[tokio::test]
async fn four_cards_are_one_message_with_a_row_each() {
    let tb = Testbed::new();
    tb.clock.set(fixtures::ts(YESTERDAY));
    seed_intention(&tb, "Send Ivan the photos", Strength::Promised).await;
    seed_intention(&tb, "Book the dentist", Strength::Promised).await;
    seed_task_due(&tb, "Fix the bike chain", date("2026-12-05")).await;
    seed_task_due(&tb, "Pay the rent", date("2026-12-04")).await;
    tb.clock.set(fixtures::ts(TODAY));
    let deps = tb.deps();

    let sent = EveningReview::new(deps.clone())
        .send(deps.clock.now())
        .await
        .unwrap();

    assert_eq!(sent, 4, "four cards went out");
    let messages = tb.chat.sent();
    assert_eq!(messages.len(), 1, "one message");
    let message = &messages[0];
    assert!(
        message.text.starts_with("**Tonight's check-in**"),
        "{}",
        message.text
    );
    for n in 1..=4 {
        assert!(
            message.text.contains(&format!("\n{n}. **")),
            "entry {n} is numbered and bold: {}",
            message.text
        );
    }
    assert_eq!(
        message
            .text
            .lines()
            .filter(|l| l.starts_with("-# "))
            .count(),
        4,
        "each entry has a small why line: {}",
        message.text
    );
    assert_eq!(message.buttons.len(), 12, "three buttons per card");
    assert_eq!(message.button_rows, vec![3, 3, 3, 3], "one row per card");
    assert_eq!(message.buttons[0].label, "1 · Done");
    assert_eq!(message.buttons[4].label, "2 · Not now");
    assert_eq!(message.buttons[11].label, "4 · Not doing it");
    let asks = deps
        .store
        .asks_since(fixtures::ts(YESTERDAY))
        .await
        .unwrap();
    assert_eq!(asks.len(), 4, "four asks");
    assert!(
        asks.iter().all(|ask| {
            ask.chat_message.as_ref().map(|message| message.id.as_str()) == Some("msg-1")
        }),
        "every ask carries the one message's id: {asks:?}"
    );
}

/// A lone card goes out as it always did — plain text, unnumbered
/// buttons — and a message with one ask is not redrawn, so a press on a card sent before
/// the review was one message behaves as before.
#[tokio::test]
async fn a_lone_card_is_the_old_card_and_is_not_redrawn() {
    let tb = Testbed::new();
    tb.clock.set(fixtures::ts(YESTERDAY));
    seed_past_event(&tb, "Landlord meeting", date("2026-12-05")).await;
    tb.clock.set(fixtures::ts(TODAY));
    let deps = tb.deps();

    let sent = EveningReview::new(deps.clone())
        .send(deps.clock.now())
        .await
        .unwrap();

    assert_eq!(sent, 1);
    let message = &tb.chat.sent()[0];
    assert!(
        message.text.starts_with("\"Landlord meeting\" — event"),
        "the old card text: {}",
        message.text
    );
    assert_eq!(message.buttons[0].label, "It happened", "no number");
    assert!(message.button_rows.is_empty());
    assert_eq!(
        letopis_engine::review::render_message(
            &deps,
            &MessageRef {
                channel: ChannelRef("dm".to_string()),
                id: "msg-1".to_string(),
            },
        )
        .await
        .unwrap(),
        None,
        "one ask: not redrawn"
    );
}

/// five cards with every field at its maximum — long titles full of characters
/// that need escaping, long project and person names, a long link — still render to one
/// message of at most 1900 characters, the chat adapter's split limit, so the buttons
/// stay on the one part.
#[tokio::test]
async fn five_worst_case_cards_fit_one_discord_message() {
    let tb = Testbed::new();
    tb.clock.set(fixtures::ts(YESTERDAY));
    for i in 0..5 {
        let project = tb.seed(ItemKind::Project, &"_".repeat(120)).await;
        let person = tb.seed(ItemKind::Person, &"*".repeat(120)).await;
        let mut draft = ItemDraft::new(ItemKind::Task, "*".repeat(120));
        draft.due = Some(date("2026-12-04"));
        draft.url = Some(format!("https://example.com/{i}/{}", "x".repeat(300)));
        draft.project = Some(letopis_core::change::ItemRef::Existing(project));
        draft.person = Some(letopis_core::change::ItemRef::Existing(person));
        tb.seed_draft(draft).await;
    }
    tb.clock.set(fixtures::ts(TODAY));
    let deps = tb.deps();

    let sent = EveningReview::new(deps.clone())
        .send(deps.clock.now())
        .await
        .unwrap();

    assert_eq!(sent, 5, "five cards went out");
    let message = &tb.chat.sent()[0];
    let length = message.text.chars().count();
    assert!(length <= 1900, "{length} characters: {}", message.text);
    assert_eq!(message.buttons.len(), 15);
    let redrawn = letopis_engine::review::render_message(
        &deps,
        &MessageRef {
            channel: ChannelRef("dm".to_string()),
            id: "msg-1".to_string(),
        },
    )
    .await
    .unwrap()
    .unwrap();
    assert!(redrawn.text.chars().count() <= 1900, "the redraw fits too");
}

/// A `closed` answer (a press on an item closed elsewhere) is not a decline: an
/// item that is live again is not kept out by the ledger, while the same setup answered
/// "Not now" is.
#[tokio::test]
async fn a_closed_answer_never_blocks_but_not_now_does() {
    let tb = Testbed::new();
    tb.clock.set(fixtures::ts(YESTERDAY));
    let closed = seed_intention(&tb, "Send Ivan the photos", Strength::Promised).await;
    let declined = seed_intention(&tb, "Book the dentist", Strength::Promised).await;
    tb.clock.set(fixtures::ts(TODAY));
    let deps = tb.deps();
    for (item, answer) in [(closed, "closed"), (declined, "notnow")] {
        attention::record_ask(&deps, AskSurface::Review, Some(item), None, None)
            .await
            .unwrap();
        attention::record_answer(&deps, AskSurface::Review, Some(item), None, answer)
            .await
            .unwrap();
    }

    let ids = picked(&tb).await;

    assert!(ids.contains(&closed), "closed is not a decline: {ids:?}");
    assert!(!ids.contains(&declined), "Not now blocks: {ids:?}");
}

/// The evening review goes to the second home when the first is down.
#[tokio::test]
async fn the_review_falls_through_to_the_next_home() {
    let tb = Testbed::new();
    tb.clock.set(fixtures::ts(YESTERDAY));
    seed_intention(&tb, "Send Ivan the photos", Strength::Promised).await;
    seed_intention(&tb, "Book the dentist", Strength::Promised).await;
    seed_task_due(&tb, "Fix the bike chain", date("2026-12-05")).await;
    tb.clock.set(fixtures::ts(TODAY));
    tb.chat.fail_channel("down:owner");
    let mut deps = tb.deps();
    deps.home = vec![
        ChannelRef("down:owner".to_string()),
        ChannelRef("dm".to_string()),
    ];
    let now = deps.clock.now();
    let sent = EveningReview::new(deps).send(now).await.unwrap();
    assert_eq!(sent, 3, "three cards went out");
    let messages = tb.chat.sent();
    assert_eq!(messages.len(), 1);
    assert_eq!(messages[0].channel.0, "dm");
}
