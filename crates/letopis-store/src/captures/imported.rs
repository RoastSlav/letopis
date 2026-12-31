//! The import's rerun capture read: the one bounded query, kept out of `mod.rs` so it
//! stays under the line cap (R7).

use letopis_core::{error::StoreError, ids::CaptureId};
use sqlx::PgPool;

use crate::error::db;

/// The `(id, imported_from)` of every capture whose `imported_from` starts with
/// `prefix`, newest said first (`said_at`, then id, descending). `starts_with` is a
/// plain text compare: `%` and `_` are not patterns.
pub(super) async fn imported_captures(
    pool: &PgPool,
    prefix: &str,
) -> Result<Vec<(CaptureId, String)>, StoreError> {
    let rows = sqlx::query_as::<_, (uuid::Uuid, String)>(
        "SELECT id, imported_from FROM captures
         WHERE imported_from IS NOT NULL AND starts_with(imported_from, $1)
         ORDER BY said_at DESC, id DESC",
    )
    .bind(prefix)
    .fetch_all(pool)
    .await
    .map_err(db)?;
    Ok(rows
        .into_iter()
        .map(|(id, imported_from)| (CaptureId(id), imported_from))
        .collect())
}
