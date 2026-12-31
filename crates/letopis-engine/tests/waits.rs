//! closing the target meets the wait, in code — the filing's `acquired`
//! verdict and the card's Done record the met for every live item waiting for the
//! closed one (one shared helper), and the receipt / the reply say so. A waiting item
//! whose target is still open gets nothing. All with fake models — never a real call.

// Test code fails loudly on broken preconditions; R6's ban on unwrap/expect/panic is for
// library code (same reason as the testkit's crate-level allow).
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use common::Testbed;
use jiff::SignedDuration;
use letopis_core::change::{
    ChangeOp, ChangeSet, ItemDraft, ItemPatch, ItemRef, Relation, RunKind, UndoTarget,
};
use letopis_core::chat::{ButtonAction, CardAction};
use letopis_core::item::{ItemKind, ItemStatus, Sensitivity, Strength};
use letopis_core::model::Role;
use letopis_core::ports::{Clock, ItemRead, KnowledgeWrite, LinkInfo, ProposalRepo};
use letopis_core::proposal::{NewProposal, ProposalDecision, ProposalKind};
use letopis_engine::focus::waiting_met;
use letopis_engine::proposals;
use letopis_engine::quick_pass::QuickPass;
use letopis_engine::receipt;
use letopis_engine::review::{act, pick};
use letopis_engine::undo::Undoer;
use serde_json::json;

/// A task `task` that waits for `target`: the condition text and the
/// `WaitsFor` link, seeded as a user run.
async fn seed_wait(
    tb: &Testbed,
    task: letopis_core::ids::ItemId,
    target: letopis_core::ids::ItemId,
) {
    let set = ChangeSet {
        run: RunKind::User,
        capture: None,
        ops: vec![ChangeOp::Link {
            from: ItemRef::Existing(task),
            to: ItemRef::Existing(target),
            relation: Relation::WaitsFor,
            reason: "the task waits for the thing".to_string(),
        }],
        role: None,
        model: None,
    };
    tb.store.apply(set, tb.clock.now()).await.unwrap();
}

/// A waiting intention titled `title`, waiting on `condition`.
async fn seed_waiting(tb: &Testbed, title: &str, condition: &str) -> letopis_core::ids::ItemId {
    let mut draft = ItemDraft::new(letopis_core::item::ItemKind::Intention, title);
    draft.waiting_on = Some(condition.to_string());
    tb.seed_filed(draft).await
}

/// The `acquired` verdict on the target meets the wait: the waiting task gets the
/// met record in the same run, and the receipt shows the `↺` line.
#[tokio::test]
async fn an_acquired_verdict_meets_the_wait_and_the_receipt_says_it() {
    let tb = Testbed::new();
    let pi = tb
        .seed(letopis_core::item::ItemKind::Intention, "Roseberry Pi 5")
        .await;
    let task = seed_waiting(&tb, "Finish the sofa move", "Mini PC").await;
    seed_wait(&tb, task, pi).await;
    tb.models.answer_json(
        Role::QuickPass,
        json!({
            "intent": "capture", "question": null, "items": [], "people": [], "projects": [],
            "updates": [],
            "verdicts": [{
                "item": 1, "verdict": "acquired",
                "details": null, "price": null, "url": null,
                "title": null, "acquired": null
            }],
            "met": [], "preferences": [], "word_fixes": []
        }),
    );
    let id = tb
        .save_enriched_capture("I already have the Roseberry Pi 5")
        .await;

    let outcome = QuickPass::new(tb.deps()).file(id).await.unwrap();

    // The wait is met, in the same run: the change log remembers it.
    let met = waiting_met(&tb.deps(), tb.clock.now(), 7).await.unwrap();
    assert!(
        met.contains(&task),
        "the waiting task got the met record: {met:?}"
    );
    // The receipt shows the `↺` line.
    let capture = tb.load(id).await;
    let text = receipt::receipt_text(
        &capture,
        &outcome,
        &[],
        tb.clock.now(),
        &tb.deps().clock.time_zone(),
    );
    assert!(
        text.contains("↺ **Finish the sofa move** was waiting on Mini PC — still want it?"),
        "the receipt shows the wait met: {text}"
    );
}

