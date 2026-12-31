//! Contract: proposals. The queue the user decides through a Discord
//! card: add, open, get, decide, the dedupe rule and the 7-day
//! re-offer of a deferred one. The
//! later tests live in [`later`], the same-person ones in
//! [`same_person`], both re-exported here.

use super::{FullStore, T0, T1, apply_ops, create_one};
use crate::fixtures::ts;
use letopis_core::change::{ChangeSet, RunKind};
use letopis_core::error::StoreError;
use letopis_core::ids::{ItemId, ProposalId, RunId};
use letopis_core::item::{ItemKind, Sensitivity};
use letopis_core::proposal::{
    MAX_EVIDENCE, MAX_SUMMARY_CHARS, NewProposal, ProposalKind, ProposalState,
};

mod about;
mod accepted;
mod later;
mod same_person;
mod stale;
pub use about::*;
pub use accepted::*;
pub use later::*;
pub use same_person::*;
pub use stale::*;

const T7: &str = "2026-12-15T10:00:00Z";

/// A note-only `Link` proposal over `evidence`.
fn proposal(evidence: &[ItemId]) -> NewProposal {
    NewProposal {
        kind: ProposalKind::Link,
        summary: "Link the dentist task to Ivan".to_string(),
        evidence: evidence.to_vec(),
        change: ChangeSet::new(RunKind::Tidy, None),
        sensitivity: Sensitivity::Normal,
        source_run: None,
    }
}

/// One live item through a change set: the stale check and the apply need a real item.
async fn one_item(s: &impl FullStore) -> ItemId {
    create_one(s, ItemKind::Task, "Call the dentist", T0).await
}

/// Add, get, open and decide round-trip: a fresh proposal is `Open`, `open` lists it
/// oldest first, and `decide` sets the state and the decision time.
pub async fn add_get_open_decide(s: &impl FullStore) {
    let a = ItemId::new();
    let b = ItemId::new();
    let first = s.add_proposal(proposal(&[a]), ts(T0)).await.unwrap();
    let second = s.add_proposal(proposal(&[b]), ts(T1)).await.unwrap();
    assert_eq!(first.state, ProposalState::Open);
    assert_eq!(first.decided_at, None);
    assert_eq!(first.created_at, ts(T0));
    assert_eq!(first.evidence, vec![a]);
    // Get returns it as stored; an unknown id is `None`.
    let got = s.get_proposal(first.id).await.unwrap().expect("added");
    assert_eq!(got.id, first.id);
    assert_eq!(
        s.get_proposal(ProposalId::new()).await.unwrap(),
        None,
        "an unknown proposal is None"
    );
    // Open lists both, oldest first.
    let open = s.open_proposals(10, ts(T1)).await.unwrap();
    assert_eq!(open.len(), 2);
    assert_eq!(open[0].id, first.id);
    assert_eq!(open[1].id, second.id);
    // Open is bounded by the limit.
    assert_eq!(s.open_proposals(1, ts(T1)).await.unwrap().len(), 1);
    // Decide: the state and the time land, and the proposal leaves the open list.
    let decided = s
        .decide_proposal(first.id, ProposalState::Accepted, ts(T1))
        .await
        .unwrap();
    assert_eq!(decided.state, ProposalState::Accepted);
    assert_eq!(decided.decided_at, Some(ts(T1)));
    let open = s.open_proposals(10, ts(T1)).await.unwrap();
    assert_eq!(open.len(), 1, "an accepted proposal is not offered again");
    assert_eq!(open[0].id, second.id);
    // The dreaming run that produced a proposal round-trips: added
    // with a `source_run`, it comes back through add, get and open with it.
    let run = RunId::new();
    let mut with_run = proposal(&[ItemId::new()]);
    with_run.source_run = Some(run);
    let added = s.add_proposal(with_run, ts(T1)).await.unwrap();
    assert_eq!(added.source_run, Some(run));
    let fetched = s.get_proposal(added.id).await.unwrap().expect("added");
    assert_eq!(fetched.source_run, Some(run), "get round-trips it");
    let open = s.open_proposals(10, ts(T1)).await.unwrap();
    let offered = open.iter().find(|p| p.id == added.id).expect("offered");
    assert_eq!(offered.source_run, Some(run), "open round-trips it");
}

