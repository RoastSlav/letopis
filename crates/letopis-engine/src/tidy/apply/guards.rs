//! The guards a tidy refile passes before it joins the plan: tidy never
//! fights its own past changes nor the user. A refile is skipped when it would
//! flip tidy's own not-undone change within [`FLIP_FLOP_WINDOW`], repeat a tidy
//! change the user undid at any age, or change a kind the user set. Every guard
//! reads the item's change log; a store failure is logged and reads as "the refile
//! stands" — the guards are a safety net, never a gate that breaks the night.

use crate::deps::Deps;
use jiff::{SignedDuration, Timestamp};
use letopis_core::change::{ChangeOp, ItemPatch, ItemRef, RunKind, in_effect};
use letopis_core::ids::ItemId;
use letopis_core::item::Item;

/// Tidy never flips a change it made to the same item or field within
/// this window — its own change log is the record (the Deal note → want → note flip).
pub(super) const FLIP_FLOP_WINDOW: SignedDuration = SignedDuration::from_hours(24 * 7);

/// Whether the item's kind was last changed by a `User` run that stands (not undone):
/// the user said what the item is — a card button, `letopis apply` — and tidy does
/// not argue with that. The history is oldest first; the walk goes newest first over
/// the `Update` rows whose patch carries a kind, and the first one
/// [`in_effect`](letopis_core::change::in_effect) decides (`run_kind == User`): a redo
/// puts the original row back in effect, and a row that is not in effect is skipped.
/// The undo runs' mirror rows declare no kind. A store failure is logged and reads as
/// "the user did not set it" — the guard is a safety net, never a gate that breaks
/// the night.
pub(super) async fn kind_is_the_owners(deps: &Deps, item: ItemId) -> bool {
    let history = match deps.store.item_history(item).await {
        Ok(history) => history,
        Err(e) => {
            tracing::warn!(error = %e, "could not read the item history for the owner-kind guard");
            return false;
        }
    };
    for record in history.iter().rev() {
        let ChangeOp::Update { patch, .. } = &record.op else {
            continue;
        };
        if patch.kind.is_none() || record.run_kind == RunKind::Undo {
            continue;
        }
        if !in_effect(record) {
            continue;
        }
        return record.run_kind == RunKind::User;
    }
    false
}

/// Whether `patch` would set a field back to the value it had **before** a `Tidy` run
/// changed the same field, within [`FLIP_FLOP_WINDOW`] of `now`. The
/// field name when it would, `None` when the refile stands. Reads the item's change
/// log; a store failure is logged and reads as "stands" — the guard is a safety net,
/// never a gate that breaks the night.
pub(super) async fn reverses_own_change(
    deps: &Deps,
    item: ItemId,
    patch: &ItemPatch,
    now: Timestamp,
) -> Option<&'static str> {
    let since = now.saturating_sub(FLIP_FLOP_WINDOW).unwrap_or(now);
    let history = match deps.store.item_history(item).await {
        Ok(history) => history,
        Err(e) => {
            tracing::warn!(error = %e, "could not read the item history for the flip-flop guard");
            return None;
        }
    };
    for record in &history {
        // Only tidy's own runs, not undone, within the window.
        if record.run_kind != RunKind::Tidy || record.undone_at.is_some() || record.at < since {
            continue;
        }
        let ChangeOp::Update { patch: earlier, .. } = &record.op else {
            continue;
        };
        // The item as it was before that change: the field's old value.
        let Some(before) = record
            .before
            .as_ref()
            .and_then(|value| serde_json::from_value::<Item>(value.clone()).ok())
        else {
            continue;
        };
        if let Some(field) = reversed_field(patch, earlier, &before) {
            return Some(field);
        }
    }
    None
}

/// Whether `patch` sets a field to the same value an earlier `Tidy` change set it to
/// and the user undid (`undone_at` set) — the Undo is a "no" to that exact change,
/// at any age. The field name when it would, `None` when the refile stands.
pub(super) async fn repeats_undone_change(
    deps: &Deps,
    item: ItemId,
    patch: &ItemPatch,
) -> Option<&'static str> {
    let history = match deps.store.item_history(item).await {
        Ok(history) => history,
        Err(e) => {
            tracing::warn!(error = %e, "could not read the item history for the undone-change guard");
            return None;
        }
    };
    for record in &history {
        // Only tidy's own runs that were undone — the user refused them.
        if record.run_kind != RunKind::Tidy || record.undone_at.is_none() {
            continue;
        }
        let ChangeOp::Update { patch: earlier, .. } = &record.op else {
            continue;
        };
        if let Some(field) = repeated_field(patch, earlier) {
            return Some(field);
        }
    }
    None
}

/// Whether `patch` sets a field that `earlier` also changed back to the value it had
/// in `before` — the flip tidy must not make. A field is compared only when this refile
/// actually sets it: an untouched double-option field flattens to `None`,
/// which would equal a `before` that is also `None` and read as a false flip — a refile
/// that changes just the kind would be refused because tidy once set a project the note
/// never had.
fn reversed_field(patch: &ItemPatch, earlier: &ItemPatch, before: &Item) -> Option<&'static str> {
    if earlier.kind.is_some() && patch.kind == Some(before.kind) {
        return Some("kind");
    }
    if earlier.project.is_some()
        && patch.project.is_some()
        && existing_id(patch.project.flatten()) == before.project
    {
        return Some("project");
    }
    if earlier.person.is_some()
        && patch.person.is_some()
        && existing_id(patch.person.flatten()) == before.person
    {
        return Some("person");
    }
    if earlier.topics.is_some() && patch.topics == Some(before.topics.clone()) {
        return Some("topics");
    }
    if earlier.strength.is_some()
        && patch.strength.is_some()
        && patch.strength.flatten() == before.strength
    {
        return Some("strength");
    }
    None
}

/// Whether `patch` sets the same value in a field that `earlier` set it to — the
/// repeat of an undone change tidy must not make. The fields a refile carries: kind,
/// project, person, topics. Strength is not compared: every refile away from
/// intention clears it, so `Some(None)` would match across two *different* kinds —
/// the kind check above catches a true repeat.
fn repeated_field(patch: &ItemPatch, earlier: &ItemPatch) -> Option<&'static str> {
    if patch.kind.is_some() && patch.kind == earlier.kind {
        return Some("kind");
    }
    if patch.project.is_some() && patch.project == earlier.project {
        return Some("project");
    }
    if patch.person.is_some() && patch.person == earlier.person {
        return Some("person");
    }
    if patch.topics.is_some() && patch.topics == earlier.topics {
        return Some("topics");
    }
    None
}

/// The id an [`ItemRef`] points at, when it points at an existing item; `None` for a
/// reference to a `Create` earlier in the same set (never in a before-image or a
/// refile's project).
fn existing_id(reference: Option<ItemRef>) -> Option<ItemId> {
    match reference {
        Some(ItemRef::Existing(id)) => Some(id),
        Some(ItemRef::New(_)) | None => None,
    }
}
