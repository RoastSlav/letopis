//! Phrasing a signal candidate into a page proposal: the one model call per candidate,
//! the outcomes, and the proposal's summary and evidence caps.

use super::super::context;
use super::super::prompt;
use super::super::prompt::MAX_CANDIDATE_ITEMS;
use super::super::reply;
use super::MAX_SIGNAL_CALLS;
use crate::deps::Deps;
use crate::error::EngineError;
use jiff::Timestamp;
use letopis_core::change::{ChangeOp, ChangeSet, RunKind};
use letopis_core::error::StoreError;
use letopis_core::ids::{ItemId, RunId};
use letopis_core::item::Item;
use letopis_core::model::{ModelRequest, Role};
use letopis_core::pages::MAX_QUESTION_CHARS;
use letopis_core::proposal::{MAX_EVIDENCE, MAX_SUMMARY_CHARS, NewProposal, ProposalKind};

/// What proposing a candidate ended in.
#[derive(Debug, PartialEq, Eq)]
pub enum ProposalOutcome {
    /// The card is live.
    Proposed,
    /// A card for the same scope and evidence is already live (the dedupe).
    Already,
    /// The model declined: it phrased nothing from the signal (an empty question list
    /// is a fine answer). Remembered by scope key; the candidate
    /// comes back when its evidence grows.
    Declined,
    /// The phrasing was not valid twice; the candidate waits for the next night.
    GaveUp,
    /// The proposal could not be added; logged, the night goes on with the rest.
    Skipped,
}

/// One model call (with one repair) phrases the candidate's standing question, and the
/// page proposal goes out with it (the user decides through the card). `source_run`
/// is the night's run id, recorded on the proposal. The question's `[n]` tokens become the
/// candidate items' titles in quotes; a number outside the candidate — or above the items
/// the prompt shows ([`MAX_CANDIDATE_ITEMS`]) — is
/// [`ProposalOutcome::GaveUp`] — the user never sees a bare number.
/// [`ProposalOutcome::Declined`] when the model phrased nothing from the signal;
/// [`ProposalOutcome::GaveUp`] when the reply was not valid twice — logged, never
/// retried, the candidate waits for the next night. `calls` counts the night's phrasing
/// calls against [`MAX_SIGNAL_CALLS`].
pub(super) async fn propose(
    deps: &Deps,
    candidate: &context::Candidate,
    now: Timestamp,
    calls: &mut u32,
    source_run: Option<RunId>,
) -> Result<ProposalOutcome, EngineError> {
    let question = match phrase(deps, candidate, calls).await? {
        PhraseOutcome::Phrased(question) => question,
        PhraseOutcome::Declined => return Ok(ProposalOutcome::Declined),
        PhraseOutcome::GaveUp => return Ok(ProposalOutcome::GaveUp),
    };
    // The user never sees an item number: the question names items as `[n]` tokens
    // and each becomes the item's title in quotes. A number outside the candidate's
    // items — or above [`MAX_CANDIDATE_ITEMS`], past what the prompt shows — drops
    // the proposal (logged), the way the knowledge build does.
    let question = crate::text::strip_refs_after_question(&question);
    let question = match crate::text::resolve_item_refs(question, |number| {
        if number > MAX_CANDIDATE_ITEMS {
            return None;
        }
        candidate
            .items
            .get(number.checked_sub(1)?)
            .map(|item| item.title.clone())
    }) {
        Some(question) => question,
        None => {
            tracing::warn!(
                "pages: the question names an item number outside the candidate; the candidate waits for the next night"
            );
            return Ok(ProposalOutcome::GaveUp);
        }
    };
    // The resolved question (titles in place of `[n]`) may now exceed the cap.
    // Cut at a word boundary, or drop with an info log — never fail the night.
    let Some(question) = cap_question(&question) else {
        return Ok(ProposalOutcome::Skipped);
    };
    let sensitivity =
        crate::context::sensitivity_of(&candidate.items).stricter(candidate.sensitivity);
    let change = ChangeSet {
        run: RunKind::Tidy,
        capture: None,
        ops: vec![ChangeOp::CreatePage {
            question: question.clone(),
            scope: candidate.scope.clone(),
            built_in: None,
            sensitivity,
            reason: format!("the signal: {}", candidate.label),
        }],
        role: None,
        model: None,
    };
    let proposal = NewProposal {
        kind: ProposalKind::Page,
        summary: proposal_summary(&question),
        evidence: evidence_of(&candidate.items),
        change,
        sensitivity,
        source_run,
    };
    match deps.store.add_proposal(proposal, now).await {
        Ok(_) => Ok(ProposalOutcome::Proposed),
        // The dedupe: a card for the same scope and evidence
        // is already live — "already proposed", not an error.
        Err(e) if is_dedupe_conflict(&e) => Ok(ProposalOutcome::Already),
        Err(e) => {
            tracing::warn!(
                error = %e,
                "pages: could not add the page proposal; the candidate is skipped"
            );
            Ok(ProposalOutcome::Skipped)
        }
    }
}

