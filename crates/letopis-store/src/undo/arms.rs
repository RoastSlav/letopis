//! What one selected row does: the state reads the new row's before-image needs,
//! the arm per op, and the before-image itself. Split out of the undo loop so both files
//! stay small; the steps are named functions.

use jiff::Timestamp;
use letopis_core::{
    change::{ChangeOp, ChangeRecord, evidence_standing, resolved_id},
    error::StoreError,
    ids::{CaptureId, ChangeId, CollectionId, ItemId},
    item::Item,
};
use sqlx::PgConnection;
use std::collections::{HashMap, HashSet};

use crate::error::{backend, db};
use crate::items::{load_item, relation_to_str};
use crate::time::to_db;

use super::{Act, fields, page_fields, redo};

/// What one selected row did: the new row's before-image, [`ArmOutcome::Kept`] or
/// [`ArmOutcome::KeptSel`] for a page row that keeps the newer page instead:
/// the row is marked undone alone — no undo row is written for it.
pub(crate) enum ArmOutcome {
    /// The row acted on; the new row's before-image.
    Acted(Option<serde_json::Value>),
    /// A page row kept the newer page: mark the root row and its redo rows.
    Kept,
    /// A re-applied page row kept the newer page: mark the undo row alone; the change
    /// row it undid stays marked — its undo effect stands.
    KeptSel,
}

/// The state reads the new row's before-image needs, all taken before any arm acts
/// (/b/d/f).
struct ArmStates {
    /// The item's state before this undo touches it: the arm row's
    /// before-image. `None` for a DropEvidence row and for rows without an item.
    item: Option<Item>,
    /// The page's state before this undo touches it, for a page row.
    page: Option<serde_json::Value>,
    /// The user marker's state before this undo touches it, for a SetOwner row.
    owner: Option<serde_json::Value>,
    /// The created collection's before-image, `None` when it was already gone.
    collection: Option<serde_json::Value>,
    /// Whether the capture is attached right now: a DropEvidence row's
    /// before-image.
    attached: bool,
}

/// Reads the states the before-image needs: the item, page, owner marker,
/// created collection and attached flag — the reads happen before any arm acts.
async fn read_states(
    tx: &mut PgConnection,
    row: &ChangeRecord,
    collection_befores: &HashMap<CollectionId, serde_json::Value>,
) -> Result<ArmStates, StoreError> {
    // The item's state before this undo touches it: the arm row's before-image.
    // A DropEvidence row's is the attached flag, not the item, so its
    // item is not loaded.
    let item = match row.item {
        Some(id) if !matches!(row.op, ChangeOp::DropEvidence { .. }) => {
            load_item(tx, id, false).await?
        }
        _ => None,
    };
    // The page's state before this undo touches it, for a page row: the undo row's
    // before-image — undoing the undo restores the page whole.
    let page = match row.page {
        Some(id) => crate::pages::page_state_json(tx, id).await?,
        None => None,
    };
    // The user marker's state before this undo touches it, for a SetOwner row: the
    // undo row's before-image — undoing the undo puts the marker back as it was.
    let owner = match row.op {
        ChangeOp::SetOwner { .. } => {
            crate::kv::get_tx(tx, letopis_core::pages::ME_OWNER_KEY).await?
        }
        _ => None,
    };
    // The created collection's before-image: read before any arm acted —
    // `None` when the collection was already gone.
    let collection = match (&row.op, row.collection) {
        (ChangeOp::CreateCollection { .. }, Some(id)) => collection_befores.get(&id).cloned(),
        _ => None,
    };
    // The DropEvidence row's before-image: whether the capture is
    // attached right now — read before the arm acts on it.
    let attached = match &row.op {
        ChangeOp::DropEvidence { item, capture, .. } => sqlx::query_scalar::<_, bool>(
            "SELECT EXISTS(SELECT 1 FROM item_captures WHERE item_id = $1 AND capture_id = $2)",
        )
        .bind(item.0)
        .bind(capture.0)
        .fetch_one(&mut *tx)
        .await
        .map_err(db)?,
        _ => false,
    };
    Ok(ArmStates {
        item,
        page,
        owner,
        collection,
        attached,
    })
}

/// Acts on one selected row: the state reads first (the item, page, owner marker and
/// attached flag the before-image needs), then the arm, then the before-image
/// assembly. `collection_befores` holds the created collections' before-images the undo
/// read before any arm acted.
pub(crate) async fn act(
    tx: &mut PgConnection,
    act: &Act,
    at: Timestamp,
    acted: &HashSet<ChangeId>,
    collection_befores: &HashMap<CollectionId, serde_json::Value>,
) -> Result<ArmOutcome, StoreError> {
    let row = act.arm();
    let states = read_states(tx, row, collection_befores).await?;
    // A page row that keeps the newer page stops here: the row is marked
    // undone alone, no undo row is written for it.
    if let Some(outcome) = run_arm(tx, act, row, at, acted, &states).await? {
        return Ok(outcome);
    }
    Ok(ArmOutcome::Acted(before_image(row, states)?))
}

