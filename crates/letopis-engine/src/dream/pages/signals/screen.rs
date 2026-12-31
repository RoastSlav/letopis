//! Screening tonight's page candidates: which scopes already have a page, a card, a no,
//! or a page over the same items. Read-only; the signals phase writes what it learns.

use crate::deps::Deps;
use crate::dream::pages::context;
use crate::error::EngineError;
use jiff::Timestamp;
use letopis_core::change::ChangeOp;
use letopis_core::ids::ItemId;
use letopis_core::pages::PageScope;
use letopis_core::proposal::{ProposalKind, ProposalState};
use std::collections::{BTreeMap, HashSet};

/// How much of a candidate's items a page or a proposal must already hold for the
/// candidate to count as a duplicate of it: at least this share. Half, because the same
/// subject reaches the signals through two scope keys (the topic `car`, the project "The
/// car") whose item sets mostly coincide, while two pages that merely touch share a few.
const OVERLAP_SHARE: f64 = 0.5;

/// How long a lapsed proposal's items stay taken: as long as its scope is held back from
/// being proposed again ([`crate::proposals::STALE_PAGE_SCOPE_DAYS`], 60 days), so the two
/// holds end together.
const STALE_BLOCK: jiff::SignedDuration =
    jiff::SignedDuration::from_hours(24 * crate::proposals::STALE_PAGE_SCOPE_DAYS);

/// Why a candidate was dropped tonight.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DropReason {
    /// A page (live or archived) already holds the scope.
    Held,
    /// The user rejected a proposal for the scope.
    Rejected,
    /// A proposal for the scope is still waiting for the user.
    Undecided,
    /// A proposal for the scope went stale recently.
    Stale,
    /// The model declined the scope and its items have not doubled since.
    Declined,
    /// The user accepted a page for the scope and then undid it, and its items have not
    /// doubled since: undoing a page counts as a no.
    UndoneBefore,
    /// Over at least [`OVERLAP_SHARE`] of its items, this page or proposal already exists.
    Overlaps(String),
}

impl DropReason {
    /// The reason in a short plain line, for `letopis preview`.
    #[must_use]
    pub fn describe(&self) -> String {
        match self {
            Self::Held => "a page already holds this scope".to_string(),
            Self::Rejected => "the owner rejected this scope".to_string(),
            Self::Undecided => "a proposal for this scope is waiting".to_string(),
            Self::Stale => "its proposal went stale recently".to_string(),
            Self::Declined => "the model declined it and its items have not doubled".to_string(),
            Self::UndoneBefore => {
                "its page was accepted and undone, and its items have not doubled".to_string()
            }
            Self::Overlaps(what) => format!("overlaps {what}"),
        }
    }
}

/// A candidate tonight's screening dropped, with the reason.
#[derive(Debug, Clone)]
pub struct Dropped {
    /// The candidate.
    pub candidate: context::Candidate,
    /// Why it was dropped.
    pub reason: DropReason,
}

/// What the screening found: the candidates to try, best first, and the ones it dropped.
#[derive(Debug, Default)]
pub(in crate::dream::pages) struct Screening {
    /// The candidates to phrase tonight, most items first.
    pub(in crate::dream::pages) kept: Vec<context::Candidate>,
    /// The candidates dropped, in the order they came.
    dropped: Vec<Dropped>,
    /// The undone pages' scope keys with the item count their decline mark should hold, for
    /// the ones whose mark is not written yet (or is lower).
    pub(in crate::dream::pages) undone: Vec<(String, usize)>,
}

/// A page's or a proposal's items, for the overlap check.
struct Taken {
    /// The scope keys it names; its own scope is judged by the key checks, not here.
    keys: Vec<String>,
    /// What it is, in words for the preview.
    label: String,
    /// The items it holds or cites.
    items: HashSet<ItemId>,
}

/// Tonight's candidates, best first: the signals' candidates minus the scopes that
/// already hold a page, carry an undecided card, were rejected by the user, or were
/// declined by the model without growing since, and minus the candidates whose items a
/// page or a proposal already holds (at least [`OVERLAP_SHARE`] of them) — most items
/// first, the scope key breaking ties. Person scopes never reach here (the person rule
/// creates their pages), and the me scope is built in.
///
/// # Errors
///
/// [`EngineError::Store`] with any store failure while reading.
pub(in crate::dream::pages) async fn tonight_candidates(
    deps: &Deps,
    now: Timestamp,
) -> Result<Vec<context::Candidate>, EngineError> {
    Ok(screen(deps, now).await?.kept)
}

/// The candidates tonight's screening dropped, with the reason, in the order they came.
///
/// # Errors
///
/// [`EngineError::Store`] with any store failure while reading.
pub(in crate::dream::pages) async fn dropped_candidates(
    deps: &Deps,
    now: Timestamp,
) -> Result<Vec<Dropped>, EngineError> {
    Ok(screen(deps, now).await?.dropped)
}

