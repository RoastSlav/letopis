//! The review, mention, proposal, golden-case and page hooks: one `impl` per trait,
//! every method runs its hook before delegating to the inner store.

use super::HookedStore;
use async_trait::async_trait;
use jiff::Timestamp;
use letopis_core::error::StoreError;
use letopis_core::golden::{GoldenCase, NewGoldenCase};
use letopis_core::ids::{CaptureId, GoldenCaseId, ItemId, PageId, ProposalId};
use letopis_core::pages::{KnowledgePage, PageScope};
use letopis_core::ports::{
    GoldenRepo, MentionRepo, MentionStat, PageRead, ProposalRepo, ReviewRepo,
};
use letopis_core::proposal::{
    AcceptOutcome, NewProposal, Proposal, ProposalKind, ProposalRate, ProposalState,
};
use letopis_core::review::ReviewState;

#[async_trait]
impl ReviewRepo for HookedStore {
    async fn review_states(&self, items: &[ItemId]) -> Result<Vec<ReviewState>, StoreError> {
        self.before("review_states").await?;
        self.inner.review_states(items).await
    }
    async fn mark_shown(&self, items: &[ItemId], at: Timestamp) -> Result<(), StoreError> {
        self.before("mark_shown").await?;
        self.inner.mark_shown(items, at).await
    }
    async fn mark_skipped(&self, item: ItemId, at: Timestamp) -> Result<u32, StoreError> {
        self.before("mark_skipped").await?;
        self.inner.mark_skipped(item, at).await
    }
    async fn reset_skips(&self, item: ItemId, at: Timestamp) -> Result<(), StoreError> {
        self.before("reset_skips").await?;
        self.inner.reset_skips(item, at).await
    }
    async fn snooze(
        &self,
        item: ItemId,
        until: Timestamp,
        at: Timestamp,
    ) -> Result<(), StoreError> {
        self.before("snooze").await?;
        self.inner.snooze(item, until, at).await
    }
    async fn set_background(
        &self,
        item: ItemId,
        on: bool,
        at: Timestamp,
    ) -> Result<(), StoreError> {
        self.before("set_background").await?;
        self.inner.set_background(item, on, at).await
    }
    async fn mark_nudged(&self, item: ItemId, at: Timestamp) -> Result<(), StoreError> {
        self.before("mark_nudged").await?;
        self.inner.mark_nudged(item, at).await
    }
}

#[async_trait]
impl MentionRepo for HookedStore {
    async fn add_mention(
        &self,
        item: ItemId,
        capture: Option<CaptureId>,
        at: Timestamp,
    ) -> Result<(), StoreError> {
        self.before("add_mention").await?;
        self.inner.add_mention(item, capture, at).await
    }
    async fn mention_stats(&self, ids: &[ItemId]) -> Result<Vec<MentionStat>, StoreError> {
        self.before("mention_stats").await?;
        self.inner.mention_stats(ids).await
    }
}

#[async_trait]
impl ProposalRepo for HookedStore {
    async fn add_proposal(
        &self,
        proposal: NewProposal,
        at: Timestamp,
    ) -> Result<Proposal, StoreError> {
        self.before("add_proposal").await?;
        self.inner.add_proposal(proposal, at).await
    }
    async fn open_proposals(&self, limit: u32, at: Timestamp) -> Result<Vec<Proposal>, StoreError> {
        self.before("open_proposals").await?;
        self.inner.open_proposals(limit, at).await
    }
    async fn undecided_proposals(&self, kind: ProposalKind) -> Result<Vec<Proposal>, StoreError> {
        self.before("undecided_proposals").await?;
        self.inner.undecided_proposals(kind).await
    }
    async fn proposals_about(
        &self,
        kind: ProposalKind,
        state: ProposalState,
        scopes: &[PageScope],
        items: &[ItemId],
    ) -> Result<Vec<Proposal>, StoreError> {
        self.before("proposals_about").await?;
        self.inner.proposals_about(kind, state, scopes, items).await
    }
    async fn get_proposal(&self, id: ProposalId) -> Result<Option<Proposal>, StoreError> {
        self.before("get_proposal").await?;
        self.inner.get_proposal(id).await
    }
    async fn decide_proposal(
        &self,
        id: ProposalId,
        state: ProposalState,
        at: Timestamp,
    ) -> Result<Proposal, StoreError> {
        self.before("decide_proposal").await?;
        self.inner.decide_proposal(id, state, at).await
    }
    async fn accept_proposal(
        &self,
        id: ProposalId,
        set: letopis_core::change::ChangeSet,
        at: Timestamp,
        now: Timestamp,
    ) -> Result<AcceptOutcome, StoreError> {
        self.before("accept_proposal").await?;
        self.inner.accept_proposal(id, set, at, now).await
    }
    async fn proposal_rates(&self) -> Result<Vec<ProposalRate>, StoreError> {
        self.before("proposal_rates").await?;
        self.inner.proposal_rates().await
    }
}

#[async_trait]
impl GoldenRepo for HookedStore {
    async fn add_golden(
        &self,
        case: NewGoldenCase,
        at: Timestamp,
    ) -> Result<GoldenCase, StoreError> {
        self.before("add_golden").await?;
        self.inner.add_golden(case, at).await
    }
    async fn golden_cases(&self) -> Result<Vec<GoldenCase>, StoreError> {
        self.before("golden_cases").await?;
        self.inner.golden_cases().await
    }
    async fn golden_count(&self) -> Result<u32, StoreError> {
        self.before("golden_count").await?;
        self.inner.golden_count().await
    }
    async fn remove_golden(&self, id: GoldenCaseId) -> Result<(), StoreError> {
        self.before("remove_golden").await?;
        self.inner.remove_golden(id).await
    }
}

#[async_trait]
impl PageRead for HookedStore {
    async fn page(&self, id: PageId) -> Result<Option<KnowledgePage>, StoreError> {
        self.before("page").await?;
        self.inner.page(id).await
    }
    async fn page_by_scope(&self, scope: &PageScope) -> Result<Option<KnowledgePage>, StoreError> {
        self.before("page_by_scope").await?;
        self.inner.page_by_scope(scope).await
    }
    async fn list_pages(&self, include_archived: bool) -> Result<Vec<KnowledgePage>, StoreError> {
        self.before("list_pages").await?;
        self.inner.list_pages(include_archived).await
    }
}
