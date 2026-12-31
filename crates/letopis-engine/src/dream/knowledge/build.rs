//! Building the proposals from a validated reply: each becomes a
//! [`NewProposal`] with its evidence, its change (or none — a note), and the strictest
//! sensitivity of its evidence, and goes into the store. The summary's `[n]` tokens
//! become the items' titles in quotes — a number outside the proposal's two items
//! drops it (logged). The store refuses a
//! duplicate of a live proposal (a [`StoreError::Conflict`]) — that is "already proposed",
//! and the proposal is skipped, not an error (the dedupe rule).
//!
//! Extra checks: a Stale proposal must name the newer item
//! that supersedes it, and the engine checks it really is newer (`created_at`) and fits
//! (same kind, or same person or project) — otherwise the proposal is stored as a note
//! with an empty change; a Link proposal is skipped when the two items are already
//! linked or one item is the other's project (already known); Confirmed items are never
//! changed — their proposals stay notes. A
//! live Thing the model names as the same object proves an open want stale on its own
//! — the user already has it — so the newer/fits bar does not apply to that pair. A
//! proposal must also anchor to at least one **window** item: two older items
//! found only by search are not tonight's news.

use crate::deps::Deps;
use crate::dream::knowledge::reply::{MAX_EVIDENCE, SUMMARY_CAP, Validated};
use crate::error::EngineError;
use jiff::Timestamp;
use letopis_core::change::{ChangeOp, ChangeSet, ItemPatch, ItemRef, Relation, RunKind};
use letopis_core::error::StoreError;
use letopis_core::ids::{ItemId, RunId};
use letopis_core::item::{Item, ItemKind, ItemStatus, Provenance};
use letopis_core::proposal::{NewProposal, ProposalKind};
use std::collections::BTreeSet;

/// Longest an operation's reason may be (a short status line, R13).
const REASON_CAP: usize = 200;

/// What the night stored, per kind (the dream report's line).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Counts {
    /// Link proposals stored.
    pub link: usize,
    /// Contradiction proposals stored.
    pub contradiction: usize,
    /// Stale proposals stored.
    pub stale: usize,
}

impl Counts {
    /// How many proposals were stored in total.
    #[must_use]
    pub fn total(&self) -> usize {
        self.link + self.contradiction + self.stale
    }
}

/// What one night's build did: what it stored, what a check dropped and what the store
/// already had live.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct BuildReport {
    /// What was stored, per kind.
    pub counts: Counts,
    /// Proposals dropped by a check before storing (an unknown number — which the reply
    /// validation already rules out — a closed stale target, an already linked pair).
    pub dropped: usize,
    /// Proposals the store already had live (a [`StoreError::Conflict`]).
    pub already: usize,
}

impl BuildReport {
    /// The report line for the dream report: what the night proposed, per kind.
    #[must_use]
    pub fn detail(&self) -> String {
        let mut parts: Vec<String> = Vec::new();
        if self.counts.link > 0 {
            parts.push(crate::text::plural_word(self.counts.link, "link"));
        }
        if self.counts.contradiction > 0 {
            parts.push(crate::text::plural_word(
                self.counts.contradiction,
                "contradiction",
            ));
        }
        if self.counts.stale > 0 {
            // "stale" stays an adjective, like the tidy trace's "3 refiled".
            parts.push(format!("{} stale", self.counts.stale));
        }
        if parts.is_empty() {
            "knowledge: no proposals".to_string()
        } else {
            format!("knowledge: {}.", parts.join(" · "))
        }
    }
}

/// Stores every validated proposal, one by one: a check that drops it (an already linked
/// pair, a summary naming a number outside the pair, a closed stale target) or the
/// store's dedupe (already proposed) skips it; any other store failure ends the pass
/// with an error. `source_run` is the night's run id, recorded on every stored proposal.
///
/// # Errors
///
/// [`EngineError::Store`] with any store failure that is not a dedupe Conflict or an
/// invalid input the build itself produced.
pub async fn store_all(
    deps: &Deps,
    validated: &[Validated],
    shown: &[Item],
    window: &BTreeSet<ItemId>,
    now: Timestamp,
    source_run: Option<RunId>,
) -> Result<BuildReport, EngineError> {
    let mut report = BuildReport::default();
    for proposal in validated {
        let Some(build) = build_one(deps, proposal, shown, window).await? else {
            report.dropped += 1;
            continue;
        };
        let evidence = build.evidence;
        if evidence.len() > MAX_EVIDENCE {
            tracing::warn!("knowledge: a proposal carried too much evidence; dropped");
            report.dropped += 1;
            continue;
        }
        let sensitivity = crate::context::sensitivity_of(&build.evidence_items);
        let new = NewProposal {
            kind: proposal.kind,
            // The summary as the user sees it: every `[n]` token replaced with the
            // item's title in quotes ([`build_one`]).
            summary: build.summary,
            evidence,
            change: build.change,
            sensitivity,
            source_run,
        };
        match deps.store.add_proposal(new, now).await {
            Ok(_) => match proposal.kind {
                ProposalKind::Link => report.counts.link += 1,
                ProposalKind::Contradiction => report.counts.contradiction += 1,
                ProposalKind::Stale => report.counts.stale += 1,
                // Not this module's kind: page proposals come from the pages module,
                // same-person ones from the same_person module.
                ProposalKind::ProjectSummary | ProposalKind::Page | ProposalKind::SamePerson => {}
            },
            // The dedupe: an open, deferred or rejected
            // proposal with the same kind and evidence is already live — "already
            // proposed", not an error.
            Err(StoreError::Conflict(_)) => {
                tracing::info!(
                    kind = proposal.kind.as_str(),
                    "knowledge: the proposal is already live; skipped"
                );
                report.already += 1;
            }
            // The build validated what it could; a refusal here is a bug in the build,
            // not in the night: log it and drop the one proposal.
            Err(StoreError::Invalid(e)) => {
                tracing::warn!(error = %e, "knowledge: the store refused a proposal; dropped");
                report.dropped += 1;
            }
            Err(e) => return Err(EngineError::Store(e)),
        }
    }
    Ok(report)
}

