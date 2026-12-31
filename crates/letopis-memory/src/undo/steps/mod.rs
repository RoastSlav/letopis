//! The steps one undo run walks (split of the one `undo` function): the selected
//! rows become acts, and each act reads the world before it acts, writes its arm back
//! (`arms`) and logs the undo row. The order of reads and writes is the order the one
//! function had; the row model is in `super`.

use jiff::Timestamp;
use letopis_core::change::{ChangeOp, ChangeRecord, RunKind, UndoTarget};
use letopis_core::error::StoreError;
use letopis_core::ids::{ChangeId, CollectionId, ItemId, RunId};
use letopis_core::item::Item;
use std::collections::{HashMap, HashSet};

use super::{Act, State, filing, pages};
use crate::collections;

mod arms;

/// Follows `undoes_change` from the selected row to its root change row over the log; a row
/// the log does not hold ends the walk and is taken as the root.
fn resolve_root(state: &State, sel: &ChangeRecord) -> Act {
    let mut current = sel.clone();
    let mut steps = 0;
    while let Some(next) = current.undoes_change {
        let Some(row) = state.log.iter().find(|r| r.id == next).cloned() else {
            break;
        };
        current = row;
        steps += 1;
    }
    Act {
        sel: sel.clone(),
        root: current,
        steps,
    }
}

/// The acts the undo walks, in order: the selected rows resolved to their roots, and the
/// rows that do not act dropped. A Conflict when nothing is left to undo.
pub(super) fn prepare(state: &State, target: UndoTarget) -> Result<Vec<Act>, StoreError> {
    let mut selected: Vec<ChangeRecord> = match target {
        UndoTarget::Change(id) => state
            .log
            .iter()
            .filter(|r| r.id == id && r.undone_at.is_none())
            .cloned()
            .collect(),
        UndoTarget::Run(run) => state
            .log
            .iter()
            .filter(|r| r.run == run && r.undone_at.is_none())
            .cloned()
            .collect(),
        UndoTarget::Filing(run) => filing::selected(state, run)?,
    };
    if selected.is_empty() {
        return Err(StoreError::Conflict("nothing left to undo".into()));
    }
    // The named targets come out of the log oldest first; the filing target is already
    // in processing order, newest first.
    if !matches!(target, UndoTarget::Filing(_)) {
        selected.reverse();
    }
    let acts: Vec<Act> = selected
        .iter()
        .map(|sel| resolve_root(state, sel))
        .collect();
    // The rows that do not act: a redo row whose root an earlier undo already reverted.
    // Drop them first, then check for empty — an undo with nothing to act on is a
    // Conflict, not an empty undo run.
    let acts: Vec<Act> = acts.into_iter().filter(Act::acts).collect();
    if acts.is_empty() {
        return Err(StoreError::Conflict("nothing left to undo".into()));
    }
    Ok(acts)
}

/// the created collections' before-images, read before any arm acts — the state
/// the undo found them in, `None` when already gone. A later row of this undo may drop a
/// membership first, so the read cannot wait for the row's own turn.
pub(super) fn collection_befores(
    state: &State,
    acts: &[Act],
) -> HashMap<CollectionId, serde_json::Value> {
    let mut befores: HashMap<CollectionId, serde_json::Value> = HashMap::new();
    for act in acts {
        let row = act.arm();
        if let (ChangeOp::CreateCollection { .. }, Some(id)) = (&row.op, row.collection)
            && let Some(image) = collections::before_json(state, id)
        {
            befores.insert(id, image);
        }
    }
    befores
}

/// What one undo run accumulates across its acts: the rows it undid, the items its
/// retraction takes with them, and how many rows it wrote.
pub(super) struct Ctx {
    /// The run every undo row of this undo names.
    pub(super) undo_run: RunId,
    /// The change rows this undo acts on: a later standing change of one of
    /// them is not a clash with another row of the same run.
    pub(super) acted: HashSet<ChangeId>,
    /// The created collections' before-images, read before any arm acts.
    pub(super) collection_befores: HashMap<CollectionId, serde_json::Value>,
    /// The items this undo removed, whose citing blocks the page retraction takes.
    pub(super) dead: HashSet<ItemId>,
    /// The rows the undo undid, in walk order — the answer.
    pub(super) undone: Vec<ChangeRecord>,
    /// The change rows reverted or re-applied: the evidence rule asks about each one's
    /// capture after every row is restored, logged and marked.
    pub(super) evidence_rows: Vec<ChangeRecord>,
    /// The rows this undo writes: a kept retraction writes none.
    pub(super) written: usize,
}