/// The card's Done on the target does the same: the met record lands in the same run
/// and the reply adds the `↺` line.
#[tokio::test]
async fn a_card_done_on_the_target_meets_the_wait() {
    let tb = Testbed::new();
    let pi = tb
        .seed(letopis_core::item::ItemKind::Task, "Roseberry Pi 5")
        .await;
    let task = seed_waiting(&tb, "Finish the sofa move", "Mini PC").await;
    seed_wait(&tb, task, pi).await;

    let reply = act(&tb.deps(), pi, CardAction::Done).await.unwrap();

    assert!(
        reply.text.starts_with("Done: Roseberry Pi 5."),
        "the Done line leads: {}",
        reply.text
    );
    assert!(
        reply
            .text
            .contains("↺ \"Finish the sofa move\" was waiting on Mini PC — still want it?"),
        "the reply adds the wait met: {}",
        reply.text
    );
    let met = waiting_met(&tb.deps(), tb.clock.now(), 7).await.unwrap();
    assert!(
        met.contains(&task),
        "the waiting task got the met record: {met:?}"
    );
}

/// A waiting item whose target is still open gets nothing: a filing that closes
/// nothing records no met.
#[tokio::test]
async fn a_wait_whose_target_is_still_open_gets_nothing() {
    let tb = Testbed::new();
    let pi = tb
        .seed(letopis_core::item::ItemKind::Intention, "Roseberry Pi 5")
        .await;
    let task = seed_waiting(&tb, "Finish the sofa move", "Mini PC").await;
    seed_wait(&tb, task, pi).await;
    tb.models.answer_json(
        Role::QuickPass,
        json!({
            "intent": "chitchat", "question": null, "items": [], "people": [], "projects": [],
            "updates": [], "verdicts": [], "met": [], "preferences": [], "word_fixes": []
        }),
    );
    let id = tb.save_enriched_capture("hello").await;

    let outcome = QuickPass::new(tb.deps()).file(id).await.unwrap();

    assert!(
        outcome.summary.met.is_empty(),
        "nothing was closed, nothing met: {:?}",
        outcome.summary.met
    );
    let met = waiting_met(&tb.deps(), tb.clock.now(), 7).await.unwrap();
    assert!(met.is_empty(), "no met record: {met:?}");
    let item = tb
        .store
        .item(task)
        .await
        .unwrap()
        .expect("the waiting task");
    assert_eq!(
        item.waiting_on.as_deref(),
        Some("Mini PC"),
        "the condition stands"
    );
}

/// The rule holds for filing too — one message makes an existing
/// item wait for a numbered item and closes that same item: nothing is recorded — the
/// source never waited — no condition, the link is stored.
#[tokio::test]
async fn a_filing_that_links_an_existing_item_to_a_target_it_closes_records_nothing() {
    let tb = Testbed::new();
    // The capture favours the move as number 1, the mini PC as number 2.
    let move_id = tb.seed(ItemKind::Task, "Finish the monitoring move").await;
    let mini_pc = tb.seed(ItemKind::Task, "Mini PC").await;
    tb.models.answer_json(
        Role::QuickPass,
        json!({
            "intent": "capture", "question": null, "items": [], "people": [], "projects": [],
            "updates": [
                { "item": 1, "status": null, "title": null, "details": null, "price": null, "due": null, "waits_for": 2 },
                { "item": 2, "status": "done", "title": null, "details": null, "price": null, "due": null, "waits_for": null }
            ],
            "verdicts": [], "met": [], "preferences": [], "word_fixes": []
        }),
    );
    let id = tb
        .save_enriched_capture("finish the monitoring move waits for mini PC")
        .await;

    let outcome = QuickPass::new(tb.deps()).file(id).await.unwrap();

    assert!(
        outcome.summary.met.is_empty(),
        "nothing is recorded — the source never waited: {:?}",
        outcome.summary.met
    );
    let met = waiting_met(&tb.deps(), tb.clock.now(), 7).await.unwrap();
    assert!(met.is_empty(), "no met record in the log: {met:?}");
    let item = tb.store.item(move_id).await.unwrap().unwrap();
    assert_eq!(
        item.waiting_on, None,
        "the closed target gives no condition"
    );
    let links = tb.store.links(move_id).await.unwrap();
    assert!(
        links.contains(&LinkInfo {
            relation: Relation::WaitsFor,
            from: move_id,
            to: mini_pc,
        }),
        "the link is stored: {links:?}"
    );
    let mini = tb.store.item(mini_pc).await.unwrap().unwrap();
    assert_eq!(mini.status, ItemStatus::Done, "the target closed");
}

