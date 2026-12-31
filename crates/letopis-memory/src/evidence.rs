//! The evidence rule on undo in the memory store: the pure rule lives in
//! `letopis_core::change::evidence`; this module applies it to the state's log and items.

use letopis_core::{
    change::{ChangeRecord, evidence_standing},
    ids::{CaptureId, ItemId},
};

use super::{MemoryStore, State};

impl MemoryStore {
    /// Seeds evidence an undo before left attached: attaches `capture` to
    /// `item` with no change-log row. Test seeding only — after no port call
    /// leaves a leftover behind.
    #[doc(hidden)]
    pub fn attach_unlogged(&self, item: ItemId, capture: CaptureId) {
        let mut guard = self.lock();
        if let Some(item) = guard.items.get_mut(&item)
            && !item.captures.contains(&capture)
        {
            item.captures.push(capture);
        }
    }
}

/// Applies the rule for every pair over the log: attach when a run of the capture is still
/// in effect, detach when none is, leave it when the log has no say.
pub(super) fn apply(state: &mut State, pairs: &[(ItemId, CaptureId)]) {
    for &(item, capture) in pairs {
        let history: Vec<ChangeRecord> = state
            .log
            .iter()
            .filter(|row| row.item == Some(item))
            .cloned()
            .collect();
        match evidence_standing(&history, capture) {
            Some(true) => {
                if let Some(item) = state.items.get_mut(&item)
                    && !item.captures.contains(&capture)
                {
                    item.captures.push(capture);
                }
            }
            Some(false) => {
                if let Some(item) = state.items.get_mut(&item) {
                    item.captures.retain(|kept| *kept != capture);
                }
            }
            None => {}
        }
    }
}
