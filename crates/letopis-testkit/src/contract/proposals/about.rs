//! Contract: the bounded proposal read the nightly screening uses — a proposal about
//! tonight's scopes or items comes back, an unrelated one does not, and the kind and
//! state filters hold. Re-exported by [`super`], the generated tests call it as
//! `proposals::<name>`.

use super::{T0, T1, proposal};
use crate::contract::FullStore;
use crate::fixtures::ts;
use letopis_core::change::{ChangeOp, ChangeSet, RunKind};
use letopis_core::ids::ItemId;
use letopis_core::item::{Sensitivity, Topic};
use letopis_core::pages::PageScope;
use letopis_core::proposal::{NewProposal, ProposalKind, ProposalState};

/// A `Page` proposal whose change creates a page on `scope`, over `evidence`.
fn page_proposal(scope: PageScope, evidence: &[ItemId]) -> NewProposal {
    let mut change = ChangeSet::new(RunKind::Page, None);
    change.ops.push(ChangeOp::CreatePage {
        question: "What about it?".to_string(),
        scope,
        built_in: None,
        sensitivity: Sensitivity::Normal,
        reason: "test".to_string(),
    });
    NewProposal {
        kind: ProposalKind::Page,
        summary: "A page".to_string(),
        evidence: evidence.to_vec(),
        change,
        sensitivity: Sensitivity::Normal,
        source_run: None,
    }
}

/// `proposals_about` matches by scope or by evidence and nothing else: the one asked
/// scope's and the one asked item's proposals come back (a proposal matching both comes
/// back once, oldest first), an unrelated rejected one, another state and another kind
/// stay out, free text in a scope is plain text (quotes, `%` and Cyrillic among it),
/// and both inputs empty ask nothing.
pub async fn proposals_about_matches_by_scope_or_evidence_and_nothing_else(s: &impl FullStore) {
    let car = Topic::parse("car").unwrap();
    let bike = Topic::parse("bike").unwrap();
    let (x, y, z, w, v) = (
        ItemId::new(),
        ItemId::new(),
        ItemId::new(),
        ItemId::new(),
        ItemId::new(),
    );
    // About an item (T1) first, then about the scope (T0), both rejected: the insertion
    // order runs against the expected oldest-first order, so only the store's sort can
    // give it.
    let mut plain = proposal(&[y]);
    plain.kind = ProposalKind::Page;
    let by_item = s.add_proposal(plain, ts(T1)).await.unwrap();
    s.decide_proposal(by_item.id, ProposalState::Rejected, ts(T1))
        .await
        .unwrap();
    let by_scope = s
        .add_proposal(
            page_proposal(PageScope::Topic { topic: car.clone() }, &[x]),
            ts(T0),
        )
        .await
        .unwrap();
    s.decide_proposal(by_scope.id, ProposalState::Rejected, ts(T0))
        .await
        .unwrap();
    // Unrelated: another scope and another evidence set.
    let unrelated = s
        .add_proposal(
            page_proposal(
                PageScope::Topic {
                    topic: bike.clone(),
                },
                &[z],
            ),
            ts(T1),
        )
        .await
        .unwrap();
    s.decide_proposal(unrelated.id, ProposalState::Rejected, ts(T1))
        .await
        .unwrap();
    // Another state (accepted), about the same scope.
    let accepted = s
        .add_proposal(
            page_proposal(PageScope::Topic { topic: car.clone() }, &[w]),
            ts(T0),
        )
        .await
        .unwrap();
    s.decide_proposal(accepted.id, ProposalState::Accepted, ts(T0))
        .await
        .unwrap();
    // Another kind (Link), about the same scope.
    let mut link = page_proposal(PageScope::Topic { topic: car.clone() }, &[v]);
    link.kind = ProposalKind::Link;
    let other_kind = s.add_proposal(link, ts(T0)).await.unwrap();
    s.decide_proposal(other_kind.id, ProposalState::Rejected, ts(T0))
        .await
        .unwrap();

    // Scope and evidence asked together: both come back, the double match once,
    // oldest first; the unrelated one stays out.
    let about = s
        .proposals_about(
            ProposalKind::Page,
            ProposalState::Rejected,
            &[PageScope::Topic { topic: car.clone() }],
            &[x, y],
        )
        .await
        .unwrap();
    let ids: Vec<_> = about.iter().map(|p| p.id).collect();
    assert_eq!(
        ids,
        vec![by_scope.id, by_item.id],
        "oldest first, once each"
    );
    // Scope only, and evidence only.
    let scope_only = s
        .proposals_about(
            ProposalKind::Page,
            ProposalState::Rejected,
            &[PageScope::Topic { topic: car.clone() }],
            &[],
        )
        .await
        .unwrap();
    assert_eq!(
        ids_of(&scope_only),
        vec![by_scope.id],
        "the scope match alone finds it"
    );
    let item_only = s
        .proposals_about(ProposalKind::Page, ProposalState::Rejected, &[], &[y])
        .await
        .unwrap();
    assert_eq!(
        ids_of(&item_only),
        vec![by_item.id],
        "the evidence match alone finds it"
    );
    // The state filter: the accepted one about the scope comes back for `Accepted`
    // and never for `Rejected`.
    let decided = s
        .proposals_about(
            ProposalKind::Page,
            ProposalState::Accepted,
            &[PageScope::Topic { topic: car.clone() }],
            &[w],
        )
        .await
        .unwrap();
    assert_eq!(
        ids_of(&decided),
        vec![accepted.id],
        "the state filter holds"
    );
    // The kind filter: the Link one comes back for `Link` and never for `Page`.
    let linked = s
        .proposals_about(
            ProposalKind::Link,
            ProposalState::Rejected,
            &[PageScope::Topic { topic: car.clone() }],
            &[v],
        )
        .await
        .unwrap();
    assert_eq!(
        ids_of(&linked),
        vec![other_kind.id],
        "the kind filter holds"
    );
    // Free text in a scope: quotes, `%` and Cyrillic letters are plain text in the
    // equality, and a scope differing in one character is not the scope.
    let free_evidence = ItemId::new();
    let free_scope = PageScope::WaitingOn {
        value: "кофе 100% \"мол\"".to_string(),
    };
    let free = s
        .add_proposal(page_proposal(free_scope.clone(), &[free_evidence]), ts(T0))
        .await
        .unwrap();
    s.decide_proposal(free.id, ProposalState::Rejected, ts(T0))
        .await
        .unwrap();
    let found = s
        .proposals_about(
            ProposalKind::Page,
            ProposalState::Rejected,
            &[free_scope],
            &[],
        )
        .await
        .unwrap();
    assert_eq!(
        ids_of(&found),
        vec![free.id],
        "the free-text scope is found as it is"
    );
    let near = PageScope::WaitingOn {
        value: "кофе 100% \"мола\"".to_string(),
    };
    let not_found = s
        .proposals_about(ProposalKind::Page, ProposalState::Rejected, &[near], &[])
        .await
        .unwrap();
    assert!(
        not_found.is_empty(),
        "a scope differing in one character is not found: {not_found:?}"
    );
    // Both inputs empty: nothing asked, nothing back.
    let empty = s
        .proposals_about(ProposalKind::Page, ProposalState::Rejected, &[], &[])
        .await
        .unwrap();
    assert!(
        empty.is_empty(),
        "both inputs empty asks nothing: {empty:?}"
    );
}

/// The proposal ids, for the assertions above.
fn ids_of(proposals: &[letopis_core::proposal::Proposal]) -> Vec<letopis_core::ids::ProposalId> {
    proposals.iter().map(|p| p.id).collect()
}
