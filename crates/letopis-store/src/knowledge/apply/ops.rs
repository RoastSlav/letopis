//! The per-operation steps of [`super::apply_set`] for items and collections: one named
//! step per op, each writing its rows and its change-log row with the before-image, in
//! the order the set lists them. Pages, the user marker and evidence live in
//! [`super::page_ops`].

use jiff::Timestamp;
use letopis_core::{
    change::{
        AppliedChange, ChangeOp, ChangeSet, CollectionRef, ItemDraft, ItemPatch, ItemRef, Relation,
        RunKind, apply_patch, merged_topics, refuse_confirmed, resolve, resolve_opt, resolve_patch,
        stamp_dormant_since,
    },
    error::{DomainError, StoreError},
    ids::{CollectionId, ItemId, RunId},
    item::{Provenance, Topic},
};
use sqlx::PgConnection;

use crate::error::db;
use crate::items::{
    insert_item, load_item, provenance_to_str, relation_to_str, update_item_row, write_topics,
};
use crate::knowledge::{draft::draft_item, insert_log_row};
use crate::time::{to_db, truncate};

/// What the ops of one set share: the connection and the run they write under, the
/// set itself, the time every row carries, the items and collections this set has
/// created so far (so later ops can resolve refs to them), and the applied changes
/// logged so far.
pub(crate) struct OpState<'a> {
    /// The caller's transaction connection.
    pub(super) conn: &'a mut PgConnection,
    /// The run row every change row of this set belongs to.
    pub(super) run: RunId,
    /// The set being applied: its run kind, capture and ops.
    pub(super) set: &'a ChangeSet,
    /// The time every row of this set carries.
    pub(super) at: Timestamp,
    /// The item each op index created, so later refs resolve (`None` until created).
    pub(super) created: Vec<Option<ItemId>>,
    /// The collection each op index created, same as `created`.
    created_collections: Vec<Option<CollectionId>>,
    /// The applied changes logged so far, in op order.
    pub(super) changes: Vec<AppliedChange>,
}

impl<'a> OpState<'a> {
    /// One state for a whole set: `created` and `created_collections` are indexed by
    /// op index, as the inline code held them.
    pub(super) fn new(
        conn: &'a mut PgConnection,
        run: RunId,
        set: &'a ChangeSet,
        at: Timestamp,
    ) -> Self {
        Self {
            conn,
            run,
            set,
            at,
            created: vec![None; set.ops.len()],
            created_collections: vec![None; set.ops.len()],
            changes: Vec::new(),
        }
    }

    /// One op of the set, applied in the order the set lists them.
    pub(super) async fn apply_op(&mut self, index: usize, op: &ChangeOp) -> Result<(), StoreError> {
        match op {
            ChangeOp::Create { draft, .. } => self.apply_create(index, op, draft).await,
            ChangeOp::Link {
                from, to, relation, ..
            } => self.apply_link(index, op, *from, *to, *relation).await,
            ChangeOp::Update { id, patch, .. } => self.apply_update(index, op, *id, patch).await,
            ChangeOp::Remove { id, .. } => self.apply_remove(index, op, *id).await,
            ChangeOp::MergeTopics { from, into, .. } => {
                self.apply_merge_topics(index, op, from, into).await
            }
            ChangeOp::CreateCollection { .. } => self.apply_create_collection(index, op).await,
            ChangeOp::AddToCollection {
                collection, item, ..
            } => {
                self.apply_add_to_collection(index, op, collection, item)
                    .await
            }
            ChangeOp::RemoveFromCollection {
                collection, item, ..
            } => {
                self.apply_remove_from_collection(index, op, *collection, *item)
                    .await
            }
            ChangeOp::CreatePage {
                question,
                scope,
                built_in,
                sensitivity,
                ..
            } => {
                self.apply_create_page(index, op, question, scope, *built_in, *sensitivity)
                    .await
            }
            ChangeOp::UpdatePage {
                id,
                question,
                sections,
                sensitivity,
                archived,
                refreshed_at,
                ..
            } => {
                self.apply_update_page(
                    index,
                    op,
                    *id,
                    question,
                    sections,
                    sensitivity,
                    archived,
                    refreshed_at,
                )
                .await
            }
            ChangeOp::SetOwner { owner, .. } => self.apply_set_owner(index, op, owner).await,
            ChangeOp::DropEvidence { item, capture, .. } => {
                self.apply_drop_evidence(index, op, *item, *capture).await
            }
        }
    }

