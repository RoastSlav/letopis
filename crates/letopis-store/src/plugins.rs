//! Plugin approvals.

use async_trait::async_trait;
use letopis_core::{
    error::StoreError,
    ports::{PluginApproval, PluginApprovalRepo},
};

use crate::error::db;
use crate::pool::PgStore;
use crate::time::{from_db, to_db};

/// A `plugin_approvals` row as sqlx reads it.
#[derive(sqlx::FromRow)]
struct ApprovalRow {
    name: String,
    sha256: String,
    approved_at: chrono::DateTime<chrono::Utc>,
}

impl ApprovalRow {
    fn into_approval(self) -> Result<PluginApproval, StoreError> {
        Ok(PluginApproval {
            name: self.name,
            sha256: self.sha256,
            approved_at: from_db(self.approved_at)?,
        })
    }
}

#[async_trait]
impl PluginApprovalRepo for PgStore {
    async fn put_plugin_approval(&self, approval: &PluginApproval) -> Result<(), StoreError> {
        sqlx::query(
            "INSERT INTO plugin_approvals (name, sha256, approved_at) VALUES ($1, $2, $3)
             ON CONFLICT (name) DO UPDATE SET sha256 = EXCLUDED.sha256,
               approved_at = EXCLUDED.approved_at",
        )
        .bind(approval.name.as_str())
        .bind(approval.sha256.as_str())
        .bind(to_db(approval.approved_at))
        .execute(&self.pool)
        .await
        .map_err(db)?;
        Ok(())
    }

    async fn plugin_approval(&self, name: &str) -> Result<Option<PluginApproval>, StoreError> {
        sqlx::query_as::<_, ApprovalRow>(
            "SELECT name, sha256, approved_at FROM plugin_approvals WHERE name = $1",
        )
        .bind(name)
        .fetch_optional(&self.pool)
        .await
        .map_err(db)?
        .map(ApprovalRow::into_approval)
        .transpose()
    }

    async fn plugin_approvals(&self) -> Result<Vec<PluginApproval>, StoreError> {
        sqlx::query_as::<_, ApprovalRow>(
            "SELECT name, sha256, approved_at FROM plugin_approvals ORDER BY name",
        )
        .fetch_all(&self.pool)
        .await
        .map_err(db)?
        .into_iter()
        .map(ApprovalRow::into_approval)
        .collect()
    }
}
