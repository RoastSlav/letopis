//! The card rendering: the text, the decision buttons and the evidence lookup of one
//! proposal card. Sending and queueing live in the parent module.

use crate::deps::Deps;
use crate::error::EngineError;
use letopis_core::chat::Button;
use letopis_core::ids::{ItemId, ProposalId};
use letopis_core::item::ItemStatus;
use letopis_core::proposal::{MAX_SUMMARY_CHARS, Proposal};
use std::collections::BTreeMap;

/// How many evidence titles one card shows.
const MAX_TITLES: usize = 5;

/// One proposal card: the message and its decision buttons.
#[derive(Debug, Clone, PartialEq)]
pub struct ProposalCard {
    /// The proposal the card is about.
    pub id: ProposalId,
    /// The message text: the summary, then up to [`MAX_TITLES`] evidence titles.
    pub text: String,
    /// The decision buttons: Accept / Reject / Not now.
    pub buttons: Vec<Button>,
}

/// Builds the cards for `proposals`: the summary plus up to [`MAX_TITLES`] evidence
/// titles (evidence the store no longer knows or that is `Removed` is skipped — the
/// owner decides a change, not deleted knowledge; "+n more" when there are more).
///
/// # Errors
///
/// [`EngineError::Store`] when the evidence lookup fails.
pub async fn cards(deps: &Deps, proposals: &[Proposal]) -> Result<Vec<ProposalCard>, EngineError> {
    let mut ids: Vec<ItemId> = Vec::new();
    for proposal in proposals {
        ids.extend(proposal.evidence.iter().copied());
    }
    let items = deps.store.items_by_id(&ids).await?;
    // A `Removed` evidence item is not listed on the card.
    let titles: BTreeMap<ItemId, String> = items
        .into_iter()
        .filter(|item| item.status != ItemStatus::Removed)
        .map(|item| (item.id, item.title))
        .collect();
    Ok(proposals
        .iter()
        .map(|proposal| {
            // The evidence the card lists: known and not removed.
            let evidence: Vec<ItemId> = proposal
                .evidence
                .iter()
                .copied()
                .filter(|id| titles.contains_key(id))
                .collect();
            card(proposal, &evidence, &titles)
        })
        .collect())
}

/// The card's text: the summary (capped char-safely, R13), then the `With:` line of up to
/// [`MAX_TITLES`] evidence titles with "+n more" when there are more. `evidence` is the
/// evidence the card lists — the ids the store knows and that are not `Removed`.
fn card_text(
    proposal: &Proposal,
    evidence: &[ItemId],
    titles: &BTreeMap<ItemId, String>,
) -> String {
    let shown: Vec<&str> = evidence
        .iter()
        .filter_map(|id| titles.get(id).map(String::as_str))
        .take(MAX_TITLES)
        .collect();
    let mut text: String = proposal.summary.chars().take(MAX_SUMMARY_CHARS).collect();
    if !shown.is_empty() {
        let quoted: Vec<String> = shown.iter().map(|title| format!("\"{title}\"")).collect();
        text.push_str("\nWith: ");
        text.push_str(&quoted.join(", "));
        let more = evidence.len().saturating_sub(MAX_TITLES);
        if more > 0 {
            text.push_str(&format!(" (+{more} more)"));
        }
    }
    text
}

/// The text of `proposal`'s card as it was offered, for the decided card to keep: the
/// same [`card_text`] over the evidence the store still knows. When the evidence cannot
/// be read, the summary alone — the decision has already gone through.
pub(in crate::proposals) async fn decided_card_text(deps: &Deps, proposal: &Proposal) -> String {
    match cards(deps, std::slice::from_ref(proposal)).await {
        Ok(mut cards) if !cards.is_empty() => cards.remove(0).text,
        Ok(_) => proposal.summary.chars().take(MAX_SUMMARY_CHARS).collect(),
        Err(e) => {
            tracing::warn!(
                error = %e, proposal = %proposal.id,
                "could not rebuild the decided card's With line; showing the summary only"
            );
            proposal.summary.chars().take(MAX_SUMMARY_CHARS).collect()
        }
    }
}

/// The card for one proposal: the summary (capped char-safely, R13), then the
/// evidence titles, then the three decision buttons. `evidence` is the evidence the
/// card lists — the ids the store knows and that are not `Removed`.
fn card(
    proposal: &Proposal,
    evidence: &[ItemId],
    titles: &BTreeMap<ItemId, String>,
) -> ProposalCard {
    ProposalCard {
        id: proposal.id,
        text: card_text(proposal, evidence, titles),
        buttons: super::decision_buttons(proposal.id),
    }
}
