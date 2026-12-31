//! Sealed secrets, in memory.

use async_trait::async_trait;
use letopis_core::error::StoreError;
use letopis_core::ports::SecretRepo;
use letopis_core::settings::SealedSecret;

use super::MemoryStore;

#[async_trait]
impl SecretRepo for MemoryStore {
    async fn put_secret(&self, secret: &SealedSecret) -> Result<(), StoreError> {
        SealedSecret::valid_name(&secret.name)?;
        let mut state = self.lock();
        let mut stored = secret.clone();
        if let Some(old) = state.secrets.get(&secret.name) {
            stored.created_at = old.created_at;
        }
        state.secrets.insert(secret.name.clone(), stored);
        Ok(())
    }

    async fn secret(&self, name: &str) -> Result<Option<SealedSecret>, StoreError> {
        Ok(self.lock().secrets.get(name).cloned())
    }

    async fn secrets(&self) -> Result<Vec<SealedSecret>, StoreError> {
        Ok(self.lock().secrets.values().cloned().collect())
    }

    async fn delete_secret(&self, name: &str) -> Result<bool, StoreError> {
        Ok(self.lock().secrets.remove(name).is_some())
    }
}
