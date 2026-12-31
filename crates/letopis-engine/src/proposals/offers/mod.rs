//! Offering the proposals as cards: the card rendering, the direct
//! send the `/proposals` command uses, and the queueing of the per-card jobs the
//! morning flow and the `proposals` job create. A card is its own job —
//! keyed `proposal-card:<id>:<offer>` — so a card goes out once per offer and a card
//! that fails retries alone, never dragging the morning message or the other cards
//! with it. At most
//! [`attention::proposal_room`] **new** cards go out per local day, across every
//! trigger — the room is what the day's attention budget still leaves after every
//! surface's asks today (`/proposals` is excepted, the user asked). `ProjectSummary`
//! proposals are not offered as cards: the dream refreshes them by itself, and the ones
//! that already wait stay for `/proposals`. The job handlers live in [`jobs`]; the card
//! rendering in [`render`].

mod render;
pub(super) use super::view::decision_buttons;
pub(super) use render::decided_card_text;
pub use render::{ProposalCard, cards};

use crate::attention;
use crate::deps::Deps;
use crate::error::EngineError;
use crate::home::send_home;
use letopis_core::chat::Outbound;
use letopis_core::error::StoreError;
use letopis_core::ids::{ItemId, ProposalId};
use letopis_core::item::ItemStatus;
use letopis_core::job::{JobKind, NewJob};
use letopis_core::proposal::{Proposal, ProposalKind, ProposalState};
use std::collections::BTreeSet;

/// How many attempts a `proposal_card` job gets: a chat send can fail
/// transiently; three tries and the card waits for `/proposals` — the per-offer key
/// means a later morning does not queue it again.
const CARD_ATTEMPTS: u32 = 3;
/// How many open proposals the offer scan reads before the evidence filter:
/// a bounded window wider than the day's proposal room, so the oldest proposals with
/// gone evidence cannot take every slot and starve the cards forever. The scan
/// marks the gone ones `Stale` as it finds them, so the window moves past them
/// instead of piling up; past the window the rest waits — pathological, and the
/// morning's count line says what waits.
const OFFER_SCAN: u32 = 50;
/// An Open or Deferred proposal not decided within this long (7 days) is marked Stale:
/// an undecided card lapses instead of piling up.
const EXPIRE_AFTER: jiff::SignedDuration = jiff::SignedDuration::from_hours(24 * 7);
/// When a proposal's lapse clock starts: its `created_at`, or for a deferred one ("Not now")
/// the moment it comes back ([`letopis_core::proposal::DEFERRED_AGAIN`] after the deferral).
/// Counting a deferred proposal from the deferral itself would lapse it exactly when it
/// becomes offerable again, so "Not now" would never return.
fn lapse_from(proposal: &Proposal) -> jiff::Timestamp {
    match (proposal.state, proposal.decided_at) {
        (ProposalState::Deferred, Some(at)) => at
            .checked_add(letopis_core::proposal::DEFERRED_AGAIN)
            .unwrap_or(at),
        _ => proposal.created_at,
    }
}

/// A page scope whose proposal went Stale is not re-proposed for this long:
/// about two months of not asking again after the user let it lapse.
pub const STALE_PAGE_SCOPE_DAYS: i64 = 60;
/// KV prefix for stale page-proposal scope markers.
pub const STALE_PAGE_SCOPE_PREFIX: &str = "page:stale-scope:";

/// Renders and sends the cards for `open` to the home channel; returns how many went
/// out. The `/proposals` command uses it directly (the user asked, so the day's cap
/// does not bind it); the morning flow and the `proposals` job queue per-card jobs
/// instead ([`enqueue_cards`]). Every card that goes out is recorded on the attention
/// ledger like the queued ones are.
///
/// # Errors
///
/// [`EngineError::Store`] when the evidence lookup fails.
pub async fn send_cards(deps: &Deps, open: &[Proposal]) -> Result<usize, EngineError> {
    if open.is_empty() {
        return Ok(0);
    }
    if deps.home.is_empty() {
        tracing::warn!("no home channel; the proposal cards have nowhere to go");
        return Ok(0);
    }
    let cards = cards(deps, open).await?;
    let mut sent = 0;
    for card in cards {
        let sent_to = send_home(&*deps.chat, &deps.home, |home| {
            let mut out = Outbound::text(home.clone(), card.text.clone());
            out.buttons = card.buttons.clone();
            out
        })
        .await;
        match sent_to {
            Ok(target) => {
                sent += 1;
                if let Err(e) = attention::record_ask(
                    deps,
                    letopis_core::attention::AskSurface::Proposal,
                    None,
                    Some(card.id),
                    Some(target),
                )
                .await
                {
                    tracing::error!(
                        error = %e, proposal = %card.id,
                        "could not record the proposal ask on the ledger"
                    );
                }
            }
            Err(e) => tracing::error!(
                error = %e, proposal = %card.id,
                "could not send a proposal card"
            ),
        }
    }
    Ok(sent)
}