/// Screens tonight's candidates: the ones to try and the ones dropped, and why.
/// The candidates come first: the proposal reads are bounded by their scopes and items,
/// so the rows behind a state only grow for the scopes tonight sees, and an undone
/// page's decline mark is written when its scope next comes up, not every night.
pub(in crate::dream::pages) async fn screen(
    deps: &Deps,
    now: Timestamp,
) -> Result<Screening, EngineError> {
    let pages = deps.store.list_pages(true).await?;
    let held: HashSet<String> = pages.iter().map(|page| page.scope.scope_key()).collect();
    let mut candidates = context::cluster_candidates(deps).await?;
    candidates.extend(context::repeated_question_candidates(deps).await?);
    let scopes: Vec<PageScope> = candidates.iter().map(|c| c.scope.clone()).collect();
    let items: Vec<ItemId> = candidates
        .iter()
        .flat_map(|c| c.items.iter().map(|item| item.id))
        .collect();
    let candidate_keys: HashSet<String> = candidates.iter().map(|c| c.scope.scope_key()).collect();
    let mut refused: HashSet<String> = HashSet::new();
    let mut taken: Vec<Taken> = Vec::new();
    for proposal in deps
        .store
        .proposals_about(ProposalKind::Page, ProposalState::Rejected, &scopes, &items)
        .await?
    {
        refused.extend(scopes_of(&proposal.change.ops));
        taken.push(proposal_taken(&proposal));
    }
    let mut undecided: HashSet<String> = HashSet::new();
    for proposal in deps.store.undecided_proposals(ProposalKind::Page).await? {
        undecided.extend(scopes_of(&proposal.change.ops));
        taken.push(proposal_taken(&proposal));
    }
    for page in &pages {
        // The me page and the person pages are about a person, not a subject: a topic
        // or project whose items mention the user or a person is not their duplicate.
        if matches!(page.scope, PageScope::Me | PageScope::Person { .. }) {
            continue;
        }
        let items = context::scope_items(deps, &page.scope, false).await?.items;
        taken.push(Taken {
            keys: vec![page.scope.scope_key()],
            label: format!("the page \"{}\"", page.question),
            items: items.iter().map(|item| item.id).collect(),
        });
    }
    // A proposal that lapsed unanswered still names its items: the same ones are not
    // proposed again under another scope key. Only for a while after it lapsed
    // (`decided_at`, else `created_at`) — the age check stays in code.
    for proposal in deps
        .store
        .proposals_about(ProposalKind::Page, ProposalState::Stale, &scopes, &items)
        .await?
    {
        let lapsed_at = proposal.decided_at.unwrap_or(proposal.created_at);
        if now.duration_since(lapsed_at) >= STALE_BLOCK {
            continue;
        }
        let mut lapsed = proposal_taken(&proposal);
        lapsed.label = format!("the lapsed proposal \"{}\"", proposal.summary);
        taken.push(lapsed);
    }
    // An accepted proposal whose scope no longer holds a page was undone: a no, like a
    // decline, remembered by its evidence count. Its evidence also counts as taken.
    // The mark is written only for scopes that are candidates tonight: for those every
    // accepted proposal comes back by its scope, so the count kept is the newest one.
    // A scope only an evidence match brought back gets its mark on the night it comes
    // up as a candidate — nothing is lost.
    let mut undone: BTreeMap<String, usize> = BTreeMap::new();
    for proposal in deps
        .store
        .proposals_about(ProposalKind::Page, ProposalState::Accepted, &scopes, &items)
        .await?
    {
        for key in scopes_of(&proposal.change.ops) {
            if !held.contains(&key) && candidate_keys.contains(&key) {
                undone.insert(key, proposal.evidence.len());
            }
        }
        taken.push(proposal_taken(&proposal));
    }
    let stale = stale_scopes(deps, now).await?;
    let mut screening = Screening::default();
    for (key, count) in &undone {
        if declined_at(deps, key)
            .await?
            .is_none_or(|marked| marked < *count)
        {
            screening.undone.push((key.clone(), *count));
        }
    }
    for candidate in candidates {
        let key = candidate.scope.scope_key();
        let reason = if held.contains(&key) {
            Some(DropReason::Held)
        } else if refused.contains(&key) {
            Some(DropReason::Rejected)
        } else if undecided.contains(&key) {
            Some(DropReason::Undecided)
        } else if stale.contains(&key) {
            Some(DropReason::Stale)
        } else if let Some((marked, undone_mark)) = mark_of(deps, &key, &undone).await?
            && !growth_lifts(marked, candidate.items.len())
        {
            // Declined or undone before: out until its evidence has grown — at least
            // twice the item count it had then. A scope declined with no items (a
            // repeated question like "ok") never grows and stays out.
            Some(if undone_mark {
                DropReason::UndoneBefore
            } else {
                DropReason::Declined
            })
        } else {
            overlap_with(&candidate, &key, &taken).map(DropReason::Overlaps)
        };
        match reason {
            Some(reason) => screening.dropped.push(Dropped { candidate, reason }),
            None => screening.kept.push(candidate),
        }
    }
    // Most items first; the scope key breaks ties deterministically. A Query candidate
    // (no items yet) goes last.
    screening.kept.sort_by(|a, b| {
        b.items
            .len()
            .cmp(&a.items.len())
            .then_with(|| a.scope.scope_key().cmp(&b.scope.scope_key()))
    });
    Ok(screening)
}

