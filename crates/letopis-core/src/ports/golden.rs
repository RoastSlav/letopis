//! The golden-set port: corrections saved as tests.

use crate::error::StoreError;
use crate::golden::{GoldenCase, NewGoldenCase};
use crate::ids::GoldenCaseId;
use async_trait::async_trait;
use jiff::Timestamp;

/// Golden cases: the corrections the user saved with "Add to tests", plus
/// the seed fixtures. Personal data like the captures they came from: never sent
/// anywhere, and a `Sensitive` capture makes a `Sensitive` case.
#[async_trait]
pub trait GoldenRepo: Send + Sync {
    /// Adds a case, created at `at`. Invalid input is [`StoreError::Invalid`].
    async fn add_golden(
        &self,
        case: NewGoldenCase,
        at: Timestamp,
    ) -> Result<GoldenCase, StoreError>;
    /// Every case, oldest first — the order and numbering `/tests` shows.
    async fn golden_cases(&self) -> Result<Vec<GoldenCase>, StoreError>;
    /// How many cases there are: the count [`golden_cases`](Self::golden_cases)
    /// would return, as a number — the startup check's gate, without reading the cases.
    async fn golden_count(&self) -> Result<u32, StoreError>;
    /// Removes one case; an unknown id is [`StoreError::NotFound`].
    async fn remove_golden(&self, id: GoldenCaseId) -> Result<(), StoreError>;
}
