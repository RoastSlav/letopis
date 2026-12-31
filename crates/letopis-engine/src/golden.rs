//! The golden set: saving a correction as a test case, and the check that
//! decides whether a filing run corrected an earlier model-made item — the one that
//! puts the **Add to tests** button on the receipt.
//!
//! A case carries its context: the original message, the recent conversation it came
//! with (the turns before it, raw), a snapshot of the items it refers to, and the
//! items' current state as the expected result (project and person as titles, never
//! ids — R12). Cases are personal data: the sensitivity is the strictest of the
//! capture and everything shown, so a `Sensitive` capture makes a `Sensitive`
//! case that never leaves the store.

use crate::deps::Deps;
use crate::error::EngineError;
use jiff::{SignedDuration, Timestamp};
use letopis_core::change::{AppliedRun, ChangeOp, RunKind};
use letopis_core::golden::{
    GoldenExpected, GoldenItem, GoldenKind, GoldenTurn, MAX_CAPTURE_TEXT, NewGoldenCase,
};
use letopis_core::ids::{CaptureId, ItemId, RunId};
use letopis_core::item::Item;

/// How long an item a model run changed is still "recent": a filing run that changes
/// it within the window corrects a model-made item.
const CORRECTION_WINDOW: SignedDuration = SignedDuration::from_hours(24 * 7);

/// What "Add to tests" saved.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SavedGolden {
    /// A new case was saved.
    Saved {
        /// The case's number in the `/tests` list (oldest first).
        number: usize,
    },
    /// A case for this run was already saved — a second press, or a concurrent one
    /// that hit the unique key.
    Already {
        /// The case's number in the `/tests` list (oldest first).
        number: usize,
    },
    /// Every record of the run was undone: the correction never stood, so no case
    /// was created.
    Undone,
}