/// The item count a scope was declined or undone at, the higher of the two marks, and
/// whether the undone one is it; `None` when neither exists.
async fn mark_of(
    deps: &Deps,
    key: &str,
    undone: &BTreeMap<String, usize>,
) -> Result<Option<(usize, bool)>, EngineError> {
    let declined = declined_at(deps, key).await?;
    Ok(match (declined, undone.get(key)) {
        (Some(d), Some(u)) if d > *u => Some((d, false)),
        (_, Some(u)) => Some((*u, true)),
        (Some(d), None) => Some((d, false)),
        (None, None) => None,
    })
}

/// What a page proposal cites, for the overlap check.
fn proposal_taken(proposal: &letopis_core::proposal::Proposal) -> Taken {
    Taken {
        keys: scopes_of(&proposal.change.ops),
        label: format!("the proposal \"{}\"", proposal.summary),
        items: proposal.evidence.iter().copied().collect(),
    }
}

/// What the candidate overlaps: the label of the first taken set, not on the candidate's
/// own scope, that holds at least [`OVERLAP_SHARE`] of its items. A candidate with no
/// items (a repeated question) overlaps nothing.
fn overlap_with(candidate: &context::Candidate, key: &str, taken: &[Taken]) -> Option<String> {
    let total = candidate.items.len();
    if total == 0 {
        return None;
    }
    taken
        .iter()
        .filter(|set| !set.keys.iter().any(|k| k == key))
        .find(|set| {
            let shared = candidate
                .items
                .iter()
                .filter(|item| set.items.contains(&item.id))
                .count();
            shared as f64 >= OVERLAP_SHARE * total as f64
        })
        .map(|set| set.label.clone())
}

/// The scope keys whose proposal went Stale recently: treated like a silent no, the same
/// page is not filed again right away.
async fn stale_scopes(deps: &Deps, now: Timestamp) -> Result<HashSet<String>, EngineError> {
    let mut stale: HashSet<String> = HashSet::new();
    for key in deps
        .store
        .kv_keys(crate::proposals::STALE_PAGE_SCOPE_PREFIX)
        .await?
    {
        let Some(value) = deps.store.kv_get(&key).await? else {
            continue;
        };
        let Some(ts) = value
            .as_str()
            .and_then(|s| s.parse::<jiff::Timestamp>().ok())
        else {
            continue;
        };
        let age_days = now.duration_since(ts).as_hours() / 24;
        if age_days < crate::proposals::STALE_PAGE_SCOPE_DAYS
            && let Some(scope_key) = key.strip_prefix(crate::proposals::STALE_PAGE_SCOPE_PREFIX)
        {
            stale.insert(scope_key.to_string());
        }
    }
    Ok(stale)
}

/// Whether a declined scope's evidence has grown enough to try it again: at least twice
/// the item count it had at the decline.
fn growth_lifts(marked: usize, now: usize) -> bool {
    marked > 0 && now >= marked.saturating_mul(2)
}

/// The kv key of a scope's decline memory.
fn decline_key(scope_key: &str) -> String {
    format!("pages:declined:{scope_key}")
}

/// Remembers the model's decline of a candidate by scope key: the item count at the
/// decline. The candidate comes back only when its evidence has grown — at least twice
/// that count.
///
/// # Errors
///
/// [`EngineError::Store`] when the write fails.
pub(super) async fn remember_decline(
    deps: &Deps,
    scope_key: &str,
    items: usize,
) -> Result<(), EngineError> {
    let value = serde_json::json!({ "items": items });
    Ok(deps.store.kv_set(&decline_key(scope_key), &value).await?)
}

/// The item count a scope was declined at, if any. A mark that
/// does not parse reads as no mark — the candidate may come back and be declined again,
/// which rewrites the mark (no silent swallow).
///
/// # Errors
///
/// [`EngineError::Store`] when the read fails.
async fn declined_at(deps: &Deps, scope_key: &str) -> Result<Option<usize>, EngineError> {
    let Some(value) = deps.store.kv_get(&decline_key(scope_key)).await? else {
        return Ok(None);
    };
    match value.get("items").and_then(serde_json::Value::as_u64) {
        Some(items) => Ok(Some(items as usize)),
        None => {
            tracing::warn!(
                key = %decline_key(scope_key),
                "the decline mark does not parse; the candidate may come back"
            );
            Ok(None)
        }
    }
}

/// The scopes a change set's page ops name.
fn scopes_of(ops: &[ChangeOp]) -> Vec<String> {
    ops.iter()
        .filter_map(|op| match op {
            ChangeOp::CreatePage { scope, .. } => Some(scope.scope_key()),
            _ => None,
        })
        .collect()
}
