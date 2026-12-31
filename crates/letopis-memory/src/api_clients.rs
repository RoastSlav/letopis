//! API clients and their call log, in memory. Mirrors the Postgres store: names and token
//! hashes are unique, revoked clients stay listed, calls need an existing client.

use async_trait::async_trait;
use jiff::Timestamp;
use letopis_core::api_client::{ApiCall, ApiClient, Scope};
use letopis_core::error::StoreError;
use letopis_core::ids::ApiClientId;
use letopis_core::ports::ApiClientRepo;
use std::collections::BTreeSet;

use super::MemoryStore;

#[async_trait]
impl ApiClientRepo for MemoryStore {
    async fn add_api_client(&self, client: &ApiClient, token_hash: &str) -> Result<(), StoreError> {
        let mut state = self.lock();
        if state.api_clients.iter().any(|(c, _)| c.name == client.name) {
            return Err(StoreError::Conflict(format!(
                "a client named {} already exists",
                client.name
            )));
        }
        if state.api_clients.iter().any(|(_, h)| h == token_hash) {
            return Err(StoreError::Conflict("that token is already in use".into()));
        }
        state
            .api_clients
            .push((client.clone(), token_hash.to_string()));
        Ok(())
    }

    async fn api_clients(&self) -> Result<Vec<ApiClient>, StoreError> {
        let mut all: Vec<ApiClient> = self
            .lock()
            .api_clients
            .iter()
            .map(|(c, _)| c.clone())
            .collect();
        all.sort_by_key(|c| c.created_at);
        Ok(all)
    }

    async fn revoke_api_client(&self, name: &str, at: Timestamp) -> Result<bool, StoreError> {
        let mut state = self.lock();
        match state
            .api_clients
            .iter_mut()
            .find(|(c, _)| c.name == name && c.revoked_at.is_none())
        {
            Some((client, _)) => {
                client.revoked_at = Some(at);
                Ok(true)
            }
            None => Ok(false),
        }
    }

    async fn set_api_client_scopes(
        &self,
        name: &str,
        scopes: &BTreeSet<Scope>,
    ) -> Result<bool, StoreError> {
        let mut state = self.lock();
        Ok(state
            .api_clients
            .iter_mut()
            .find(|(c, _)| c.name == name && c.revoked_at.is_none())
            .map(|(c, _)| c.scopes = scopes.clone())
            .is_some())
    }

    async fn set_api_client_trusted(&self, name: &str, trusted: bool) -> Result<bool, StoreError> {
        let mut state = self.lock();
        Ok(state
            .api_clients
            .iter_mut()
            .find(|(c, _)| c.name == name && c.revoked_at.is_none())
            .map(|(c, _)| c.trusted = trusted)
            .is_some())
    }

    async fn api_client_by_token(&self, token_hash: &str) -> Result<Option<ApiClient>, StoreError> {
        Ok(self
            .lock()
            .api_clients
            .iter()
            .find(|(c, h)| h == token_hash && c.revoked_at.is_none())
            .map(|(c, _)| c.clone()))
    }

    async fn record_api_call(&self, call: &ApiCall) -> Result<(), StoreError> {
        let mut state = self.lock();
        if !state.api_clients.iter().any(|(c, _)| c.id == call.client) {
            return Err(StoreError::NotFound(format!("client {}", call.client)));
        }
        state.api_calls.push(call.clone());
        Ok(())
    }

    async fn api_calls(&self, client: ApiClientId, limit: u32) -> Result<Vec<ApiCall>, StoreError> {
        let mut calls: Vec<ApiCall> = self
            .lock()
            .api_calls
            .iter()
            .rev()
            .filter(|c| c.client == client)
            .cloned()
            .collect();
        // Stable: calls at the same instant keep newest-recorded first.
        calls.sort_by_key(|c| std::cmp::Reverse(c.at));
        calls.truncate(limit as usize);
        Ok(calls)
    }
}
