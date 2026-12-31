//! Contract: the stale proposals the pages signals keep lapsed evidence taken, through
//! the bounded [`proposals_about`](letopis_core::ports::ProposalRepo::proposals_about)
//! read: the stale ones about the asked items come back, the others do not.
//! Re-exported by [`super`], the generated tests call it as `proposals::<name>`.

use super::{T0, T1, proposal};
use crate::contract::FullStore;
use crate::fixtures::ts;
use letopis_core::ids::{ItemId, ProposalId};
use letopis_core::proposal::{ProposalKind, ProposalState};

/// The `Stale` proposals of one kind asked for by their evidence come back oldest
/// first, with their evidence, and not the open, accepted or other-kind ones.
pub async fn stale_sees_the_stale_of_one_kind_only(s: &impl FullStore) {
    let a = ItemId::new();
    let first = s.add_proposal(proposal(&[a]), ts(T0)).await.unwrap();
    s.decide_proposal(first.id, ProposalState::Stale, ts(T0))
        .await
        .unwrap();
    let second_evidence = ItemId::new();
    let second = s
        .add_proposal(proposal(&[second_evidence]), ts(T1))
        .await
        .unwrap();
    s.decide_proposal(second.id, ProposalState::Stale, ts(T1))
        .await
        .unwrap();
    // Open, accepted and another kind: their evidence rides in every query, so it is
    // the state and kind filters — not the evidence asked — that keep them out.
    let open_evidence = ItemId::new();
    let open = s
        .add_proposal(proposal(&[open_evidence]), ts(T1))
        .await
        .unwrap();
    let accepted_evidence = ItemId::new();
    let accepted = s
        .add_proposal(proposal(&[accepted_evidence]), ts(T1))
        .await
        .unwrap();
    s.decide_proposal(accepted.id, ProposalState::Accepted, ts(T1))
        .await
        .unwrap();
    let other_evidence = ItemId::new();
    let mut other = proposal(&[other_evidence]);
    other.kind = ProposalKind::ProjectSummary;
    let other = s.add_proposal(other, ts(T0)).await.unwrap();
    s.decide_proposal(other.id, ProposalState::Stale, ts(T0))
        .await
        .unwrap();

    let all = [
        a,
        second_evidence,
        open_evidence,
        accepted_evidence,
        other_evidence,
    ];
    let stale = s
        .proposals_about(ProposalKind::Link, ProposalState::Stale, &[], &all)
        .await
        .unwrap();
    let ids: Vec<ProposalId> = stale.iter().map(|p| p.id).collect();
    assert_eq!(ids, vec![first.id, second.id], "oldest first, stale only");
    assert_eq!(stale[0].evidence, vec![a], "the evidence rides along");
    assert!(!ids.contains(&open.id) && !ids.contains(&accepted.id));
    let others = s
        .proposals_about(
            ProposalKind::ProjectSummary,
            ProposalState::Stale,
            &[],
            &all,
        )
        .await
        .unwrap();
    assert_eq!(others.len(), 1, "the kind filter holds");
}
