//! Proposals: dreaming findings that change nothing until the user
//! decides them. A proposal carries a summary, the evidence items behind it and the
//! change set Accept would apply; the Discord card offers Accept / Reject / Not now.
//!
//! Bookkeeping like the review state: never in the change log, never undone — but the
//! change set of an accepted proposal is applied through [`KnowledgeWrite::apply`] as a
//! user run, so it is logged and undoable like any other change.

use crate::change::{AppliedRun, ChangeOp, ChangeSet, ItemRef};
use crate::error::DomainError;
use crate::ids::{ItemId, ProposalId, RunId};
use crate::item::Sensitivity;
use jiff::{SignedDuration, Timestamp};
use serde::{Deserialize, Serialize};
mod basis;
pub use basis::{basis_is_stale, build_basis};

/// The longest a proposal's summary may be (short reasons and facts, R13).
pub const MAX_SUMMARY_CHARS: usize = 300;
/// The most evidence items one proposal may carry.
pub const MAX_EVIDENCE: usize = 10;
/// How long a "Not now" proposal waits before it is offered again.
pub const DEFERRED_AGAIN: SignedDuration = SignedDuration::from_hours(24 * 7);

/// What a proposal is about.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProposalKind {
    /// Two items should be linked.
    Link,
    /// Two stored facts contradict each other.
    Contradiction,
    /// An item is stale and should be updated or closed.
    Stale,
    /// A project's summary should be refreshed.
    ProjectSummary,
    /// A standing page should be kept: the dream found a pattern — a cluster of
    /// items, a repeated question — and proposes keeping a page on it. Accept creates
    /// the page; reject remembers the scope so it is never proposed again.
    Page,
    /// Two Person items are the same person: the dream's pair scoring found
    /// them alike — name, shared items, close in time. Accept merges them as a user
    /// run (logged and undoable); reject remembers the pair so it is never
    /// proposed again.
    SamePerson,
}

impl ProposalKind {
    /// Every kind, in a stable order — the one typed list the pages build from.
    pub const ALL: [ProposalKind; 6] = [
        Self::Link,
        Self::Contradiction,
        Self::Stale,
        Self::ProjectSummary,
        Self::Page,
        Self::SamePerson,
    ];

    /// The name used in the database.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Link => "link",
            Self::Contradiction => "contradiction",
            Self::Stale => "stale",
            Self::ProjectSummary => "project_summary",
            Self::Page => "page",
            Self::SamePerson => "same_person",
        }
    }

    /// Parses [`ProposalKind::as_str`] output.
    ///
    /// # Errors
    ///
    /// [`DomainError::Invalid`] for an unknown name.
    pub fn parse(s: &str) -> Result<Self, DomainError> {
        [
            Self::Link,
            Self::Contradiction,
            Self::Stale,
            Self::ProjectSummary,
            Self::Page,
            Self::SamePerson,
        ]
        .into_iter()
        .find(|v| v.as_str() == s)
        .ok_or_else(|| DomainError::invalid("proposal_kind", format!("unknown kind {s:?}")))
    }
}

/// Where a proposal is in its life. `Stale` was added after /// lessons: an evidence or target item was removed or changed after the proposal was
/// made, so accepting it would apply a change to knowledge that has moved on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProposalState {
    /// Waiting for.
    Open,
    /// The user accepted; the change set was applied as a user run (or there was none).
    Accepted,
    /// The user rejected; the idea is never offered again.
    Rejected,
    /// "Not now": offered again after [`DEFERRED_AGAIN`].
    Deferred,
    /// The evidence or a target changed after the proposal was made.
    Stale,
}

impl ProposalState {
    /// The name used in the database.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Open => "open",
            Self::Accepted => "accepted",
            Self::Rejected => "rejected",
            Self::Deferred => "deferred",
            Self::Stale => "stale",
        }
    }

    /// Parses [`ProposalState::as_str`] output.
    ///
    /// # Errors
    ///
    /// [`DomainError::Invalid`] for an unknown name.
    pub fn parse(s: &str) -> Result<Self, DomainError> {
        [
            Self::Open,
            Self::Accepted,
            Self::Rejected,
            Self::Deferred,
            Self::Stale,
        ]
        .into_iter()
        .find(|v| v.as_str() == s)
        .ok_or_else(|| DomainError::invalid("proposal_state", format!("unknown state {s:?}")))
    }
}

/// Accept/reject rates per proposal kind (`/quality`): the clearest quality
/// signal the dreaming run gets. Proposals do not record which model produced them,
/// so the rates are per kind; the model dimension lives in the correction metrics
/// ([`crate::quality::CorrectionWeek`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProposalRate {
    /// What the proposals are about.
    pub kind: ProposalKind,
    /// Decided and applied.
    pub accepted: u32,
    /// Refused; never offered again.
    pub rejected: u32,
    /// `Open` or `Deferred`: waiting for the user.
    pub undecided: u32,
}

