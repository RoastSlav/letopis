//! The change-log row writer of the memory store's apply, split out of
//! [`super::apply_set`] under R7.

use jiff::Timestamp;
use letopis_core::change::{ChangeOp, ChangeRecord, ChangeSet};
use letopis_core::error::StoreError;
use letopis_core::ids::{ChangeId, CollectionId, ItemId, RunId};
use letopis_core::item::Item;

use crate::State;

/// Appends one change-log row and returns it. `collection` names the collection a collection
/// op touched, so undoing a `CreateCollection` knows which one to delete.
#[allow(
    clippy::too_many_arguments,
    reason = "the logging arguments (run, op index, item/page, op, before, at) travel with every row"
)]
pub(crate) fn push_row(
    state: &mut State,
    run: RunId,
    set: &ChangeSet,
    item: Option<ItemId>,
    collection: Option<CollectionId>,
    op: ChangeOp,
    before: Option<&Item>,
    at: Timestamp,
) -> Result<ChangeRecord, StoreError> {
    let before = before
        .map(|item| {
            serde_json::to_value(item)
                .map_err(|e| StoreError::Backend(format!("serialize before-image: {e}")))
        })
        .transpose()?;
    let row = ChangeRecord {
        id: ChangeId::new(),
        run,
        run_kind: set.run,
        capture: set.capture,
        item,
        collection,
        page: None,
        op,
        before,
        at,
        undone_at: None,
        undoes_change: None,
    };
    state.log.push(row.clone());
    Ok(row)
}
