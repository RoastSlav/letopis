//! What a card button does: Done closes the item, Not now fades it (an old item goes
//! to the background for good), Not doing it drops it. Every change goes through
//! `apply` as a user run, so it is logged and undoable. Done and Drop carry provenance
//! `Confirmed` — closing an item is the user approving its end — while Not now and
//! Someday only fade strength: fading is not approval, and `Confirmed` would make the item
//! invisible to the waiting-on trigger and untouchable by later model runs.

use super::answers::{close_open_asks, record_press_answer};
use super::cards;
use super::{CardReply, FADE_AFTER_SKIPS, OLD_AFTER_DAYS, REVIEW_ANSWER_REASON};
use crate::attention;
use crate::deps::Deps;
use crate::dream::pages::owner_item;
use crate::error::EngineError;
use jiff::{SignedDuration, Timestamp};
use letopis_core::attention::AskSurface;
use letopis_core::change::{ChangeOp, ChangeSet, ItemPatch, Relation, RunKind, UndoTarget};
use letopis_core::chat::{Button, ButtonAction, CardAction, MessageRef};
use letopis_core::ids::{ItemId, RunId};
use letopis_core::item::{Item, ItemKind, ItemStatus, Origin, Provenance, Strength};

/// Acts on one card button press: the action goes through first, then the press
/// answers the attention ledger's open ask for the item — the review card's
/// ask for the review's own actions, the `Fade` ask the follow-up question recorded for
/// its buttons. A follow-up question the reply carries — the gentle fade's, the drop
/// confirmation — is recorded as a `Fade` ask of its own. Returns the reply text and any
/// buttons the reply carries: the gentle fade's question after the fourth skip, the drop
/// confirmation for a promised item or one made for someone, or an Undo button
/// for a change that can be taken back.
///
/// # Errors
///
/// [`EngineError::Invalid`] when the item is unknown or the action does not fit its kind;
/// [`EngineError::Store`] with any store failure.
pub async fn act(deps: &Deps, item: ItemId, action: CardAction) -> Result<CardReply, EngineError> {
    act_on_message(deps, item, action, None).await
}

/// [`act`] for a press on a known chat message: the press answers the ask of
/// that message when the item has an unanswered one there — the same item may be in an
/// older review message too — and otherwise the newest open ask for the item, as `act`.
///
/// # Errors
///
/// As [`act`].
pub async fn act_on_message(
    deps: &Deps,
    item: ItemId,
    action: CardAction,
    message: Option<&MessageRef>,
) -> Result<CardReply, EngineError> {
    let now = deps.clock.now();
    let Some(item) = deps.store.item(item).await? else {
        return Err(EngineError::Invalid(format!("no item {item}")));
    };
    if !item.status.is_live() {
        // The press still closes its ask, so the card's row does not stay open on
        // the review message; "closed" is not a decline.
        close_open_asks(deps, &item, message).await;
        return Ok(CardReply::text("That one is already taken care of."));
    }
    let reply = match action {
        CardAction::Done => done(deps, &item, now).await,
        CardAction::NotNow => not_now(deps, &item, now).await,
        CardAction::Drop => drop_item(deps, &item, now, false).await,
        CardAction::DropConfirmed => drop_item(deps, &item, now, true).await,
        CardAction::Someday => someday(deps, &item, now).await,
        CardAction::Wake => wake(deps, &item, now).await,
        CardAction::Background => background(deps, &item, now).await,
        CardAction::Happened => {
            event_outcome(
                deps,
                &item,
                now,
                ItemStatus::Happened,
                "It happened",
                "Happened",
            )
            .await
        }
        CardAction::DidNotHappen => {
            event_outcome(
                deps,
                &item,
                now,
                ItemStatus::Cancelled,
                "Didn't happen",
                "Didn't happen",
            )
            .await
        }
        CardAction::Moved => Ok(CardReply::text("Tell me the new date.")),
    }?;
    // The press answers the ledger's open ask, after the action went
    // through: the review card's Done / Not now / Not doing it answer the `Review`
    // ask, and the follow-up question's Someday and the confirmed drop answer the
    // `Fade` ask the question itself recorded. Drop answers whichever is open — the
    // fade question's "Drop it" when one is, the review card's "Not doing it"
    // otherwise.
    record_press_answer(deps, &item, action, message).await;
    // The follow-up questions this reply carries — the gentle fade's, the drop
    // confirmation — are asks of their own: recorded as `Fade` asks,
    // after the press that asked them is answered, so the two never cross. A ledger
    // failure is logged, never fails the button.
    if reply
        .buttons
        .iter()
        .any(|button| matches!(button.action, ButtonAction::Card { .. }))
        && let Err(e) =
            attention::record_ask(deps, AskSurface::Fade, Some(item.id), None, None).await
    {
        tracing::error!(
            error = %e, item = %item.id,
            "could not record the follow-up ask on the ledger"
        );
    }
    Ok(reply)
}