/// Queues one `proposal_card` job per offerable open proposal: up to
/// [`attention::proposal_room`], each keyed `proposal-card:<id>:<offer>` — the offer is the
/// proposal's `created_at` for a first offer, or the deferral's `decided_at` for a
/// re-offer after "Not now" (no daily nag). A key the
/// queue has seen in any state — queued, running, done or given up — means that offer
/// already has its card, so a card goes out **once per offer**, not every morning, and
/// the morning job and the `proposals` job can both queue without doubling it (no repeated messages on retry). The seen check runs **before** a
/// slot is taken: carded-but-undecided offers do not hold the slots,
/// and a new proposal behind them still gets a card. Proposals whose evidence items
/// are all gone are not offered. Returns how many jobs went in.
///
/// The cap is the day's attention budget on the ledger: at most
/// [`attention::proposal_room`] new cards a day — the proposal cap minus today's
/// proposal asks, bounded by what is left of the daily total — so a morning that
/// already spent the day's proposals leaves nothing for the `proposals` job the same
/// day. `/proposals` is excepted — the user asked.
///
/// # Errors
///
/// [`EngineError::Store`] when reading the open proposals, their evidence or the job
/// queue fails.
pub async fn enqueue_cards(deps: &Deps) -> Result<usize, EngineError> {
    let now = deps.clock.now();
    let mut queued = 0;
    for (proposal, key) in super::next_offers(deps).await? {
        // `None` when a job with the same key slipped in between the seen check and
        // the insert: the unique key did its job.
        if deps
            .store
            .enqueue(NewJob {
                kind: JobKind::proposal_card(),
                payload: serde_json::json!({ "proposal": proposal.id.to_string() }),
                run_at: now,
                unique_key: Some(key),
                max_attempts: CARD_ATTEMPTS,
            })
            .await?
            .is_some()
        {
            queued += 1;
        }
    }
    Ok(queued)
}

/// The open proposals to offer now: the wide offer
/// scan — [`OFFER_SCAN`] at a time — filtered by evidence, newest first (a deferred one by its `decided_at` when that is newer). Gone-evidence
/// proposals are marked `Stale` as they are found, so they leave the
/// open set and the next scan reads past them instead of piling up against them; the
/// Marks old undecided proposals as stale in the nightly proposals step.
/// Age is measured from the last decision, or creation when never decided.
/// Gone-evidence proposals are also marked stale here (not in the morning render).
///
/// # Errors
///
/// [`EngineError::Store`] when the store reads or writes fail.
pub async fn sweep_stale_proposals(deps: &Deps) -> Result<(), EngineError> {
    let now = deps.clock.now();
    let mut expired = 0usize;
    let kinds = [
        ProposalKind::Link,
        ProposalKind::Contradiction,
        ProposalKind::Stale,
        ProposalKind::ProjectSummary,
        ProposalKind::Page,
        ProposalKind::SamePerson,
    ];
    // Expire old undecided proposals (age from last decision, or creation).
    for kind in kinds {
        for proposal in deps.store.undecided_proposals(kind).await? {
            if now.duration_since(lapse_from(&proposal)) >= EXPIRE_AFTER
                && proposal.is_decidable_at(now)
            {
                match deps
                    .store
                    .decide_proposal(proposal.id, ProposalState::Stale, now)
                    .await
                {
                    Ok(_) => {
                        expired += 1;
                        record_stale_page_scopes(deps, &proposal, now).await?;
                    }
                    Err(StoreError::Conflict(_)) | Err(StoreError::NotFound(_)) => {}
                    Err(e) => return Err(EngineError::Store(e)),
                }
            }
        }
    }
    if expired > 0 {
        tracing::info!(count = expired, "expired old undecided proposals");
    }
    // Mark gone-evidence open proposals stale (moved out of the read-only morning scan).
    let mut gone_count = 0usize;
    loop {
        let page = deps.store.open_proposals(OFFER_SCAN, now).await?;
        if page.is_empty() {
            break;
        }
        let (_live, gone) = split_by_evidence(deps, &page).await?;
        if !gone.is_empty() {
            for proposal in &gone {
                match deps
                    .store
                    .decide_proposal(proposal.id, ProposalState::Stale, now)
                    .await
                {
                    Ok(_) => {
                        gone_count += 1;
                        record_stale_page_scopes(deps, proposal, now).await?;
                    }
                    Err(StoreError::Conflict(_)) | Err(StoreError::NotFound(_)) => {}
                    Err(e) => return Err(EngineError::Store(e)),
                }
            }
        }
        let full = u32::try_from(page.len()).unwrap_or(u32::MAX) >= OFFER_SCAN;
        if gone.is_empty() || !full {
            break;
        }
    }
    if gone_count > 0 {
        tracing::debug!(
            count = gone_count,
            "proposals with gone evidence were marked stale"
        );
    }
    Ok(())
}

async fn record_stale_page_scopes(
    deps: &Deps,
    proposal: &Proposal,
    now: jiff::Timestamp,
) -> Result<(), EngineError> {
    if proposal.kind != ProposalKind::Page {
        return Ok(());
    }
    for op in &proposal.change.ops {
        if let letopis_core::change::ChangeOp::CreatePage { scope, .. } = op {
            let key = format!("{STALE_PAGE_SCOPE_PREFIX}{}", scope.scope_key());
            let value = serde_json::Value::String(now.to_string());
            deps.store.kv_set(&key, &value).await?;
        }
    }
    Ok(())
}