impl Ctx {
    /// A fresh context for one undo run.
    pub(super) fn new(
        undo_run: RunId,
        acted: HashSet<ChangeId>,
        collection_befores: HashMap<CollectionId, serde_json::Value>,
    ) -> Self {
        Self {
            undo_run,
            acted,
            collection_befores,
            dead: HashSet::new(),
            undone: Vec::new(),
            evidence_rows: Vec::new(),
            written: 0,
        }
    }
}

/// The state one act reads before it acts: the item, page, owner marker and collection
/// as they stand now, and whether a DropEvidence row's capture is attached.
pub(super) struct Pre {
    /// The item as it stands; `None` when the row touches no item.
    pub(super) item: Option<Item>,
    /// The page's state JSON, for a page row.
    pub(super) page: Option<serde_json::Value>,
    /// The user marker's value, for a SetOwner row.
    pub(super) owner: Option<serde_json::Value>,
    /// The created collection's before-image; `None` when already gone.
    pub(super) collection: Option<serde_json::Value>,
    /// Whether the DropEvidence row's capture is attached right now.
    pub(super) attached_now: bool,
}

/// Reads what one act acts on, before the act changes anything: the item, the page, the
/// owner marker, the created collection's before-image and — for a
/// DropEvidence row — whether its capture is attached right now.
fn pre_read(
    state: &State,
    row: &ChangeRecord,
    collection_befores: &HashMap<CollectionId, serde_json::Value>,
) -> Pre {
    // The item's state before this undo touches it; a DropEvidence row's
    // before-image is the attached flag, not the item, so its item
    // is not loaded.
    let item = match row.item {
        Some(id) if !matches!(row.op, ChangeOp::DropEvidence { .. }) => {
            state.items.get(&id).cloned()
        }
        _ => None,
    };
    // The page's state before this undo touches it, for a page row: the undo row's
    // before-image — undoing the undo restores the page whole.
    let page = row.page.and_then(|id| pages::state_json_of(state, id));
    // The user marker's state before this undo touches it, for a SetOwner row:
    // the undo row's before-image — undoing the undo puts
    // the marker back as it was.
    let owner = match row.op {
        ChangeOp::SetOwner { .. } => state.kv.get(letopis_core::pages::ME_OWNER_KEY).cloned(),
        _ => None,
    };
    // The created collection's before-image: read before any arm
    // acted — `None` when the collection was already gone.
    let collection = match (&row.op, row.collection) {
        (ChangeOp::CreateCollection { .. }, Some(id)) => collection_befores.get(&id).cloned(),
        _ => None,
    };
    // The DropEvidence row's before-image: whether the capture is
    // attached right now — read before the arm acts on it.
    let attached_now = match &row.op {
        ChangeOp::DropEvidence { item, capture, .. } => state
            .items
            .get(item)
            .is_some_and(|item| item.captures.contains(capture)),
        _ => false,
    };
    Pre {
        item,
        page,
        owner,
        collection,
        attached_now,
    }
}

/// One act of the undo: reads the world it acts on, writes its arm back, and logs the
/// undo row — unless the arm kept the newer page, which is then marked undone
/// alone and stays out of the returned records.
pub(super) fn act(
    state: &mut State,
    act: &Act,
    at: Timestamp,
    ctx: &mut Ctx,
) -> Result<(), StoreError> {
    let row = act.arm();
    let pre = pre_read(state, row, &ctx.collection_befores);
    // set when a page row keeps the newer page instead of writing its
    // touched keys back — the row to mark undone alone, and whether its redo rows
    // go with it (a re-applied row marks only itself, as Postgres does).
    let kept = arms::apply(state, act, row, &pre, at, &ctx.acted)?;
    // a page row kept the newer page — it is marked undone
    // alone: no undo row is written for it and it stays out of the returned
    // records. A re-applied row marks only itself; a reverted row marks itself
    // and its redo rows, as Postgres does.
    if let Some((row_id, redo_rows)) = kept {
        if redo_rows {
            mark_undone(state, row_id, at);
        } else {
            mark_row(state, row_id, at);
        }
        return Ok(());
    }
    record(state, act, row, pre, at, ctx)
}

