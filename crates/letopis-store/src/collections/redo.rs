//! The redo side of the collection ops: the before-image the undo of a
//! create reads, and the re-apply of the three collection undo rows. Registered
//! through [`super`].

use jiff::Timestamp;
use letopis_core::{
    change::{ChangeOp, ChangeRecord},
    error::StoreError,
    ids::{CollectionId, ItemId},
};
use sqlx::PgConnection;

use crate::error::{backend, db};
use crate::time::to_db;

/// A collections row as the before-image read sees it.
#[derive(sqlx::FromRow)]
struct BeforeRow {
    id: uuid::Uuid,
    name: String,
    sensitivity: String,
    created_at: chrono::DateTime<chrono::Utc>,
}

/// The created collection's state for the undo row's before-image: the collection
/// and its member ids, read before any undo arm acts — `None` when the collection is
/// already gone.
pub(crate) async fn before_json(
    conn: &mut PgConnection,
    id: CollectionId,
) -> Result<Option<serde_json::Value>, StoreError> {
    let row = sqlx::query_as::<_, BeforeRow>(
        "SELECT id, name, sensitivity, created_at FROM collections WHERE id = $1",
    )
    .bind(id.0)
    .fetch_optional(&mut *conn)
    .await
    .map_err(db)?;
    let Some(row) = row else {
        return Ok(None);
    };
    let members: Vec<uuid::Uuid> =
        sqlx::query_scalar("SELECT item_id FROM collection_items WHERE collection_id = $1")
            .bind(id.0)
            .fetch_all(&mut *conn)
            .await
            .map_err(db)?;
    let collection = letopis_core::collection::Collection {
        id: CollectionId(row.id),
        name: row.name,
        sensitivity: crate::captures::sensitivity_from_str(&row.sensitivity)?,
        created_at: crate::time::from_db(row.created_at)?,
    };
    Ok(Some(serde_json::json!({
        "collection": serde_json::to_value(&collection).map_err(backend)?,
        "members": members,
    })))
}

/// Re-applies a `CreateCollection` undo row: the collection comes back with the id,
/// name and `created_at` the undo saved, its members that still exist (membership time now),
/// and the sensitivity as the stricter of the saved one and every restored member's current
/// one. A row from an older version holds no before-image: the id comes from the row, the
/// name and sensitivity from the op, `created_at` from the change row's time, no members.
/// Refuses ([`StoreError::Changed`]) when the id exists or the name is taken since.
pub(crate) async fn restore_collection(
    conn: &mut PgConnection,
    row: &ChangeRecord,
    root: &ChangeRecord,
    at: Timestamp,
) -> Result<(), StoreError> {
    let Some(id) = row.collection else {
        return Ok(());
    };
    let saved: Option<(letopis_core::collection::Collection, Vec<ItemId>)> =
        match &row.before {
            Some(before) => {
                Some((
                    serde_json::from_value(before.get("collection").cloned().ok_or_else(|| {
                        backend("a collection before-image without its collection")
                    })?)
                    .map_err(backend)?,
                    serde_json::from_value(
                        before.get("members").cloned().ok_or_else(|| {
                            backend("a collection before-image without its members")
                        })?,
                    )
                    .map_err(backend)?,
                ))
            }
            None => None,
        };
    let (name, mut sensitivity, created_at) = match &saved {
        Some((collection, _)) => (
            collection.name.clone(),
            collection.sensitivity,
            collection.created_at,
        ),
        None => {
            let ChangeOp::CreateCollection {
                name, sensitivity, ..
            } = &row.op
            else {
                return Err(backend("create_collection called with another op"));
            };
            (name.trim().to_string(), *sensitivity, root.at)
        }
    };
    let exists: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM collections WHERE id = $1)")
        .bind(id.0)
        .fetch_one(&mut *conn)
        .await
        .map_err(db)?;
    if exists {
        return Err(StoreError::changed(format!("collection {id} exists since")));
    }
    let taken: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM collections WHERE lower(btrim(name)) = lower($1))",
    )
    .bind(&name)
    .fetch_one(&mut *conn)
    .await
    .map_err(db)?;
    if taken {
        return Err(StoreError::changed(format!(
            "the name of collection {id} is taken since"
        )));
    }
    // The members that still exist, and the level they raise the saved one to.
    let mut members: Vec<ItemId> = Vec::new();
    for member in saved.map(|(_, members)| members).unwrap_or_default() {
        let item_sensitivity: Option<String> =
            sqlx::query_scalar("SELECT sensitivity FROM items WHERE id = $1")
                .bind(member.0)
                .fetch_optional(&mut *conn)
                .await
                .map_err(db)?;
        let Some(item_sensitivity) = item_sensitivity else {
            continue; // the member is gone: it does not come back
        };
        sensitivity =
            sensitivity.stricter(crate::captures::sensitivity_from_str(&item_sensitivity)?);
        members.push(member);
    }
    sqlx::query(
        "INSERT INTO collections (id, name, sensitivity, created_at)
         VALUES ($1, $2, $3, $4)",
    )
    .bind(id.0)
    .bind(&name)
    .bind(crate::captures::sensitivity_to_str(sensitivity))
    .bind(to_db(created_at))
    .execute(&mut *conn)
    .await
    .map_err(db)?;
    for member in members {
        sqlx::query(
            "INSERT INTO collection_items (collection_id, item_id, created_at)
             VALUES ($1, $2, $3)",
        )
        .bind(id.0)
        .bind(member.0)
        .bind(to_db(at))
        .execute(&mut *conn)
        .await
        .map_err(db)?;
    }
    Ok(())
}