/// Done: a task becomes `done`, an intention `achieved`; the skip count forgets.
async fn done(deps: &Deps, item: &Item, now: Timestamp) -> Result<CardReply, EngineError> {
    let status = match item.kind {
        ItemKind::Task => ItemStatus::Done,
        ItemKind::Intention => ItemStatus::Achieved,
        kind => {
            return Err(EngineError::Invalid(format!(
                "a {} has no done answer",
                kind.as_str()
            )));
        }
    };
    let (applied, records) = update_with_waits(
        deps,
        item,
        ItemPatch {
            status: Some(status),
            provenance: Some(Provenance::Confirmed),
            ..ItemPatch::default()
        },
        "answered Done on an evening review card",
        now,
    )
    .await?;
    deps.store.reset_skips(item.id, now).await?;
    // closing the item meets the wait of every live item waiting for
    // it — the reply says so, like the receipt's `↺` line.
    let mut text = cards::cap(&format!("Done: {}.", item.title));
    for record in &records {
        text.push('\n');
        text.push_str(&record.line());
    }
    Ok(CardReply {
        text,
        buttons: vec![Button {
            label: "Undo".to_string(),
            action: ButtonAction::Undo(UndoTarget::Run(applied)),
        }],
    })
}

/// A past-event outcome: mark the event with `status`. A user run, undoable.
async fn event_outcome(
    deps: &Deps,
    item: &Item,
    now: Timestamp,
    status: ItemStatus,
    answer_name: &str,
    reply_label: &str,
) -> Result<CardReply, EngineError> {
    if item.kind != ItemKind::Event {
        return Err(EngineError::Invalid(format!(
            "a {} is not an event",
            item.kind.as_str()
        )));
    }
    let (applied, records) = update_with_waits(
        deps,
        item,
        ItemPatch {
            status: Some(status),
            provenance: Some(Provenance::Confirmed),
            ..ItemPatch::default()
        },
        &format!("answered {answer_name} on an event card"),
        now,
    )
    .await?;
    let mut text = cards::cap(&format!("{reply_label}: {}.", item.title));
    for record in &records {
        text.push('\n');
        text.push_str(&record.line());
    }
    Ok(CardReply {
        text,
        buttons: vec![Button {
            label: "Undo".to_string(),
            action: ButtonAction::Undo(UndoTarget::Run(applied)),
        }],
    })
}

/// Not now: an old item goes to the background for good; a recent one fades
/// one strength step (a task keeps its status, only the skip count grows). On the fourth
/// skip the gentle fade asks instead — nothing changes on its own.
async fn not_now(deps: &Deps, item: &Item, now: Timestamp) -> Result<CardReply, EngineError> {
    if is_old(item, now) {
        deps.store.set_background(item.id, true, now).await?;
        return Ok(CardReply::text("OK, I'll leave it in the background."));
    }
    let skips = deps.store.mark_skipped(item.id, now).await?;
    if skips >= FADE_AFTER_SKIPS {
        return Ok(cards::fade_question(item.id));
    }
    if item.kind == ItemKind::Intention
        && let Some(next) = step_down(item.strength)
    {
        update(
            deps,
            item,
            ItemPatch {
                strength: Some(Some(next)),
                ..ItemPatch::default()
            },
            "answered Not now on an evening review card",
            now,
        )
        .await?;
    }
    Ok(CardReply::text("OK, not now."))
}

