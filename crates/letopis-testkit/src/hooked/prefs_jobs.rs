//! The preference, vocabulary, turn, search and job-queue hooks: one `impl` per trait,
//! every method runs its hook before delegating to the inner store.

use super::HookedStore;
use async_trait::async_trait;
use jiff::{SignedDuration, Timestamp};
use letopis_core::error::StoreError;
use letopis_core::ids::{CaptureId, ItemId, JobId, PreferenceId, TurnId};
use letopis_core::job::{Job, JobKind, JobsOverview, NewJob};
use letopis_core::ports::{
    JobQueue, PreferenceRepo, Search, SearchHit, SearchQuery, TurnRepo, VocabularyRepo,
};
use letopis_core::prefs::{Preference, VocabularyEntry};
use letopis_core::turn::Turn;

#[async_trait]
impl PreferenceRepo for HookedStore {
    async fn active_preferences(&self) -> Result<Vec<Preference>, StoreError> {
        self.before("active_preferences").await?;
        self.inner.active_preferences().await
    }
    async fn add_preference(
        &self,
        text: &str,
        source: Option<CaptureId>,
        at: Timestamp,
    ) -> Result<Preference, StoreError> {
        self.before("add_preference").await?;
        self.inner.add_preference(text, source, at).await
    }
    async fn deactivate_preference(&self, id: PreferenceId) -> Result<(), StoreError> {
        self.before("deactivate_preference").await?;
        self.inner.deactivate_preference(id).await
    }
}

#[async_trait]
impl VocabularyRepo for HookedStore {
    async fn vocabulary(&self) -> Result<Vec<VocabularyEntry>, StoreError> {
        self.before("vocabulary").await?;
        self.inner.vocabulary().await
    }
    async fn add_vocabulary(
        &self,
        entry: &VocabularyEntry,
        at: Timestamp,
    ) -> Result<(), StoreError> {
        self.before("add_vocabulary").await?;
        self.inner.add_vocabulary(entry, at).await
    }
    async fn remove_vocabulary(&self, heard: &str) -> Result<bool, StoreError> {
        self.before("remove_vocabulary").await?;
        self.inner.remove_vocabulary(heard).await
    }
}

#[async_trait]
impl TurnRepo for HookedStore {
    async fn add_turn(&self, turn: &Turn) -> Result<(), StoreError> {
        self.before("add_turn").await?;
        self.inner.add_turn(turn).await
    }
    async fn add_turn_once(&self, turn: &Turn) -> Result<bool, StoreError> {
        self.before("add_turn_once").await?;
        self.inner.add_turn_once(turn).await
    }
    async fn recent_turns(
        &self,
        channel: &str,
        since: Timestamp,
        limit: u32,
    ) -> Result<Vec<Turn>, StoreError> {
        self.before("recent_turns").await?;
        self.inner.recent_turns(channel, since, limit).await
    }
    async fn recent_turns_excluding(
        &self,
        exclude_prefixes: &[&str],
        exclude_exact: &[&str],
        since: Timestamp,
        limit: u32,
    ) -> Result<Vec<Turn>, StoreError> {
        self.before("recent_turns_excluding").await?;
        self.inner
            .recent_turns_excluding(exclude_prefixes, exclude_exact, since, limit)
            .await
    }
    async fn turns_before(
        &self,
        channel: &str,
        before: Timestamp,
        limit: u32,
    ) -> Result<Vec<Turn>, StoreError> {
        self.before("turns_before").await?;
        self.inner.turns_before(channel, before, limit).await
    }
    async fn turns_after(
        &self,
        channel: &str,
        after: Timestamp,
        limit: u32,
    ) -> Result<Vec<Turn>, StoreError> {
        self.before("turns_after").await?;
        self.inner.turns_after(channel, after, limit).await
    }
    async fn raise_turn_sensitivity(&self, capture: CaptureId) -> Result<u64, StoreError> {
        self.before("raise_turn_sensitivity").await?;
        self.inner.raise_turn_sensitivity(capture).await
    }
    async fn raise_turns_sensitivity(&self, ids: &[TurnId]) -> Result<u64, StoreError> {
        self.before("raise_turns_sensitivity").await?;
        self.inner.raise_turns_sensitivity(ids).await
    }
}

