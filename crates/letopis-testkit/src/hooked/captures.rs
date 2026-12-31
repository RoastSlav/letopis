//! The capture, item-read, knowledge-write and change-log hooks: one `impl` per trait,
//! every method runs its hook before delegating to the inner store.

use super::HookedStore;
use async_trait::async_trait;
use jiff::Timestamp;
use letopis_core::capture::{Capture, CaptureStatus, Enrichment, ImageNote, NewCapture};
use letopis_core::change::{
    AppliedRun, ChangeRecord, ChangeSet, LeftoverEvidence, RunKind, RunSummary, UndoTarget,
};
use letopis_core::collection::Collection;
use letopis_core::error::StoreError;
use letopis_core::ids::{CaptureId, ItemId, RunId};
use letopis_core::item::{Item, Topic};
use letopis_core::ports::{
    CaptureJob, CaptureRepo, ChangeLogRead, ItemQuery, ItemRead, KnowledgeWrite, LinkInfo,
};
use letopis_core::quality::CorrectionWeek;

#[async_trait]
impl CaptureRepo for HookedStore {
    async fn save_capture(&self, c: NewCapture, at: Timestamp) -> Result<Capture, StoreError> {
        self.before("save_capture").await?;
        self.inner.save_capture(c, at).await
    }
    async fn save_capture_queued(
        &self,
        c: NewCapture,
        at: Timestamp,
        job: CaptureJob,
    ) -> Result<Capture, StoreError> {
        self.before("save_capture_queued").await?;
        self.inner.save_capture_queued(c, at, job).await
    }
    async fn capture(&self, id: CaptureId) -> Result<Option<Capture>, StoreError> {
        self.before("capture").await?;
        self.inner.capture(id).await
    }
    async fn set_enrichment(&self, id: CaptureId, e: &Enrichment) -> Result<(), StoreError> {
        self.before("set_enrichment").await?;
        self.inner.set_enrichment(id, e).await
    }
    async fn add_image_note(&self, id: CaptureId, note: &ImageNote) -> Result<(), StoreError> {
        self.before("add_image_note").await?;
        self.inner.add_image_note(id, note).await
    }
    async fn set_capture_status(
        &self,
        id: CaptureId,
        status: CaptureStatus,
        error: Option<String>,
        at: Timestamp,
    ) -> Result<(), StoreError> {
        self.before("set_capture_status").await?;
        self.inner.set_capture_status(id, status, error, at).await
    }
    async fn raise_capture_sensitivity(&self, id: CaptureId) -> Result<bool, StoreError> {
        self.before("raise_capture_sensitivity").await?;
        self.inner.raise_capture_sensitivity(id).await
    }
    async fn recent_captures(
        &self,
        since: Timestamp,
        limit: u32,
    ) -> Result<Vec<Capture>, StoreError> {
        self.before("recent_captures").await?;
        self.inner.recent_captures(since, limit).await
    }
    async fn imported_captures(
        &self,
        prefix: &str,
    ) -> Result<Vec<(CaptureId, String)>, StoreError> {
        self.before("imported_captures").await?;
        self.inner.imported_captures(prefix).await
    }
    async fn captures_saved_since(
        &self,
        since: Timestamp,
        limit: u32,
    ) -> Result<Vec<Capture>, StoreError> {
        self.before("captures_saved_since").await?;
        self.inner.captures_saved_since(since, limit).await
    }
    async fn unprocessed_captures(&self, limit: u32) -> Result<Vec<Capture>, StoreError> {
        self.before("unprocessed_captures").await?;
        self.inner.unprocessed_captures(limit).await
    }
    async fn count_unprocessed_captures(&self) -> Result<u32, StoreError> {
        self.before("count_unprocessed_captures").await?;
        self.inner.count_unprocessed_captures().await
    }
    async fn count_captures_since(&self, since: Timestamp) -> Result<u32, StoreError> {
        self.before("count_captures_since").await?;
        self.inner.count_captures_since(since).await
    }
}