/// Writes the undo row for one act: its before-image, the row itself taking item,
/// collection, page and op from the selected row (not the root) and naming the row it
/// undid, the marks, and the rows the undo collects.
fn record(
    state: &mut State,
    act: &Act,
    row: &ChangeRecord,
    pre: Pre,
    at: Timestamp,
    ctx: &mut Ctx,
) -> Result<(), StoreError> {
    // The new row's before-image: for a DropEvidence row the attached flag, for everything else the item, page, marker or collection
    // state above.
    let before = if matches!(row.op, ChangeOp::DropEvidence { .. }) {
        Some(serde_json::json!({ "attached": pre.attached_now }))
    } else {
        match (&pre.item, pre.page, pre.owner, pre.collection) {
            (Some(item), _, _, _) => Some(
                serde_json::to_value(item)
                    .map_err(|e| StoreError::Backend(format!("serialize: {e}")))?,
            ),
            (None, Some(page_state), _, _) => Some(page_state),
            (None, None, Some(kv), _) => Some(kv),
            (None, None, None, Some(collection)) => Some(collection),
            (None, None, None, None) => None,
        }
    };
    // The new row takes its place, item, collection, page and op from the selected row
    // (not the root) and names the row it undid.
    state.log.push(ChangeRecord {
        id: ChangeId::new(),
        run: ctx.undo_run,
        run_kind: RunKind::Undo,
        capture: None,
        item: act.sel.item,
        collection: act.sel.collection,
        page: act.sel.page,
        op: act.sel.op.clone(),
        before,
        at,
        undone_at: None,
        undoes_change: Some(act.undoes()),
    });
    ctx.written += 1;
    // Mark: a change row and a redo row revert their root and every redo row of it;
    // an undo row is undone and the change row it reverted is back in effect.
    if act.steps == 1 {
        mark_row(state, act.sel.id, at);
        clear_undone(state, act.root.id);
    } else {
        mark_undone(state, act.root.id, at);
    }
    let id = if act.steps <= 1 {
        act.sel.id
    } else {
        act.root.id
    };
    ctx.undone.push(row_of(state, id)?);
    ctx.evidence_rows.push(act.root.clone());
    // retraction takes only the `Create` rows this undo reverts —
    // a re-applied create brings its item back, and the page blocks its
    // mirrored page rows restore stay.
    if act.steps != 1
        && matches!(row.op, ChangeOp::Create { .. })
        && let Some(item) = row.item
    {
        ctx.dead.insert(item);
    }
    Ok(())
}

/// Marks one row undone at `at`, and every redo row of the change row `root` that has none:
/// a redo row is one that names an undo row of `root`.
fn mark_undone(state: &mut State, root: ChangeId, at: Timestamp) {
    let undo_rows: Vec<ChangeId> = state
        .log
        .iter()
        .filter(|r| r.undoes_change == Some(root))
        .map(|r| r.id)
        .collect();
    for row in &mut state.log {
        if row.undone_at.is_none() && row.undoes_change.is_some_and(|u| undo_rows.contains(&u)) {
            row.undone_at = Some(at);
        }
    }
    if let Some(row) = state.log.iter_mut().find(|r| r.id == root) {
        row.undone_at = Some(at);
    }
}

/// Marks one row undone at `at` (the undo row itself).
fn mark_row(state: &mut State, id: ChangeId, at: Timestamp) {
    if let Some(row) = state.log.iter_mut().find(|r| r.id == id) {
        row.undone_at = Some(at);
    }
}

/// Clears `undone_at`: the row is back in effect (a re-applied change row).
fn clear_undone(state: &mut State, id: ChangeId) {
    if let Some(row) = state.log.iter_mut().find(|r| r.id == id) {
        row.undone_at = None;
    }
}

/// The row in the log by id, cloned after the marks above.
fn row_of(state: &State, id: ChangeId) -> Result<ChangeRecord, StoreError> {
    state
        .log
        .iter()
        .find(|r| r.id == id)
        .cloned()
        .ok_or_else(|| StoreError::Backend("lost change row".into()))
}
