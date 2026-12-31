//! Proposals: the dreaming findings the user decides through a Discord
//! card. Nothing structural changes until the user taps Accept: the card offers
//! Accept / Reject / Not now, Accept applies the proposal's change set as a
//! `RunKind::User` run (undoable) in the same store transaction as the decision,
//! Reject remembers the decision, and Not now defers the proposal until it is
//! offered again after [`DEFERRED_AGAIN`](letopis_core::proposal::DEFERRED_AGAIN)
//! (7 days).
//!
//! The decision re-checks what the proposal is about: evidence goes
//! stale only when **removed**; a target goes stale when it was
//! removed or one of the fields the change will change now differs. Then the proposal
//! is marked `Stale` and the card says so instead of applying a change to knowledge
//! that moved on.
//!
//! Cards go to the user's home channel (the Discord DM), never to ntfy with titles.
//! Offering them — the card rendering, the direct send, the per-card jobs — lives in
//! [`offers`]; the morning message queues them through
//! [`enqueue_cards`], one `proposal_card` job per card keyed
//! `proposal-card:<id>:<offer>` (the offer: the proposal's `created_at`, or the
//! deferral's `decided_at` for a re-offer after "Not now"), so a card goes out once
//! per offer — never a daily nag — and a card that fails retries alone.

mod count;
mod jobs;
mod offers;
mod view;

pub use count::inbox_count;
pub use jobs::{MORNING_DUE_WINDOW, ProposalCardJob, Proposals};
pub use offers::open_offerable;
pub use offers::sweep_stale_proposals;
pub use offers::{
    ProposalCard, STALE_PAGE_SCOPE_DAYS, STALE_PAGE_SCOPE_PREFIX, cards, enqueue_cards, send_cards,
};
pub use view::{
    EvidenceItem, INBOX_LIMIT, InboxProposal, decision_buttons, inbox, proposal_is_sensitive,
};

use crate::attention;
use crate::deps::Deps;
use crate::error::EngineError;
use crate::layout::small;
use jiff::Timestamp;
use letopis_core::attention::AskSurface;
use letopis_core::change::{ChangeOp, ChangeSet, RunKind, UndoTarget};
use letopis_core::chat::{Button, ButtonAction};
use letopis_core::error::StoreError;
use letopis_core::ids::ProposalId;
use letopis_core::proposal::{AcceptOutcome, Proposal, ProposalDecision, ProposalState};

/// How many waiting proposals stop the dream from making new ones: two mornings of cards
/// (three a morning at most). At or over it the knowledge and page phases propose nothing
/// until the user has decided some.
pub const BACKLOG_STOP: usize = 6;

/// How many proposals wait for the user: the length of [`open_offerable`] — card kinds
/// only, evidence still live, not expired. The dream's backpressure ([`BACKLOG_STOP`])
/// reads it.
///
/// # Errors
///
/// [`EngineError::Store`] when the store reads fail.
pub async fn waiting_count(deps: &Deps) -> Result<usize, EngineError> {
    Ok(open_offerable(deps).await?.len())
}

/// The proposal cards the next morning would queue, in offer order, each with its job key
/// `proposal-card:<id>:<offer>`: the offerable open proposals ([`open_offerable`], oldest
/// first) whose offer the queue has not seen in any state, up to [`attention::proposal_room`].
/// The offer is the proposal's `created_at` for a first offer, or the deferral's
/// `decided_at` for a re-offer after "Not now": two offers, two cards; one offer, one card,
/// never a daily nag. The seen check runs before a slot is taken, so carded-but-undecided
/// offers do not hold the slots. The room is read before the slots are taken: a trigger
/// that already spent today's proposals leaves nothing for the rest of the day.
/// [`enqueue_cards`] queues exactly this list; `letopis preview cards` prints it. Nothing
/// is written.
///
/// # Errors
///
/// [`EngineError::Store`] when reading the open proposals, their evidence or the job queue
/// fails.
pub async fn next_offers(deps: &Deps) -> Result<Vec<(Proposal, String)>, EngineError> {
    // The wide scan first: the evidence filter runs before the card slots are taken, so
    // gone-evidence proposals cannot starve the good ones.
    let offerable = open_offerable(deps).await?;
    let room = attention::proposal_room(deps).await?;
    let mut out = Vec::new();
    for proposal in offerable {
        if out.len() >= room {
            break; // Today's cards are full; the rest waits for a later day.
        }
        let offer = match proposal.state {
            ProposalState::Open => proposal.created_at,
            ProposalState::Deferred => proposal.decided_at.unwrap_or(proposal.created_at),
            // open_offerable returns only decidable proposals; defensive.
            _ => continue,
        };
        let key = format!("proposal-card:{}:{offer}", proposal.id);
        if deps.store.seen(&key).await? {
            continue; // This offer's card is queued, running, done or given up already.
        }
        out.push((proposal, key));
    }
    Ok(out)
}