/// What the user's button press decides.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProposalDecision {
    /// Apply the change set as a user run.
    Accept,
    /// Refuse the idea; it is never offered again.
    Reject,
    /// Not now: offered again after [`DEFERRED_AGAIN`].
    NotNow,
}

impl ProposalDecision {
    /// The name used in the button id.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Accept => "accept",
            Self::Reject => "reject",
            Self::NotNow => "notnow",
        }
    }

    /// Parses [`ProposalDecision::as_str`] output.
    ///
    /// # Errors
    ///
    /// [`DomainError::Invalid`] for an unknown name.
    pub fn parse(s: &str) -> Result<Self, DomainError> {
        [Self::Accept, Self::Reject, Self::NotNow]
            .into_iter()
            .find(|v| v.as_str() == s)
            .ok_or_else(|| DomainError::invalid("proposal_decision", format!("unknown {s:?}")))
    }
}

/// What accepting a proposal did: the decision and the apply happen
/// in one store transaction, so nothing is half-done — a failed apply leaves the
/// proposal decidable, and a second press cannot double-apply.
#[derive(Debug, Clone, PartialEq)]
pub enum AcceptOutcome {
    /// The change set applied with the decision; the run is the undo target.
    Applied(AppliedRun),
    /// A note-only proposal (no ops): decided, nothing applied, nothing to undo.
    Noted,
    /// An evidence or target item moved on since the proposal was made: the proposal
    /// is now `Stale` and nothing was applied.
    Stale,
    /// The proposal was decided between the caller's check and this transaction (a
    /// second press, an old card): nothing was decided and nothing applied. A
    /// dedicated outcome keeps a [`StoreError::Conflict`]
    /// from the apply itself — a duplicate collection, a unique index — from
    /// reading as "Already decided."; those stay errors.
    ///
    /// [`StoreError::Conflict`]: crate::error::StoreError::Conflict
    NotDecidable,
}

/// A proposal: a dreaming finding the user decides through a card.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Proposal {
    /// Its id.
    pub id: ProposalId,
    /// What it is about.
    pub kind: ProposalKind,
    /// What it suggests, in one short line (at most [`MAX_SUMMARY_CHARS`] characters).
    pub summary: String,
    /// The items behind it, at most [`MAX_EVIDENCE`].
    pub evidence: Vec<ItemId>,
    /// What Accept applies; may be empty for a "note only" proposal.
    pub change: ChangeSet,
    /// The strictest sensitivity of the evidence and the change's targets.
    pub sensitivity: Sensitivity,
    /// Where it is in its life.
    pub state: ProposalState,
    /// When it was made.
    pub created_at: Timestamp,
    /// When it was decided, if it was.
    pub decided_at: Option<Timestamp>,
    /// The dreaming run that produced it, when there is one.
    pub source_run: Option<RunId>,
    /// The stale-check basis, recorded by the store when the proposal
    /// is added: for every existing item the change set touches, the current values of
    /// exactly the fields the operations will change, plus a `removed` marker. At
    /// Accept the proposal is stale only when an evidence item was removed or a target
    /// was removed or one of these fields now differs — a tidy refiling an unrelated
    /// field is not stale. Bookkeeping: not knowledge, never in the change log.
    pub basis: serde_json::Value,
}

impl Proposal {
    /// Whether the proposal can be decided at `now`: an `Open` one,
    /// or a `Deferred` one whose 7-day wait is over — a re-offered "Not now" stays
    /// decidable, or it could never be answered and would be re-sent forever.
    #[must_use]
    pub fn is_decidable_at(&self, now: Timestamp) -> bool {
        match self.state {
            ProposalState::Open => true,
            ProposalState::Deferred => self.decided_at.is_some_and(|at| now - at >= DEFERRED_AGAIN),
            _ => false,
        }
    }
}

/// A proposal as it goes into the store: everything but the id, the state, the times
/// and the decision, which the store and the user's press supply.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NewProposal {
    /// What it is about.
    pub kind: ProposalKind,
    /// What it suggests (at most [`MAX_SUMMARY_CHARS`] characters, not blank).
    pub summary: String,
    /// The items behind it, at most [`MAX_EVIDENCE`].
    pub evidence: Vec<ItemId>,
    /// What Accept would apply; may be empty.
    pub change: ChangeSet,
    /// The strictest sensitivity of the evidence and the change's targets.
    pub sensitivity: Sensitivity,
    /// The dreaming run that produced it, when there is one.
    pub source_run: Option<RunId>,
}

