//! Settings sections and their change history.

use async_trait::async_trait;
use jiff::Timestamp;
use letopis_core::{
    error::StoreError,
    ports::SettingsRepo,
    settings::{SettingsChange, check_section_value, new_change_id},
};
use serde_json::Value;
use uuid::Uuid;

use crate::error::db;
use crate::pool::PgStore;
use crate::time::{from_db, to_db};

/// A `settings_history` row as sqlx reads it.
#[derive(sqlx::FromRow)]
struct ChangeRow {
    id: Uuid,
    section: String,
    before: Option<Value>,
    after: Option<Value>,
    at: chrono::DateTime<chrono::Utc>,
    by: String,
    undoes: Option<Uuid>,
}

impl ChangeRow {
    /// The domain type.
    fn into_change(self) -> Result<SettingsChange, StoreError> {
        Ok(SettingsChange {
            id: self.id,
            section: self.section,
            before: self.before,
            after: self.after,
            at: from_db(self.at)?,
            by: self.by,
            undoes: self.undoes,
        })
    }
}

/// Writes `value` into `section` and logs the change, all inside the caller's transaction,
/// holding the section's advisory lock.
async fn write_section(
    tx: &mut sqlx::PgConnection,
    section: &str,
    value: Option<Value>,
    by: &str,
    at: Timestamp,
    undoes: Option<Uuid>,
) -> Result<SettingsChange, StoreError> {
    sqlx::query("SELECT pg_advisory_xact_lock(hashtext($1))")
        .bind(section)
        .execute(&mut *tx)
        .await
        .map_err(db)?;
    let before = current(tx, section).await?;
    write_row(tx, section, value.as_ref(), by, at).await?;
    log_change(tx, section, before, value, by, at, undoes).await
}

/// The stored value of a section.
async fn current(tx: &mut sqlx::PgConnection, section: &str) -> Result<Option<Value>, StoreError> {
    sqlx::query_scalar("SELECT value FROM settings WHERE section = $1")
        .bind(section)
        .fetch_optional(&mut *tx)
        .await
        .map_err(db)
}

/// Upserts or deletes the section's row.
async fn write_row(
    tx: &mut sqlx::PgConnection,
    section: &str,
    value: Option<&Value>,
    by: &str,
    at: Timestamp,
) -> Result<(), StoreError> {
    match value {
        Some(v) => sqlx::query(
            "INSERT INTO settings (section, value, updated_at, updated_by)
             VALUES ($1, $2, $3, $4)
             ON CONFLICT (section) DO UPDATE SET value = EXCLUDED.value,
               updated_at = EXCLUDED.updated_at, updated_by = EXCLUDED.updated_by",
        )
        .bind(section)
        .bind(v)
        .bind(to_db(at))
        .bind(by)
        .execute(&mut *tx),
        None => sqlx::query("DELETE FROM settings WHERE section = $1")
            .bind(section)
            .execute(&mut *tx),
    }
    .await
    .map_err(db)?;
    Ok(())
}

/// Inserts the history row.
async fn log_change(
    tx: &mut sqlx::PgConnection,
    section: &str,
    before: Option<Value>,
    after: Option<Value>,
    by: &str,
    at: Timestamp,
    undoes: Option<Uuid>,
) -> Result<SettingsChange, StoreError> {
    let id = new_change_id();
    sqlx::query(
        "INSERT INTO settings_history (id, section, before, after, at, by, undoes)
         VALUES ($1, $2, $3, $4, $5, $6, $7)",
    )
    .bind(id)
    .bind(section)
    .bind(&before)
    .bind(&after)
    .bind(to_db(at))
    .bind(by)
    .bind(undoes)
    .execute(&mut *tx)
    .await
    .map_err(db)?;
    Ok(SettingsChange {
        id,
        section: section.to_string(),
        before,
        after,
        at,
        by: by.to_string(),
        undoes,
    })
}

#[async_trait]
impl SettingsRepo for PgStore {
    async fn settings_all(&self) -> Result<Vec<(String, Value)>, StoreError> {
        sqlx::query_as("SELECT section, value FROM settings ORDER BY section")
            .fetch_all(&self.pool)
            .await
            .map_err(db)
    }

    async fn set_section(
        &self,
        section: &str,
        value: Option<Value>,
        by: &str,
        at: Timestamp,
    ) -> Result<SettingsChange, StoreError> {
        check_section_value(section, value.as_ref())?;
        let mut tx = self.pool.begin().await.map_err(db)?;
        let change = write_section(&mut tx, section, value, by, at, None).await?;
        tx.commit().await.map_err(db)?;
        Ok(change)
    }

    async fn settings_history(&self, limit: u32) -> Result<Vec<SettingsChange>, StoreError> {
        sqlx::query_as::<_, ChangeRow>(
            "SELECT id, section, before, after, at, by, undoes FROM settings_history
             ORDER BY at DESC, id DESC LIMIT $1",
        )
        .bind(i64::from(limit))
        .fetch_all(&self.pool)
        .await
        .map_err(db)?
        .into_iter()
        .map(ChangeRow::into_change)
        .collect()
    }

    async fn settings_change(&self, id: Uuid) -> Result<Option<SettingsChange>, StoreError> {
        sqlx::query_as::<_, ChangeRow>(
            "SELECT id, section, before, after, at, by, undoes FROM settings_history WHERE id = $1",
        )
        .bind(id)
        .fetch_optional(&self.pool)
        .await
        .map_err(db)?
        .map(ChangeRow::into_change)
        .transpose()
    }

    async fn undo_setting(
        &self,
        id: Uuid,
        by: &str,
        at: Timestamp,
    ) -> Result<SettingsChange, StoreError> {
        let Some(target) = self.settings_change(id).await? else {
            return Err(StoreError::NotFound(format!("settings change {id}")));
        };
        let mut tx = self.pool.begin().await.map_err(db)?;
        sqlx::query("SELECT pg_advisory_xact_lock(hashtext($1))")
            .bind(&target.section)
            .execute(&mut *tx)
            .await
            .map_err(db)?;
        if current(&mut tx, &target.section).await? != target.after {
            return Err(StoreError::Conflict(format!(
                "section {} changed since that change",
                target.section
            )));
        }
        let change =
            write_section(&mut tx, &target.section, target.before, by, at, Some(id)).await?;
        tx.commit().await.map_err(db)?;
        Ok(change)
    }
}