/// Saves the correction `run` made to `capture` as a golden case: the original
/// message, the recent conversation (the newest turns before the capture), a snapshot
/// of the items BEFORE the correction (the change log's before images of every update
/// and remove, removed items included) and the current state of every item the run
/// created or updated as the expected result. "Already saved" is keyed on the run: a
/// second press (or a concurrent one that hits the store's unique key on
/// `source_run`) finds the case again. If every record of the run was undone, no
/// case is created and [`SavedGolden::Undone`] comes back; when only some records
/// were undone, the case is built from the records that stand — the undone ones
/// belong in neither the expected result nor the snapshot.
///
/// # Errors
///
/// [`EngineError::Store`] when the capture does not exist or a store read or write
/// fails.
pub async fn save_from_run(
    deps: &Deps,
    capture_id: CaptureId,
    run_id: RunId,
) -> Result<SavedGolden, EngineError> {
    let capture = deps.store.capture(capture_id).await?.ok_or_else(|| {
        EngineError::Store(letopis_core::error::StoreError::NotFound(format!(
            "capture {capture_id}"
        )))
    })?;
    let records = deps.store.run_changes(run_id).await?;
    // "Already saved" is keyed on the run.
    let existing = deps.store.golden_cases().await?;
    if let Some(at) = existing
        .iter()
        .position(|case| case.source_run == Some(run_id))
    {
        return Ok(SavedGolden::Already { number: at + 1 });
    }
    // Every record of the run undone: the correction never stood.
    if !records.is_empty() && records.iter().all(|record| record.undone_at.is_some()) {
        return Ok(SavedGolden::Undone);
    }
    // Only the records that stand build the case: when part of a correcting run
    // was undone, those corrections never stood, so they belong in neither the
    // expected result nor the snapshot.
    let records: Vec<letopis_core::change::ChangeRecord> = records
        .into_iter()
        .filter(|record| record.undone_at.is_none())
        .collect();
    // The items the run created or updated, in change order; removed items are not
    // part of a corrected result. Project and person as titles, never ids (R12).
    let touched = touched_ids(&records);
    let (items, titles) = with_ref_titles(deps, &touched).await?;
    // The conversation: the newest turns before the message, raw. The turns
    // carry the captures they came from; those captures' sensitivities fold into
    // the case's too (an earlier Sensitive message makes the whole case Sensitive).
    let mut conversation: Vec<GoldenTurn> = Vec::new();
    let mut turn_captures: Vec<CaptureId> = Vec::new();
    // The turns' own sensitivity folds too: Bayun's and Hermes's turns have no capture.
    let mut turns_sensitivity = letopis_core::item::Sensitivity::Normal;
    if let Some(channel) = &capture.input.channel {
        let limit = u32::try_from(letopis_core::golden::MAX_CONVERSATION_TURNS).unwrap_or(u32::MAX);
        for turn in deps
            .store
            .turns_before(channel, capture.input.said_at, limit)
            .await?
        {
            if let Some(cap) = turn.capture {
                turn_captures.push(cap);
            }
            turns_sensitivity = turns_sensitivity.stricter(turn.sensitivity);
            conversation.push(GoldenTurn {
                speaker: turn.speaker,
                text: turn.text,
            });
        }
    }
    let expected: Vec<GoldenExpected> = items
        .iter()
        .map(|item| GoldenExpected {
            kind: Some(item.kind),
            title: item.title.clone(),
            status: Some(item.status),
            due: item.due,
            repeat: item.repeat,
            topics: item.topics.clone(),
            project: title_of(&titles, item.project),
            person: title_of(&titles, item.person),
            provenance: item.provenance,
            strength: item.strength,
            waiting_on: item.waiting_on.clone(),
            update_of: None,
        })
        .collect();
    // The snapshot: the items BEFORE the correction — the change log's before
    // images of every update and remove the run made, first row per item (the
    // records come oldest first, so the first row is the state before this run).
    // A removed item stays in the snapshot even though the item is gone now.
    let mut seen: Vec<ItemId> = Vec::new();
    let mut snapshot_items: Vec<Item> = Vec::new();
    for record in &records {
        let target = match &record.op {
            ChangeOp::Update { .. } | ChangeOp::Remove { .. } => record.item,
            _ => None,
        };
        let Some(id) = target else { continue };
        if seen.contains(&id) {
            continue;
        }
        seen.push(id);
        let Some(before) = &record.before else {
            continue;
        };
        let Ok(item) = serde_json::from_value::<Item>(before.clone()) else {
            continue;
        };
        snapshot_items.push(item);
    }
    let snapshot: Vec<GoldenItem> = snapshot_items
        .iter()
        .map(|item| GoldenItem {
            kind: item.kind,
            title: item.title.clone(),
            // Cases saved from a run keep the snapshot small:
            // the body is not carried, so a recall case carries its own.
            body: None,
            status: item.status,
            due: item.due,
            waiting_on: item.waiting_on.clone(),
            price: item.price.clone(),
            strength: item.strength,
            url: item.url.clone(),
        })
        .collect();
    // The strictest sensitivity of the capture, every item shown — the
    // current items and the snapshot's before images — and the captures the
    // carried conversation turns came from (one batched read, in the
    // order asked; sensitivity folds the same way).
    let mut sensitivity = capture
        .input
        .sensitivity
        .stricter(crate::context::sensitivity_of(&items))
        .stricter(crate::context::sensitivity_of(&snapshot_items))
        .stricter(turns_sensitivity);
    for cap in deps.store.captures_by_ids(&turn_captures).await? {
        sensitivity = sensitivity.stricter(cap.input.sensitivity);
    }
    let new = NewGoldenCase {
        kind: GoldenKind::Filing,
        capture_text: capture
            .text_for_model()
            .chars()
            .take(MAX_CAPTURE_TEXT)
            .collect(),
        conversation,
        items: snapshot,
        expected,
        answer_note: None,
        sensitivity,
        source_run: Some(run_id),
    };
    // A concurrent second press hits the store's unique key on `source_run`: the
    // case is there, this press only finds its number again.
    match deps.store.add_golden(new, deps.clock.now()).await {
        Ok(_) => Ok(SavedGolden::Saved {
            number: existing.len() + 1,
        }),
        Err(letopis_core::error::StoreError::Conflict(_)) => {
            let cases = deps.store.golden_cases().await?;
            match cases
                .iter()
                .position(|case| case.source_run == Some(run_id))
            {
                Some(at) => Ok(SavedGolden::Already { number: at + 1 }),
                None => Err(EngineError::Store(
                    letopis_core::error::StoreError::Conflict(format!(
                        "a golden case for run {run_id} was refused but is not saved"
                    )),
                )),
            }
        }
        Err(e) => Err(EngineError::Store(e)),
    }
}