impl NewProposal {
    /// Checks what can be checked without the store: the summary is not blank and not
    /// too long, the evidence is not too much, and the change set is valid.
    ///
    /// # Errors
    ///
    /// [`DomainError::Invalid`] when a rule is broken.
    pub fn validate(&self) -> Result<(), DomainError> {
        if self.summary.trim().is_empty() {
            return Err(DomainError::invalid(
                "summary",
                "a proposal needs a summary",
            ));
        }
        if self.summary.chars().count() > MAX_SUMMARY_CHARS {
            return Err(DomainError::invalid(
                "summary",
                format!("summary is over {MAX_SUMMARY_CHARS} characters"),
            ));
        }
        if self.evidence.len() > MAX_EVIDENCE {
            return Err(DomainError::invalid(
                "evidence",
                format!("proposal carries {} evidence items", self.evidence.len()),
            ));
        }
        self.change.validate()
    }
}

/// The dedupe key of a proposal: the evidence set sorted, deduplicated and
/// joined with commas, so the same kind with the same items in any order is one idea.
/// The store refuses a second live proposal with the same key (an open, a deferred or
/// a rejected one — a rejected idea is never offered again).
#[must_use]
pub fn evidence_key(evidence: &[ItemId]) -> String {
    let mut ids: Vec<ItemId> = evidence.to_vec();
    ids.sort_unstable();
    ids.dedup();
    ids.iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join(",")
}

/// The existing items one change-set operation targets: the item an
/// update, remove or collection op touches, and the existing ends of a link. A create
/// targets nothing that exists yet; its project and person refs are targets.
#[must_use]
pub fn op_targets(op: &ChangeOp) -> Vec<ItemId> {
    let mut out: Vec<ItemId> = Vec::new();
    match op {
        ChangeOp::Create { draft, .. } => {
            for r in [&draft.project, &draft.person].into_iter().flatten() {
                push_existing(&mut out, r);
            }
        }
        ChangeOp::Update { id, patch, .. } => {
            out.push(*id);
            for r in [&patch.project, &patch.person]
                .into_iter()
                .flatten()
                .flatten()
            {
                push_existing(&mut out, r);
            }
        }
        ChangeOp::Remove { id, .. } => out.push(*id),
        ChangeOp::Link { from, to, .. } => {
            push_existing(&mut out, from);
            push_existing(&mut out, to);
        }
        ChangeOp::MergeTopics { .. } | ChangeOp::CreateCollection { .. } => {}
        ChangeOp::AddToCollection { item, .. } => push_existing(&mut out, item),
        ChangeOp::RemoveFromCollection { item, .. } => out.push(*item),
        // Page ops target pages, not items: the stale check re-checks the
        // evidence items, and the page's own state is checked at apply time.
        ChangeOp::CreatePage { .. } | ChangeOp::UpdatePage { .. } => {}
        // The user marker targets the user Person item: a removed
        // owner makes the set stale at Accept.
        ChangeOp::SetOwner { owner, .. } => push_existing(&mut out, owner),
        // The leftover evidence op targets the item it detaches from.
        ChangeOp::DropEvidence { item, .. } => out.push(*item),
    }
    out
}

/// Pushes an existing item ref; a `New` ref targets nothing that exists yet.
fn push_existing(out: &mut Vec<ItemId>, r: &ItemRef) {
    if let ItemRef::Existing(id) = *r {
        out.push(id);
    }
}

