//! Raising the user's own words when a filing marks something sensitive.

use crate::deps::Deps;
use crate::error::EngineError;
use letopis_core::change::{ChangeOp, ChangeSet};
use letopis_core::ids::{CaptureId, TurnId};
use letopis_core::item::Sensitivity;

/// Whether the change set creates or updates an item above `base`: the filing marked
/// something `Sensitive` that the capture itself is not.
pub(super) fn filing_raises_above(set: &ChangeSet, base: Sensitivity) -> bool {
    set.ops.iter().any(|op| {
        let level = match op {
            ChangeOp::Create { draft, .. } => Some(draft.sensitivity),
            ChangeOp::Update { patch, .. } => patch.sensitivity,
            _ => None,
        };
        level.is_some_and(|level| base.stricter(level) != base)
    })
}

/// Raises the capture, its turns, and (for an assistant session's capture) the session turns
/// it was joined from. Raise-only bookkeeping on text the user already wrote, not a knowledge
/// change, so it is logged for debugging only.
pub(super) async fn raise_text(deps: &Deps, capture: CaptureId) -> Result<(), EngineError> {
    let capture_raised = deps.store.raise_capture_sensitivity(capture).await?;
    let mut turns_raised = deps.store.raise_turn_sensitivity(capture).await?;
    let sources = deps
        .store
        .kv_get(&letopis_core::capture::source_turns_key(capture))
        .await?;
    if let Some(value) = sources
        && let Some(list) = value.get("turns")
    {
        let ids: Vec<TurnId> = serde_json::from_value(list.clone()).unwrap_or_else(|e| {
            tracing::warn!(%capture, error = %e, "the session turns note is malformed; skipping it");
            Vec::new()
        });
        turns_raised += deps.store.raise_turns_sensitivity(&ids).await?;
    }
    tracing::debug!(%capture, capture_raised, turns_raised, "raised the capture's text");
    Ok(())
}