/// The dedupe rule: the same kind and the same sorted evidence set
/// never goes live twice — over open, deferred **and rejected** proposals; the evidence
/// order does not matter, and an accepted proposal does not block.
pub async fn dedupe_covers_open_deferred_and_rejected(s: &impl FullStore) {
    let a = ItemId::new();
    let b = ItemId::new();
    let c = ItemId::new();
    let d = ItemId::new();
    let e = ItemId::new();
    // An open one blocks, however the evidence is ordered.
    s.add_proposal(proposal(&[a]), ts(T0)).await.unwrap();
    let err = s.add_proposal(proposal(&[a]), ts(T0)).await.unwrap_err();
    assert!(
        matches!(err, StoreError::Conflict(_)),
        "a live proposal with the same evidence is a Conflict: {err:?}"
    );
    // A deferred one blocks.
    let deferred = s.add_proposal(proposal(&[b]), ts(T0)).await.unwrap();
    s.decide_proposal(deferred.id, ProposalState::Deferred, ts(T0))
        .await
        .unwrap();
    let err = s.add_proposal(proposal(&[b]), ts(T0)).await.unwrap_err();
    assert!(matches!(err, StoreError::Conflict(_)), "{err:?}");
    // A rejected one blocks too: a rejected idea is never offered again.
    let rejected = s.add_proposal(proposal(&[c]), ts(T0)).await.unwrap();
    s.decide_proposal(rejected.id, ProposalState::Rejected, ts(T0))
        .await
        .unwrap();
    let err = s.add_proposal(proposal(&[c]), ts(T0)).await.unwrap_err();
    assert!(matches!(err, StoreError::Conflict(_)), "{err:?}");
    // An accepted one does not: its change is already applied.
    let accepted = s.add_proposal(proposal(&[d]), ts(T0)).await.unwrap();
    s.decide_proposal(accepted.id, ProposalState::Accepted, ts(T0))
        .await
        .unwrap();
    s.add_proposal(proposal(&[d]), ts(T0)).await.unwrap();
    // Different evidence is a different idea.
    s.add_proposal(proposal(&[e]), ts(T0)).await.unwrap();
}

/// Deciding twice is a Conflict (a second press, an old card); an
/// unknown id is NotFound.
pub async fn decide_twice_is_a_conflict(s: &impl FullStore) {
    let a = ItemId::new();
    let p = s.add_proposal(proposal(&[a]), ts(T0)).await.unwrap();
    s.decide_proposal(p.id, ProposalState::Rejected, ts(T0))
        .await
        .unwrap();
    let err = s
        .decide_proposal(p.id, ProposalState::Accepted, ts(T1))
        .await
        .unwrap_err();
    assert!(
        matches!(err, StoreError::Conflict(_)),
        "a decided proposal is a Conflict: {err:?}"
    );
    let err = s
        .decide_proposal(ProposalId::new(), ProposalState::Accepted, ts(T0))
        .await
        .unwrap_err();
    assert!(
        matches!(err, StoreError::NotFound(_)),
        "an unknown proposal is NotFound: {err:?}"
    );
}

/// "Not now" re-offers after 7 days: before the week is up the deferred
/// proposal stays out of the open list and out of reach; from the 7th day on it is
/// back **and decidable** (or a re-offered card could never be answered).
pub async fn deferred_re_offers_after_seven_days(s: &impl FullStore) {
    let a = ItemId::new();
    let p = s.add_proposal(proposal(&[a]), ts(T0)).await.unwrap();
    s.decide_proposal(p.id, ProposalState::Deferred, ts(T0))
        .await
        .unwrap();
    let six_days = "2026-12-14T10:00:00Z";
    assert!(
        s.open_proposals(10, ts(six_days)).await.unwrap().is_empty(),
        "six days is not enough"
    );
    // Before the week is up, a press is still a Conflict.
    let err = s
        .decide_proposal(p.id, ProposalState::Accepted, ts(six_days))
        .await
        .unwrap_err();
    assert!(
        matches!(err, StoreError::Conflict(_)),
        "a fresh deferral holds: {err:?}"
    );
    let open = s.open_proposals(10, ts(T7)).await.unwrap();
    assert_eq!(open.len(), 1, "seven days re-offers it");
    assert_eq!(open[0].id, p.id);
    // And the re-offered proposal decides for good.
    let decided = s
        .decide_proposal(p.id, ProposalState::Accepted, ts(T7))
        .await
        .unwrap();
    assert_eq!(decided.state, ProposalState::Accepted);
    let err = s
        .decide_proposal(p.id, ProposalState::Rejected, ts(T7))
        .await
        .unwrap_err();
    assert!(matches!(err, StoreError::Conflict(_)), "{err:?}");
}

