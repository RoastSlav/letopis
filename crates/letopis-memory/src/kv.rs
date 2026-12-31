//! The small `kv` state, in memory.

use async_trait::async_trait;
use letopis_core::error::StoreError;
use letopis_core::ports::KvStore;

use super::MemoryStore;

#[async_trait]
impl KvStore for MemoryStore {
    async fn kv_get(&self, key: &str) -> Result<Option<serde_json::Value>, StoreError> {
        Ok(self.lock().kv.get(key).cloned())
    }

    /// The values of the `keys` that exist, in any order; each existing key comes
    /// back once even when asked twice — one pass over the asked keys.
    async fn kv_get_many(
        &self,
        keys: &[String],
    ) -> Result<Vec<(String, serde_json::Value)>, StoreError> {
        let state = self.lock();
        let mut seen: std::collections::HashSet<&str> = std::collections::HashSet::new();
        let mut out = Vec::new();
        for key in keys {
            if seen.insert(key.as_str())
                && let Some(value) = state.kv.get(key)
            {
                out.push((key.clone(), value.clone()));
            }
        }
        Ok(out)
    }

    async fn kv_set(&self, key: &str, value: &serde_json::Value) -> Result<(), StoreError> {
        self.lock().kv.insert(key.to_string(), value.clone());
        Ok(())
    }

    async fn kv_delete(&self, key: &str) -> Result<(), StoreError> {
        self.lock().kv.remove(key);
        Ok(())
    }

    async fn kv_keys(&self, prefix: &str) -> Result<Vec<String>, StoreError> {
        Ok(self
            .lock()
            .kv
            .keys()
            .filter(|key| key.starts_with(prefix))
            .cloned()
            .collect())
    }
}
