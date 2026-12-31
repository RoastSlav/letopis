//! Contract: applying change sets, undo, the change log and reading items.
//! The tests live in `apply/`, `queries/`, `reads/`, `things.rs` and `undo/`;
//! the shared helpers are here.

mod apply;
mod evidence;
mod filing_undo;
mod queries;
mod reads;
mod redo;
mod revert;
mod things;
mod undo;

pub use apply::*;
pub use evidence::*;
pub use filing_undo::*;
pub use queries::*;
pub use reads::*;
pub use redo::*;
pub use revert::*;
pub use things::*;
pub use undo::*;

use super::{FullStore, T0, apply_ops};
use crate::fixtures::create;
use letopis_core::change::{ChangeOp, ItemPatch, RunKind};
use letopis_core::ids::ItemId;
use letopis_core::item::ItemKind;

/// One item of `kind` titled `title` with `topics`, filed at `T0`.
async fn one(s: &impl FullStore, kind: ItemKind, title: &str, topics: &[&str]) -> ItemId {
    apply_ops(s, RunKind::Filing, vec![create(kind, title, topics)], T0)
        .await
        .created(0)
        .expect("created")
}

fn update(id: ItemId, patch: ItemPatch) -> ChangeOp {
    ChangeOp::Update {
        id,
        patch,
        reason: "test".into(),
    }
}
