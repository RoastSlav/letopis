//! The change log port: the runs and changes every applied change set writes,
//! read back for receipts, undo lists, `/status` and the dreaming modules' scans.

use crate::change::{ChangeRecord, LeftoverEvidence, RunKind, RunSummary};
use crate::error::StoreError;
use crate::ids::{ItemId, RunId};
use crate::quality::CorrectionWeek;
use async_trait::async_trait;
use jiff::Timestamp;

/// Reading the change log.
#[async_trait]
pub trait ChangeLogRead: Send + Sync {
    /// The changes of one run, in order.
    async fn run_changes(&self, run: RunId) -> Result<Vec<ChangeRecord>, StoreError>;
    /// The changes of every run in `runs`: grouped in the order the runs were asked,
    /// inside a run as [`run_changes`](Self::run_changes). Unknown ids give nothing;
    /// an empty `runs` gives nothing without a query; a run asked twice comes back
    /// once, at its first position — the batched read where a caller scans whole runs
    /// (the wake gate, the grader's sample) at once.
    async fn runs_changes(&self, runs: &[RunId]) -> Result<Vec<ChangeRecord>, StoreError>;
    /// Recent runs, newest first, optionally of one kind.
    async fn recent_runs(
        &self,
        kind: Option<RunKind>,
        limit: u32,
    ) -> Result<Vec<RunSummary>, StoreError>;
    /// Every change to one item, oldest first.
    async fn item_history(&self, item: ItemId) -> Result<Vec<ChangeRecord>, StoreError>;
    /// The leftover evidence links: attached (item, capture) pairs whose every
    /// adding run is undone — the state an undo before left behind — each with
    /// the latest run that added it. Sorted by (item, capture).
    async fn leftover_evidence(&self) -> Result<Vec<LeftoverEvidence>, StoreError>;
    /// Every change row for any of `items` at or after `since`, oldest first — one
    /// batched read where the nightly page scan needs the change counts of a whole
    /// scope, not one [`ChangeLogRead::item_history`] per item. An empty `items`
    /// reads as no rows.
    async fn item_changes(
        &self,
        items: &[ItemId],
        since: Timestamp,
    ) -> Result<Vec<ChangeRecord>, StoreError>;
    /// Change rows for items that moved out of one of `projects` since `since`:
    /// the not-undone `Update` rows whose
    /// before-image names one of the projects **and whose item's current project
    /// differs from it** — only real moves, so ordinary edits on a child that is still
    /// in the project cannot fill the bounded read and cut a move off — newest first,
    /// at most `limit`. A child that moved out is no longer in any project's children
    /// list, so the dreaming modules read its move from here instead of scanning
    /// touched items' histories; the caller checks the patch actually set the project
    /// field and attributes the move to the old project.
    async fn moves_since(
        &self,
        projects: &[ItemId],
        since: Timestamp,
        limit: u32,
    ) -> Result<Vec<ChangeRecord>, StoreError>;
    /// Correction metrics: per (role, model, ISO week) of the items the
    /// attributed model runs created at or after `since`, how many the user edited
    /// within 7 days and how many were undone or removed. A week is the UTC Monday
    /// the items were created in. Runs without a role and model — every run before
    /// the metrics existed and the non-model runs — are not counted; an item whose creating run was
    /// undone, or that a later filing or user run removed, within 7 days counts as
    /// undone; an edit counts when a later `Filing` or `User` run updated the item
    /// while it was still `Extracted`, within 7 days of its creation, and the row is
    /// not itself undone or a review-card answer.
    async fn correction_metrics(&self, since: Timestamp)
    -> Result<Vec<CorrectionWeek>, StoreError>;
}