/// The closing entry before the linking one — the same set judged
/// whole — records nothing either.
#[tokio::test]
async fn a_filing_close_entry_before_the_link_records_nothing_too() {
    let tb = Testbed::new();
    let move_id = tb.seed(ItemKind::Task, "Finish the monitoring move").await;
    let mini_pc = tb.seed(ItemKind::Task, "Mini PC").await;
    tb.models.answer_json(
        Role::QuickPass,
        json!({
            "intent": "capture", "question": null, "items": [], "people": [], "projects": [],
            "updates": [
                { "item": 2, "status": "done", "title": null, "details": null, "price": null, "due": null, "waits_for": null },
                { "item": 1, "status": null, "title": null, "details": null, "price": null, "due": null, "waits_for": 2 }
            ],
            "verdicts": [], "met": [], "preferences": [], "word_fixes": []
        }),
    );
    let id = tb
        .save_enriched_capture("finish the monitoring move waits for mini PC")
        .await;

    let outcome = QuickPass::new(tb.deps()).file(id).await.unwrap();

    assert!(
        outcome.summary.met.is_empty(),
        "nothing is recorded in either order: {:?}",
        outcome.summary.met
    );
    let item = tb.store.item(move_id).await.unwrap().unwrap();
    assert_eq!(
        item.waiting_on, None,
        "the closed target gives no condition"
    );
    let mini = tb.store.item(mini_pc).await.unwrap().unwrap();
    assert_eq!(mini.status, ItemStatus::Done, "the target closed");
}

/// A new item in a filing waiting for one the same filing closes:
/// no condition on the draft, nothing recorded, the link is stored.
#[tokio::test]
async fn a_filing_new_item_waiting_for_one_the_same_filing_closes_stores_the_link_only() {
    let tb = Testbed::new();
    let mini_pc = tb.seed(ItemKind::Task, "Mini PC").await;
    tb.models.answer_json(
        Role::QuickPass,
        json!({
            "intent": "capture", "question": null,
            "items": [{
                "kind": "task", "title": "Order new tyres", "details": null,
                "person": null, "project": null, "strength": null, "waiting_on": null,
                "waits_for": 1,
                "due": null, "url": null, "price": null, "topics": []
            }],
            "people": [], "projects": [],
            "updates": [
                { "item": 1, "status": "done", "title": null, "details": null, "price": null, "due": null, "waits_for": null }
            ],
            "verdicts": [], "met": [], "preferences": [], "word_fixes": []
        }),
    );
    let id = tb
        .save_enriched_capture("order new tyres, mini PC is done")
        .await;

    let outcome = QuickPass::new(tb.deps()).file(id).await.unwrap();

    assert!(
        outcome.summary.met.is_empty(),
        "nothing is recorded: {:?}",
        outcome.summary.met
    );
    let created = outcome.run.unwrap().created(0).unwrap();
    let item = tb.store.item(created).await.unwrap().unwrap();
    assert_eq!(
        item.waiting_on, None,
        "the closed target gives the new item no condition"
    );
    let links = tb.store.links(created).await.unwrap();
    assert!(
        links.contains(&LinkInfo {
            relation: Relation::WaitsFor,
            from: created,
            to: mini_pc,
        }),
        "the link is stored: {links:?}"
    );
    let mini = tb.store.item(mini_pc).await.unwrap().unwrap();
    assert_eq!(mini.status, ItemStatus::Done, "the target closed");
}

