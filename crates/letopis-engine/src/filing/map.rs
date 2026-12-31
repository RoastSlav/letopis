//! Mapping the model's words onto the domain: which status an update's `status` becomes
//! for an item's kind.

use super::FilingError;
use super::json::UpdateStatus;
use letopis_core::item::{ItemKind, ItemStatus};

/// The status an update's `status` becomes for a kind: "done" is the first of `Done`,
/// `Achieved`, `Happened` the kind allows; "dropped" is `Dropped`, or `Cancelled` for
/// events.
pub(super) fn map_status(status: UpdateStatus, kind: ItemKind) -> Result<ItemStatus, FilingError> {
    match status {
        UpdateStatus::Done => [ItemStatus::Done, ItemStatus::Achieved, ItemStatus::Happened]
            .into_iter()
            .find(|s| kind.statuses().contains(s))
            .ok_or_else(|| FilingError::Invalid(format!("{} can't be done", kind.as_str()))),
        UpdateStatus::Dropped if kind == ItemKind::Event => Ok(ItemStatus::Cancelled),
        UpdateStatus::Dropped => kind
            .statuses()
            .contains(&ItemStatus::Dropped)
            .then_some(ItemStatus::Dropped)
            .ok_or_else(|| FilingError::Invalid(format!("{} can't be dropped", kind.as_str()))),
    }
}
