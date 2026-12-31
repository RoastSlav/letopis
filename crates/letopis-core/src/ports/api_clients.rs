//! The API clients port.

use crate::api_client::{ApiCall, ApiClient, Scope};
use crate::error::StoreError;
use crate::ids::ApiClientId;
use async_trait::async_trait;
use jiff::Timestamp;
use std::collections::BTreeSet;

/// API clients and their call log.
#[async_trait]
pub trait ApiClientRepo: Send + Sync {
    /// Stores a client with the hash of its token ([`crate::api_client::token_hash`]); the token
    /// itself is never stored. A name or hash already taken is [`StoreError::Conflict`].
    async fn add_api_client(&self, client: &ApiClient, token_hash: &str) -> Result<(), StoreError>;
    /// Every client, revoked ones included, oldest first.
    async fn api_clients(&self) -> Result<Vec<ApiClient>, StoreError>;
    /// Revokes the live client of this name at `at`; false when unknown or already revoked.
    async fn revoke_api_client(&self, name: &str, at: Timestamp) -> Result<bool, StoreError>;
    /// Replaces the scopes of the live client of this name; false when unknown or revoked.
    async fn set_api_client_scopes(
        &self,
        name: &str,
        scopes: &BTreeSet<Scope>,
    ) -> Result<bool, StoreError>;
    /// Sets whether the live client of this name is trusted; false when unknown or revoked.
    async fn set_api_client_trusted(&self, name: &str, trusted: bool) -> Result<bool, StoreError>;
    /// The live (not revoked) client whose token has this hash.
    async fn api_client_by_token(&self, token_hash: &str) -> Result<Option<ApiClient>, StoreError>;
    /// Logs one call. The client must exist.
    async fn record_api_call(&self, call: &ApiCall) -> Result<(), StoreError>;
    /// A client's latest calls, newest first, at most `limit`.
    async fn api_calls(&self, client: ApiClientId, limit: u32) -> Result<Vec<ApiCall>, StoreError>;
}
