//! Collections: the apply, undo and redo helpers `knowledge.rs` and `undo.rs` call
//! for the three collection ops. The collection reads live with the rest of [`ItemRead`]
//! in `items.rs`.

mod redo;
pub(crate) use redo::*;

use jiff::Timestamp;
use letopis_core::{
    change::{AppliedChange, ChangeOp, CollectionRef, ItemRef, resolve},
    error::StoreError,
    ids::{CollectionId, ItemId, RunId},
};
use sqlx::PgConnection;

use crate::error::{backend, db};
use crate::knowledge::insert_log_row;
use crate::time::to_db;

/// Resolves a collection reference to a real id. `New(i)` must point at a `CreateCollection`
/// earlier in the same set, which the change set's `validate` already checked.
pub(crate) fn resolve_collection(
    r: &CollectionRef,
    created: &[Option<CollectionId>],
) -> Result<CollectionId, StoreError> {
    match r {
        CollectionRef::Existing(id) => Ok(*id),
        CollectionRef::New(i) => created.get(*i).copied().flatten().ok_or_else(|| {
            backend(format!(
                "collection ref to op {i}, which made no collection"
            ))
        }),
    }
}

/// One `CreateCollection`: the name is trimmed and unique case-insensitively (a duplicate is
/// a [`StoreError::Conflict`], like a confirmed item a model run must not touch); the op
/// index records the new id so later adds can refer to it with `CollectionRef::New`.
pub(crate) async fn create_collection(
    conn: &mut PgConnection,
    run: RunId,
    op_index: usize,
    op: &ChangeOp,
    created_collections: &mut [Option<CollectionId>],
    at: Timestamp,
) -> Result<AppliedChange, StoreError> {
    let ChangeOp::CreateCollection {
        name, sensitivity, ..
    } = op
    else {
        return Err(backend("create_collection called with another op"));
    };
    let name = name.trim().to_string();
    let duplicate: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM collections WHERE lower(btrim(name)) = lower($1))",
    )
    .bind(&name)
    .fetch_one(&mut *conn)
    .await
    .map_err(db)?;
    if duplicate {
        return Err(StoreError::Conflict(format!(
            "a collection named {name:?} already exists"
        )));
    }
    let id = CollectionId::new();
    sqlx::query(
        "INSERT INTO collections (id, name, sensitivity, created_at)
         VALUES ($1, $2, $3, $4)",
    )
    .bind(id.0)
    .bind(&name)
    .bind(crate::captures::sensitivity_to_str(*sensitivity))
    .bind(to_db(at))
    .execute(&mut *conn)
    .await
    .map_err(db)?;
    created_collections[op_index] = Some(id);
    let mut row_op = op.clone();
    if let ChangeOp::CreateCollection { name: recorded, .. } = &mut row_op {
        *recorded = name;
    }
    let change = insert_log_row(conn, run, op_index, None, Some(id), &row_op, None, at).await?;
    Ok(AppliedChange {
        change: Some(change),
        op_index,
        item: None,
    })
}

