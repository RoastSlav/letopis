//! What the user's inbox reads from the engine: the open proposals with their
//! evidence, the plain-words change lines and the decision buttons, plus the one answer
//! the press route needs before rendering — whether a proposal is sensitive.
//!
//! Read-only: nothing here decides, marks stale or writes. The state lives in the store,
//! so a card decided on Discord says "already decided" here and the other way round.

use crate::apply_plan::{Named, named_by_lines};
use crate::deps::Deps;
use crate::error::EngineError;
use letopis_core::change::ChangeOp;
use letopis_core::chat::{Button, ButtonAction};
use letopis_core::ids::{ItemId, ProposalId};
use letopis_core::item::{Item, ItemStatus, Sensitivity};
use letopis_core::proposal::{Proposal, ProposalDecision, op_targets};
use std::collections::BTreeMap;

/// How many open proposals the inbox reads at once: the user's list, newest first.
pub const INBOX_LIMIT: u32 = 50;

/// The scan limit of [`inbox`]: every open proposal, so the newest-first sort runs
/// over all of them **before** the cut to [`INBOX_LIMIT`] — the store hands the
/// oldest rows back first, and cutting before sorting dropped the newest.
/// The open list is small in practice: the dream stops making
/// proposals at [`BACKLOG_STOP`](crate::proposals::BACKLOG_STOP) waiting ones.
/// The count ([`inbox_count`]) reads the same scan and cuts to the same limit.
pub(crate) const INBOX_SCAN: u32 = u32::MAX;

/// One evidence item of an inbox proposal: the store's own item when it knows it —
/// title and sensitivity as they are now, `removed` when the item is closed — and the
/// plain `None`/`Normal` pair when the store no longer knows the id.
#[derive(Debug, Clone, PartialEq)]
pub struct EvidenceItem {
    /// The evidence item's id.
    pub id: ItemId,
    /// Its title, `None` when the store no longer knows it.
    pub title: Option<String>,
    /// Whether the item is `Removed` (the title is kept for that one).
    pub removed: bool,
    /// Its sensitivity; `Normal` for an id the store does not know.
    pub sensitivity: Sensitivity,
}

/// One proposal as the inbox shows it: the proposal itself, its evidence, the plain
/// words of what Accept would do, the decision buttons and whether the row is
/// sensitive (the user's own decision hides a sensitive row from a session with the
/// "Sensitive" toggle off).
#[derive(Debug, Clone, PartialEq)]
pub struct InboxProposal {
    /// The proposal as the store holds it.
    pub proposal: Proposal,
    /// Its evidence, in the order the proposal carries it.
    pub evidence: Vec<EvidenceItem>,
    /// One plain-words line per op of the change set, with the current titles; the
    /// ops' reasons when a named item is gone.
    pub lines: Vec<String>,
    /// The three decision buttons, the same as the Discord card's ([`decision_buttons`]).
    pub buttons: Vec<Button>,
    /// Whether the proposal is sensitive: itself, an op's own level, its
    /// evidence, or anything the change lines name is `Sensitive`.
    pub sensitive: bool,
}

/// The three decision buttons a proposal card carries: Accept, Reject, Not now. The
/// Discord card ([`crate::proposals::cards`]) and the inbox share them, so a press on
/// either means the same thing.
#[must_use]
pub fn decision_buttons(id: ProposalId) -> Vec<Button> {
    [
        ProposalDecision::Accept,
        ProposalDecision::Reject,
        ProposalDecision::NotNow,
    ]
    .into_iter()
    .map(|action| Button {
        label: decision_label(action).to_string(),
        action: ButtonAction::Proposal { id, action },
    })
    .collect()
}

/// The button's word: Accept, Reject, Not now.
fn decision_label(action: ProposalDecision) -> &'static str {
    match action {
        ProposalDecision::Accept => "Accept",
        ProposalDecision::Reject => "Reject",
        ProposalDecision::NotNow => "Not now",
    }
}

