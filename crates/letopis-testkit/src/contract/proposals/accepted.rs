//! Contract: the accepted proposals the pages signals read to spot an undone page,
//! through the bounded [`proposals_about`](letopis_core::ports::ProposalRepo::proposals_about)
//! read: the accepted ones about the asked items come back, the others do not.
//! Re-exported by [`super`], the generated tests call it as `proposals::<name>`.

use super::{T0, T1, proposal};
use crate::contract::FullStore;
use crate::fixtures::ts;
use letopis_core::ids::{ItemId, ProposalId};
use letopis_core::proposal::{ProposalKind, ProposalState};

/// The `Accepted` proposals of one kind asked for by their evidence come back oldest
/// first, with their evidence — not the open, rejected or other-kind ones.
pub async fn accepted_sees_the_accepted_of_one_kind_only(s: &impl FullStore) {
    let a = ItemId::new();
    let first = s.add_proposal(proposal(&[a]), ts(T0)).await.unwrap();
    s.decide_proposal(first.id, ProposalState::Accepted, ts(T0))
        .await
        .unwrap();
    let b = ItemId::new();
    let second = s.add_proposal(proposal(&[b]), ts(T1)).await.unwrap();
    s.decide_proposal(second.id, ProposalState::Accepted, ts(T1))
        .await
        .unwrap();
    // Open, rejected and another kind: none of them is accepted. Their evidence rides
    // in every query, so it is the state and kind filters — not the evidence asked —
    // that keep them out.
    let open_evidence = ItemId::new();
    let open = s
        .add_proposal(proposal(&[open_evidence]), ts(T1))
        .await
        .unwrap();
    let rejected_evidence = ItemId::new();
    let rejected = s
        .add_proposal(proposal(&[rejected_evidence]), ts(T1))
        .await
        .unwrap();
    s.decide_proposal(rejected.id, ProposalState::Rejected, ts(T1))
        .await
        .unwrap();
    let other_evidence = ItemId::new();
    let mut other = proposal(&[other_evidence]);
    other.kind = ProposalKind::ProjectSummary;
    let other = s.add_proposal(other, ts(T0)).await.unwrap();
    s.decide_proposal(other.id, ProposalState::Accepted, ts(T0))
        .await
        .unwrap();

    let all = [a, b, open_evidence, rejected_evidence, other_evidence];
    let accepted = s
        .proposals_about(ProposalKind::Link, ProposalState::Accepted, &[], &all)
        .await
        .unwrap();
    let ids: Vec<ProposalId> = accepted.iter().map(|p| p.id).collect();
    assert_eq!(
        ids,
        vec![first.id, second.id],
        "oldest first, accepted only"
    );
    assert_eq!(accepted[0].evidence, vec![a], "the evidence rides along");
    assert!(!ids.contains(&open.id) && !ids.contains(&rejected.id));
    let others = s
        .proposals_about(
            ProposalKind::ProjectSummary,
            ProposalState::Accepted,
            &[],
            &all,
        )
        .await
        .unwrap();
    assert_eq!(others.len(), 1, "the kind filter holds");
    assert_eq!(others[0].id, other.id);
}