/// One `AddToCollection`: both ends must exist; a membership already there changes nothing
/// (`ON CONFLICT DO NOTHING`).
#[allow(
    clippy::too_many_arguments,
    reason = "one argument per resolved end of the two refs"
)]
pub(crate) async fn add_to_collection(
    conn: &mut PgConnection,
    run: RunId,
    op_index: usize,
    op: &ChangeOp,
    collection: &CollectionRef,
    item: &ItemRef,
    created: &[Option<ItemId>],
    created_collections: &[Option<CollectionId>],
    at: Timestamp,
) -> Result<AppliedChange, StoreError> {
    let id = resolve_collection(collection, created_collections)?;
    let member = resolve(item, created)?;
    let ChangeOp::AddToCollection { sensitivity, .. } = op else {
        return Err(backend("add_to_collection called with another op"));
    };
    let collection_exists: bool =
        sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM collections WHERE id = $1)")
            .bind(id.0)
            .fetch_one(&mut *conn)
            .await
            .map_err(db)?;
    if !collection_exists {
        return Err(StoreError::NotFound(format!("collection {id}")));
    }
    let item_exists: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM items WHERE id = $1)")
        .bind(member.0)
        .fetch_one(&mut *conn)
        .await
        .map_err(db)?;
    if !item_exists {
        return Err(StoreError::NotFound(format!("item {member}")));
    }
    // Membership does not change the item, so a Confirmed item may sit in a collection
    // (guards the item's fields, not its memberships).
    let result = sqlx::query(
        "INSERT INTO collection_items (collection_id, item_id, created_at)
         VALUES ($1, $2, $3)
         ON CONFLICT (collection_id, item_id) DO NOTHING",
    )
    .bind(id.0)
    .bind(member.0)
    .bind(to_db(at))
    .execute(&mut *conn)
    .await
    .map_err(db)?;
    // The run's level and the member's own sensitivity both raise the collection's sticky
    // level, never lower it: only a Normal collection moves, and
    // only up to sensitive.
    sqlx::query(
        "UPDATE collections SET sensitivity = 'sensitive'
         WHERE id = $1 AND sensitivity = 'normal'
           AND ($2 = 'sensitive'
                OR EXISTS (SELECT 1 FROM items
                           WHERE id = $3 AND sensitivity = 'sensitive'))",
    )
    .bind(id.0)
    .bind(crate::captures::sensitivity_to_str(*sensitivity))
    .bind(member.0)
    .execute(&mut *conn)
    .await
    .map_err(db)?;
    if result.rows_affected() == 0 {
        // A re-add writes no log row: undoing it must not remove the older membership.
        return Ok(AppliedChange {
            change: None,
            op_index,
            item: Some(member),
        });
    }
    let row_op = ChangeOp::AddToCollection {
        collection: CollectionRef::Existing(id),
        item: ItemRef::Existing(member),
        sensitivity: *sensitivity,
        reason: op.reason().to_string(),
    };
    let change = insert_log_row(
        conn,
        run,
        op_index,
        Some(member),
        Some(id),
        &row_op,
        None,
        at,
    )
    .await?;
    Ok(AppliedChange {
        change: Some(change),
        op_index,
        item: Some(member),
    })
}

/// One `RemoveFromCollection`: the membership must be there; the item itself stays.
pub(crate) async fn remove_from_collection(
    conn: &mut PgConnection,
    run: RunId,
    op_index: usize,
    op: &ChangeOp,
    collection: CollectionId,
    item: ItemId,
    at: Timestamp,
) -> Result<AppliedChange, StoreError> {
    let result =
        sqlx::query("DELETE FROM collection_items WHERE collection_id = $1 AND item_id = $2")
            .bind(collection.0)
            .bind(item.0)
            .execute(&mut *conn)
            .await
            .map_err(db)?;
    if result.rows_affected() == 0 {
        return Err(StoreError::NotFound(format!(
            "item {item} is not in collection {collection}"
        )));
    }
    let change = insert_log_row(
        conn,
        run,
        op_index,
        Some(item),
        Some(collection),
        op,
        None,
        at,
    )
    .await?;
    Ok(AppliedChange {
        change: Some(change),
        op_index,
        item: Some(item),
    })
}

/// Undoing a created collection: the row goes, its memberships cascade (undo runs newest row
/// first, so memberships added in the same run were already removed before this).
pub(crate) async fn undo_create_collection(
    conn: &mut PgConnection,
    id: CollectionId,
) -> Result<(), StoreError> {
    sqlx::query("DELETE FROM collections WHERE id = $1")
        .bind(id.0)
        .execute(&mut *conn)
        .await
        .map_err(db)?;
    Ok(())
}

/// Undoing an add: just that membership goes.
pub(crate) async fn undo_add_to_collection(
    conn: &mut PgConnection,
    collection: CollectionId,
    item: ItemId,
) -> Result<(), StoreError> {
    sqlx::query("DELETE FROM collection_items WHERE collection_id = $1 AND item_id = $2")
        .bind(collection.0)
        .bind(item.0)
        .execute(&mut *conn)
        .await
        .map_err(db)?;
    Ok(())
}

/// Undoing a remove: the membership comes back — but only if the collection and the item
/// still exist. A later undo may have deleted the collection (its memberships cascade with
/// it), and this store then skips the re-add like the memory store does, instead of
/// failing on the foreign key.
pub(crate) async fn undo_remove_from_collection(
    conn: &mut PgConnection,
    collection: CollectionId,
    item: ItemId,
    at: Timestamp,
) -> Result<(), StoreError> {
    sqlx::query(
        "INSERT INTO collection_items (collection_id, item_id, created_at)
         SELECT $1, $2, $3
         WHERE EXISTS (SELECT 1 FROM collections WHERE id = $1)
           AND EXISTS (SELECT 1 FROM items WHERE id = $2)
           AND NOT EXISTS (
               SELECT 1 FROM collection_items
               WHERE collection_id = $1 AND item_id = $2
           )",
    )
    .bind(collection.0)
    .bind(item.0)
    .bind(to_db(at))
    .execute(&mut *conn)
    .await
    .map_err(db)?;
    Ok(())
}
