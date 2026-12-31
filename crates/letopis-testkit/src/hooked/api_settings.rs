//! The api-client, settings, secret, plugin-approval and app-outbox hooks: one `impl`
//! per trait, every method runs its hook before delegating to the inner store.

use super::HookedStore;
use async_trait::async_trait;
use jiff::Timestamp;
use letopis_core::api_client::{ApiCall, ApiClient, Scope};
use letopis_core::chat::Button;
use letopis_core::error::StoreError;
use letopis_core::ids::ApiClientId;
use letopis_core::ports::{
    ApiClientRepo, AppMessage, AppOutbox, NewAppMessage, PluginApproval, PluginApprovalRepo,
    SecretRepo, SettingsRepo,
};
use letopis_core::settings::{SealedSecret, SettingsChange};
use serde_json::Value;
use std::collections::BTreeSet;

#[async_trait]
impl ApiClientRepo for HookedStore {
    async fn add_api_client(&self, client: &ApiClient, token_hash: &str) -> Result<(), StoreError> {
        self.before("add_api_client").await?;
        self.inner.add_api_client(client, token_hash).await
    }
    async fn api_clients(&self) -> Result<Vec<ApiClient>, StoreError> {
        self.before("api_clients").await?;
        self.inner.api_clients().await
    }
    async fn revoke_api_client(&self, name: &str, at: Timestamp) -> Result<bool, StoreError> {
        self.before("revoke_api_client").await?;
        self.inner.revoke_api_client(name, at).await
    }
    async fn set_api_client_scopes(
        &self,
        name: &str,
        scopes: &BTreeSet<Scope>,
    ) -> Result<bool, StoreError> {
        self.before("set_api_client_scopes").await?;
        self.inner.set_api_client_scopes(name, scopes).await
    }
    async fn set_api_client_trusted(&self, name: &str, trusted: bool) -> Result<bool, StoreError> {
        self.before("set_api_client_trusted").await?;
        self.inner.set_api_client_trusted(name, trusted).await
    }
    async fn api_client_by_token(&self, token_hash: &str) -> Result<Option<ApiClient>, StoreError> {
        self.before("api_client_by_token").await?;
        self.inner.api_client_by_token(token_hash).await
    }
    async fn record_api_call(&self, call: &ApiCall) -> Result<(), StoreError> {
        self.before("record_api_call").await?;
        self.inner.record_api_call(call).await
    }
    async fn api_calls(&self, client: ApiClientId, limit: u32) -> Result<Vec<ApiCall>, StoreError> {
        self.before("api_calls").await?;
        self.inner.api_calls(client, limit).await
    }
}

#[async_trait]
impl SettingsRepo for HookedStore {
    async fn settings_all(&self) -> Result<Vec<(String, Value)>, StoreError> {
        self.before("settings_all").await?;
        self.inner.settings_all().await
    }
    async fn set_section(
        &self,
        section: &str,
        value: Option<Value>,
        by: &str,
        at: Timestamp,
    ) -> Result<SettingsChange, StoreError> {
        self.before("set_section").await?;
        self.inner.set_section(section, value, by, at).await
    }
    async fn settings_history(&self, limit: u32) -> Result<Vec<SettingsChange>, StoreError> {
        self.before("settings_history").await?;
        self.inner.settings_history(limit).await
    }
    async fn settings_change(&self, id: uuid::Uuid) -> Result<Option<SettingsChange>, StoreError> {
        self.before("settings_change").await?;
        self.inner.settings_change(id).await
    }
    async fn undo_setting(
        &self,
        id: uuid::Uuid,
        by: &str,
        at: Timestamp,
    ) -> Result<SettingsChange, StoreError> {
        self.before("undo_setting").await?;
        self.inner.undo_setting(id, by, at).await
    }
}