/// filing with a stored `Sensitive` target — the item that
/// starts waiting for it is raised in the same run, and the receipt shows its lock like
/// any raised item.
#[tokio::test]
async fn a_filing_waiting_for_a_sensitive_target_raises_the_item_and_locks_the_receipt() {
    let tb = Testbed::new();
    let move_id = tb.seed(ItemKind::Task, "Finish the monitoring move").await;
    let mini_pc = tb
        .seed_item(ItemKind::Task, "Mini PC", Sensitivity::Sensitive)
        .await;
    tb.models.answer_json(
        Role::QuickPass,
        json!({
            "intent": "capture", "question": null, "items": [], "people": [], "projects": [],
            "updates": [
                { "item": 1, "status": null, "title": null, "details": null, "price": null, "due": null, "waits_for": 2 }
            ],
            "verdicts": [], "met": [], "preferences": [], "word_fixes": []
        }),
    );
    let id = tb
        .save_enriched_capture("finish the monitoring move waits for mini PC")
        .await;

    let outcome = QuickPass::new(tb.deps()).file(id).await.unwrap();

    let item = tb.store.item(move_id).await.unwrap().unwrap();
    assert_eq!(
        item.sensitivity,
        Sensitivity::Sensitive,
        "the sensitive target's title raised the item"
    );
    assert_eq!(item.waiting_on.as_deref(), Some("Mini PC"));
    let mini = tb.store.item(mini_pc).await.unwrap().unwrap();
    assert_eq!(
        mini.sensitivity,
        Sensitivity::Sensitive,
        "the target kept its level"
    );
    assert!(
        outcome
            .summary
            .raised
            .contains(&"Finish the monitoring move".to_string()),
        "the receipt shows the lock: {:?}",
        outcome.summary.raised
    );
}

/// The lock is for an item raised above the message's own level —
/// a `Sensitive` message's ordinary update raises the item to the capture's level, not
/// above it: nothing in `summary.raised`, no lock on the receipt.
#[tokio::test]
async fn a_sensitive_message_update_gets_no_lock() {
    let tb = Testbed::new();
    let note = tb.seed(ItemKind::Note, "Blood pressure").await;
    tb.models.answer_json(
        Role::QuickPass,
        json!({
            "intent": "capture", "question": null, "items": [], "people": [], "projects": [],
            "updates": [
                { "item": 1, "status": null, "title": null, "details": "High", "price": null, "due": null, "waits_for": null }
            ],
            "verdicts": [], "met": [], "preferences": [], "word_fixes": []
        }),
    );
    let id = tb
        .save_capture_with("my blood pressure is high", Sensitivity::Sensitive)
        .await;

    let outcome = QuickPass::new(tb.deps()).file(id).await.unwrap();

    let item = tb.store.item(note).await.unwrap().unwrap();
    assert_eq!(
        item.sensitivity,
        Sensitivity::Sensitive,
        "the capture's level raised the item"
    );
    assert!(
        outcome.summary.raised.is_empty(),
        "nothing was raised above the message's own level: {:?}",
        outcome.summary.raised
    );
    let capture = tb.load(id).await;
    let text = receipt::receipt_text(
        &capture,
        &outcome,
        &[],
        tb.clock.now(),
        &jiff::tz::TimeZone::UTC,
    );
    assert!(
        !text.contains("Blood pressure** 🔒"),
        "no lock on the receipt: {text}"
    );
}

