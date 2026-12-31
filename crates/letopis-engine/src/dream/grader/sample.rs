//! Sampling this night's Dreaming outputs for the grader: the tidy
//! changes and the new proposals made since the dream run started (the run's own
//! start — last night's outputs are not this night's),
//! **all Normal only** — an output with a `Sensitive` item in it (or its
//! evidence/targets) is never sampled — at most [`SAMPLE_SIZE`] of them,
//! newest first. Outputs with nothing to check are never sampled either:
//! a topic merge, a collection create or a removal names no live
//! item the filter could vouch for. The model refers to them only by their
//! numbers (rule R12); the data stays next to the lines.

use crate::deps::Deps;
use crate::dream::grades::WHAT_CAP;
use crate::error::EngineError;
use jiff::Timestamp;
use letopis_core::change::{ChangeOp, ItemRef, RunKind};
use letopis_core::ids::{ItemId, RunId};
use letopis_core::item::Sensitivity;
use letopis_core::proposal::{ProposalKind, ProposalState, op_targets};
use std::collections::BTreeMap;

/// The sample: at most this many outputs a night (5).
pub const SAMPLE_SIZE: usize = 5;
/// How many recent tidy runs are scanned (a cap on the work, not a goal).
const RUN_SCAN: u32 = 20;
/// How many change-log rows are scanned in total across those runs.
const CHANGE_SCAN: usize = 60;
/// How many offerable proposals are scanned; past that the oldest fill the read
/// and the newest (last night's) may be missed — a bounded read, generous in
/// practice (the user decides the cards daily).
const PROPOSAL_SCAN: u32 = 100;

/// One output the grader may grade: a numbered line for the prompt (rule R12).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Sampled {
    /// The number the prompt shows it as (1-based).
    pub number: usize,
    /// One line describing the output: shown to the model and stored as the
    /// grade's `what` (within [`WHAT_CAP`]).
    pub what: String,
}

/// A candidate before the Sensitive filter and the cut to [`SAMPLE_SIZE`].
struct Candidate {
    /// When the output was applied or created (the sort key, newest first).
    at: Timestamp,
    /// The items whose sensitivity must be `Normal`: any `Sensitive` among them
    /// takes the output out of the sample. An id that cannot be read counts as
    /// `Sensitive` — fail closed.
    check: Vec<ItemId>,
    /// What the output is, described once the items behind it are loaded.
    source: Source,
}

/// Where a candidate comes from: a change-log row of a tidy run, or a proposal.
enum Source {
    /// A change-log row: the operation. Boxed — a `ChangeOp` is far larger than
    /// the proposal variant, and the enum would carry that size on every candidate
    /// (clippy::large_enum_variant).
    Change { op: Box<ChangeOp> },
    /// A proposal: its kind and summary.
    Proposal { kind: ProposalKind, summary: String },
}

