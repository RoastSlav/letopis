//! Proposals: the dreaming findings the user decides. Bookkeeping, not
//! knowledge; the same rules as the Postgres store, checked by hand (the table has no
//! foreign key on the evidence, so nothing else to mirror).

use async_trait::async_trait;
use jiff::Timestamp;
use letopis_core::change::{ChangeOp, ChangeSet};
use letopis_core::error::StoreError;
use letopis_core::ids::{ItemId, ProposalId};
use letopis_core::pages::PageScope;
use letopis_core::ports::ProposalRepo;
use letopis_core::proposal::{
    AcceptOutcome, DEFERRED_AGAIN, NewProposal, Proposal, ProposalKind, ProposalRate,
    ProposalState, basis_is_stale, build_basis, evidence_key,
};

use super::{MemoryStore, State};

/// The states a duplicate blocks on: open, deferred and
/// rejected. An accepted proposal does not block — its change is already applied.
/// A rejected `project_summary` does not block either — a summary's
/// evidence is ids only, so a later real change to the same child must be able to
/// propose again (the watermark prevents a re-ask without one). The other kinds keep
/// the rule, and the Postgres dedupe index (migration 0007) mirrors this.
fn blocks_duplicate(kind: ProposalKind, state: ProposalState) -> bool {
    match state {
        ProposalState::Open | ProposalState::Deferred => true,
        ProposalState::Rejected => kind != ProposalKind::ProjectSummary,
        ProposalState::Accepted | ProposalState::Stale => false,
    }
}

/// Whether a change set holds a `CreatePage` for exactly `scope` — the equality
/// [`proposals_about`](ProposalRepo::proposals_about) uses, the same as a `scope_key`
/// comparison, never the scope's text.
fn change_has_scope(change: &ChangeSet, scope: &PageScope) -> bool {
    change
        .ops
        .iter()
        .any(|op| matches!(op, ChangeOp::CreatePage { scope: held, .. } if held == scope))
}

#[async_trait]
impl ProposalRepo for MemoryStore {
    /// Adds a proposal in state `Open`; a live proposal with the same kind and the same
    /// evidence set is a [`StoreError::Conflict`] — except a rejected `project_summary`,
    /// which never blocks (migration 0007).
    async fn add_proposal(
        &self,
        proposal: NewProposal,
        at: Timestamp,
    ) -> Result<Proposal, StoreError> {
        proposal.validate()?;
        let key = evidence_key(&proposal.evidence);
        let mut state = self.lock();
        let clash = state.proposals.iter().any(|existing| {
            existing.kind == proposal.kind
                && evidence_key(&existing.evidence) == key
                && blocks_duplicate(existing.kind, existing.state)
        });
        if clash {
            return Err(StoreError::Conflict(format!(
                "a {} proposal with the same evidence is already live",
                proposal.kind.as_str()
            )));
        }
        let saved = Proposal {
            id: ProposalId::new(),
            kind: proposal.kind,
            summary: proposal.summary,
            evidence: proposal.evidence,
            change: proposal.change.clone(),
            // The stale-check basis: the current values of exactly
            // the fields the change set will change.
            basis: build_basis(&proposal.change.ops, &state.items),
            sensitivity: proposal.sensitivity,
            state: ProposalState::Open,
            created_at: at,
            decided_at: None,
            source_run: proposal.source_run,
        };
        state.proposals.push(saved.clone());
        Ok(saved)
    }

    /// The proposals to offer at `now`: every `Open` one, plus the `Deferred` ones whose
    /// deferral is at least [`DEFERRED_AGAIN`] old, oldest first.
    async fn open_proposals(
        &self,
        limit: u32,
        now: Timestamp,
    ) -> Result<Vec<Proposal>, StoreError> {
        let reoffer = now - DEFERRED_AGAIN;
        let mut out: Vec<Proposal> = self
            .lock()
            .proposals
            .iter()
            .filter(|p| match p.state {
                ProposalState::Open => true,
                ProposalState::Deferred => p.decided_at.is_some_and(|at| at <= reoffer),
                _ => false,
            })
            .cloned()
            .collect();
        out.sort_by_key(|p| p.created_at);
        out.truncate(limit as usize);
        Ok(out)
    }

    /// The undecided proposals of one kind: every `Open` and every
    /// `Deferred` one, whether its re-offer wait is due or not, oldest first.
    async fn undecided_proposals(&self, kind: ProposalKind) -> Result<Vec<Proposal>, StoreError> {
        let mut out: Vec<Proposal> = self
            .lock()
            .proposals
            .iter()
            .filter(|p| {
                p.kind == kind && matches!(p.state, ProposalState::Open | ProposalState::Deferred)
            })
            .cloned()
            .collect();
        out.sort_by_key(|p| p.created_at);
        Ok(out)
    }

    /// The proposals of one kind and state that are about the given scopes or items:
    /// a `CreatePage` op with one asked scope (JSON equality, the same as `scope_key`),
    /// or evidence holding one asked id. Oldest first; both inputs empty asks nothing.
    async fn proposals_about(
        &self,
        kind: ProposalKind,
        state: ProposalState,
        scopes: &[PageScope],
        items: &[ItemId],
    ) -> Result<Vec<Proposal>, StoreError> {
        if scopes.is_empty() && items.is_empty() {
            return Ok(Vec::new());
        }
        let mut out: Vec<Proposal> = self
            .lock()
            .proposals
            .iter()
            .filter(|p| {
                p.kind == kind
                    && p.state == state
                    && (scopes
                        .iter()
                        .any(|scope| change_has_scope(&p.change, scope))
                        || items.iter().any(|item| p.evidence.contains(item)))
            })
            .cloned()
            .collect();
        out.sort_by_key(|p| p.created_at);
        Ok(out)
    }