/// A `Deferred` proposal goes `Stale` whatever its wait — the nightly scan closes an
/// old card without waiting out the week; every other target state keeps the 7-day
/// rule: an `Accept` inside the wait is still a `Conflict`. Only a deferred proposal
/// may go stale inside its wait: a `Rejected` and an `Accepted` one answer `Conflict`
/// to `Stale` and keep their state.
pub async fn a_deferred_proposal_can_go_stale_inside_its_wait(s: &impl FullStore) {
    let a = ItemId::new();
    let p = s.add_proposal(proposal(&[a]), ts(T0)).await.unwrap();
    s.decide_proposal(p.id, ProposalState::Deferred, ts(T0))
        .await
        .unwrap();
    // Inside the wait, `Stale` goes through — the scan closes the card.
    let stale = s
        .decide_proposal(p.id, ProposalState::Stale, ts(T0))
        .await
        .unwrap();
    assert_eq!(stale.state, ProposalState::Stale);
    // On another deferred one, `Accept` inside the wait is still a Conflict:
    // the exception is for `Stale` alone.
    let b = ItemId::new();
    let q = s.add_proposal(proposal(&[b]), ts(T0)).await.unwrap();
    s.decide_proposal(q.id, ProposalState::Deferred, ts(T0))
        .await
        .unwrap();
    let err = s
        .decide_proposal(q.id, ProposalState::Accepted, ts(T0))
        .await
        .unwrap_err();
    assert!(
        matches!(err, StoreError::Conflict(_)),
        "an Accept inside the wait is still a Conflict: {err:?}"
    );
    // A decided proposal keeps its decision: a Rejected one answers Conflict to
    // Stale and stays Rejected.
    let c = ItemId::new();
    let rejected = s.add_proposal(proposal(&[c]), ts(T0)).await.unwrap();
    s.decide_proposal(rejected.id, ProposalState::Rejected, ts(T0))
        .await
        .unwrap();
    let err = s
        .decide_proposal(rejected.id, ProposalState::Stale, ts(T0))
        .await
        .unwrap_err();
    assert!(
        matches!(err, StoreError::Conflict(_)),
        "a rejected proposal is a Conflict to Stale: {err:?}"
    );
    assert_eq!(
        s.get_proposal(rejected.id)
            .await
            .unwrap()
            .expect("the rejected proposal")
            .state,
        ProposalState::Rejected,
        "the rejection stands"
    );
    // An Accepted one too: Conflict to Stale, and the acceptance stands.
    let d = ItemId::new();
    let accepted = s.add_proposal(proposal(&[d]), ts(T0)).await.unwrap();
    s.decide_proposal(accepted.id, ProposalState::Accepted, ts(T0))
        .await
        .unwrap();
    let err = s
        .decide_proposal(accepted.id, ProposalState::Stale, ts(T0))
        .await
        .unwrap_err();
    assert!(
        matches!(err, StoreError::Conflict(_)),
        "an accepted proposal is a Conflict to Stale: {err:?}"
    );
    assert_eq!(
        s.get_proposal(accepted.id)
            .await
            .unwrap()
            .expect("the accepted proposal")
            .state,
        ProposalState::Accepted,
        "the acceptance stands"
    );
}

/// The caps the store enforces: an over-long or blank summary and too much evidence are
/// [`StoreError::Invalid`], and nothing is written.
pub async fn the_caps_are_enforced(s: &impl FullStore) {
    let a = ItemId::new();
    let mut long = proposal(&[a]);
    long.summary = "x".repeat(MAX_SUMMARY_CHARS + 1);
    assert!(matches!(
        s.add_proposal(long, ts(T0)).await.unwrap_err(),
        StoreError::Invalid(_)
    ));
    let mut blank = proposal(&[a]);
    blank.summary = "   ".to_string();
    assert!(matches!(
        s.add_proposal(blank, ts(T0)).await.unwrap_err(),
        StoreError::Invalid(_)
    ));
    let mut much = proposal(&[a]);
    much.evidence = vec![a; MAX_EVIDENCE + 1];
    assert!(matches!(
        s.add_proposal(much, ts(T0)).await.unwrap_err(),
        StoreError::Invalid(_)
    ));
    // The at-most-`MAX_EVIDENCE` proposal itself is fine.
    let ok = proposal(&[a; MAX_EVIDENCE]);
    s.add_proposal(ok, ts(T0)).await.unwrap();
}