/// Re-applies an `AddToCollection` undo row: the membership goes back in and the
/// collection's level rises as apply does. Already a member → nothing to do. Refuses
/// ([`StoreError::Changed`]) when the collection or the item is gone.
pub(crate) async fn redo_add(
    conn: &mut PgConnection,
    row: &ChangeRecord,
    at: Timestamp,
) -> Result<(), StoreError> {
    let (Some(collection), Some(item)) = (row.collection, row.item) else {
        return Ok(());
    };
    let ChangeOp::AddToCollection { sensitivity, .. } = &row.op else {
        return Err(backend("add_to_collection called with another op"));
    };
    let collection_exists: bool =
        sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM collections WHERE id = $1)")
            .bind(collection.0)
            .fetch_one(&mut *conn)
            .await
            .map_err(db)?;
    if !collection_exists {
        return Err(StoreError::changed(format!(
            "collection {collection} is gone"
        )));
    }
    let item_exists: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM items WHERE id = $1)")
        .bind(item.0)
        .fetch_one(&mut *conn)
        .await
        .map_err(db)?;
    if !item_exists {
        return Err(StoreError::changed(format!("item {item} is gone")));
    }
    sqlx::query(
        "INSERT INTO collection_items (collection_id, item_id, created_at)
         VALUES ($1, $2, $3)
         ON CONFLICT (collection_id, item_id) DO NOTHING",
    )
    .bind(collection.0)
    .bind(item.0)
    .bind(to_db(at))
    .execute(&mut *conn)
    .await
    .map_err(db)?;
    // The run's level and the member's own sensitivity both raise the collection's
    // sticky level, never lower it: only a Normal collection moves, and
    // only up to sensitive (as apply does).
    sqlx::query(
        "UPDATE collections SET sensitivity = 'sensitive'
         WHERE id = $1 AND sensitivity = 'normal'
           AND ($2 = 'sensitive'
                OR EXISTS (SELECT 1 FROM items
                           WHERE id = $3 AND sensitivity = 'sensitive'))",
    )
    .bind(collection.0)
    .bind(crate::captures::sensitivity_to_str(*sensitivity))
    .bind(item.0)
    .execute(&mut *conn)
    .await
    .map_err(db)?;
    Ok(())
}

/// Re-applies a `RemoveFromCollection` undo row: the membership goes out; not
/// there → nothing to do.
pub(crate) async fn redo_remove(
    conn: &mut PgConnection,
    row: &ChangeRecord,
) -> Result<(), StoreError> {
    let (Some(collection), Some(item)) = (row.collection, row.item) else {
        return Ok(());
    };
    sqlx::query("DELETE FROM collection_items WHERE collection_id = $1 AND item_id = $2")
        .bind(collection.0)
        .bind(item.0)
        .execute(&mut *conn)
        .await
        .map_err(db)?;
    Ok(())
}