/// What phrasing a candidate ended in.
enum PhraseOutcome {
    /// The model phrased the standing question.
    Phrased(String),
    /// The model declined: an empty question list is a fine answer — this signal earns
    /// no page, and the decline is remembered by scope key.
    Declined,
    /// The reply was not valid twice (or the night's calls ran out); the candidate
    /// waits for the next night.
    GaveUp,
}

/// The candidate's standing question: one call on the `Role::Tidy` role (the Dreaming
/// role) at the strictest sensitivity of everything shown, with one repair
/// attempt when the reply cannot be parsed or nothing valid is left. `calls` counts the
/// night's phrasing calls against [`MAX_SIGNAL_CALLS`].
async fn phrase(
    deps: &Deps,
    candidate: &context::Candidate,
    calls: &mut u32,
) -> Result<PhraseOutcome, EngineError> {
    let (system, user) = prompt::render_question(std::slice::from_ref(candidate))?;
    let sensitivity =
        crate::context::sensitivity_of(&candidate.items).stricter(candidate.sensitivity);
    let mut bad_reply = String::new();
    let mut last_error = String::new();
    for attempt in 0..2 {
        if *calls >= MAX_SIGNAL_CALLS {
            tracing::info!("pages: the signals phase spent its calls; the candidate waits");
            break;
        }
        let message = crate::prompt::repair_message(&user, &bad_reply, &last_error, attempt);
        let request = ModelRequest {
            role: Role::Tidy,
            system: system.clone(),
            user: message,
            images: Vec::new(),
            json: true,
            reasoning: true,
            sensitivity,
        };
        *calls += 1;
        let text = deps.models.complete(request).await?.text;
        let parsed = match reply::parse_questions(&text) {
            Ok(parsed) => parsed,
            Err(e) => {
                bad_reply = text;
                last_error = e.to_string();
                continue;
            }
        };
        let (good, dropped) = reply::validate_questions(&parsed, 1);
        if parsed.questions.is_empty() {
            // An empty list is a fine answer: the model declined this candidate —
            // remembered by scope key, not given up on.
            return Ok(PhraseOutcome::Declined);
        }
        if good.is_empty() {
            bad_reply = text;
            last_error = dropped.join("; ");
            continue;
        }
        let question = good
            .into_iter()
            .next()
            .map(|q| q.question)
            .unwrap_or_default();
        return Ok(PhraseOutcome::Phrased(question));
    }
    tracing::warn!(
        error = %last_error,
        "the page question was not phrased; the candidate waits for the next night"
    );
    Ok(PhraseOutcome::GaveUp)
}

/// The proposal's summary: "Keep a page on <question>?", cut to the cap. A question
/// that already ends in "?" or "？" keeps exactly one — the trailing question marks
/// (and the spaces around them) are trimmed before the card adds its own.
#[must_use]
pub fn proposal_summary(question: &str) -> String {
    let mut base = question.trim_end();
    while let Some(stripped) = base.strip_suffix('?').or_else(|| base.strip_suffix('？')) {
        base = stripped.trim_end();
    }
    let full = format!("Keep a page on {base}?");
    full.chars().take(MAX_SUMMARY_CHARS).collect()
}

/// Caps a resolved question to [`MAX_QUESTION_CHARS`] at a word boundary. Returns
/// `None` when it cannot be cut cleanly (so the caller can drop it with a log).
fn cap_question(question: &str) -> Option<String> {
    let text = question.trim();
    if text.chars().count() <= MAX_QUESTION_CHARS {
        return Some(text.to_string());
    }
    let taken: String = text.chars().take(MAX_QUESTION_CHARS).collect();
    let cut = match taken.rfind(char::is_whitespace) {
        Some(index) if index > 0 => taken[..index].trim_end().to_string(),
        _ => {
            tracing::info!(
                "pages: the resolved question was over the cap and could not be cut; dropped"
            );
            return None;
        }
    };
    if cut.is_empty() {
        tracing::info!(
            "pages: the resolved question was over the cap and could not be cut; dropped"
        );
        return None;
    }
    tracing::info!("pages: the resolved question was over the cap and was cut at a word boundary");
    Some(cut)
}

