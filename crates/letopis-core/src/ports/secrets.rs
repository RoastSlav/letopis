//! The sealed-secrets port.

use crate::error::StoreError;
use crate::settings::SealedSecret;
use async_trait::async_trait;

/// Secrets, stored already encrypted (encryption is the hub's job; the store never sees a
/// plaintext secret).
///
/// Secrets have no history: an old ciphertext is never kept, so rotating a secret drops the
/// previous one. This is the one documented exception to the rule that every change is
/// logged and undoable; keeping old ciphertexts would defeat the rotation.
#[async_trait]
pub trait SecretRepo: Send + Sync {
    /// Inserts or replaces a secret by name. On replace `created_at` is kept and the rest is
    /// taken from `secret`. A name that fails [`SealedSecret::valid_name`] is
    /// [`StoreError::Invalid`].
    async fn put_secret(&self, secret: &SealedSecret) -> Result<(), StoreError>;
    /// One secret.
    async fn secret(&self, name: &str) -> Result<Option<SealedSecret>, StoreError>;
    /// Every secret, sorted by name.
    async fn secrets(&self) -> Result<Vec<SealedSecret>, StoreError>;
    /// Deletes a secret; false when there was none.
    async fn delete_secret(&self, name: &str) -> Result<bool, StoreError>;
}