/// The gentle fade's answer: keep the item, but as "someday". An intention's
/// strength drops all the way there; a task has no strength, so "someday" moves it to the
/// background for good. Either way the skip
/// count forgets.
async fn someday(deps: &Deps, item: &Item, now: Timestamp) -> Result<CardReply, EngineError> {
    match item.kind {
        ItemKind::Intention => {
            if item.strength != Some(Strength::Someday) {
                update(
                    deps,
                    item,
                    ItemPatch {
                        strength: Some(Some(Strength::Someday)),
                        ..ItemPatch::default()
                    },
                    "chose someday in the evening review",
                    now,
                )
                .await?;
            }
        }
        ItemKind::Task => {
            // No strength to lower: the background flag is what keeps the review off it.
            deps.store.set_background(item.id, true, now).await?;
        }
        _ => {}
    }
    deps.store.reset_skips(item.id, now).await?;
    Ok(CardReply::text("OK, I'll keep it as a someday."))
}

/// Not doing it: status `dropped`, kept in history. A promised item asks once to
/// confirm first; a task made for someone asks the same way; the confirm button
/// re-sends the action as [`CardAction::DropConfirmed`]. The reads behind the ask — the
/// owner, the links, the person — that fail are errors of the press, never a silent drop.
async fn drop_item(
    deps: &Deps,
    item: &Item,
    now: Timestamp,
    confirmed: bool,
) -> Result<CardReply, EngineError> {
    if !confirmed && item.strength == Some(Strength::Promised) {
        return Ok(drop_confirm(
            item,
            format!("\"{}\" is promised. Drop it anyway?", item.title),
        ));
    }
    if !confirmed && made_for_someone(deps, item).await? {
        return Ok(drop_confirm(
            item,
            format!("\"{}\" is for someone. Drop it anyway?", item.title),
        ));
    }
    let (applied, _records) = update_with_waits(
        deps,
        item,
        ItemPatch {
            status: Some(ItemStatus::Dropped),
            provenance: Some(Provenance::Confirmed),
            ..ItemPatch::default()
        },
        "answered Not doing it on an evening review card",
        now,
    )
    .await?;
    deps.store.reset_skips(item.id, now).await?;
    Ok(CardReply {
        text: cards::cap(&format!("Dropped: {}.", item.title)),
        buttons: vec![Button {
            label: "Undo".to_string(),
            action: ButtonAction::Undo(UndoTarget::Run(applied)),
        }],
    })
}

/// The drop confirmation: the question and the one confirm button, as the
/// promised case's. The text names the task, never who it is for — the person may be
/// sensitive.
fn drop_confirm(item: &Item, question: String) -> CardReply {
    CardReply {
        text: cards::cap(&question),
        buttons: vec![Button {
            label: "Yes, drop it".to_string(),
            action: ButtonAction::Card {
                item: item.id,
                action: CardAction::DropConfirmed,
            },
        }],
    }
}

/// Whether the task is made for someone: its `person` field, or the target
/// of a `For` link from itself, is a `Person` item — an archived or merged one is
/// still a person, the kind is what counts. The user's own item never asks; no
/// owner known, any person asks (the safe side). A link of another relation, or a
/// link into the task from elsewhere, does not count. Every read that fails is the
/// press's error, never a silent drop.
async fn made_for_someone(deps: &Deps, item: &Item) -> Result<bool, EngineError> {
    if item.kind != ItemKind::Task {
        return Ok(false);
    }
    let mut targets: Vec<ItemId> = Vec::new();
    if let Some(person) = item.person {
        targets.push(person);
    }
    for link in deps.store.links(item.id).await? {
        if link.relation == Relation::For && link.from == item.id {
            targets.push(link.to);
        }
    }
    if targets.is_empty() {
        return Ok(false);
    }
    let owner = owner_item(deps).await?;
    for target in targets {
        let Some(person) = deps.store.item(target).await? else {
            continue;
        };
        if person.kind != ItemKind::Person {
            continue;
        }
        if owner.is_some_and(|owner| owner == person.id) {
            continue;
        }
        return Ok(true);
    }
    Ok(false)
}