    /// One proposal, `None` when the id is unknown.
    async fn get_proposal(&self, id: ProposalId) -> Result<Option<Proposal>, StoreError> {
        Ok(self.lock().proposals.iter().find(|p| p.id == id).cloned())
    }

    /// Decides a decidable proposal (`Open`, or `Deferred` past its 7-day wait — fix
    /// 1); a `Deferred` one goes `Stale` whatever its wait — the nightly scan must be
    /// able to close an old card. A proposal that is no longer decidable is a
    /// [`StoreError::Conflict`], an unknown id a [`StoreError::NotFound`].
    async fn decide_proposal(
        &self,
        id: ProposalId,
        state: ProposalState,
        at: Timestamp,
    ) -> Result<Proposal, StoreError> {
        let mut store = self.lock();
        let Some(p) = store.proposals.iter_mut().find(|p| p.id == id) else {
            return Err(StoreError::NotFound(format!("proposal {id}")));
        };
        // A deferred one goes stale whatever its wait; every other target state
        // keeps the 7-day rule.
        let deferred_to_stale = p.state == ProposalState::Deferred && state == ProposalState::Stale;
        if !p.is_decidable_at(at) && !deferred_to_stale {
            return Err(StoreError::Conflict(format!(
                "proposal {id} is already decided"
            )));
        }
        p.state = state;
        p.decided_at = Some(at);
        Ok(p.clone())
    }

    /// Accepts a proposal under one lock: the decidable check, the
    /// stale check, the decision and the apply all happen together, on a clone that
    /// only reaches the store when everything succeeded — a failed apply leaves the
    /// proposal decidable, and a second press cannot double-apply. A proposal that is
    /// no longer decidable is [`AcceptOutcome::NotDecidable`], not a
    /// [`StoreError::Conflict`]: a Conflict from the apply itself
    /// stays an error.
    async fn accept_proposal(
        &self,
        id: ProposalId,
        set: ChangeSet,
        at: Timestamp,
        now: Timestamp,
    ) -> Result<AcceptOutcome, StoreError> {
        set.validate()?;
        let mut guard = self.lock();
        let Some(proposal) = guard.proposals.iter().find(|p| p.id == id) else {
            return Err(StoreError::NotFound(format!("proposal {id}")));
        };
        if !proposal.is_decidable_at(now) {
            // A dedicated outcome, not a Conflict — a Conflict from
            // the apply itself must stay distinguishable (and must stay an error).
            return Ok(AcceptOutcome::NotDecidable);
        }
        // The stale check happens under the same lock as the decision and the apply,
        // so nothing can move the items in between. The rule is the basis: an
        // evidence item removed, or a target removed or one of its
        // recorded fields differing.
        if out_of_date(&guard, proposal) {
            let mut state = guard.clone();
            // The proposal was found in `guard` above and `state` is its clone, so
            // it is there too; the `let … else` keeps the no-panic rule.
            let Some(p) = state.proposals.iter_mut().find(|p| p.id == id) else {
                return Err(StoreError::NotFound(format!("proposal {id}")));
            };
            p.state = ProposalState::Stale;
            p.decided_at = Some(now);
            *guard = state;
            return Ok(AcceptOutcome::Stale);
        }
        // Decide and apply on a clone; only commit on success.
        let mut state = guard.clone();
        let Some(p) = state.proposals.iter_mut().find(|p| p.id == id) else {
            return Err(StoreError::NotFound(format!("proposal {id}")));
        };
        p.state = ProposalState::Accepted;
        p.decided_at = Some(at);
        if set.ops.is_empty() {
            // Note-only: decided, nothing to apply, no run written.
            *guard = state;
            return Ok(AcceptOutcome::Noted);
        }
        match super::knowledge::apply_set(&mut state, set, at) {
            Ok(applied) => {
                *guard = state;
                Ok(AcceptOutcome::Applied(applied))
            }
            Err(e) => Err(e),
        }
    }

    /// Accept/reject counts per proposal kind (`/quality`), ordered by kind
    /// name — the same order the Postgres query returns.
    async fn proposal_rates(&self) -> Result<Vec<ProposalRate>, StoreError> {
        let state = self.lock();
        let mut rates: Vec<ProposalRate> = Vec::new();
        for kind in [
            ProposalKind::Contradiction,
            ProposalKind::Link,
            ProposalKind::ProjectSummary,
            ProposalKind::SamePerson,
            ProposalKind::Stale,
        ] {
            let mut rate = ProposalRate {
                kind,
                accepted: 0,
                rejected: 0,
                undecided: 0,
            };
            for proposal in state.proposals.iter().filter(|p| p.kind == kind) {
                match proposal.state {
                    ProposalState::Accepted => rate.accepted += 1,
                    ProposalState::Rejected => rate.rejected += 1,
                    ProposalState::Open | ProposalState::Deferred => rate.undecided += 1,
                    ProposalState::Stale => {}
                }
            }
            if rate.accepted + rate.rejected + rate.undecided > 0 {
                rates.push(rate);
            }
        }
        Ok(rates)
    }
}

/// Whether the decision re-check finds the proposal stale: an evidence
/// item removed (or gone), or a target removed (or gone) or one of its recorded basis
/// fields differing. Runs under the same lock as the decision, so the items cannot move
/// between the check and the apply.
fn out_of_date(state: &State, proposal: &Proposal) -> bool {
    basis_is_stale(&proposal.basis, &proposal.evidence, &state.items)
}