/// Samples this night's Dreaming outputs for the grader at `now`: the tidy
/// changes and the new proposals made since the run started (`since` — the
/// dream run's own start; last night's outputs, made
/// after the *previous* run's start, are not this night's), the all-Normal ones
/// only, newest first, at most [`SAMPLE_SIZE`].
///
/// # Errors
///
/// [`EngineError::Store`] with any store failure while reading.
pub async fn sample(
    deps: &Deps,
    now: Timestamp,
    since: Timestamp,
) -> Result<Vec<Sampled>, EngineError> {
    let mut candidates = tidy_candidates(deps, since).await?;
    candidates.extend(proposal_candidates(deps, now, since).await?);
    if candidates.is_empty() {
        return Ok(Vec::new());
    }
    // Every item behind every candidate in one read, for the titles (the lines)
    // and the sensitivities (the filter).
    let mut ids: Vec<ItemId> = Vec::new();
    for candidate in &candidates {
        ids.extend(candidate.check.iter().copied());
    }
    ids.sort_unstable();
    ids.dedup();
    let items = deps.store.items_by_id(&ids).await?;
    let mut titles: BTreeMap<ItemId, String> = BTreeMap::new();
    let mut sensitivities: BTreeMap<ItemId, Sensitivity> = BTreeMap::new();
    for item in &items {
        titles.insert(item.id, item.title.clone());
        sensitivities.insert(item.id, item.sensitivity);
    }
    // The all-Normal ones only: a candidate whose every checked item is
    // Normal stays; one with a Sensitive (or an unreadable) item drops. An output
    // with nothing to check is never sampled: an empty check list
    // would pass `.all()` vacuously — there is no sensitivity to vouch for.
    let mut kept: Vec<(Timestamp, String)> = Vec::new();
    for candidate in candidates {
        if candidate.check.is_empty() {
            continue;
        }
        let all_normal = candidate.check.iter().all(|id| {
            sensitivities
                .get(id)
                .is_some_and(|sensitivity| *sensitivity == Sensitivity::Normal)
        });
        if !all_normal {
            continue;
        }
        let what = match candidate.source {
            Source::Change { op } => describe_change(&op, &titles),
            Source::Proposal { kind, summary } => {
                format!("proposal ({}): {summary}", kind.as_str())
            }
        };
        kept.push((candidate.at, what));
    }
    // Newest first (a stable sort keeps the collection order on ties), at most
    // SAMPLE_SIZE, numbered from 1 for the prompt (rule R12).
    kept.sort_by_key(|(at, _)| std::cmp::Reverse(*at));
    kept.truncate(SAMPLE_SIZE);
    Ok(kept
        .into_iter()
        .enumerate()
        .map(|(index, (_, what))| Sampled {
            number: index + 1,
            what: what.chars().take(WHAT_CAP).collect(),
        })
        .collect())
}

/// The tidy runs made since the window's lower bound (the run's start) and their
/// change-log rows, newest run first: every row of a run that is not undone and
/// changed something is a candidate, up to [`CHANGE_SCAN`] rows in total. The runs
/// are read in one batched call — the same filter, the same order and the same cap.
async fn tidy_candidates(deps: &Deps, since: Timestamp) -> Result<Vec<Candidate>, EngineError> {
    let runs = deps
        .store
        .recent_runs(Some(RunKind::Tidy), RUN_SCAN)
        .await?;
    let mut wanted: Vec<RunId> = Vec::new();
    for run in &runs {
        if run.at >= since && !run.undone && run.changes != 0 {
            wanted.push(run.run);
        }
    }
    let mut candidates = Vec::new();
    for record in deps.store.runs_changes(&wanted).await? {
        if candidates.len() >= CHANGE_SCAN {
            break;
        }
        // Outputs the grader never samples: a topic merge or a
        // collection create names no item the all-Normal filter could vouch
        // for — the row's item is incidental (the retagged one), not what the
        // change did — and a removal's item is gone (removed), so there is
        // nothing live to show the grader or verify against.
        if matches!(
            record.op,
            ChangeOp::MergeTopics { .. }
                | ChangeOp::CreateCollection { .. }
                | ChangeOp::Remove { .. }
        ) {
            continue;
        }
        let mut check: Vec<ItemId> = Vec::new();
        if let Some(item) = record.item {
            check.push(item);
        }
        check.extend(op_targets(&record.op));
        check.sort_unstable();
        check.dedup();
        candidates.push(Candidate {
            at: record.at,
            check,
            source: Source::Change {
                op: Box::new(record.op),
            },
        });
    }
    Ok(candidates)
}

/// The offerable proposals created since the window's lower bound (the run's
/// start): the `Open` ones (a deferred card is decided, not new), each with its
/// evidence and change targets as the items to check. Oldest first from the
/// store; the sort below reorders.
async fn proposal_candidates(
    deps: &Deps,
    now: Timestamp,
    since: Timestamp,
) -> Result<Vec<Candidate>, EngineError> {
    let proposals = deps.store.open_proposals(PROPOSAL_SCAN, now).await?;
    let mut candidates = Vec::new();
    for proposal in proposals {
        // The proposal's own sensitivity counts: it is the
        // strictest level of everything the proposal carries, so a Sensitive
        // proposal never reaches the grader — even when its evidence reads
        // Normal. A deferred card is decided, not new; an old one is not last
        // night's.
        if proposal.state != ProposalState::Open
            || proposal.sensitivity != Sensitivity::Normal
            || proposal.created_at < since
        {
            continue;
        }
        let mut check: Vec<ItemId> = proposal.evidence.clone();
        for op in &proposal.change.ops {
            check.extend(op_targets(op));
        }
        check.sort_unstable();
        check.dedup();
        candidates.push(Candidate {
            at: proposal.created_at,
            check,
            source: Source::Proposal {
                kind: proposal.kind,
                summary: proposal.summary,
            },
        });
    }
    Ok(candidates)
}