/// What a press ended in: the outcome the web shows in its result panel
/// ([`DecisionOutcome::label`]), never the Discord markup of [`ProposalReply::text`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DecisionOutcome {
    /// The change set was applied, or a note-only proposal was decided.
    Accepted,
    /// The user refused; the idea is never offered again.
    Rejected,
    /// "Not now": the proposal waits and comes back after [`DEFERRED_AGAIN`].
    Later,
    /// An evidence or target item moved on: nothing was applied.
    OutOfDate,
    /// The proposal was already decided — a second press, an old card.
    AlreadyDecided,
}

impl DecisionOutcome {
    /// The status line the card carries for this outcome: the plain words a page shows.
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::Accepted => ACCEPTED,
            Self::Rejected => REJECTED,
            Self::Later => LATER,
            Self::OutOfDate => OUT_OF_DATE,
            Self::AlreadyDecided => ALREADY,
        }
    }
}

/// The reply to a proposal decision: the text to show, the buttons it carries and the
/// outcome. The text is the card as it was offered — summary and `With:` line — with one
/// small line at the end saying what happened. Accept keeps an Undo button on the edited
/// card.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProposalReply {
    /// The card text, then a small line: `-# ✓ accepted`, `-# ✗ rejected`, `-# later`,
    /// `-# out of date — nothing changed` or `-# already decided`.
    pub text: String,
    /// Buttons the reply carries; empty for a plain acknowledgement.
    pub buttons: Vec<Button>,
    /// What the press ended in.
    pub outcome: DecisionOutcome,
}

impl ProposalReply {
    /// A plain reply with no buttons: the card's small status line for `outcome`.
    fn text(outcome: DecisionOutcome) -> Self {
        Self {
            text: small(outcome.label()),
            buttons: Vec::new(),
            outcome,
        }
    }
}

/// Acts on one proposal button press. Records the answer on the attention ledger — the card's ask, if it is still open — then decides the proposal.
/// Returns the reply the hub shows and edits the card to.
///
/// # Errors
///
/// [`EngineError::Invalid`] when the proposal is unknown; [`EngineError::Store`] with
/// any store failure. A proposal that is no longer decidable — a second press, an old
/// card — is `Ok("Already decided.")`, not an error. A deferred proposal past its
/// 7-day wait is decidable again.
pub async fn decide(
    deps: &Deps,
    id: ProposalId,
    action: ProposalDecision,
) -> Result<ProposalReply, EngineError> {
    let now = deps.clock.now();
    let Some(proposal) = deps.store.get_proposal(id).await? else {
        return Err(EngineError::Invalid(format!("no proposal {id}")));
    };
    // A re-offered "Not now" (deferred past its 7-day wait) stays
    // decidable; anything already decided — a second press, an old card — is not.
    if !proposal.is_decidable_at(now) {
        return Ok(with_card(
            deps,
            &proposal,
            ProposalReply::text(DecisionOutcome::AlreadyDecided),
        )
        .await);
    }
    let reply = match action {
        ProposalDecision::Accept => accept(deps, &proposal, now).await,
        // A losing race — a second press, an old card — says "Already
        // decided." instead of surfacing a store error, like Accept's race mapping.
        ProposalDecision::Reject => {
            decide_or_race_reply(
                deps,
                id,
                ProposalState::Rejected,
                now,
                DecisionOutcome::Rejected,
            )
            .await
        }
        ProposalDecision::NotNow => {
            decide_or_race_reply(
                deps,
                id,
                ProposalState::Deferred,
                now,
                DecisionOutcome::Later,
            )
            .await
        }
    }?;
    // The press answers the card's ask on the ledger: after the
    // decision went through. A ledger failure is logged, never fails the button.
    if let Err(e) =
        attention::record_answer(deps, AskSurface::Proposal, None, Some(id), action.as_str()).await
    {
        tracing::error!(
            error = %e, proposal = %id,
            "could not record the proposal answer on the ledger"
        );
    }
    Ok(with_card(deps, &proposal, reply).await)
}

/// The small status lines that end a decided card.
const ACCEPTED: &str = "✓ accepted";
/// A rejected card's status line.
const REJECTED: &str = "✗ rejected";
/// A deferred card's status line.
const LATER: &str = "later";
/// A stale card's status line.
const OUT_OF_DATE: &str = "out of date — nothing changed";
/// The status line when the proposal was already decided.
const ALREADY: &str = "already decided";

