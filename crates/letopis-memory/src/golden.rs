//! Golden cases: the corrections saved as tests, in memory. Mirrors the
//! Postgres store: oldest first, invalid input refused, an unknown id is `NotFound`.

use async_trait::async_trait;
use jiff::Timestamp;
use letopis_core::error::StoreError;
use letopis_core::golden::{GoldenCase, NewGoldenCase};
use letopis_core::ids::GoldenCaseId;
use letopis_core::ports::GoldenRepo;

use super::MemoryStore;

#[async_trait]
impl GoldenRepo for MemoryStore {
    async fn add_golden(
        &self,
        case: NewGoldenCase,
        at: Timestamp,
    ) -> Result<GoldenCase, StoreError> {
        case.validate().map_err(StoreError::Invalid)?;
        let mut state = self.lock();
        // "Already saved" is keyed on the run: the unique key catches a second
        // press, concurrent or not (mirrors the Postgres `source_run UNIQUE`).
        if let Some(run) = case.source_run
            && state
                .golden
                .iter()
                .any(|saved| saved.source_run == Some(run))
        {
            return Err(StoreError::Conflict(format!(
                "a golden case for run {run} is already saved"
            )));
        }
        let saved = GoldenCase {
            id: GoldenCaseId::new(),
            kind: case.kind,
            capture_text: case.capture_text,
            conversation: case.conversation,
            items: case.items,
            expected: case.expected,
            answer_note: case.answer_note,
            sensitivity: case.sensitivity,
            source_run: case.source_run,
            created_at: at,
        };
        state.golden.push(saved.clone());
        Ok(saved)
    }

    async fn golden_cases(&self) -> Result<Vec<GoldenCase>, StoreError> {
        Ok(self.lock().golden.clone())
    }

    /// How many cases there are: the count [`golden_cases`](Self::golden_cases)
    /// would return, as a number.
    async fn golden_count(&self) -> Result<u32, StoreError> {
        Ok(self.lock().golden.len() as u32)
    }

    async fn remove_golden(&self, id: GoldenCaseId) -> Result<(), StoreError> {
        let mut state = self.lock();
        let before = state.golden.len();
        state.golden.retain(|case| case.id != id);
        if state.golden.len() == before {
            return Err(StoreError::NotFound(format!("golden case {id}")));
        }
        Ok(())
    }
}