/// Whether `id` is sensitive: the proposal itself, any op's own level, any
/// evidence item, or anything the change lines name — an item's title, a move's
/// "from" project, a collection's name — is `Sensitive`. The press route asks this
/// before rendering a target it has not shown; the inbox answers the same through
/// [`inbox`], from the same function, so the 403 agrees with what the page hides.
///
/// # Errors
///
/// [`EngineError::Invalid`] when no proposal carries the id; [`EngineError::Store`]
/// when the item reads fail.
pub async fn proposal_is_sensitive(deps: &Deps, id: ProposalId) -> Result<bool, EngineError> {
    let proposal = deps
        .store
        .get_proposal(id)
        .await?
        .ok_or_else(|| EngineError::Invalid(format!("no proposal {id}")))?;
    let mut rows = evidence_of(deps, std::slice::from_ref(&proposal)).await?;
    let evidence = rows.remove(0);
    let named = named_of(deps, &proposal).await?;
    Ok(proposal_sensitive(&proposal, &evidence, &named))
}

/// The open proposals the inbox lists, newest first: every `Open` one and the
/// `Deferred` ones whose 7-day wait is over ([`ProposalRepo::open_proposals`]), ordered
/// by the last decision or the creation — as the offer scan does, so a deferral does not
/// jump the queue forever. At most [`INBOX_LIMIT`]: the scan reads every open proposal
/// ([`INBOX_SCAN`]), sorts newest first, **then** cuts.
///
/// Read-only: nothing is marked stale here (the nightly sweep does that), and a gone
/// evidence item is shown as such instead of dropping the proposal.
///
/// # Errors
///
/// [`EngineError::Store`] when reading the open proposals, their evidence or the
/// fallback's targets fails.
pub async fn inbox(deps: &Deps) -> Result<Vec<InboxProposal>, EngineError> {
    let mut open = deps
        .store
        .open_proposals(INBOX_SCAN, deps.clock.now())
        .await?;
    open.sort_by_key(|proposal| {
        std::cmp::Reverse(
            proposal
                .decided_at
                .unwrap_or(proposal.created_at)
                .max(proposal.created_at),
        )
    });
    open.truncate(INBOX_LIMIT as usize);
    let evidence = evidence_of(deps, &open).await?;
    let mut out: Vec<InboxProposal> = Vec::with_capacity(open.len());
    for (proposal, evidence) in open.into_iter().zip(evidence) {
        let named = named_of(deps, &proposal).await?;
        out.push(InboxProposal {
            sensitive: proposal_sensitive(&proposal, &evidence, &named),
            lines: named.lines,
            buttons: decision_buttons(proposal.id),
            proposal,
            evidence,
        });
    }
    Ok(out)
}

/// Every proposal's evidence, in the order of the proposals' own evidence lists: one
/// store read for all of them. An id the store no longer knows is `None`, which
/// [`evidence_item`] shows as no title and `Normal` sensitivity.
async fn evidence_of(
    deps: &Deps,
    proposals: &[Proposal],
) -> Result<Vec<Vec<EvidenceItem>>, EngineError> {
    let ids: Vec<ItemId> = proposals
        .iter()
        .flat_map(|proposal| proposal.evidence.iter().copied())
        .collect();
    let found = deps.store.items_by_id(&ids).await?;
    let items: BTreeMap<ItemId, &Item> = found.iter().map(|item| (item.id, item)).collect();
    Ok(proposals
        .iter()
        .map(|proposal| {
            proposal
                .evidence
                .iter()
                .map(|id| evidence_item(*id, items.get(id).copied()))
                .collect()
        })
        .collect())
}

/// One evidence id as the inbox shows it: the store's item when it knows it, the plain
/// unknown pair when it does not. A `Removed` item keeps its title, marked removed.
fn evidence_item(id: ItemId, item: Option<&Item>) -> EvidenceItem {
    match item {
        Some(item) => EvidenceItem {
            id,
            title: Some(item.title.clone()),
            removed: item.status == ItemStatus::Removed,
            sensitivity: item.sensitivity,
        },
        None => EvidenceItem {
            id,
            title: None,
            removed: false,
            sensitivity: Sensitivity::Normal,
        },
    }
}