#[async_trait]
impl ItemRead for HookedStore {
    async fn item(&self, id: ItemId) -> Result<Option<Item>, StoreError> {
        self.before("item").await?;
        self.inner.item(id).await
    }
    async fn items_by_id(&self, ids: &[ItemId]) -> Result<Vec<Item>, StoreError> {
        self.before("items_by_id").await?;
        self.inner.items_by_id(ids).await
    }
    async fn list_items(&self, query: &ItemQuery) -> Result<Vec<Item>, StoreError> {
        self.before("list_items").await?;
        self.queries.lock().unwrap().push(query.clone());
        self.inner.list_items(query).await
    }
    async fn bodies_containing(&self, needle: &str) -> Result<Vec<String>, StoreError> {
        self.before("bodies_containing").await?;
        self.inner.bodies_containing(needle).await
    }
    async fn count_live_items(&self) -> Result<u32, StoreError> {
        self.before("count_live_items").await?;
        self.inner.count_live_items().await
    }
    async fn topics(&self) -> Result<Vec<(Topic, u32)>, StoreError> {
        self.before("topics").await?;
        self.inner.topics().await
    }
    async fn topics_visible(
        &self,
        include_sensitive: bool,
    ) -> Result<Vec<(Topic, u32)>, StoreError> {
        self.before("topics_visible").await?;
        self.inner.topics_visible(include_sensitive).await
    }
    async fn waiting_on_values(&self, limit: u32) -> Result<Vec<(String, u32)>, StoreError> {
        self.before("waiting_on_values").await?;
        self.inner.waiting_on_values(limit).await
    }
    async fn links(&self, item: ItemId) -> Result<Vec<LinkInfo>, StoreError> {
        self.before("links").await?;
        self.inner.links(item).await
    }
    async fn links_of(&self, items: &[ItemId]) -> Result<Vec<LinkInfo>, StoreError> {
        self.before("links_of").await?;
        self.inner.links_of(items).await
    }
    async fn collections(&self) -> Result<Vec<(Collection, u32)>, StoreError> {
        self.before("collections").await?;
        self.inner.collections().await
    }
    async fn collection_items(
        &self,
        id: letopis_core::ids::CollectionId,
    ) -> Result<Vec<ItemId>, StoreError> {
        self.before("collection_items").await?;
        self.inner.collection_items(id).await
    }
    async fn collections_of(&self, id: ItemId) -> Result<Vec<Collection>, StoreError> {
        self.before("collections_of").await?;
        self.inner.collections_of(id).await
    }
}

#[async_trait]
impl KnowledgeWrite for HookedStore {
    async fn apply(&self, set: ChangeSet, at: Timestamp) -> Result<AppliedRun, StoreError> {
        self.before("apply").await?;
        self.inner.apply(set, at).await
    }
    async fn apply_if_unchanged(
        &self,
        set: ChangeSet,
        pages: &[(letopis_core::ids::PageId, u32)],
        at: Timestamp,
    ) -> Result<AppliedRun, StoreError> {
        self.before("apply_if_unchanged").await?;
        self.inner.apply_if_unchanged(set, pages, at).await
    }
    async fn undo(
        &self,
        target: UndoTarget,
        at: Timestamp,
    ) -> Result<Vec<ChangeRecord>, StoreError> {
        self.before("undo").await?;
        self.inner.undo(target, at).await
    }
}

#[async_trait]
impl ChangeLogRead for HookedStore {
    async fn run_changes(&self, run: RunId) -> Result<Vec<ChangeRecord>, StoreError> {
        self.before("run_changes").await?;
        self.inner.run_changes(run).await
    }
    async fn runs_changes(&self, runs: &[RunId]) -> Result<Vec<ChangeRecord>, StoreError> {
        self.before("runs_changes").await?;
        self.inner.runs_changes(runs).await
    }
    async fn recent_runs(
        &self,
        kind: Option<RunKind>,
        limit: u32,
    ) -> Result<Vec<RunSummary>, StoreError> {
        self.before("recent_runs").await?;
        self.inner.recent_runs(kind, limit).await
    }
    async fn item_history(&self, item: ItemId) -> Result<Vec<ChangeRecord>, StoreError> {
        self.before("item_history").await?;
        self.inner.item_history(item).await
    }
    async fn leftover_evidence(&self) -> Result<Vec<LeftoverEvidence>, StoreError> {
        self.before("leftover_evidence").await?;
        self.inner.leftover_evidence().await
    }
    async fn item_changes(
        &self,
        ids: &[ItemId],
        at: Timestamp,
    ) -> Result<Vec<ChangeRecord>, StoreError> {
        self.before("item_changes").await?;
        self.inner.item_changes(ids, at).await
    }
    async fn moves_since(
        &self,
        projects: &[ItemId],
        since: Timestamp,
        limit: u32,
    ) -> Result<Vec<ChangeRecord>, StoreError> {
        self.before("moves_since").await?;
        self.inner.moves_since(projects, since, limit).await
    }
    async fn correction_metrics(
        &self,
        since: Timestamp,
    ) -> Result<Vec<CorrectionWeek>, StoreError> {
        self.before("correction_metrics").await?;
        self.inner.correction_metrics(since).await
    }
}
