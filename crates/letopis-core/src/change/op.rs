//! The operations a change set holds.

use super::draft::{ItemDraft, ItemPatch};
use super::{CollectionRef, ItemRef, Relation};
use crate::ids::{CaptureId, CollectionId, ItemId, PageId};
use crate::item::{Sensitivity, Topic};
use crate::pages::{BuiltIn, PageScope};
use jiff::Timestamp;
use serde::{Deserialize, Serialize};

/// One operation in a change set. Every operation carries a short reason in plain words; it is
/// shown in receipts and the change log.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum ChangeOp {
    /// Create an item.
    Create {
        /// The new item.
        draft: ItemDraft,
        /// Why.
        reason: String,
    },
    /// Change fields of an item.
    Update {
        /// Which item.
        id: ItemId,
        /// What changes.
        patch: ItemPatch,
        /// Why.
        reason: String,
    },
    /// Mark an item removed (never a hard delete).
    Remove {
        /// Which item.
        id: ItemId,
        /// Why (a duplicate of…, not a real thing…).
        reason: String,
    },
    /// Link two items.
    Link {
        /// Source.
        from: ItemRef,
        /// Target.
        to: ItemRef,
        /// How they relate.
        relation: Relation,
        /// Why.
        reason: String,
    },
    /// Rename topics everywhere: every item tagged with one of `from` gets `into` instead.
    MergeTopics {
        /// Topics that go away.
        from: Vec<Topic>,
        /// The topic that stays.
        into: Topic,
        /// Why.
        reason: String,
    },
    /// Create a collection: a named set of items, not an item itself.
    CreateCollection {
        /// The name, unique case-insensitively.
        name: String,
        /// The request level this op was made at: the new collection
        /// starts at this level.
        sensitivity: Sensitivity,
        /// Why.
        reason: String,
    },
    /// Add an item to a collection.
    AddToCollection {
        /// The collection (existing, or created earlier in the same set).
        collection: CollectionRef,
        /// The item.
        item: ItemRef,
        /// The request level this op was made at: adding raises the
        /// collection's level to the stricter of the two, never lowers it.
        sensitivity: Sensitivity,
        /// Why.
        reason: String,
    },
    /// Remove an item from a collection (the item itself stays).
    RemoveFromCollection {
        /// The collection.
        collection: CollectionId,
        /// The item.
        item: ItemId,
        /// Why.
        reason: String,
    },
    /// Create a standing page: the standing question, the scope it answers
    /// over, the built-in kind (`None` for a page the dream proposed) and the
    /// strictest sensitivity of everything it was built from. The page starts empty;
    /// the first refresh fills it. One page per scope: the store refuses a second
    /// create on a scope it already holds.
    CreatePage {
        /// The standing question.
        question: String,
        /// What the page answers over.
        scope: PageScope,
        /// The built-in kind, when there is one.
        built_in: Option<BuiltIn>,
        /// The strictest sensitivity of everything the page was built from.
        sensitivity: Sensitivity,
        /// Why.
        reason: String,
    },
    /// Change a standing page: the sections a refresh wrote (delta edits keep
    /// the blocks the model did not mention, byte for byte), the sensitivity the page
    /// now holds, the archive flag and the refresh time. `question` replaces the
    /// standing question when `Some` — a proposal that extends an existing page. The
    /// store keeps the previous state as the before-image, so every change is undoable; pages are derived views and never change an item.
    UpdatePage {
        /// The page.
        id: PageId,
        /// The new standing question, when the change replaces it.
        question: Option<String>,
        /// The sections after the change.
        sections: Vec<crate::pages::PageSection>,
        /// The strictest sensitivity of everything the page now cites.
        sensitivity: Sensitivity,
        /// The archive flag after the change.
        archived: bool,
        /// The refresh time after the change; `None` until the first build.
        refreshed_at: Option<Timestamp>,
        /// Why.
        reason: String,
    },
    /// Marks the user Person item in the kv (`me:owner`): the user is the
    /// Person item the me page and the answer step read about themselves. The marker
    /// is a change like any other — logged with its before-image and undone with the
    /// run — so undoing the filing that made the user also
    /// clears the marker.
    SetOwner {
        /// The user Person item: an existing one, or one this set creates earlier.
        owner: ItemRef,
        /// Why.
        reason: String,
    },
    /// Detaches a leftover evidence link: the capture an undo before
    /// left attached although no run of it stands. Only a user run may carry it —
    /// [`validate`](ChangeSet::validate) refuses it anywhere else — and the stores
    /// decide again inside the transaction: only an attached pair the log says is
    /// leftover is detached, and only that writes a row.
    DropEvidence {
        /// The item holding the capture.
        item: ItemId,
        /// The capture left attached.
        capture: CaptureId,
        /// Why.
        reason: String,
    },
}

impl ChangeOp {
    /// The operation's reason.
    pub fn reason(&self) -> &str {
        match self {
            Self::Create { reason, .. }
            | Self::Update { reason, .. }
            | Self::Remove { reason, .. }
            | Self::Link { reason, .. }
            | Self::MergeTopics { reason, .. }
            | Self::CreateCollection { reason, .. }
            | Self::AddToCollection { reason, .. }
            | Self::RemoveFromCollection { reason, .. }
            | Self::CreatePage { reason, .. }
            | Self::UpdatePage { reason, .. }
            | Self::SetOwner { reason, .. }
            | Self::DropEvidence { reason, .. } => reason,
        }
    }
}