/// One proposal's evidence and change, ready to store; `None` when a check drops it.
struct Built {
    /// The evidence item ids, subject first.
    evidence: Vec<ItemId>,
    /// The evidence items themselves (for the proposal's sensitivity).
    evidence_items: Vec<Item>,
    /// What Accept would apply; empty for a note-only proposal.
    change: ChangeSet,
    /// The summary as the user sees it: the `[n]` tokens replaced with titles.
    summary: String,
}

/// Builds one proposal, or `None` when a check drops it. The rules:
/// - **Any kind:** dropped when neither item is a window item — two older items
///   found only by search are not tonight's news; the summary's `[n]` tokens become
///   the items' titles, and a number outside the proposal's two items drops it.
/// - **Link:** skipped when the two items are already linked or one item is the other's
///   project (already known); the change is a `Link` op
///   (`about` — the database knows no other "belongs together" relation), or empty when
///   either item is Confirmed.
/// - **Contradiction:** always a note — the summary names both items, nothing changes.
/// - **Stale:** dropped when the target is closed or removed; the change closes the
///   target with the status its kind allows only when the second item really is newer
///   and fits — or when the second item is a live Thing proving an
///   open want stale — and never when the target is Confirmed.
async fn build_one(
    deps: &Deps,
    proposal: &Validated,
    shown: &[Item],
    window: &BTreeSet<ItemId>,
) -> Result<Option<Built>, EngineError> {
    let [first_no, second_no] = proposal.numbers;
    let (Some(first), Some(second)) = (
        crate::prompt::item_at(shown, first_no),
        crate::prompt::item_at(shown, second_no),
    ) else {
        // The reply validation already ruled this out; a number that vanished here is a
        // bug in the shown list, and the proposal drops.
        tracing::warn!(
            kind = proposal.kind.as_str(),
            "knowledge: a proposal names an item that is not in the list; dropped"
        );
        return Ok(None);
    };
    // A proposal must anchor to at least one window item. Two older items found
    // only by the search are not tonight's news, so the proposal drops.
    if !window.contains(&first.id) && !window.contains(&second.id) {
        tracing::info!(
            kind = proposal.kind.as_str(),
            "knowledge: a proposal of two older items is not tonight's news; dropped"
        );
        return Ok(None);
    }
    // The user never sees an item number: the summary names items as `[n]` tokens
    // and each becomes the item's title in quotes. A number outside the proposal's
    // two items drops the proposal (logged) — the user would see a number that
    // names nothing they were shown.
    let summary = match crate::text::resolve_item_refs(&proposal.summary, |number| {
        if number == first_no {
            Some(first.title.clone())
        } else if number == second_no {
            Some(second.title.clone())
        } else {
            None
        }
    }) {
        Some(summary) => crate::text::cut(&summary, SUMMARY_CAP),
        None => {
            tracing::warn!(
                kind = proposal.kind.as_str(),
                "knowledge: a summary names an item number outside the proposal; dropped"
            );
            return Ok(None);
        }
    };
    let evidence = vec![first.id, second.id];
    let evidence_items = vec![first.clone(), second.clone()];
    let change = match proposal.kind {
        ProposalKind::Link => {
            if already_linked(deps, first, second).await? {
                tracing::info!(
                    "knowledge: the two items are already linked; the proposal is skipped"
                );
                return Ok(None);
            }
            if first.project == Some(second.id) || second.project == Some(first.id) {
                // One item is the other's project — the database already knows the
                // membership; proposing the pair asks the user about what is true.
                tracing::info!(
                    "knowledge: one item is the other's project; the proposal is skipped"
                );
                return Ok(None);
            }
            if first.provenance == Provenance::Confirmed
                || second.provenance == Provenance::Confirmed
            {
                // a confirmed item is never changed without asking; the proposal
                // stays a note the user can still see.
                note()
            } else {
                ChangeSet {
                    run: RunKind::Tidy,
                    capture: None,
                    ops: vec![ChangeOp::Link {
                        from: ItemRef::Existing(first.id),
                        to: ItemRef::Existing(second.id),
                        relation: Relation::About,
                        reason: reason(&summary),
                    }],
                    role: None,
                    model: None,
                }
            }
        }
        ProposalKind::Contradiction => note(),
        ProposalKind::Stale => {
            // Skip closed/removed items as stale targets — the proposal is
            // dropped, not stored as a note.
            if stale_target_closed(first) {
                tracing::info!("knowledge: a stale proposal targets a closed item; dropped");
                return Ok(None);
            }
            stale_change(first, second, &summary)
        }
        ProposalKind::ProjectSummary => {
            // Not this module's kind: the summaries module proposes those.
            return Ok(None);
        }
        ProposalKind::Page => {
            // Not this module's kind: the pages module proposes those.
            return Ok(None);
        }
        ProposalKind::SamePerson => {
            // Not this module's kind: the same_person module scores and proposes those.
            return Ok(None);
        }
    };
    Ok(Some(Built {
        evidence,
        evidence_items,
        change,
        summary,
    }))
}