/// A condition the message worded stays — the link to an
/// open target never overwrites it with the target's title, and no record rides.
#[tokio::test]
async fn a_filing_keeps_a_condition_the_message_worded() {
    let tb = Testbed::new();
    let mini_pc = tb.seed(ItemKind::Task, "Mini PC").await;
    tb.models.answer_json(
        Role::QuickPass,
        json!({
            "intent": "capture", "question": null,
            "items": [{
                "kind": "intention", "title": "Finish the monitoring move", "details": null,
                "person": null, "project": null, "strength": null, "waiting_on": "money",
                "waits_for": 1,
                "due": null, "url": null, "price": null, "topics": []
            }],
            "people": [], "projects": [], "updates": [],
            "verdicts": [], "met": [], "preferences": [], "word_fixes": []
        }),
    );
    let id = tb
        .save_enriched_capture("the move waits for money and the mini PC")
        .await;

    let outcome = QuickPass::new(tb.deps()).file(id).await.unwrap();

    assert!(
        outcome.summary.met.is_empty(),
        "the open target meets nothing: {:?}",
        outcome.summary.met
    );
    let created = outcome.run.unwrap().created(0).unwrap();
    let item = tb.store.item(created).await.unwrap().unwrap();
    assert_eq!(
        item.waiting_on.as_deref(),
        Some("money"),
        "the message's words stand, not the target's title"
    );
    let mini = tb.store.item(mini_pc).await.unwrap().unwrap();
    assert_eq!(mini.status, ItemStatus::Open, "the target stayed open");
}

/// A waiting item stays out of the evening review until its condition
/// is met — a promised waiting intention gets no card while it waits, and gets one
/// once closing its target recorded the met.
#[tokio::test]
async fn a_waiting_intention_gets_no_card_until_its_condition_is_met() {
    let tb = Testbed::new();
    // Seeded yesterday: items created on the review's local day are not candidates, so the seeds sit a day earlier and the test is about the wait.
    tb.clock
        .set(letopis_testkit::fixtures::ts("2026-12-07T10:00:00Z"));
    // A control the review asks about anyway: promised, nothing waiting on it.
    let mut control_draft = ItemDraft::new(
        letopis_core::item::ItemKind::Intention,
        "Send Ivan the photos",
    );
    control_draft.strength = Some(Strength::Promised);
    let control = tb.seed_filed(control_draft).await;
    // The waiting one: promised too, so only the wait keeps it out of the cards.
    let waiting = seed_waiting(&tb, "Finish the sofa move", "money").await;
    tb.clock
        .set(letopis_testkit::fixtures::ts("2026-12-08T10:00:00Z"));

    let cards = pick(&tb.deps(), tb.clock.now()).await.unwrap();
    assert!(
        cards.iter().any(|card| card.item == control),
        "the control still gets its card: {:?}",
        cards.iter().map(|card| card.item).collect::<Vec<_>>()
    );
    assert!(
        !cards.iter().any(|card| card.item == waiting),
        "the waiting intention gets no card: {:?}",
        cards.iter().map(|card| card.item).collect::<Vec<_>>()
    );

    // Closing the target meets the wait, and then the card can come.
    let mini_pc = tb.seed(letopis_core::item::ItemKind::Task, "Mini PC").await;
    seed_wait(&tb, waiting, mini_pc).await;
    act(&tb.deps(), mini_pc, CardAction::Done).await.unwrap();

    let cards = pick(&tb.deps(), tb.clock.now()).await.unwrap();
    assert!(
        cards.iter().any(|card| card.item == waiting),
        "after the condition is met the intention can get a card: {:?}",
        cards.iter().map(|card| card.item).collect::<Vec<_>>()
    );
}