/// The items a proposal's decision re-checks: the evidence plus every
/// existing item the change set touches, sorted and deduplicated.
#[must_use]
pub fn stale_check_ids(evidence: &[ItemId], ops: &[ChangeOp]) -> Vec<ItemId> {
    let mut ids: Vec<ItemId> = evidence.to_vec();
    for op in ops {
        ids.extend(op_targets(op));
    }
    ids.sort_unstable();
    ids.dedup();
    ids
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::change::{ChangeOp, ItemPatch, RunKind};

    fn proposal(summary: &str, evidence: Vec<ItemId>) -> NewProposal {
        NewProposal {
            kind: ProposalKind::Link,
            summary: summary.to_string(),
            evidence,
            change: ChangeSet::new(RunKind::Tidy, None),
            sensitivity: Sensitivity::Normal,
            source_run: None,
        }
    }

    #[test]
    fn the_caps_hold() {
        let ok = proposal(
            &"x".repeat(MAX_SUMMARY_CHARS),
            vec![ItemId::new(); MAX_EVIDENCE],
        );
        assert!(ok.validate().is_ok());
        let long = proposal(&"x".repeat(MAX_SUMMARY_CHARS + 1), Vec::new());
        assert!(long.validate().is_err(), "an over-long summary is refused");
        let blank = proposal("   ", Vec::new());
        assert!(blank.validate().is_err(), "a blank summary is refused");
        let much = proposal("ok", vec![ItemId::new(); MAX_EVIDENCE + 1]);
        assert!(much.validate().is_err(), "too much evidence is refused");
    }

    #[test]
    fn an_invalid_change_set_is_refused() {
        let mut set = ChangeSet::new(RunKind::Tidy, None);
        set.ops.push(ChangeOp::Update {
            id: ItemId::new(),
            patch: Default::default(),
            reason: "x".into(),
        });
        let mut proposal = proposal("ok", Vec::new());
        proposal.change = set;
        assert!(proposal.validate().is_err());
    }

    #[test]
    fn the_dedupe_key_is_order_free_and_repeat_free() {
        let a = ItemId::new();
        let b = ItemId::new();
        assert_eq!(evidence_key(&[a, b]), evidence_key(&[b, a]));
        assert_eq!(evidence_key(&[a, a, b]), evidence_key(&[a, b]));
        assert_eq!(evidence_key(&[]), "");
        assert!(!evidence_key(&[a]).is_empty());
    }

    /// The stale check looks at the evidence plus every existing item
    /// the change set touches — updates, removes, link ends and collection members.
    #[test]
    fn the_stale_check_covers_evidence_and_targets() {
        use crate::change::{ItemDraft, Relation};
        use crate::item::ItemKind;
        let a = ItemId::new();
        let b = ItemId::new();
        let update = ChangeOp::Update {
            id: a,
            patch: ItemPatch::default(),
            reason: "x".into(),
        };
        assert_eq!(op_targets(&update), vec![a]);
        // A link targets its existing ends; a `New` ref targets nothing yet.
        let link = ChangeOp::Link {
            from: ItemRef::Existing(a),
            to: ItemRef::New(0),
            relation: Relation::About,
            reason: "x".into(),
        };
        assert_eq!(op_targets(&link), vec![a]);
        // A create targets its project and person refs only.
        let mut draft = ItemDraft::new(ItemKind::Task, "x");
        draft.project = Some(ItemRef::Existing(b));
        let create = ChangeOp::Create {
            draft,
            reason: "x".into(),
        };
        assert_eq!(op_targets(&create), vec![b]);
        // Topic merges and collection creates name no item.
        let merge = ChangeOp::MergeTopics {
            from: vec![],
            into: crate::item::Topic::parse("home-lab").unwrap(),
            reason: "x".into(),
        };
        assert!(op_targets(&merge).is_empty());
        // The check dedupes the evidence against the targets.
        let ids = stale_check_ids(&[a, a, b], &[update]);
        assert_eq!(ids, vec![a, b]);
    }

    #[test]
    fn kinds_and_states_round_trip_through_names() {
        for kind in [
            ProposalKind::Link,
            ProposalKind::Contradiction,
            ProposalKind::Stale,
            ProposalKind::ProjectSummary,
            ProposalKind::Page,
            ProposalKind::SamePerson,
        ] {
            assert_eq!(ProposalKind::parse(kind.as_str()).unwrap(), kind);
        }
        for state in [
            ProposalState::Open,
            ProposalState::Accepted,
            ProposalState::Rejected,
            ProposalState::Deferred,
            ProposalState::Stale,
        ] {
            assert_eq!(ProposalState::parse(state.as_str()).unwrap(), state);
        }
        assert!(ProposalKind::parse("nope").is_err());
        assert!(ProposalState::parse("nope").is_err());
    }

    /// A deferred proposal is decidable only once its 7-day wait is
    /// over — before that, a press is a Conflict, and after, the re-offered card
    /// decides for good.
    #[test]
    fn a_re_offered_deferred_proposal_is_decidable() {
        let made = "2026-12-08T10:00:00Z".parse().unwrap();
        let mut proposal = Proposal {
            id: ProposalId::new(),
            kind: ProposalKind::Link,
            summary: "Link the dentist task to Ivan".to_string(),
            evidence: Vec::new(),
            change: ChangeSet::new(RunKind::Tidy, None),
            sensitivity: Sensitivity::Normal,
            state: ProposalState::Open,
            created_at: made,
            decided_at: None,
            source_run: None,
            basis: serde_json::json!({}),
        };
        assert!(proposal.is_decidable_at(made), "an open one is decidable");
        proposal.state = ProposalState::Deferred;
        proposal.decided_at = Some(made);
        let six_days = made + SignedDuration::from_hours(24 * 6);
        let seven_days = made + SignedDuration::from_hours(24 * 7);
        assert!(
            !proposal.is_decidable_at(six_days),
            "six days is not enough"
        );
        assert!(
            proposal.is_decidable_at(seven_days),
            "seven days re-offers it"
        );
        proposal.state = ProposalState::Accepted;
        assert!(
            !proposal.is_decidable_at(seven_days),
            "a real decision holds"
        );
    }
}
