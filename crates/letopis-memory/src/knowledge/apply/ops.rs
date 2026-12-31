//! The per-operation steps of [`super::apply_set`] for items and collections: one named
//! step per op, each writing its rows and its change-log row with the before-image, in
//! the order the set lists them. Pages, the user marker and evidence live in
//! [`super::page_ops`].

use jiff::Timestamp;
use letopis_core::{
    change::{
        AppliedChange, ChangeOp, ChangeSet, CollectionRef, ItemDraft, ItemPatch, ItemRef, Relation,
        apply_patch, merged_topics, refuse_confirmed, resolve, resolve_opt, resolve_opt_id,
        resolve_patch, stamp_dormant_since,
    },
    error::{DomainError, StoreError},
    ids::{CollectionId, ItemId, RunId},
    item::{Item, ItemStatus, Topic},
    ports::LinkInfo,
};

use crate::knowledge::rows::push_row;
use crate::{State, collections, truncate};

/// What the ops of one set share: the state they write, the run they write under, the
/// set itself, the time every row carries, the items and collections this set has
/// created so far (so later ops can resolve refs to them), and the applied changes
/// logged so far.
pub(crate) struct OpState<'a> {
    /// The state the caller owns.
    pub(super) state: &'a mut State,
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
    pub(super) fn new(state: &'a mut State, run: RunId, set: &'a ChangeSet, at: Timestamp) -> Self {
        Self {
            state,
            run,
            set,
            at,
            created: vec![None; set.ops.len()],
            created_collections: vec![None; set.ops.len()],
            changes: Vec::new(),
        }
    }

    /// The state, the run and the changes logged so far, for the caller's retraction
    /// and run row — the rest of the state dies with `self`, releasing `set`.
    pub(super) fn into_parts(self) -> (&'a mut State, RunId, Vec<AppliedChange>) {
        (self.state, self.run, self.changes)
    }

    /// One op of the set, applied in the order the set lists them.
    pub(super) fn apply_op(&mut self, index: usize, op: &ChangeOp) -> Result<(), StoreError> {
        match op {
            ChangeOp::Create { draft, .. } => self.apply_create(index, op, draft),
            ChangeOp::Link {
                from, to, relation, ..
            } => self.apply_link(index, op, from, to, *relation),
            ChangeOp::Update { id, patch, .. } => self.apply_update(index, op, *id, patch),
            ChangeOp::Remove { id, .. } => self.apply_remove(index, op, *id),
            ChangeOp::MergeTopics { from, into, .. } => {
                self.apply_merge_topics(index, op, from, into)
            }
            ChangeOp::CreateCollection { .. } => self.apply_create_collection(index, op),
            ChangeOp::AddToCollection {
                collection, item, ..
            } => self.apply_add_to_collection(index, op, collection, item),
            ChangeOp::RemoveFromCollection {
                collection, item, ..
            } => self.apply_remove_from_collection(index, op, *collection, *item),
            ChangeOp::CreatePage {
                question,
                scope,
                built_in,
                sensitivity,
                ..
            } => self.apply_create_page(index, op, question, scope, built_in, sensitivity),
            ChangeOp::UpdatePage {
                id,
                question,
                sections,
                sensitivity,
                archived,
                refreshed_at,
                ..
            } => self.apply_update_page(
                index,
                op,
                *id,
                question,
                sections,
                sensitivity,
                archived,
                refreshed_at,
            ),
            ChangeOp::SetOwner { owner, .. } => self.apply_set_owner(index, op, owner),
            ChangeOp::DropEvidence { item, capture, .. } => {
                self.apply_drop_evidence(index, op, *item, *capture)
            }
        }
    }

    /// One `Create`: the item the draft asks for, its own refs recorded as the ids
    /// created so far, and the log row carrying the resolved draft.
    fn apply_create(
        &mut self,
        index: usize,
        op: &ChangeOp,
        draft: &ItemDraft,
    ) -> Result<(), StoreError> {
        let id = ItemId::new();
        let mut captures: Vec<_> = self.set.capture.into_iter().collect();
        let (mut created_at, mut updated_at) = (self.at, self.at);
        // An import draft carries the imported row's own times and capture link;
        // `ChangeSet::validate` has already refused them on any other run.
        if let Some(info) = draft.import {
            created_at = truncate(info.created_at)?;
            updated_at = truncate(info.updated_at)?;
            if let Some(cap) = info.capture
                && !captures.contains(&cap)
            {
                captures.push(cap);
            }
        }
        let mut new = Item {
            id,
            kind: draft.kind,
            title: draft.title.clone(),
            body: draft.body.clone(),
            url: draft.url.clone(),
            price: draft.price.clone(),
            status: draft.status.unwrap_or_else(|| draft.kind.default_status()),
            strength: draft.strength,
            due: draft.due,
            due_time: draft.due_time,
            acquired: draft.acquired,
            warranty_until: draft.warranty_until,
            repeat: draft.repeat,
            waiting_on: draft.waiting_on.clone(),
            aliases: letopis_core::aliases::normalize(&draft.aliases),
            project: resolve_opt_id(draft.project.as_ref(), &self.created)?,
            person: resolve_opt_id(draft.person.as_ref(), &self.created)?,
            topics: draft.topics.clone(),
            provenance: draft.provenance,
            origin: draft.origin,
            dormant: draft.dormant,
            dormant_since: None,
            sensitivity: draft.sensitivity,
            captures,
            created_at,
            updated_at,
        };
        // a dormant create carries the marker from the start — an
        // import keeps the source's time, a new dormant item its creation time.
        stamp_dormant_since(&mut new, false, updated_at);
        new.validate()?;
        self.created[index] = Some(id);
        let mut row_op = op.clone();
        if let ChangeOp::Create {
            draft: recorded, ..
        } = &mut row_op
        {
            recorded.project = resolve_opt(draft.project.as_ref(), &self.created)?;
            recorded.person = resolve_opt(draft.person.as_ref(), &self.created)?;
        }
        self.state.items.insert(id, new);
        let row = push_row(
            self.state,
            self.run,
            self.set,
            Some(id),
            None,
            row_op,
            None,
            self.at,
        )?;
        self.changes.push(AppliedChange {
            change: Some(row.id),
            op_index: index,
            item: Some(id),
        });
        Ok(())
    }

    /// One `Link`: both ends must exist, an item cannot link to itself; the row
    /// records both ends as they resolved.
    fn apply_link(
        &mut self,
        index: usize,
        op: &ChangeOp,
        from: &ItemRef,
        to: &ItemRef,
        relation: Relation,
    ) -> Result<(), StoreError> {
        let from = resolve(from, &self.created)?;
        let to = resolve(to, &self.created)?;
        if from == to {
            return Err(StoreError::Invalid(DomainError::invalid(
                "link",
                format!("item {from} cannot link to itself"),
            )));
        }
        for end in [from, to] {
            if !self.state.items.contains_key(&end) {
                return Err(StoreError::NotFound(format!("item {end}")));
            }
        }
        let info = LinkInfo { relation, from, to };
        match self.state.links.iter_mut().find(|(l, _)| *l == info) {
            Some((_, removed)) => *removed = false,
            None => self.state.links.push((info, false)),
        }
        let row_op = ChangeOp::Link {
            from: ItemRef::Existing(from),
            to: ItemRef::Existing(to),
            relation,
            reason: op.reason().to_string(),
        };
        let row = push_row(
            self.state,
            self.run,
            self.set,
            Some(from),
            None,
            row_op,
            None,
            self.at,
        )?;
        self.changes.push(AppliedChange {
            change: Some(row.id),
            op_index: index,
            item: Some(from),
        });
        Ok(())
    }

    /// One `Update`: the patch on the stored item, the dormancy stamp at the same time
    /// `updated_at` gets, the set's capture attached, and the log row with the
    /// resolved patch and the item's before-image.
    fn apply_update(
        &mut self,
        index: usize,
        op: &ChangeOp,
        id: ItemId,
        patch: &ItemPatch,
    ) -> Result<(), StoreError> {
        let existing = self
            .state
            .items
            .get(&id)
            .ok_or_else(|| StoreError::NotFound(format!("item {id}")))?
            .clone();
        refuse_confirmed(id, existing.provenance, self.set.run)?;
        let mut updated = existing.clone();
        apply_patch(&mut updated, patch, &self.created)?;
        // the dormancy stamp takes the same time `updated_at` gets.
        stamp_dormant_since(&mut updated, existing.dormant, self.at);
        updated.updated_at = self.at;
        if let Some(cap) = self.set.capture
            && !updated.captures.contains(&cap)
        {
            updated.captures.push(cap);
        }
        updated.validate()?;
        let mut row_op = op.clone();
        if let ChangeOp::Update {
            patch: recorded, ..
        } = &mut row_op
        {
            *recorded = resolve_patch(patch, &self.created)?;
        }
        self.state.write_item(&updated);
        let row = push_row(
            self.state,
            self.run,
            self.set,
            Some(id),
            None,
            row_op,
            Some(&existing),
            self.at,
        )?;
        self.changes.push(AppliedChange {
            change: Some(row.id),
            op_index: index,
            item: Some(id),
        });
        Ok(())
    }

    /// One `Remove`: the item is marked removed, never hard-deleted, and the log row
    /// keeps its before-image for undo.
    fn apply_remove(&mut self, index: usize, op: &ChangeOp, id: ItemId) -> Result<(), StoreError> {
        let existing = self
            .state
            .items
            .get(&id)
            .ok_or_else(|| StoreError::NotFound(format!("item {id}")))?
            .clone();
        refuse_confirmed(id, existing.provenance, self.set.run)?;
        let mut removed = existing.clone();
        removed.status = ItemStatus::Removed;
        removed.updated_at = self.at;
        self.state.items.insert(id, removed);
        let row = push_row(
            self.state,
            self.run,
            self.set,
            Some(id),
            None,
            op.clone(),
            Some(&existing),
            self.at,
        )?;
        self.changes.push(AppliedChange {
            change: Some(row.id),
            op_index: index,
            item: Some(id),
        });
        Ok(())
    }

    /// One `MergeTopics`: every item tagged with one of `from`, retagged in place; one
    /// log row per item, so undo restores each item's own topics.
    fn apply_merge_topics(
        &mut self,
        index: usize,
        op: &ChangeOp,
        from: &[Topic],
        into: &Topic,
    ) -> Result<(), StoreError> {
        let mut retagged: Vec<(ItemId, Item)> = Vec::new();
        for (id, item) in self.state.items.iter_mut() {
            if !item.topics.iter().any(|t| from.contains(t)) {
                continue;
            }
            let before = item.clone();
            item.topics = merged_topics(&before.topics, from, into);
            retagged.push((*id, before));
        }
        for (id, before) in retagged {
            let row = push_row(
                self.state,
                self.run,
                self.set,
                Some(id),
                None,
                op.clone(),
                Some(&before),
                self.at,
            )?;
            self.changes.push(AppliedChange {
                change: Some(row.id),
                op_index: index,
                item: Some(id),
            });
        }
        Ok(())
    }

    /// One `CreateCollection`: the collection, indexed by op index so later
    /// `AddToCollection` ops in the same set can resolve it.
    fn apply_create_collection(&mut self, index: usize, op: &ChangeOp) -> Result<(), StoreError> {
        let change = collections::create(
            self.state,
            self.run,
            self.set,
            index,
            op,
            &mut self.created_collections,
            self.at,
        )?;
        self.changes.push(change);
        Ok(())
    }

    /// One `AddToCollection`: both ends resolved against what the set created so far.
    fn apply_add_to_collection(
        &mut self,
        index: usize,
        op: &ChangeOp,
        collection: &CollectionRef,
        item: &ItemRef,
    ) -> Result<(), StoreError> {
        let change = collections::add(
            self.state,
            self.run,
            self.set,
            index,
            op,
            collection,
            item,
            &self.created,
            &self.created_collections,
            self.at,
        )?;
        self.changes.push(change);
        Ok(())
    }

    /// One `RemoveFromCollection`: the item itself stays.
    fn apply_remove_from_collection(
        &mut self,
        index: usize,
        op: &ChangeOp,
        collection: CollectionId,
        item: ItemId,
    ) -> Result<(), StoreError> {
        let change = collections::remove(
            self.state, self.run, self.set, index, op, collection, item, self.at,
        )?;
        self.changes.push(change);
        Ok(())
    }
}