/// `undecided_proposals` sees every `Open` and every `Deferred` proposal
/// of the kind — a deferred card whose week is not up yet is still a card — while a
/// `Rejected` one is decided and stays out; the kind filter holds.
pub async fn undecided_sees_open_and_deferred_only(s: &impl FullStore) {
    let a = ItemId::new();
    let open = s.add_proposal(proposal(&[a]), ts(T0)).await.unwrap();
    let b = ItemId::new();
    let deferred = s.add_proposal(proposal(&[b]), ts(T1)).await.unwrap();
    s.decide_proposal(deferred.id, ProposalState::Deferred, ts(T1))
        .await
        .unwrap();
    let c = ItemId::new();
    let rejected = s.add_proposal(proposal(&[c]), ts(T1)).await.unwrap();
    s.decide_proposal(rejected.id, ProposalState::Rejected, ts(T1))
        .await
        .unwrap();
    // Another kind, still open.
    let mut other = proposal(&[ItemId::new()]);
    other.kind = ProposalKind::ProjectSummary;
    let other = s.add_proposal(other, ts(T1)).await.unwrap();

    let undecided = s.undecided_proposals(ProposalKind::Link).await.unwrap();
    let ids: Vec<ProposalId> = undecided.iter().map(|p| p.id).collect();
    assert_eq!(undecided.len(), 2, "the open and the deferred one: {ids:?}");
    assert!(ids.contains(&open.id));
    assert!(
        ids.contains(&deferred.id),
        "a deferred card is still a card before its re-offer wait is due"
    );
    assert!(
        !ids.contains(&rejected.id),
        "a rejected idea is decided and stays out"
    );
    assert!(
        undecided.iter().all(|p| p.kind == ProposalKind::Link),
        "the kind filter holds"
    );
    // Oldest first.
    assert_eq!(undecided[0].id, open.id);
    // The other kind sees its own.
    let others = s
        .undecided_proposals(ProposalKind::ProjectSummary)
        .await
        .unwrap();
    assert_eq!(others.len(), 1);
    assert_eq!(others[0].id, other.id);
}

/// A rejected `project_summary` does not block the same kind
/// and evidence — a later real change to the same child must be able to propose again —
/// while an open or deferred one still blocks, and other kinds keep the rule that a
/// rejected idea is never offered again. The Postgres side is the dedupe index
/// (migration 0007); this is the same rule the memory store checks by hand.
pub async fn a_rejected_project_summary_does_not_block(s: &impl FullStore) {
    let a = ItemId::new();
    let summary = || {
        let mut proposal = proposal(&[a]);
        proposal.kind = ProposalKind::ProjectSummary;
        proposal
    };
    let rejected = s.add_proposal(summary(), ts(T0)).await.unwrap();
    s.decide_proposal(rejected.id, ProposalState::Rejected, ts(T0))
        .await
        .unwrap();
    // The same kind and evidence after the rejection: no Conflict — the idea can come
    // back when a real change warrants it.
    let again = s.add_proposal(summary(), ts(T0)).await.unwrap();
    assert_ne!(again.id, rejected.id);
    // But an open one still blocks the same key (one live card per project).
    let err = s.add_proposal(summary(), ts(T0)).await.unwrap_err();
    assert!(matches!(err, StoreError::Conflict(_)), "{err:?}");
    // Other kinds keep the rule: a rejected one blocks the same key.
    let link = || proposal(&[a]);
    let rejected_link = s.add_proposal(link(), ts(T0)).await.unwrap();
    s.decide_proposal(rejected_link.id, ProposalState::Rejected, ts(T0))
        .await
        .unwrap();
    let err = s.add_proposal(link(), ts(T0)).await.unwrap_err();
    assert!(matches!(err, StoreError::Conflict(_)), "{err:?}");
}