#[async_trait]
impl Search for HookedStore {
    async fn search_items(&self, query: &SearchQuery) -> Result<Vec<SearchHit>, StoreError> {
        self.before("search_items").await?;
        self.inner.search_items(query).await
    }
    async fn similar_items(
        &self,
        embedding: &[f32],
        min_similarity: f32,
        limit: u32,
    ) -> Result<Vec<(ItemId, f32)>, StoreError> {
        self.before("similar_items").await?;
        self.inner
            .similar_items(embedding, min_similarity, limit)
            .await
    }
    async fn set_embedding(
        &self,
        item: ItemId,
        model: &str,
        text: &str,
        vector: &[f32],
    ) -> Result<(), StoreError> {
        self.before("set_embedding").await?;
        self.inner.set_embedding(item, model, text, vector).await
    }
    async fn needs_embedding(
        &self,
        model: &str,
        limit: u32,
    ) -> Result<Vec<(ItemId, String)>, StoreError> {
        self.before("needs_embedding").await?;
        self.inner.needs_embedding(model, limit).await
    }
}

#[async_trait]
impl JobQueue for HookedStore {
    async fn enqueue(&self, job: NewJob) -> Result<Option<JobId>, StoreError> {
        self.before("enqueue").await?;
        self.inner.enqueue(job).await
    }
    async fn claim(
        &self,
        kinds: &[JobKind],
        now: Timestamp,
        lease: SignedDuration,
    ) -> Result<Option<Job>, StoreError> {
        self.before("claim").await?;
        self.inner.claim(kinds, now, lease).await
    }
    async fn complete(&self, id: JobId, at: Timestamp) -> Result<(), StoreError> {
        self.before("complete").await?;
        self.inner.complete(id, at).await
    }
    async fn fail(
        &self,
        id: JobId,
        error: &str,
        at: Timestamp,
        retry_at: Option<Timestamp>,
    ) -> Result<(), StoreError> {
        self.before("fail").await?;
        self.inner.fail(id, error, at, retry_at).await
    }
    async fn reschedule(&self, id: JobId, at: Timestamp) -> Result<(), StoreError> {
        self.before("reschedule").await?;
        self.inner.reschedule(id, at).await
    }
    async fn seen(&self, unique_key: &str) -> Result<bool, StoreError> {
        self.before("seen").await?;
        self.inner.seen(unique_key).await
    }
    async fn queued(&self, kinds: &[JobKind], now: Timestamp) -> Result<u32, StoreError> {
        self.before("queued").await?;
        self.inner.queued(kinds, now).await
    }
    async fn queued_since(&self, kinds: &[JobKind], since: Timestamp) -> Result<u32, StoreError> {
        self.before("queued_since").await?;
        self.inner.queued_since(kinds, since).await
    }
    async fn active(&self, kinds: &[JobKind]) -> Result<u32, StoreError> {
        self.before("active").await?;
        self.inner.active(kinds).await
    }
    async fn earliest_run_at_after(&self, now: Timestamp) -> Result<Option<Timestamp>, StoreError> {
        self.before("earliest_run_at_after").await?;
        self.inner.earliest_run_at_after(now).await
    }
    async fn due_counts(&self, now: Timestamp) -> Result<Vec<(JobKind, u32)>, StoreError> {
        self.before("due_counts").await?;
        self.inner.due_counts(now).await
    }
    async fn overview(
        &self,
        now: Timestamp,
        since: Timestamp,
        failed_limit: u32,
    ) -> Result<JobsOverview, StoreError> {
        self.before("overview").await?;
        self.inner.overview(now, since, failed_limit).await
    }
}