    /// One `Create`: the item the draft asks for, its own refs recorded as the ids
    /// created so far, and the log row carrying the resolved draft.
    async fn apply_create(
        &mut self,
        index: usize,
        op: &ChangeOp,
        draft: &ItemDraft,
    ) -> Result<(), StoreError> {
        let item = draft_item(draft, self.set.capture, &self.created, self.at)?;
        insert_item(self.conn, &item).await?;
        self.created[index] = Some(item.id);
        let mut row_op = op.clone();
        if let ChangeOp::Create {
            draft: recorded, ..
        } = &mut row_op
        {
            recorded.project = resolve_opt(draft.project.as_ref(), &self.created)?;
            recorded.person = resolve_opt(draft.person.as_ref(), &self.created)?;
        }
        let change = insert_log_row(
            self.conn,
            self.run,
            index,
            Some(item.id),
            None,
            &row_op,
            None,
            self.at,
        )
        .await?;
        self.changes.push(AppliedChange {
            change: Some(change),
            op_index: index,
            item: Some(item.id),
        });
        Ok(())
    }

    /// One `Link`: both ends must exist, an item cannot link to itself; links the
    /// model draws are extracted, the user's own are confirmed.
    async fn apply_link(
        &mut self,
        index: usize,
        op: &ChangeOp,
        from: ItemRef,
        to: ItemRef,
        relation: Relation,
    ) -> Result<(), StoreError> {
        let from = resolve(&from, &self.created)?;
        let to = resolve(&to, &self.created)?;
        if from == to {
            return Err(StoreError::Invalid(DomainError::invalid(
                "link",
                format!("item {from} cannot link to itself"),
            )));
        }
        for end in [from, to] {
            let exists: bool =
                sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM items WHERE id = $1)")
                    .bind(end.0)
                    .fetch_one(&mut *self.conn)
                    .await
                    .map_err(db)?;
            if !exists {
                return Err(StoreError::NotFound(format!("item {end}")));
            }
        }
        // Links the model draws are extracted; the user's own are confirmed.
        let provenance = match self.set.run {
            RunKind::User => Provenance::Confirmed,
            _ => Provenance::Extracted,
        };
        sqlx::query(
            "INSERT INTO links (from_id, to_id, relation, provenance, created_at,
                                  removed_at)
                           VALUES ($1, $2, $3, $4, $5, NULL)
                           ON CONFLICT (from_id, to_id, relation) DO UPDATE
                               SET removed_at = NULL",
        )
        .bind(from.0)
        .bind(to.0)
        .bind(relation_to_str(relation))
        .bind(provenance_to_str(provenance))
        .bind(to_db(self.at))
        .execute(&mut *self.conn)
        .await
        .map_err(db)?;
        let row_op = ChangeOp::Link {
            from: ItemRef::Existing(from),
            to: ItemRef::Existing(to),
            relation,
            reason: op.reason().to_string(),
        };
        let change = insert_log_row(
            self.conn,
            self.run,
            index,
            Some(from),
            None,
            &row_op,
            None,
            self.at,
        )
        .await?;
        self.changes.push(AppliedChange {
            change: Some(change),
            op_index: index,
            item: Some(from),
        });
        Ok(())
    }

    /// One `Update`: the patch on the locked row, the dormancy stamp at the same time
    /// `updated_at` gets, the set's capture attached, and the log row with the
    /// resolved patch and the item's before-image.
    async fn apply_update(
        &mut self,
        index: usize,
        op: &ChangeOp,
        id: ItemId,
        patch: &ItemPatch,
    ) -> Result<(), StoreError> {
        let Some(existing) = load_item(self.conn, id, true).await? else {
            return Err(StoreError::NotFound(format!("item {id}")));
        };
        refuse_confirmed(id, existing.provenance, self.set.run)?;
        // the dormancy stamp takes the same time `updated_at` gets.
        let stamp_at = truncate(self.at)?;
        let mut updated = existing.clone();
        apply_patch(&mut updated, patch, &self.created)?;
        stamp_dormant_since(&mut updated, existing.dormant, stamp_at);
        updated.updated_at = stamp_at;
        if let Some(cap) = self.set.capture
            && !updated.captures.contains(&cap)
        {
            updated.captures.push(cap);
        }
        updated.validate().map_err(StoreError::Invalid)?;
        let mut row_op = op.clone();
        if let ChangeOp::Update {
            patch: recorded, ..
        } = &mut row_op
        {
            *recorded = resolve_patch(patch, &self.created)?;
        }
        update_item_row(self.conn, &updated).await?;
        if let Some(cap) = self.set.capture {
            sqlx::query(
                "INSERT INTO item_captures (item_id, capture_id) VALUES ($1, $2)
                             ON CONFLICT DO NOTHING",
            )
            .bind(id.0)
            .bind(cap.0)
            .execute(&mut *self.conn)
            .await
            .map_err(db)?;
        }
        let change = insert_log_row(
            self.conn,
            self.run,
            index,
            Some(id),
            None,
            &row_op,
            Some(&existing),
            self.at,
        )
        .await?;
        self.changes.push(AppliedChange {
            change: Some(change),
            op_index: index,
            item: Some(id),
        });
        Ok(())
    }

    /// One `Remove`: the item is marked removed, never hard-deleted, and the log row
    /// keeps its before-image for undo.
    async fn apply_remove(
        &mut self,
        index: usize,
        op: &ChangeOp,
        id: ItemId,
    ) -> Result<(), StoreError> {
        let Some(existing) = load_item(self.conn, id, true).await? else {
            return Err(StoreError::NotFound(format!("item {id}")));
        };
        refuse_confirmed(id, existing.provenance, self.set.run)?;
        sqlx::query("UPDATE items SET status = 'removed', updated_at = $2 WHERE id = $1")
            .bind(id.0)
            .bind(to_db(self.at))
            .execute(&mut *self.conn)
            .await
            .map_err(db)?;
        let change = insert_log_row(
            self.conn,
            self.run,
            index,
            Some(id),
            None,
            op,
            Some(&existing),
            self.at,
        )
        .await?;
        self.changes.push(AppliedChange {
            change: Some(change),
            op_index: index,
            item: Some(id),
        });
        Ok(())
    }

    /// One `MergeTopics`: every item tagged with one of `from`, retagged in place; one
    /// log row per item, so undo restores each item's own topics.
    async fn apply_merge_topics(
        &mut self,
        index: usize,
        op: &ChangeOp,
        from: &[Topic],
        into: &Topic,
    ) -> Result<(), StoreError> {
        let ids = sqlx::query_scalar::<_, uuid::Uuid>(
            "SELECT DISTINCT item_id FROM item_topics
                         WHERE topic = ANY($1)
                         ORDER BY item_id",
        )
        .bind(from.iter().map(Topic::as_str).collect::<Vec<_>>())
        .fetch_all(&mut *self.conn)
        .await
        .map_err(db)?;
        for item_id in ids {
            let id = ItemId(item_id);
            let Some(existing) = load_item(self.conn, id, true).await? else {
                return Err(StoreError::NotFound(format!("item {id}")));
            };
            let topics = merged_topics(&existing.topics, from, into);
            write_topics(self.conn, id, &topics).await?;
            let change = insert_log_row(
                self.conn,
                self.run,
                index,
                Some(id),
                None,
                op,
                Some(&existing),
                self.at,
            )
            .await?;
            self.changes.push(AppliedChange {
                change: Some(change),
                op_index: index,
                item: Some(id),
            });
        }
        Ok(())
    }

    /// One `CreateCollection`: the collection row, indexed by op index so later
    /// `AddToCollection` ops in the same set can resolve it.
    async fn apply_create_collection(
        &mut self,
        index: usize,
        op: &ChangeOp,
    ) -> Result<(), StoreError> {
        let change = crate::collections::create_collection(
            self.conn,
            self.run,
            index,
            op,
            &mut self.created_collections,
            self.at,
        )
        .await?;
        self.changes.push(change);
        Ok(())
    }

    /// One `AddToCollection`: both ends resolved against what the set created so far.
    async fn apply_add_to_collection(
        &mut self,
        index: usize,
        op: &ChangeOp,
        collection: &CollectionRef,
        item: &ItemRef,
    ) -> Result<(), StoreError> {
        let change = crate::collections::add_to_collection(
            self.conn,
            self.run,
            index,
            op,
            collection,
            item,
            &self.created,
            &self.created_collections,
            self.at,
        )
        .await?;
        self.changes.push(change);
        Ok(())
    }

    /// One `RemoveFromCollection`: the item itself stays.
    async fn apply_remove_from_collection(
        &mut self,
        index: usize,
        op: &ChangeOp,
        collection: CollectionId,
        item: ItemId,
    ) -> Result<(), StoreError> {
        let change = crate::collections::remove_from_collection(
            self.conn, self.run, index, op, collection, item, self.at,
        )
        .await?;
        self.changes.push(change);
        Ok(())
    }
}