/// The evidence ids of a candidate's items, at most [`MAX_EVIDENCE`] — the proposal
/// cap: a bigger cluster would fail the proposal's validation
/// and hold the night. The prompt counts the rest.
#[must_use]
pub fn evidence_of(items: &[Item]) -> Vec<ItemId> {
    items
        .iter()
        .map(|item| item.id)
        .take(MAX_EVIDENCE)
        .collect()
}

/// The store refusal that means "already live".
fn is_dedupe_conflict(error: &StoreError) -> bool {
    matches!(error, StoreError::Conflict(_))
}

#[cfg(test)]
mod tests {
    use super::{evidence_of, proposal_summary};
    use letopis_core::ids::ItemId;
    use letopis_core::item::{Item, ItemKind, Origin, Provenance, Sensitivity};
    use letopis_core::proposal::MAX_EVIDENCE;

    #[test]
    fn trailing_refs_after_question_are_dropped() {
        let q = crate::text::strip_refs_after_question("What remains to do? [1] [2] [3]");
        let q = crate::text::resolve_item_refs(q, |_| Some("x".to_string())).unwrap();
        assert_eq!(proposal_summary(&q), "Keep a page on What remains to do?");

        // Refs inside the sentence still resolve.
        let q = crate::text::strip_refs_after_question("What about [1]? [2]");
        let q = crate::text::resolve_item_refs(q, |n| (n == 1).then(|| "the faucet".to_string()))
            .unwrap();
        assert_eq!(q, "What about \"the faucet\"?");
    }

    /// A minimal live item; the test only needs its id.
    fn item() -> Item {
        Item {
            id: ItemId::new(),
            kind: ItemKind::Note,
            title: "a note".to_string(),
            body: String::new(),
            url: None,
            price: None,
            status: ItemKind::Note.default_status(),
            strength: None,
            due: None,
            due_time: None,
            acquired: None,
            warranty_until: None,
            repeat: None,
            waiting_on: None,
            aliases: Vec::new(),
            project: None,
            person: None,
            topics: Vec::new(),
            provenance: Provenance::Stated,
            origin: Origin::Said,
            dormant: false,
            dormant_since: None,
            sensitivity: Sensitivity::Normal,
            captures: Vec::new(),
            created_at: "2026-12-01T10:00:00Z".parse().unwrap(),
            updated_at: "2026-12-01T10:00:00Z".parse().unwrap(),
        }
    }

    /// The evidence cap — a cluster bigger than the proposal cap
    /// carries at most [`MAX_EVIDENCE`] ids, so the proposal validates instead of
    /// failing the night; a smaller one carries all of its items.
    #[test]
    fn the_evidence_cap_holds_the_proposal_cap() {
        let many: Vec<Item> = (0..MAX_EVIDENCE + 2).map(|_| item()).collect();
        assert_eq!(evidence_of(&many).len(), MAX_EVIDENCE);
        let few: Vec<Item> = (0..2).map(|_| item()).collect();
        assert_eq!(evidence_of(&few).len(), 2);
    }

    /// A question ending in "?" renders with exactly one — no doubled "??".
    #[test]
    fn a_trailing_question_mark_is_not_doubled() {
        assert_eq!(
            proposal_summary("What is waiting on money?"),
            "Keep a page on What is waiting on money?"
        );
        assert_eq!(
            proposal_summary("What is waiting on money??"),
            "Keep a page on What is waiting on money?"
        );
        assert_eq!(
            proposal_summary("What is waiting on money? "),
            "Keep a page on What is waiting on money?"
        );
        // Full-width question mark (and trailing space) also gets exactly one.
        assert_eq!(
            proposal_summary("What is waiting on money？"),
            "Keep a page on What is waiting on money?"
        );
        assert_eq!(
            proposal_summary("What is waiting on money？ "),
            "Keep a page on What is waiting on money?"
        );
    }
}