/// One update through the change log as a user run; returns the run's id (an undo target).
/// The reason carries [`REVIEW_ANSWER_REASON`], so the focus step does not read the answer
/// as a fresh touch (faded items do not come straight back).
async fn update(
    deps: &Deps,
    item: &Item,
    patch: ItemPatch,
    reason: &str,
    now: Timestamp,
) -> Result<RunId, EngineError> {
    apply_patch(
        deps,
        item,
        patch,
        format!("{REVIEW_ANSWER_REASON}{reason}"),
        now,
    )
    .await
}

/// One update through the change log as a user run with the reason as given; returns the
/// run's id (an undo target).
async fn apply_patch(
    deps: &Deps,
    item: &Item,
    patch: ItemPatch,
    reason: String,
    now: Timestamp,
) -> Result<RunId, EngineError> {
    let set = ChangeSet {
        run: RunKind::User,
        capture: None,
        ops: vec![ChangeOp::Update {
            id: item.id,
            patch,
            reason,
        }],
        role: None,
        model: None,
    };
    let applied = deps.store.apply(set, now).await?;
    Ok(applied.run)
}

/// One update through the change log as a user run with the reason as given, plus the
/// met records the closure produces: every live item waiting for the
/// closed one gets its record in the same run, one `/undo` takes them back. Returns
/// the run's id (an undo target) and the records, for the reply.
async fn update_with_waits(
    deps: &Deps,
    item: &Item,
    patch: ItemPatch,
    reason: &str,
    now: Timestamp,
) -> Result<(RunId, Vec<crate::waits::MetRecord>), EngineError> {
    let mut set = ChangeSet {
        run: RunKind::User,
        capture: None,
        ops: vec![ChangeOp::Update {
            id: item.id,
            patch,
            reason: format!("{REVIEW_ANSWER_REASON}{reason}"),
        }],
        role: None,
        model: None,
    };
    let records = crate::waits::record_met(deps, &mut set).await?;
    let applied = deps.store.apply(set, now).await?;
    Ok((applied.run, records))
}

/// Wake: the item the user woke from a nudge is relevant after all. The patch
/// lifts the dormant flag when there is one; on an awake item it is a plain touch —
/// `updated_at` becomes fresh, so an older item cannot be nudged again for another 60
/// idle days. Either way it is a user run: logged and undoable, and the
/// reply carries the Undo button like every card change. The reason is a plain user run,
/// not a review answer: waking is a fresh touch, and the focus signal should see it.
async fn wake(deps: &Deps, item: &Item, now: Timestamp) -> Result<CardReply, EngineError> {
    let applied = apply_patch(
        deps,
        item,
        ItemPatch {
            dormant: Some(false),
            ..ItemPatch::default()
        },
        "woke it from a nudge".to_string(),
        now,
    )
    .await?;
    Ok(CardReply {
        text: "OK, it's back.".to_string(),
        buttons: vec![Button {
            label: "Undo".to_string(),
            action: ButtonAction::Undo(UndoTarget::Run(applied)),
        }],
    })
}

/// Background: the nudge's "this is old, leave it" answer — the review-state
/// background flag, bookkeeping, no change log entry.
async fn background(deps: &Deps, item: &Item, now: Timestamp) -> Result<CardReply, EngineError> {
    deps.store.set_background(item.id, true, now).await?;
    Ok(CardReply::text("OK, I'll leave it."))
}

/// One strength step down: promised → planned → someday; a someday intention (or a
/// task, which has no strength) does not step further.
fn step_down(strength: Option<Strength>) -> Option<Strength> {
    match strength {
        Some(Strength::Promised) => Some(Strength::Planned),
        Some(Strength::Planned) => Some(Strength::Someday),
        Some(Strength::Someday) | None => None,
    }
}

/// Whether an item is old for the background rule: imported, or created more than
/// [`OLD_AFTER_DAYS`] days ago.
fn is_old(item: &Item, now: Timestamp) -> bool {
    if item.origin == Origin::Imported {
        return true;
    }
    let age = SignedDuration::from_hours(24 * OLD_AFTER_DAYS);
    now - item.created_at > age
}