/// scan keeps reading while a full page had gone ones to mark. The queue takes the
/// day's room of them ([`attention::proposal_room`]); the morning's Overnight count reads the whole
/// list, so it never caps at the card count. Each proposal appears once: the scan
/// re-reads from the oldest on every page, so a live proposal that
/// survives a page is read again on the next — deduped by id.
///
/// # Errors
///
/// [`EngineError::Store`] when the store reads fail.
pub async fn open_offerable(deps: &Deps) -> Result<Vec<Proposal>, EngineError> {
    let now = deps.clock.now();
    let kinds = [
        ProposalKind::Link,
        ProposalKind::Contradiction,
        ProposalKind::Stale,
        ProposalKind::ProjectSummary,
        ProposalKind::Page,
        ProposalKind::SamePerson,
    ];
    let mut all: Vec<Proposal> = Vec::new();
    for kind in kinds {
        for proposal in deps.store.undecided_proposals(kind).await? {
            if proposal.is_decidable_at(now) {
                all.push(proposal);
            }
        }
    }
    // Newest first: by `created_at`, but a deferred proposal ("Not now") sits where its
    // `decided_at` puts it when that is newer, so a deferral does not jump the queue forever.
    all.sort_by_key(|p| std::cmp::Reverse(p.decided_at.unwrap_or(p.created_at).max(p.created_at)));
    let (live, _gone) = split_by_evidence(deps, &all).await?;
    let mut offerable: Vec<Proposal> = Vec::new();
    let mut seen_ids: BTreeSet<ProposalId> = BTreeSet::new();
    for proposal in live {
        if now.duration_since(lapse_from(&proposal)) >= EXPIRE_AFTER {
            continue; // read-only expiry filter (night marks Stale)
        }
        // `ProjectSummary` proposals are not offered as cards any more — the
        // dream refreshes them by itself; the ones that already wait stay for
        // `/proposals`, the user's own call.
        if is_card_kind(&proposal) && seen_ids.insert(proposal.id) {
            offerable.push(proposal);
        }
    }
    Ok(offerable)
}

/// The proposals whose card may go out: every one, except
/// those whose evidence items are all gone — the store no longer knows them or they
/// are `Removed` — and the `ProjectSummary` ones, which are not offered as cards any
/// more ([`is_card_kind`]): the dream refreshes them by itself, and the ones that
/// already wait stay for `/proposals`. A proposal with no evidence (a note) is always
/// offerable; one with evidence keeps its card while at least one evidence item remains.
/// [`open_offerable`] runs it over the wide scan, so the morning's count and the card
/// queue never offer a card for deleted knowledge.
///
/// # Errors
///
/// [`EngineError::Store`] when the evidence lookup fails.
pub(super) async fn offerable(
    deps: &Deps,
    open: &[Proposal],
) -> Result<Vec<Proposal>, EngineError> {
    Ok(split_by_evidence(deps, open)
        .await?
        .0
        .into_iter()
        .filter(is_card_kind)
        .collect())
}

/// Whether a proposal's kind may go out as a card: `ProjectSummary` ones may not — the
/// dream refreshes project summaries by itself now, and
/// the ones that already wait stay for `/proposals`, the user's own call. Every other
/// kind is fine.
fn is_card_kind(proposal: &Proposal) -> bool {
    proposal.kind != ProposalKind::ProjectSummary
}

/// Splits `open` into the proposals whose card may go out and the ones whose evidence
/// is all gone: an evidence item the store no longer knows or
/// that is `Removed` does not keep a card alive, and a proposal with no evidence (a
/// note) is always offerable. [`open_offerable`] marks the gone ones `Stale`.
///
/// # Errors
///
/// [`EngineError::Store`] when the evidence lookup fails.
async fn split_by_evidence(
    deps: &Deps,
    open: &[Proposal],
) -> Result<(Vec<Proposal>, Vec<Proposal>), EngineError> {
    if open.iter().all(|proposal| proposal.evidence.is_empty()) {
        return Ok((open.to_vec(), Vec::new()));
    }
    let mut ids: Vec<ItemId> = Vec::new();
    for proposal in open {
        ids.extend(proposal.evidence.iter().copied());
    }
    let items = deps.store.items_by_id(&ids).await?;
    let live: BTreeSet<ItemId> = items
        .into_iter()
        .filter(|item| item.status != ItemStatus::Removed)
        .map(|item| item.id)
        .collect();
    let mut keep: Vec<Proposal> = Vec::new();
    let mut gone: Vec<Proposal> = Vec::new();
    for proposal in open {
        if proposal.evidence.is_empty() || proposal.evidence.iter().any(|id| live.contains(id)) {
            keep.push(proposal.clone());
        } else {
            gone.push(proposal.clone());
        }
    }
    Ok((keep, gone))
}
