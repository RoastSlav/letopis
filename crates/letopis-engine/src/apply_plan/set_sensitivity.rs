//! The plan's `set_sensitivity` op: the user lowers (or raises) one item's sensitivity.
//! `{ "op": "set_sensitivity", "item": <id>, "sensitivity": "normal" | "sensitive",
//! "reason": … }` becomes a [`ChangeOp::Update`] whose patch carries only the sensitivity,
//! so it is logged and undone like any other plan op. The filing model can only raise;
//! this op is how the user lowers.

use crate::error::EngineError;
use letopis_core::change::{ChangeOp, ItemPatch};
use letopis_core::ids::ItemId;
use letopis_core::item::Sensitivity;
use serde::Deserialize;

/// `{"op": "set_sensitivity", "item": …, "sensitivity": …, "reason": …}` — the op's fields
/// only; the `"op"` name is checked before the body is read.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct SetSensitivityOp {
    /// Which item.
    item: ItemId,
    /// The new level, by name: `normal` or `sensitive`.
    sensitivity: String,
    /// Why; the plan's reason when absent.
    #[serde(default)]
    reason: Option<String>,
}

/// The level a plan names: exactly `normal` or `sensitive` (the stored spellings).
fn level(name: &str, at: usize) -> Result<Sensitivity, EngineError> {
    match name {
        "normal" => Ok(Sensitivity::Normal),
        "sensitive" => Ok(Sensitivity::Sensitive),
        other => Err(EngineError::Invalid(format!(
            "op {at}: unknown sensitivity {other:?}; use \"normal\" or \"sensitive\""
        ))),
    }
}

/// The update the op stands for. A value the item already has is accepted: the update is
/// a logged no-op, never an error.
pub(super) fn parse(
    op: SetSensitivityOp,
    plan_reason: &str,
    at: usize,
) -> Result<ChangeOp, EngineError> {
    Ok(ChangeOp::Update {
        id: op.item,
        patch: ItemPatch {
            sensitivity: Some(level(&op.sensitivity, at)?),
            ..ItemPatch::default()
        },
        reason: op.reason.unwrap_or_else(|| plan_reason.to_string()),
    })
}