/// Runs the arm for the row's op (–f): `Some(outcome)` when the arm kept the
/// newer page and the row stops, `None` when it acted.
async fn run_arm(
    tx: &mut PgConnection,
    act: &Act,
    row: &ChangeRecord,
    at: Timestamp,
    acted: &HashSet<ChangeId>,
    states: &ArmStates,
) -> Result<Option<ArmOutcome>, StoreError> {
    match &row.op {
        // The item rows: only the keys the change touched are written back,
        // from the root row's before-image replay; a later change to the same field
        // refuses the whole undo. A re-applied row takes the keys forward
        // instead. The diff comes from the root: an undo row's before-image is the
        // post-change state, so replaying its op on it finds nothing.
        ChangeOp::Create { .. }
        | ChangeOp::Update { .. }
        | ChangeOp::Remove { .. }
        | ChangeOp::MergeTopics { .. } => {
            fields::write(
                tx,
                &act.root,
                states.item.as_ref(),
                acted,
                act.steps != 1,
                at,
            )
            .await?;
        }
        ChangeOp::Link {
            from, to, relation, ..
        } => {
            let from = resolved_id(from)?;
            let to = resolved_id(to)?;
            if act.steps == 1 {
                // re-apply — the link comes back live.
                redo::restore_link(tx, from, to, *relation).await?;
            } else {
                sqlx::query(
                    "UPDATE links SET removed_at = $1
                     WHERE from_id = $2 AND to_id = $3 AND relation = $4",
                )
                .bind(to_db(at))
                .bind(from.0)
                .bind(to.0)
                .bind(relation_to_str(*relation))
                .execute(&mut *tx)
                .await
                .map_err(db)?;
            }
        }
        // Collections: the created one goes with its memberships, an undone add just
        // drops its membership, an undone remove puts it back. Undoing the undo re-applies: the collection comes back as the undo saved it, an
        // add puts its member back, a remove takes it out again.
        ChangeOp::CreateCollection { .. } => create_collection_arm(tx, act, row, at).await?,
        ChangeOp::AddToCollection { .. } => add_to_collection_arm(tx, act, row, at).await?,
        ChangeOp::RemoveFromCollection { .. } => {
            remove_from_collection_arm(tx, act, row, at).await?;
        }
        // Pages: undoing a create deletes the page — the faithful reversal; undoing
        // the undo restores it from this row's before-image (the direction
        // decides, not the page's presence). An undone update writes its touched keys
        // back field-wise; a row that never blocks keeps the newer page.
        ChangeOp::CreatePage { .. } => {
            if let Some(id) = row.page {
                if act.steps == 1 {
                    redo::restore_create_page(tx, id, row).await?;
                } else if crate::pages::load_page(tx, id).await?.is_some() {
                    crate::pages::delete_page(tx, id).await?;
                }
            }
        }
        // Pages: field-wise — the touched keys of the root row's replay, the
        // version current + 1, the sensitivity never lowered. A page row that came along
        // with item changes never blocks: when the write would be refused, the newer
        // page stays and the row is marked undone alone.
        ChangeOp::UpdatePage { .. } => {
            return page_arm(tx, act, row, acted, at).await;
        }
        // The user marker: undoing the set writes the
        // marker back as it was — or clears it when there was none before, so
        // undoing the filing that made the user clears the marker with it.
        // Undo and redo alike check first: a later standing `SetOwner` change
        // blocks, or a current marker that is neither side.
        ChangeOp::SetOwner { .. } => {
            owner_arm(tx, act, row.before.as_ref(), acted).await?;
        }
        // The leftover evidence: the undo puts back the state in the
        // before-image of the row it is given — `attached` true attaches, false
        // detaches — never the item's JSON. The detach side narrows:
        // a redo or a new run may have made the evidence stand again since,
        // and then it stays attached.
        ChangeOp::DropEvidence { item, capture, .. } => {
            evidence_arm(tx, *item, *capture, row.before.as_ref()).await?;
        }
    }
    Ok(None)
}
/// The CreateCollection arm: undoing the create takes the collection with its
/// memberships; undoing the undo re-applies it as the undo saved it.
async fn create_collection_arm(
    tx: &mut PgConnection,
    act: &Act,
    row: &ChangeRecord,
    at: Timestamp,
) -> Result<(), StoreError> {
    if let Some(id) = row.collection {
        if act.steps == 1 {
            crate::collections::restore_collection(tx, row, &act.root, at).await?;
        } else {
            crate::collections::undo_create_collection(tx, id).await?;
        }
    }
    Ok(())
}

