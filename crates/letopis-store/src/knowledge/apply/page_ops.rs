//! The page, owner-marker and evidence steps of [`super::ops::OpState::apply_op`]: the ops
//! that change standing pages, the me marker and evidence links, each with its
//! before-image in the change log.

use jiff::Timestamp;
use letopis_core::{
    change::{AppliedChange, ChangeOp, ItemRef, evidence_standing, resolve},
    error::StoreError,
    ids::{CaptureId, ItemId, PageId},
    item::Sensitivity,
    pages::{BuiltIn, KnowledgePage, ME_OWNER_KEY, PageScope, PageSection},
};

use crate::error::db;
use crate::items::load_item;
use crate::knowledge::insert_json_log_row;
use crate::time::truncate;

use super::ops::OpState;

impl OpState<'_> {
    /// One `CreatePage`: a standing page is created empty; the first refresh fills it.
    /// One page per scope: the unique index makes a second create on a held scope a
    /// Conflict.
    pub(super) async fn apply_create_page(
        &mut self,
        index: usize,
        op: &ChangeOp,
        question: &str,
        scope: &PageScope,
        built_in: Option<BuiltIn>,
        sensitivity: Sensitivity,
    ) -> Result<(), StoreError> {
        let page = KnowledgePage::new_empty(
            question.to_string(),
            scope.clone(),
            built_in,
            sensitivity,
            truncate(self.at)?,
        );
        crate::pages::insert_page(self.conn, &page).await?;
        let change = crate::pages::insert_page_log_row(
            self.conn, self.run, index, page.id, op, None, self.at,
        )
        .await?;
        self.changes.push(AppliedChange {
            change: Some(change),
            op_index: index,
            item: None,
        });
        Ok(())
    }

    /// One `UpdatePage`: the page takes the new state; the before-image (the page as it
    /// was) rides in the change log, so undo puts it back whole.
    // the row is locked while it is read, so this step never builds on
    // a version another writer holds. The set's own page lock usually holds it
    // already — taking it again here keeps the step's read honest on its own, whoever
    // calls it.
    #[allow(
        clippy::too_many_arguments,
        reason = "the page fields travel together from the op's arm, as the inline code read them"
    )]
    pub(super) async fn apply_update_page(
        &mut self,
        index: usize,
        op: &ChangeOp,
        id: PageId,
        question: &Option<String>,
        sections: &[PageSection],
        sensitivity: &Sensitivity,
        archived: &bool,
        refreshed_at: &Option<Timestamp>,
    ) -> Result<(), StoreError> {
        let Some(existing) = crate::pages::load_page_locked(self.conn, id).await? else {
            return Err(StoreError::NotFound(format!("page {id}")));
        };
        let before = crate::pages::state_json(&existing)?;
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
        let mut updated = existing;
        if let Some(question) = question {
            updated.question = question.clone();
        }
        updated.sections = sections.to_vec();
        updated.sensitivity = *sensitivity;
        updated.archived = *archived;
        updated.archived_by = archived_by;
        updated.refreshed_at = match refreshed_at {
            // the clock's time truncated to what the column keeps.
            Some(at) => Some(truncate(*at)?),
            None => None,
        };
        updated.version += 1;
        updated.updated_at = truncate(self.at)?;
        let change = crate::pages::write_page_update(
            self.conn, self.run, index, op, &updated, &before, self.at,
        )
        .await?;
        self.changes.push(change);
        Ok(())
    }

    /// One `SetOwner`: the user marker is a change like any other — written where it is
    /// logged, with its before-image, so undoing the set puts the marker back as it was
    /// (or clears it when there was none). The row records the resolved owner, so the undo's checks read the value the change set without resolving
    /// a ref.
    pub(super) async fn apply_set_owner(
        &mut self,
        index: usize,
        op: &ChangeOp,
        owner: &ItemRef,
    ) -> Result<(), StoreError> {
        let owner = resolve(owner, &self.created)?;
        let before = crate::kv::get_tx(self.conn, ME_OWNER_KEY).await?;
        crate::kv::set_tx(
            self.conn,
            ME_OWNER_KEY,
            &serde_json::json!({ "item": owner.to_string() }),
        )
        .await?;
        let row_op = ChangeOp::SetOwner {
            owner: ItemRef::Existing(owner),
            reason: op.reason().to_string(),
        };
        let change = insert_json_log_row(
            self.conn, self.run, index, None, None, &row_op, before, self.at,
        )
        .await?;
        self.changes.push(AppliedChange {
            change: Some(change),
            op_index: index,
            item: None,
        });
        Ok(())
    }

    /// One `DropEvidence`: the decision again inside the transaction — lock
    /// the item; only when the capture is still attached and the log says no run of it
    /// stands, detach it and write a row. The item's fields, `updated_at` and
    /// sensitivity do not change.
    pub(super) async fn apply_drop_evidence(
        &mut self,
        index: usize,
        op: &ChangeOp,
        id: ItemId,
        capture: CaptureId,
    ) -> Result<(), StoreError> {
        if load_item(self.conn, id, true).await?.is_none() {
            return Err(StoreError::NotFound(format!("item {id}")));
        }
        let attached: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM item_captures WHERE item_id = $1 AND capture_id = $2)",
        )
        .bind(id.0)
        .bind(capture.0)
        .fetch_one(&mut *self.conn)
        .await
        .map_err(db)?;
        let history = crate::evidence::history_of(self.conn, id).await?;
        let drop = attached && matches!(evidence_standing(&history, capture), Some(false));
        if drop {
            crate::evidence::detach(self.conn, id, capture).await?;
        }
        let change = if drop {
            Some(
                insert_json_log_row(
                    self.conn,
                    self.run,
                    index,
                    Some(id),
                    None,
                    op,
                    Some(serde_json::json!({ "attached": true })),
                    self.at,
                )
                .await?,
            )
        } else {
            None
        };
        self.changes.push(AppliedChange {
            change,
            op_index: index,
            item: Some(id),
        });
        Ok(())
    }
}