/// The sensitivity an op carries of its own: the create draft's level, the
/// update patch's level, the collection ops' request level and the page ops' level —
/// whichever the op holds. The inbox hides a proposal when any of them is
/// `Sensitive`. Every
/// variant has an arm of its own: a future variant with its own level is a compile
/// error here, never a silent `None`.
fn op_sensitivity(op: &ChangeOp) -> Option<Sensitivity> {
    match op {
        ChangeOp::Create { draft, .. } => Some(draft.sensitivity),
        ChangeOp::Update { patch, .. } => patch.sensitivity,
        ChangeOp::CreateCollection { sensitivity, .. } => Some(*sensitivity),
        ChangeOp::AddToCollection { sensitivity, .. } => Some(*sensitivity),
        ChangeOp::CreatePage { sensitivity, .. } => Some(*sensitivity),
        ChangeOp::UpdatePage { sensitivity, .. } => Some(*sensitivity),
        ChangeOp::Remove { .. } => None,
        ChangeOp::Link { .. } => None,
        ChangeOp::MergeTopics { .. } => None,
        ChangeOp::RemoveFromCollection { .. } => None,
        ChangeOp::SetOwner { .. } => None,
        // The leftover evidence op carries no level of its own.
        ChangeOp::DropEvidence { .. } => None,
    }
}

/// Whether the proposal is sensitive: the proposal itself is `Sensitive`, any
/// op carries its own `Sensitive` level, any evidence item is, or anything the change
/// lines name is — [`named_by_lines`] reports what the lines read (their items and
/// collections), so what the lines show and what hides them cannot drift (that covers
/// a move's "from" project and the ops' own
/// levels). An id the store does not know names nothing, which is `Normal`.
fn proposal_sensitive(proposal: &Proposal, evidence: &[EvidenceItem], named: &Named) -> bool {
    if proposal.sensitivity == Sensitivity::Sensitive {
        return true;
    }
    if proposal
        .change
        .ops
        .iter()
        .any(|op| op_sensitivity(op) == Some(Sensitivity::Sensitive))
    {
        return true;
    }
    if evidence
        .iter()
        .any(|item| item.sensitivity == Sensitivity::Sensitive)
    {
        return true;
    }
    named
        .items
        .iter()
        .any(|(_, sensitivity)| *sensitivity == Sensitivity::Sensitive)
        || named
            .collections
            .iter()
            .any(|collection| collection.sensitivity == Sensitivity::Sensitive)
}

/// The proposal's change lines **and** what they name: [`named_by_lines`] for the
/// change set. When a named item is gone it falls back to the ops' reasons, one per
/// op — never an error for the user: the reason is the best the store can say
/// about a change it cannot name. The fallback names no titles, but the sensitivity
/// check must never depend on whether the lines succeeded: every op's
/// targets are read here, in one batch, and fill [`Named`]'s items — unknown ids
/// simply absent, which is `Normal`.
///
/// # Errors
///
/// [`EngineError::Store`] when the fallback's target read fails.
async fn named_of(deps: &Deps, proposal: &Proposal) -> Result<Named, EngineError> {
    match named_by_lines(&*deps.store, &proposal.change).await {
        Ok(named) => Ok(named),
        Err(e) => {
            tracing::debug!(
                error = %e, proposal = %proposal.id,
                "the change lines name an item the store no longer knows; showing the ops' reasons"
            );
            let mut wanted: Vec<ItemId> = proposal.change.ops.iter().flat_map(op_targets).collect();
            wanted.sort_unstable();
            wanted.dedup();
            let found = deps.store.items_by_id(&wanted).await?;
            Ok(Named {
                lines: proposal
                    .change
                    .ops
                    .iter()
                    .enumerate()
                    .map(|(at, op)| format!("{}. {}", at + 1, op.reason()))
                    .collect(),
                items: found
                    .into_iter()
                    .map(|item| (item.id, item.sensitivity))
                    .collect(),
                collections: Vec::new(),
            })
        }
    }
}