#[async_trait]
impl SecretRepo for HookedStore {
    async fn put_secret(&self, secret: &SealedSecret) -> Result<(), StoreError> {
        self.before("put_secret").await?;
        self.inner.put_secret(secret).await
    }
    async fn secret(&self, name: &str) -> Result<Option<SealedSecret>, StoreError> {
        self.before("secret").await?;
        self.inner.secret(name).await
    }
    async fn secrets(&self) -> Result<Vec<SealedSecret>, StoreError> {
        self.before("secrets").await?;
        self.inner.secrets().await
    }
    async fn delete_secret(&self, name: &str) -> Result<bool, StoreError> {
        self.before("delete_secret").await?;
        self.inner.delete_secret(name).await
    }
}

#[async_trait]
impl PluginApprovalRepo for HookedStore {
    async fn put_plugin_approval(&self, approval: &PluginApproval) -> Result<(), StoreError> {
        self.before("put_plugin_approval").await?;
        self.inner.put_plugin_approval(approval).await
    }
    async fn plugin_approval(&self, name: &str) -> Result<Option<PluginApproval>, StoreError> {
        self.before("plugin_approval").await?;
        self.inner.plugin_approval(name).await
    }
    async fn plugin_approvals(&self) -> Result<Vec<PluginApproval>, StoreError> {
        self.before("plugin_approvals").await?;
        self.inner.plugin_approvals().await
    }
}

#[async_trait]
impl AppOutbox for HookedStore {
    async fn add_app_message(
        &self,
        message: NewAppMessage,
        at: Timestamp,
    ) -> Result<AppMessage, StoreError> {
        self.before("add_app_message").await?;
        self.inner.add_app_message(message, at).await
    }
    async fn add_app_message_keyed(
        &self,
        message: NewAppMessage,
        key: Option<&str>,
        at: Timestamp,
    ) -> Result<(AppMessage, bool), StoreError> {
        self.before("add_app_message_keyed").await?;
        self.inner.add_app_message_keyed(message, key, at).await
    }
    async fn mark_app_message_handled(&self, id: i64, at: Timestamp) -> Result<(), StoreError> {
        self.before("mark_app_message_handled").await?;
        self.inner.mark_app_message_handled(id, at).await
    }
    async fn app_message(&self, id: i64) -> Result<Option<AppMessage>, StoreError> {
        self.before("app_message").await?;
        self.inner.app_message(id).await
    }
    async fn edit_app_message(
        &self,
        id: i64,
        text: Option<&str>,
        buttons: &[Button],
        at: Timestamp,
    ) -> Result<(), StoreError> {
        self.before("edit_app_message").await?;
        self.inner.edit_app_message(id, text, buttons, at).await
    }
    async fn set_app_reaction(
        &self,
        id: i64,
        emoji: &str,
        on: bool,
        at: Timestamp,
    ) -> Result<(), StoreError> {
        self.before("set_app_reaction").await?;
        self.inner.set_app_reaction(id, emoji, on, at).await
    }
    async fn app_messages_after(
        &self,
        channel: &str,
        after_seq: i64,
        limit: u32,
    ) -> Result<Vec<AppMessage>, StoreError> {
        self.before("app_messages_after").await?;
        self.inner
            .app_messages_after(channel, after_seq, limit)
            .await
    }
    async fn app_messages_recent(
        &self,
        channel: &str,
        limit: u32,
    ) -> Result<Vec<AppMessage>, StoreError> {
        self.before("app_messages_recent").await?;
        self.inner.app_messages_recent(channel, limit).await
    }
    async fn app_messages_before(
        &self,
        channel: &str,
        before_id: i64,
        limit: u32,
    ) -> Result<Vec<AppMessage>, StoreError> {
        self.before("app_messages_before").await?;
        self.inner
            .app_messages_before(channel, before_id, limit)
            .await
    }
    async fn app_max_seq(&self, channel: &str) -> Result<i64, StoreError> {
        self.before("app_max_seq").await?;
        self.inner.app_max_seq(channel).await
    }
}