/// The AddToCollection arm: an undone add just drops its membership; undoing
/// the undo puts the member back.
async fn add_to_collection_arm(
    tx: &mut PgConnection,
    act: &Act,
    row: &ChangeRecord,
    at: Timestamp,
) -> Result<(), StoreError> {
    if let (Some(collection), Some(item)) = (row.collection, row.item) {
        if act.steps == 1 {
            crate::collections::redo_add(tx, row, at).await?;
        } else {
            crate::collections::undo_add_to_collection(tx, collection, item).await?;
        }
    }
    Ok(())
}

/// The RemoveFromCollection arm: an undone remove puts the member back;
/// undoing the undo takes it out again.
async fn remove_from_collection_arm(
    tx: &mut PgConnection,
    act: &Act,
    row: &ChangeRecord,
    at: Timestamp,
) -> Result<(), StoreError> {
    if let (Some(collection), Some(item)) = (row.collection, row.item) {
        if act.steps == 1 {
            crate::collections::redo_remove(tx, row).await?;
        } else {
            crate::collections::undo_remove_from_collection(tx, collection, item, at).await?;
        }
    }
    Ok(())
}

/// The UpdatePage arm: field-wise write of the touched keys; when the write
/// would be refused and the row never blocks, the newer page stays — `Some(outcome)`
/// tells the caller to mark the row undone alone, `None` that the keys are written.
async fn page_arm(
    tx: &mut PgConnection,
    act: &Act,
    row: &ChangeRecord,
    acted: &HashSet<ChangeId>,
    at: Timestamp,
) -> Result<Option<ArmOutcome>, StoreError> {
    let Some(id) = row.page else {
        return Ok(None);
    };
    let never = page_fields::never_blocks(tx, &act.root).await?;
    match page_fields::write(tx, &act.root, id, act.steps != 1, acted, at).await {
        Ok(()) => Ok(None),
        Err(StoreError::Changed { .. }) if never => Ok(Some(if act.steps == 1 {
            ArmOutcome::KeptSel
        } else {
            ArmOutcome::Kept
        })),
        Err(e) => Err(e),
    }
}

/// The SetOwner arm: after the standing-change check, writes the marker back
/// as it was — or clears it when there was none before, so undoing the filing that made
/// the user clears the marker with it.
async fn owner_arm(
    tx: &mut PgConnection,
    act: &Act,
    before: Option<&serde_json::Value>,
    acted: &HashSet<ChangeId>,
) -> Result<(), StoreError> {
    redo::refuse_owner_changed(tx, act, acted).await?;
    match before {
        Some(value) => crate::kv::set_tx(tx, letopis_core::pages::ME_OWNER_KEY, value).await?,
        None => crate::kv::delete_tx(tx, letopis_core::pages::ME_OWNER_KEY).await?,
    }
    Ok(())
}

/// The DropEvidence arm: attaches or detaches per the row's attached flag,
/// never the item's JSON. The detach side narrows: a redo or a new run may have
/// made the evidence stand again since, and then it stays attached.
async fn evidence_arm(
    tx: &mut PgConnection,
    item: ItemId,
    capture: CaptureId,
    before: Option<&serde_json::Value>,
) -> Result<(), StoreError> {
    let attached = before
        .and_then(|before| before.get("attached"))
        .and_then(serde_json::Value::as_bool)
        .ok_or_else(|| backend("a drop_evidence row without its attached flag"))?;
    if attached {
        crate::evidence::attach(tx, item, capture).await?;
    } else {
        let history = crate::evidence::history_of(tx, item).await?;
        if matches!(evidence_standing(&history, capture), Some(false)) {
            crate::evidence::detach(tx, item, capture).await?;
        }
    }
    Ok(())
}

/// The new row's before-image: for a DropEvidence row the attached flag, for everything else the item, page, marker or collection
/// state above.
fn before_image(
    row: &ChangeRecord,
    states: ArmStates,
) -> Result<Option<serde_json::Value>, StoreError> {
    if matches!(row.op, ChangeOp::DropEvidence { .. }) {
        return Ok(Some(serde_json::json!({ "attached": states.attached })));
    }
    Ok(
        match (&states.item, states.page, states.owner, states.collection) {
            (Some(item), _, _, _) => Some(serde_json::to_value(item).map_err(backend)?),
            (None, Some(state), _, _) => Some(state),
            (None, None, Some(kv), _) => Some(kv),
            (None, None, None, Some(collection)) => Some(collection),
            (None, None, None, None) => None,
        },
    )
}
