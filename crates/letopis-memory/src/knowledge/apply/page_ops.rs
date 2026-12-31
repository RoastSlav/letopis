//! The per-operation steps of [`super::apply_set`] for the standing pages, the user
//! marker and evidence: one named step per op, each writing its rows and its
//! change-log row with the before-image, in the order the set lists them.

use letopis_core::{
    change::{AppliedChange, ChangeOp, ChangeRecord, ItemRef, evidence_standing, resolve},
    error::StoreError,
    ids::{CaptureId, ChangeId, ItemId, PageId},
    item::Sensitivity,
    pages::{BuiltIn, KnowledgePage, ME_OWNER_KEY, PageScope, PageSection},
};

use super::ops::OpState;
use crate::{pages, truncate};

impl OpState<'_> {
    /// One `CreatePage`: a standing page created empty; the first refresh fills it.
    /// One page per scope: a second create on a held scope is a Conflict.
    pub(super) fn apply_create_page(
        &mut self,
        index: usize,
        op: &ChangeOp,
        question: &str,
        scope: &PageScope,
        built_in: &Option<BuiltIn>,
        sensitivity: &Sensitivity,
    ) -> Result<(), StoreError> {
        let page = KnowledgePage::new_empty(
            question.to_string(),
            scope.clone(),
            *built_in,
            *sensitivity,
            self.at,
        );
        pages::insert(self.state, &page)?;
        let row = pages::push_page_row(
            self.state,
            self.run,
            self.set,
            page.id,
            op.clone(),
            None,
            self.at,
        );
        self.changes.push(AppliedChange {
            change: Some(row.id),
            op_index: index,
            item: None,
        });
        Ok(())
    }

    /// One `UpdatePage`: the page takes the new state; the before-image (the page as
    /// it was) rides in the change log, so undo puts it back whole.
    #[allow(
        clippy::too_many_arguments,
        reason = "the page fields travel together from the op's arm, as the inline code read them"
    )]
    pub(super) fn apply_update_page(
        &mut self,
        index: usize,
        op: &ChangeOp,
        id: PageId,
        question: &Option<String>,
        sections: &[PageSection],
        sensitivity: &Sensitivity,
        archived: &bool,
        refreshed_at: &Option<jiff::Timestamp>,
    ) -> Result<(), StoreError> {
        let Some(existing) = self.state.pages.get(&id).cloned() else {
            return Err(StoreError::NotFound(format!("page {id}")));
        };
        let before = pages::state_json(&existing)?;
        // Who archived it: the run kind records whose
        // action it was — a user run is the user's `/page archive`, any other
        // run the dream's state rule. An update that leaves the flag alone keeps
        // who archived it; un-archiving clears it. The derivation lives in the
        // core, so the undo's replay derives it the same way.
        let archived_by = letopis_core::change::revert::derived_archive_by(
            *archived,
            existing.archived,
            existing.archived_by,
            self.set.run,
        );
        let page = self
            .state
            .pages
            .get_mut(&id)
            .ok_or_else(|| StoreError::Backend(format!("page {id} vanished mid-update")))?;
        if let Some(question) = question {
            page.question = question.clone();
        }
        page.sections = sections.to_vec();
        page.sensitivity = *sensitivity;
        page.archived = *archived;
        page.archived_by = archived_by;
        page.refreshed_at = match refreshed_at {
            // the clock's time truncated to what the column keeps.
            Some(at) => Some(truncate(*at)?),
            None => None,
        };
        page.version += 1;
        page.updated_at = self.at;
        let row = pages::push_page_row(
            self.state,
            self.run,
            self.set,
            id,
            op.clone(),
            Some(before),
            self.at,
        );
        self.changes.push(AppliedChange {
            change: Some(row.id),
            op_index: index,
            item: None,
        });
        Ok(())
    }

    /// One `SetOwner`: the user marker written where it is logged, with the marker's
    /// before-image, so undoing the set puts it back as it was (or clears it when
    /// there was none). The row records the resolved owner.
    pub(super) fn apply_set_owner(
        &mut self,
        index: usize,
        op: &ChangeOp,
        owner: &ItemRef,
    ) -> Result<(), StoreError> {
        let owner = resolve(owner, &self.created)?;
        let before = self.state.kv.get(ME_OWNER_KEY).cloned();
        self.state.kv.insert(
            ME_OWNER_KEY.to_string(),
            serde_json::json!({ "item": owner.to_string() }),
        );
        let row = ChangeRecord {
            id: ChangeId::new(),
            run: self.run,
            run_kind: self.set.run,
            capture: self.set.capture,
            item: None,
            collection: None,
            page: None,
            op: ChangeOp::SetOwner {
                owner: ItemRef::Existing(owner),
                reason: op.reason().to_string(),
            },
            before,
            at: self.at,
            undone_at: None,
            undoes_change: None,
        };
        self.state.log.push(row.clone());
        self.changes.push(AppliedChange {
            change: Some(row.id),
            op_index: index,
            item: None,
        });
        Ok(())
    }

    /// One `DropEvidence`: the decision again under the lock — only when the
    /// capture is still attached and the log says no run of it stands, detach it and
    /// write a row. The item's fields, `updated_at` and sensitivity do not change.
    pub(super) fn apply_drop_evidence(
        &mut self,
        index: usize,
        op: &ChangeOp,
        item: ItemId,
        capture: CaptureId,
    ) -> Result<(), StoreError> {
        let attached = self
            .state
            .items
            .get(&item)
            .ok_or_else(|| StoreError::NotFound(format!("item {item}")))?
            .captures
            .contains(&capture);
        let history: Vec<ChangeRecord> = self
            .state
            .log
            .iter()
            .filter(|row| row.item == Some(item))
            .cloned()
            .collect();
        let drop = attached && matches!(evidence_standing(&history, capture), Some(false));
        if drop {
            if let Some(item) = self.state.items.get_mut(&item) {
                item.captures.retain(|kept| kept != &capture);
            }
            // The row rides only with the drop: a standing source writes
            // no row at all, so undoing the run never meets a
            // before-imageless `DropEvidence` row.
            let row = ChangeRecord {
                id: ChangeId::new(),
                run: self.run,
                run_kind: self.set.run,
                capture: self.set.capture,
                item: Some(item),
                collection: None,
                page: None,
                op: op.clone(),
                before: Some(serde_json::json!({ "attached": true })),
                at: self.at,
                undone_at: None,
                undoes_change: None,
            };
            self.state.log.push(row.clone());
            self.changes.push(AppliedChange {
                change: Some(row.id),
                op_index: index,
                item: Some(item),
            });
        } else {
            self.changes.push(AppliedChange {
                change: None,
                op_index: index,
                item: Some(item),
            });
        }
        Ok(())
    }
}
