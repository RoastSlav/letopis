//! API clients and their call log.

use async_trait::async_trait;
use jiff::Timestamp;
use letopis_core::{
    api_client::{ApiCall, ApiClient, Scope},
    error::StoreError,
    ids::ApiClientId,
    ports::ApiClientRepo,
};
use std::collections::BTreeSet;

use crate::error::{backend, db};
use crate::pool::PgStore;
use crate::time::{from_db, to_db};

/// An `api_clients` row as sqlx reads it.
#[derive(sqlx::FromRow)]
struct ClientRow {
    id: uuid::Uuid,
    name: String,
    trusted: bool,
    scopes: Vec<String>,
    created_at: chrono::DateTime<chrono::Utc>,
    revoked_at: Option<chrono::DateTime<chrono::Utc>>,
}

impl ClientRow {
    /// The domain type.
    fn into_client(self) -> Result<ApiClient, StoreError> {
        Ok(ApiClient {
            id: ApiClientId(self.id),
            name: self.name,
            trusted: self.trusted,
            scopes: self
                .scopes
                .iter()
                .map(|s| s.parse::<Scope>())
                .collect::<Result<_, _>>()
                .map_err(backend)?,
            created_at: from_db(self.created_at)?,
            revoked_at: self.revoked_at.map(from_db).transpose()?,
        })
    }
}

/// An `api_calls` row as sqlx reads it.
#[derive(sqlx::FromRow)]
struct CallRow {
    client_id: uuid::Uuid,
    at: chrono::DateTime<chrono::Utc>,
    endpoint: String,
    status: i32,
    results: i32,
}

impl CallRow {
    /// The domain type.
    fn into_call(self) -> Result<ApiCall, StoreError> {
        Ok(ApiCall {
            client: ApiClientId(self.client_id),
            at: from_db(self.at)?,
            endpoint: self.endpoint,
            status: u16::try_from(self.status).map_err(backend)?,
            results: u32::try_from(self.results).map_err(backend)?,
        })
    }
}

/// The scopes as the sorted text array the column holds.
fn scope_texts(scopes: &BTreeSet<Scope>) -> Vec<String> {
    scopes.iter().map(Scope::to_string).collect()
}

#[async_trait]
impl ApiClientRepo for PgStore {
    async fn add_api_client(&self, client: &ApiClient, token_hash: &str) -> Result<(), StoreError> {
        sqlx::query(
            "INSERT INTO api_clients (id, name, token_hash, trusted, scopes, created_at, revoked_at)
             VALUES ($1, $2, $3, $4, $5, $6, $7)",
        )
        .bind(client.id.0)
        .bind(client.name.as_str())
        .bind(token_hash)
        .bind(client.trusted)
        .bind(scope_texts(&client.scopes))
        .bind(to_db(client.created_at))
        .bind(client.revoked_at.map(to_db))
        .execute(&self.pool)
        .await
        .map_err(db)?;
        Ok(())
    }

    async fn api_clients(&self) -> Result<Vec<ApiClient>, StoreError> {
        sqlx::query_as::<_, ClientRow>(
            "SELECT id, name, trusted, scopes, created_at, revoked_at FROM api_clients
             ORDER BY created_at, id",
        )
        .fetch_all(&self.pool)
        .await
        .map_err(db)?
        .into_iter()
        .map(ClientRow::into_client)
        .collect()
    }

    async fn revoke_api_client(&self, name: &str, at: Timestamp) -> Result<bool, StoreError> {
        let result = sqlx::query(
            "UPDATE api_clients SET revoked_at = $2 WHERE name = $1 AND revoked_at IS NULL",
        )
        .bind(name)
        .bind(to_db(at))
        .execute(&self.pool)
        .await
        .map_err(db)?;
        Ok(result.rows_affected() > 0)
    }

    async fn set_api_client_scopes(
        &self,
        name: &str,
        scopes: &BTreeSet<Scope>,
    ) -> Result<bool, StoreError> {
        let result = sqlx::query(
            "UPDATE api_clients SET scopes = $2 WHERE name = $1 AND revoked_at IS NULL",
        )
        .bind(name)
        .bind(scope_texts(scopes))
        .execute(&self.pool)
        .await
        .map_err(db)?;
        Ok(result.rows_affected() > 0)
    }

    async fn set_api_client_trusted(&self, name: &str, trusted: bool) -> Result<bool, StoreError> {
        let result = sqlx::query(
            "UPDATE api_clients SET trusted = $2 WHERE name = $1 AND revoked_at IS NULL",
        )
        .bind(name)
        .bind(trusted)
        .execute(&self.pool)
        .await
        .map_err(db)?;
        Ok(result.rows_affected() > 0)
    }

    async fn api_client_by_token(&self, token_hash: &str) -> Result<Option<ApiClient>, StoreError> {
        sqlx::query_as::<_, ClientRow>(
            "SELECT id, name, trusted, scopes, created_at, revoked_at FROM api_clients
             WHERE token_hash = $1 AND revoked_at IS NULL",
        )
        .bind(token_hash)
        .fetch_optional(&self.pool)
        .await
        .map_err(db)?
        .map(ClientRow::into_client)
        .transpose()
    }

    async fn record_api_call(&self, call: &ApiCall) -> Result<(), StoreError> {
        sqlx::query(
            "INSERT INTO api_calls (client_id, at, endpoint, status, results)
             VALUES ($1, $2, $3, $4, $5)",
        )
        .bind(call.client.0)
        .bind(to_db(call.at))
        .bind(call.endpoint.as_str())
        .bind(i32::from(call.status))
        .bind(i32::try_from(call.results).map_err(backend)?)
        .execute(&self.pool)
        .await
        .map_err(db)?;
        Ok(())
    }

    async fn api_calls(&self, client: ApiClientId, limit: u32) -> Result<Vec<ApiCall>, StoreError> {
        sqlx::query_as::<_, CallRow>(
            "SELECT client_id, at, endpoint, status, results FROM api_calls
             WHERE client_id = $1 ORDER BY at DESC, id DESC LIMIT $2",
        )
        .bind(client.0)
        .bind(i64::from(limit))
        .fetch_all(&self.pool)
        .await
        .map_err(db)?
        .into_iter()
        .map(CallRow::into_call)
        .collect()
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, reason = "test code")]
mod tests {
    use super::*;
    use letopis_core::api_client::default_scopes;

    /// A row written without scopes (as before migration 0028) reads back as read and write.
    #[tokio::test]
    async fn a_row_without_scopes_defaults_to_read_and_write() {
        let Some(store) = PgStore::fresh_test_db().await else {
            eprintln!("skipped: no LETOPIS_TEST_DATABASE_URL");
            return;
        };
        sqlx::query(
            "INSERT INTO api_clients (id, name, token_hash, trusted, created_at)
             VALUES ($1, 'old', 'h', false, now())",
        )
        .bind(uuid::Uuid::now_v7())
        .execute(&store.pool)
        .await
        .unwrap();
        let all = store.api_clients().await.unwrap();
        assert_eq!(all[0].scopes, default_scopes());
    }
}
