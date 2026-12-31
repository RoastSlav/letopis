//! Collections: named sets of items the tidy pass groups.
//!
//! A collection is **not an item** — the item kinds are fixed — so it lives in its own table
//! and its membership changes travel through the change log as [`crate::change::ChangeOp`]
//! variants, logged and undone like any other change.

use crate::ids::CollectionId;
use crate::item::Sensitivity;
use jiff::Timestamp;
use serde::{Deserialize, Serialize};

/// Longest a collection name may be (the tidy prompt promises the same cap, R13).
pub const MAX_NAME_CHARS: usize = 60;

/// A named set of items, created and maintained by the tidy pass.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Collection {
    /// Its id.
    pub id: CollectionId,
    /// The name, unique case-insensitively.
    pub name: String,
    /// The strictest sensitivity of its members and of the runs that touched it:
    /// sticky — set to the creating request's level, raised (never lowered)
    /// when a stricter run adds members. A `Sensitive` collection never appears in a
    /// `Normal` request: its name may carry private text.
    pub sensitivity: Sensitivity,
    /// When it was created.
    pub created_at: Timestamp,
}
