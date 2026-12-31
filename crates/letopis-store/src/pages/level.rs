//! The level a page read returns: a page is at least as sensitive as what it
//! is about and what it cites. The stored level never changes here — the read raises
//! it to the strictest of the stored level, the scope's person or project and the
//! current levels of the items its sections cite, so a raise and a lowering both show
//! at once and an old row is right without a refresh. A removed item still counts —
//! its name may still be in the question — and only an id with no row counts as
//! nothing.

use letopis_core::{error::StoreError, item::Sensitivity, pages::KnowledgePage};
use sqlx::PgPool;
use std::collections::HashMap;

use crate::captures::sensitivity_from_str;
use crate::error::db;

/// The pages as a read hands them on: every page's `sensitivity` raised to what it
/// names, from one query for the whole list — none when no page names an item.
///
/// # Errors
///
/// [`StoreError::Backend`] when the item read fails, [`StoreError::Invalid`] when a
/// level string is unknown.
pub(super) async fn raise(
    pool: &PgPool,
    pages: Vec<KnowledgePage>,
) -> Result<Vec<KnowledgePage>, StoreError> {
    let wanted: Vec<uuid::Uuid> = pages
        .iter()
        .flat_map(|page| page.named_items())
        .map(|id| id.0)
        .collect();
    if wanted.is_empty() {
        return Ok(pages);
    }
    let rows: Vec<(uuid::Uuid, String)> =
        sqlx::query_as("SELECT id, sensitivity FROM items WHERE id = ANY($1)")
            .bind(&wanted)
            .fetch_all(pool)
            .await
            .map_err(db)?;
    let mut levels: HashMap<uuid::Uuid, Sensitivity> = HashMap::new();
    for (id, raw) in rows {
        levels.insert(id, sensitivity_from_str(&raw)?);
    }
    Ok(pages
        .into_iter()
        .map(|page| {
            let mut level = page.sensitivity;
            for id in page.named_items() {
                if let Some(found) = levels.get(&id.0) {
                    level = level.stricter(*found);
                }
            }
            KnowledgePage {
                sensitivity: level,
                ..page
            }
        })
        .collect())
}