/// `reply` with the card's own text in front: the decided card keeps saying what was
/// decided about. `reply.text` holds the small status line until here.
async fn with_card(deps: &Deps, proposal: &Proposal, mut reply: ProposalReply) -> ProposalReply {
    let card = offers::decided_card_text(deps, proposal).await;
    reply.text = format!("{card}\n{}", reply.text);
    reply
}

/// Decides a proposal and replies with the `status` line; a [`StoreError::Conflict`] — the
/// proposal was decided between the pre-check and this write — is
/// the "Already decided." line, not an error.
///
/// # Errors
///
/// [`EngineError::Store`] for any other store failure.
async fn decide_or_race_reply(
    deps: &Deps,
    id: ProposalId,
    state: ProposalState,
    now: Timestamp,
    outcome: DecisionOutcome,
) -> Result<ProposalReply, EngineError> {
    match deps.store.decide_proposal(id, state, now).await {
        Ok(_) => Ok(ProposalReply::text(outcome)),
        Err(StoreError::Conflict(_)) => Ok(ProposalReply::text(DecisionOutcome::AlreadyDecided)),
        Err(e) => Err(EngineError::Store(e)),
    }
}

/// Accept: the store decides and applies in **one transaction** —
/// the decidable check, the stale check, the decision and the apply all happen
/// together, so a failed apply leaves the proposal decidable and a second press
/// cannot double-apply. The user's approval is what lets the change through: a user
/// run, so the confirmed-item rule that refuses model runs does not apply.
/// A note-only proposal (no ops) is decided without a run ([`AcceptOutcome::Noted`]).
async fn accept(
    deps: &Deps,
    proposal: &Proposal,
    now: Timestamp,
) -> Result<ProposalReply, EngineError> {
    let ops = extend_page_creates(deps, &proposal.change.ops).await?;
    let mut set = ChangeSet {
        run: RunKind::User,
        capture: proposal.change.capture,
        ops,
        role: None,
        model: None,
    };
    // A proposal that closes an item (the dream's stale drop) meets the
    // wait of every live item waiting for it, in the same run as the decision.
    crate::waits::record_met(deps, &mut set).await?;
    match deps.store.accept_proposal(proposal.id, set, now, now).await {
        Ok(AcceptOutcome::Applied(applied)) => Ok(ProposalReply {
            text: small(ACCEPTED),
            buttons: vec![Button {
                label: "Undo".to_string(),
                action: ButtonAction::Undo(UndoTarget::Run(applied.run)),
            }],
            outcome: DecisionOutcome::Accepted,
        }),
        Ok(AcceptOutcome::Noted) => Ok(ProposalReply::text(DecisionOutcome::Accepted)),
        // The stale check ran inside the transaction: the
        // proposal is `Stale` and nothing was applied.
        Ok(AcceptOutcome::Stale) => Ok(ProposalReply::text(DecisionOutcome::OutOfDate)),
        // The proposal was decided between the pre-check and the
        // transaction — a second press, an old card.
        Ok(AcceptOutcome::NotDecidable) => Ok(ProposalReply::text(DecisionOutcome::AlreadyDecided)),
        // A store Conflict from the apply itself (a duplicate
        // collection, a unique index) is a real failure, not "Already decided."
        Err(e) => Err(EngineError::Store(e)),
    }
}

/// One page per scope: a `CreatePage` whose scope a page already holds — the
/// scope filled between the signal and the accept — becomes an `UpdatePage` on that
/// page instead: the page keeps its question and sections, its sensitivity becomes the
/// strictest of the two, and the proposal's items ride along at the next
/// refresh. The proposal extends the page instead of adding a second one; the store's
/// unique index stays the last line of defence.
async fn extend_page_creates(deps: &Deps, ops: &[ChangeOp]) -> Result<Vec<ChangeOp>, EngineError> {
    let mut out = Vec::with_capacity(ops.len());
    for op in ops {
        let ChangeOp::CreatePage {
            scope, sensitivity, ..
        } = op
        else {
            out.push(op.clone());
            continue;
        };
        match deps.store.page_by_scope(scope).await? {
            Some(page) => out.push(ChangeOp::UpdatePage {
                id: page.id,
                question: None,
                sections: page.sections.clone(),
                sensitivity: page.sensitivity.stricter(*sensitivity),
                archived: page.archived,
                refreshed_at: page.refreshed_at,
                reason: "the proposal's scope already holds a page; it extends it".to_string(),
            }),
            None => out.push(op.clone()),
        }
    }
    Ok(out)
}