/// Whether the filing run `run` corrected an earlier model-made item: one of
/// its update or remove ops touches an item whose previous change — the newest
/// change not from this run — came from a model run (`Filing`, `Check` or `Tidy`,
/// the runs that must not touch confirmed items) within [`CORRECTION_WINDOW`] of
/// the change. Such a run's receipt gets the **Add to tests** button.
///
/// The check reads in one batch: every change to the items the run touched since
/// the earliest record's window start — a previous change older than that is past
/// every record's window anyway — instead of one history per item.
///
/// # Errors
///
/// [`EngineError::Store`] when the change log cannot be read.
pub async fn corrects_model_item(deps: &Deps, run: &AppliedRun) -> Result<bool, EngineError> {
    let records = deps.store.run_changes(run.run).await?;
    // The items the run updated or removed, with each record's time, in record
    // order; nothing touched means no correction and no read.
    let targets: Vec<(ItemId, Timestamp)> = records
        .iter()
        .filter_map(|record| match &record.op {
            ChangeOp::Update { .. } | ChangeOp::Remove { .. } => Some((record.item?, record.at)),
            _ => None,
        })
        .collect();
    if targets.is_empty() {
        return Ok(false);
    }
    // One batched read: every change to the targeted items since the earliest
    // record's window start, oldest first.
    let since = targets
        .iter()
        .map(|(_, at)| window_start(*at))
        .min()
        .unwrap_or(Timestamp::UNIX_EPOCH);
    let ids: Vec<ItemId> = targets.iter().map(|(id, _)| *id).collect();
    let changes = deps.store.item_changes(&ids, since).await?;
    for (id, at) in &targets {
        // The newest change not from this run: the item's previous state.
        let Some(previous) = changes
            .iter()
            .rev()
            .find(|row| row.item == Some(*id) && row.run != run.run)
        else {
            continue;
        };
        // A model run (filing, check, tidy — the runs that must not touch confirmed
        // items) that changed the item within the window before this change. Tidy
        // counts on purpose: a tidy change to an item means the item was model-made
        // and the user is correcting it, even though the correction metrics only
        // attribute the quick_pass and check runs (the ones that file items).
        let model_run = matches!(
            previous.run_kind,
            RunKind::Filing | RunKind::Check | RunKind::Tidy
        );
        if model_run && previous.at >= window_start(*at) {
            return Ok(true);
        }
    }
    Ok(false)
}

/// The start of the correction window around `at`: the oldest change that still
/// counts for a record applied at `at`.
fn window_start(at: Timestamp) -> Timestamp {
    at.saturating_sub(CORRECTION_WINDOW).unwrap_or(at)
}

/// The item ids the run created or updated, in change order, without duplicates;
/// removed items are not among them.
pub(crate) fn touched_ids(records: &[letopis_core::change::ChangeRecord]) -> Vec<ItemId> {
    let mut touched: Vec<ItemId> = Vec::new();
    for record in records {
        let target = match &record.op {
            ChangeOp::Create { .. } | ChangeOp::Update { .. } => record.item,
            _ => None,
        };
        if let Some(id) = target
            && !touched.contains(&id)
        {
            touched.push(id);
        }
    }
    touched
}

/// The items of `ids` (store order), then their project and person items — the refs
/// read for titles, never ids shown (R12).
pub(crate) async fn with_ref_titles(
    deps: &Deps,
    ids: &[ItemId],
) -> Result<(Vec<Item>, Vec<Item>), EngineError> {
    let items: Vec<Item> = deps.store.items_by_id(ids).await?;
    let refs: Vec<ItemId> = items
        .iter()
        .flat_map(|item| [item.project, item.person].into_iter().flatten())
        .collect();
    let titles: Vec<Item> = deps.store.items_by_id(&refs).await?;
    Ok((items, titles))
}

/// The title of the item a ref points at, `None` when it points nowhere or the store
/// no longer knows it.
pub(crate) fn title_of(items: &[Item], id: Option<ItemId>) -> Option<String> {
    let id = id?;
    items
        .iter()
        .find(|item| item.id == id)
        .map(|item| item.title.clone())
}
