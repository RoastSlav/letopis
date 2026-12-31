//! The `capture_files` rows: one batched query for the files of many captures, kept out
//! of `mod.rs` so it stays under the line cap (R7).

use letopis_core::{capture::FileRef, error::StoreError};
use sqlx::PgPool;
use std::collections::HashMap;

use crate::error::{backend, db};

/// A `capture_files` row as sqlx reads it, with the capture it belongs to.
#[derive(sqlx::FromRow)]
pub(super) struct FileRow {
    pub(super) capture_id: uuid::Uuid,
    pub(super) sha256: String,
    pub(super) mime: String,
    pub(super) name: Option<String>,
    pub(super) bytes: i64,
    pub(super) duration_secs: Option<f64>,
}

/// The files of many captures in one query, grouped per capture, each group in
/// position order. Empty `ids` reads nothing.
pub(super) async fn files_of_many(
    pool: &PgPool,
    ids: &[uuid::Uuid],
) -> Result<HashMap<uuid::Uuid, Vec<FileRef>>, StoreError> {
    if ids.is_empty() {
        return Ok(HashMap::new());
    }
    let rows = sqlx::query_as::<_, FileRow>(
        "SELECT capture_id, sha256, mime, name, bytes, duration_secs FROM capture_files
         WHERE capture_id = ANY($1) ORDER BY capture_id, position",
    )
    .bind(ids)
    .fetch_all(pool)
    .await
    .map_err(db)?;
    let mut out: HashMap<uuid::Uuid, Vec<FileRef>> = HashMap::new();
    for row in rows {
        out.entry(row.capture_id)
            .or_default()
            .push(file_from_row(row)?);
    }
    Ok(out)
}

/// One file row as a [`FileRef`].
fn file_from_row(row: FileRow) -> Result<FileRef, StoreError> {
    Ok(FileRef {
        sha256: row.sha256,
        mime: row.mime,
        name: row.name,
        bytes: u64::try_from(row.bytes)
            .map_err(|_| backend(format!("file size {} is not a count", row.bytes)))?,
        duration_secs: row.duration_secs,
    })
}
