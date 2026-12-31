//! The passive-record, kv, model-call and attention hooks: one `impl` per trait, every
//! method runs its hook before delegating to the inner store. `asks_since` also hands
//! back the asks added with [`HookedStore::add_ask`](super::HookedStore::add_ask).

use super::HookedStore;
use async_trait::async_trait;
use jiff::{Timestamp, tz::TimeZone};
use letopis_core::attention::{Ask, NewAsk};
use letopis_core::chat::MessageRef;
use letopis_core::error::StoreError;
use letopis_core::ids::AskId;
use letopis_core::model::ModelCall;
use letopis_core::passive::{
    NewPassiveRecord, PassiveKind, PassiveQuery, PassiveRecord, PassiveStats, UpsertCounts,
};
use letopis_core::ports::{
    AttentionRepo, CallSpend, KvStore, ModelCallLog, ModelCallStats, PassiveRepo, UsageRow,
};
use serde_json::Value;

#[async_trait]
impl PassiveRepo for HookedStore {
    async fn upsert_passive(
        &self,
        client: &str,
        records: &[NewPassiveRecord],
        at: Timestamp,
    ) -> Result<UpsertCounts, StoreError> {
        self.before("upsert_passive").await?;
        self.inner.upsert_passive(client, records, at).await
    }
    async fn search_passive(&self, query: &PassiveQuery) -> Result<Vec<PassiveRecord>, StoreError> {
        self.before("search_passive").await?;
        self.inner.search_passive(query).await
    }
    async fn count_passive(
        &self,
        client: &str,
        kind: Option<PassiveKind>,
        location: Option<&str>,
    ) -> Result<u64, StoreError> {
        self.before("count_passive").await?;
        self.inner.count_passive(client, kind, location).await
    }
    async fn delete_passive(
        &self,
        client: &str,
        kind: Option<PassiveKind>,
        location: Option<&str>,
    ) -> Result<u64, StoreError> {
        self.before("delete_passive").await?;
        self.inner.delete_passive(client, kind, location).await
    }
    async fn delete_passive_keys(
        &self,
        client: &str,
        keys: &[(PassiveKind, String)],
    ) -> Result<u64, StoreError> {
        self.before("delete_passive_keys").await?;
        self.inner.delete_passive_keys(client, keys).await
    }
    async fn passive_stats(&self) -> Result<PassiveStats, StoreError> {
        self.before("passive_stats").await?;
        self.inner.passive_stats().await
    }
}

#[async_trait]
impl KvStore for HookedStore {
    async fn kv_get(&self, key: &str) -> Result<Option<Value>, StoreError> {
        self.before("kv_get").await?;
        self.inner.kv_get(key).await
    }
    async fn kv_get_many(&self, keys: &[String]) -> Result<Vec<(String, Value)>, StoreError> {
        self.before("kv_get_many").await?;
        self.inner.kv_get_many(keys).await
    }
    async fn kv_set(&self, key: &str, value: &Value) -> Result<(), StoreError> {
        self.before("kv_set").await?;
        self.inner.kv_set(key, value).await
    }
    async fn kv_delete(&self, key: &str) -> Result<(), StoreError> {
        self.before("kv_delete").await?;
        self.inner.kv_delete(key).await
    }
    async fn kv_keys(&self, prefix: &str) -> Result<Vec<String>, StoreError> {
        self.before("kv_keys").await?;
        self.inner.kv_keys(prefix).await
    }
}

#[async_trait]
impl ModelCallLog for HookedStore {
    async fn record(&self, call: &ModelCall) -> Result<(), StoreError> {
        self.before("record").await?;
        self.inner.record(call).await
    }
}

#[async_trait]
impl ModelCallStats for HookedStore {
    async fn call_spend(&self, since: Timestamp) -> Result<CallSpend, StoreError> {
        self.before("call_spend").await?;
        self.inner.call_spend(since).await
    }
    async fn usage(
        &self,
        since: Timestamp,
        until: Timestamp,
        tz: &TimeZone,
    ) -> Result<Vec<UsageRow>, StoreError> {
        self.before("usage").await?;
        self.inner.usage(since, until, tz).await
    }
}

#[async_trait]
impl AttentionRepo for HookedStore {
    async fn record_ask(&self, ask: NewAsk, at: Timestamp) -> Result<Ask, StoreError> {
        self.before("record_ask").await?;
        self.inner.record_ask(ask, at).await
    }
    async fn record_answer(
        &self,
        id: AskId,
        answer: &str,
        at: Timestamp,
    ) -> Result<(), StoreError> {
        self.before("record_answer").await?;
        self.inner.record_answer(id, answer, at).await
    }
    /// The inner store's asks, then every ask added with `add_ask` (a subject the store
    /// does not know: a seeded card the review reads back).
    async fn asks_since(&self, since: Timestamp) -> Result<Vec<Ask>, StoreError> {
        self.before("asks_since").await?;
        let mut asks = self.inner.asks_since(since).await?;
        asks.extend(self.extra_asks.lock().unwrap().clone());
        Ok(asks)
    }
    async fn asks_for_message(&self, message: &MessageRef) -> Result<Vec<Ask>, StoreError> {
        self.before("asks_for_message").await?;
        self.inner.asks_for_message(message).await
    }
}