/// One change-log row as a prompt line: what the operation did to the item(s) it
/// names, with the tidier's reason. Titles come from the loaded items; an item
/// that cannot be read is "an item" (the line stays useful, never an id).
fn describe_change(op: &ChangeOp, titles: &BTreeMap<ItemId, String>) -> String {
    let title = |id: Option<ItemId>| {
        id.and_then(|id| titles.get(&id))
            .cloned()
            .unwrap_or_else(|| "an item".to_string())
    };
    let described = match op {
        ChangeOp::Create { draft, .. } => {
            format!("created {} \"{}\"", draft.kind, draft.title)
        }
        ChangeOp::Update { id, .. } => format!("updated \"{}\"", title(Some(*id))),
        ChangeOp::Remove { id, .. } => format!("removed \"{}\"", title(Some(*id))),
        ChangeOp::Link { from, to, .. } => {
            format!(
                "linked \"{}\" to \"{}\"",
                ref_title(from, titles),
                ref_title(to, titles)
            )
        }
        ChangeOp::MergeTopics { from, into, .. } => {
            let topics: Vec<String> = from.iter().map(ToString::to_string).collect();
            format!("merged the topics {} into {into}", topics.join(", "))
        }
        ChangeOp::CreateCollection { name, .. } => format!("created the collection \"{name}\""),
        ChangeOp::AddToCollection { item, .. } => {
            format!("added \"{}\" to a collection", ref_title(item, titles))
        }
        ChangeOp::RemoveFromCollection { item, .. } => {
            format!("removed \"{}\" from a collection", title(Some(*item)))
        }
        // Pages are derived views, not items: the line names the page, never an
        // id — the grader vouches for the evidence items, not for the view.
        ChangeOp::CreatePage { .. } => "created a page".to_string(),
        ChangeOp::UpdatePage { .. } => "updated a page".to_string(),
        // The user marker: the line names the change, never an id.
        ChangeOp::SetOwner { .. } => "marked the owner".to_string(),
        // The leftover evidence op: the line names the item, never an id.
        ChangeOp::DropEvidence { item, .. } => {
            format!("removed a leftover source from \"{}\"", title(Some(*item)))
        }
    };
    // The tidier's reason is the claim being graded; it rides the line (capped).
    format!("{described} — {}", op.reason())
}

/// The title of an operation's item reference: the stored item's title, or "a new
/// item" for a ref created earlier in the same run.
fn ref_title(reference: &ItemRef, titles: &BTreeMap<ItemId, String>) -> String {
    match reference {
        ItemRef::Existing(id) => titles
            .get(id)
            .cloned()
            .unwrap_or_else(|| "an item".to_string()),
        ItemRef::New(_) => "a new item".to_string(),
    }
}

/// The sample's pieces: the check set's shape and the description's no-id rule.
#[cfg(test)]
mod tests {
    use super::*;

    /// The item a record checks is the record's item plus its op's targets,
    /// sorted and deduplicated.
    #[test]
    fn the_check_set_covers_the_item_and_targets() {
        let id = ItemId::new();
        let op = ChangeOp::Update {
            id,
            patch: Default::default(),
            reason: "x".into(),
        };
        let mut check: Vec<ItemId> = vec![id];
        check.extend(op_targets(&op));
        check.sort_unstable();
        check.dedup();
        assert_eq!(check, vec![id]);
    }

    /// A description never leaks a raw id: an unreadable item is "an item".
    #[test]
    fn a_description_never_names_an_unknown_id() {
        let op = ChangeOp::Remove {
            id: ItemId::new(),
            reason: "a duplicate".into(),
        };
        let line = describe_change(&op, &BTreeMap::new());
        assert!(line.starts_with("removed \"an item\""), "{line}");
        assert!(line.ends_with("— a duplicate"), "{line}");
    }
}