/// The stale change: the change closes the target only when the second item
/// really is newer and fits the target, and the target is not Confirmed. Otherwise
/// the proposal stays a note with an empty change. A **live
/// Thing** the model names as the same object proves an open Intention or Task stale on
/// its own — the user already has the object, so the want drops. The Thing is the
/// proof, so the newer-and-fits bar does not apply (the Thing may predate the want, and
/// the kinds differ by design); a sold or gone Thing proves nothing. (The closed-target
/// drop happens before this call, in [`build_one`].)
fn stale_change(first: &Item, second: &Item, summary: &str) -> ChangeSet {
    // A live Thing (owned, lent or broken — the user still has it) the model
    // names as the same object as an open Intention or Task proves the want stale.
    let thing_proves = second.kind == ItemKind::Thing
        && second.status.is_live()
        && matches!(first.kind, ItemKind::Intention | ItemKind::Task);
    let newer = thing_proves || (second.created_at > first.created_at && fits(first, second));
    let status = closing_status(first.kind);
    match (newer, status) {
        (true, Some(status)) if first.provenance != Provenance::Confirmed => ChangeSet {
            run: RunKind::Tidy,
            capture: None,
            ops: vec![ChangeOp::Update {
                id: first.id,
                patch: ItemPatch {
                    status: Some(status),
                    ..ItemPatch::default()
                },
                reason: reason(summary),
            }],
            role: None,
            model: None,
        },
        _ => note(),
    }
}

/// Whether a stale target is closed or removed (skip those; [`ItemStatus::is_live`]
/// is false for every closed status, `Removed` included).
fn stale_target_closed(item: &Item) -> bool {
    !item.status.is_live()
}

/// Whether the newer item fits the one it supersedes: the
/// same kind, or the same person, or the same project. A stale **Project** is stricter:
/// "a newer project exists" is not enough — two projects may be unrelated — so a
/// Project target only fits through the same person or the same project.
fn fits(first: &Item, second: &Item) -> bool {
    let same_person = first.person.is_some() && first.person == second.person;
    let same_project = first.project.is_some() && first.project == second.project;
    if first.kind == ItemKind::Project {
        return same_person || same_project;
    }
    first.kind == second.kind || same_person || same_project
}

/// The status a superseded item gets, per kind: a task or intention is let go
/// (`dropped`), a decision is `superseded`, an event `cancelled`, a note or project
/// `done` ("no longer current"). A person is never closed this way — `None`, so the
/// proposal stays a note. A thing is never closed this way either: a newer
/// thing does not say the old one was sold or lost — `None` keeps the proposal a note.
fn closing_status(kind: ItemKind) -> Option<ItemStatus> {
    match kind {
        ItemKind::Task | ItemKind::Intention => Some(ItemStatus::Dropped),
        ItemKind::Decision => Some(ItemStatus::Superseded),
        ItemKind::Event => Some(ItemStatus::Cancelled),
        ItemKind::Note | ItemKind::Project => Some(ItemStatus::Done),
        ItemKind::Person | ItemKind::Thing => None,
    }
}

/// Whether the two items are already linked, in either direction (skip a Link proposal for an already linked pair).
async fn already_linked(deps: &Deps, first: &Item, second: &Item) -> Result<bool, EngineError> {
    let links = deps.store.links(first.id).await?;
    Ok(links.iter().any(|link| {
        (link.from == first.id && link.to == second.id)
            || (link.from == second.id && link.to == first.id)
    }))
}

/// An empty change set: a note-only proposal.
fn note() -> ChangeSet {
    ChangeSet::new(RunKind::Tidy, None)
}

/// The op's reason: the summary, cut char-safely to [`REASON_CAP`] (R13).
fn reason(summary: &str) -> String {
    summary.chars().take(REASON_CAP).collect()
}