/// An accepted proposal that closes an item meets its waiters — the met
/// record rides the same run as the decision. The shape is the dream's stale drop: a
/// `Stale` proposal whose change closes the target.
#[tokio::test]
async fn an_accepted_stale_drop_proposal_meets_the_wait() {
    let tb = Testbed::new();
    let target = tb
        .seed(letopis_core::item::ItemKind::Task, "Roseberry Pi 5")
        .await;
    let task = seed_waiting(&tb, "Finish the sofa move", "Mini PC").await;
    seed_wait(&tb, task, target).await;
    let change = ChangeSet {
        run: RunKind::Tidy,
        capture: None,
        ops: vec![ChangeOp::Update {
            id: target,
            patch: ItemPatch {
                status: Some(ItemStatus::Dropped),
                ..ItemPatch::default()
            },
            reason: "a newer item supersedes it".to_string(),
        }],
        role: None,
        model: None,
    };
    let id = tb
        .store
        .add_proposal(
            NewProposal {
                kind: ProposalKind::Stale,
                summary: "The want is stale".to_string(),
                evidence: vec![target],
                change,
                sensitivity: Sensitivity::Normal,
                source_run: None,
            },
            tb.clock.now(),
        )
        .await
        .unwrap()
        .id;

    let reply = proposals::decide(&tb.deps(), id, ProposalDecision::Accept)
        .await
        .unwrap();
    assert!(reply.text.ends_with("\n-# ✓ accepted"), "{}", reply.text);
    let met = waiting_met(&tb.deps(), tb.clock.now(), 7).await.unwrap();
    assert!(
        met.contains(&task),
        "the waiting task got the met record: {met:?}"
    );
}

/// A met wait is no longer waiting — the record clears the condition
/// (the log keeps it as the before-image), the item can get a review card after the
/// seven-day window, and undo of the closing run restores the condition.
#[tokio::test]
async fn a_met_wait_is_no_longer_waiting() {
    let tb = Testbed::new();
    let target = tb
        .seed(letopis_core::item::ItemKind::Task, "Roseberry Pi 5")
        .await;
    let mut draft = ItemDraft::new(
        letopis_core::item::ItemKind::Intention,
        "Finish the sofa move",
    );
    draft.waiting_on = Some("Mini PC".to_string());
    draft.strength = Some(Strength::Promised);
    let task = tb.seed_draft(draft).await;
    seed_wait(&tb, task, target).await;

    // The card's Done closes the target: the met clears the condition, and the reply
    // still names it — read before clearing.
    let reply = act(&tb.deps(), target, CardAction::Done).await.unwrap();
    assert!(
        reply
            .text
            .contains("↺ \"Finish the sofa move\" was waiting on Mini PC — still want it?"),
        "the reply still names the condition: {}",
        reply.text
    );
    let item = tb.store.item(task).await.unwrap().unwrap();
    assert_eq!(item.waiting_on, None, "the met cleared the condition");

    // Eight days on — out of the seven-day window — the item can get a card: it is
    // no longer waiting, and its promised strength is a reason of its own.
    tb.clock
        .set(tb.clock.now() + SignedDuration::from_hours(24 * 8));
    let cards = pick(&tb.deps(), tb.clock.now()).await.unwrap();
    assert!(
        cards.iter().any(|card| card.item == task),
        "after the window the item can get a card: {:?}",
        cards.iter().map(|card| card.item).collect::<Vec<_>>()
    );

    // Undo of the closing run restores the condition.
    let undo = match &reply.buttons[0].action {
        ButtonAction::Undo(UndoTarget::Run(run)) => *run,
        other => panic!("expected an undo button, got {other:?}"),
    };
    Undoer::new(tb.deps())
        .undo(UndoTarget::Run(undo))
        .await
        .unwrap();
    let item = tb.store.item(task).await.unwrap().unwrap();
    assert_eq!(
        item.waiting_on.as_deref(),
        Some("Mini PC"),
        "undo restores the condition"
    );
}
