//! The waiting-on item filter and the page proposal kind end to end. Registered
//! under the `pages` group (re-exported by [`super`]).

use super::{FullStore, T0, T1, T2, create, create_item, create_waiting};
use crate::fixtures::ts;
use letopis_core::change::{ChangeOp, ChangeSet, ItemPatch, RunKind};
use letopis_core::error::StoreError;
use letopis_core::item::{ItemStatus, Sensitivity};
use letopis_core::pages::PageScope;
use letopis_core::ports::ItemQuery;
use letopis_core::proposal::{AcceptOutcome, NewProposal, ProposalKind, ProposalState};

/// The waiting-on item filter the money scope reads: only items waiting on exactly
/// the condition, closed ones out unless asked.
pub async fn waiting_on_filter_lists_only_matching(s: &impl FullStore) {
    create_waiting(s, "Buy a telescope", "money", T0).await;
    create_waiting(s, "Camera upgrade", "money", T0).await;
    create_waiting(s, "Wait for Ivan", "ivan's answer", T0).await;
    let money = s
        .list_items(&ItemQuery {
            waiting_on: Some("money".to_string()),
            ..ItemQuery::default()
        })
        .await
        .unwrap();
    assert_eq!(money.len(), 2, "the two money items");
    // A closed one is out of the default list; `include_closed` brings it back.
    let mut achieved = ChangeSet::new(RunKind::User, None);
    achieved.ops.push(ChangeOp::Update {
        id: money[0].id,
        patch: ItemPatch {
            status: Some(ItemStatus::Achieved),
            ..ItemPatch::default()
        },
        reason: "bought it".to_string(),
    });
    s.apply(achieved, ts(T1)).await.unwrap();
    let money = s
        .list_items(&ItemQuery {
            waiting_on: Some("money".to_string()),
            ..ItemQuery::default()
        })
        .await
        .unwrap();
    assert_eq!(money.len(), 1);
    let all = s
        .list_items(&ItemQuery {
            waiting_on: Some("money".to_string()),
            include_closed: true,
            ..ItemQuery::default()
        })
        .await
        .unwrap();
    assert_eq!(all.len(), 2);
}

/// The page proposal kind end to end: a proposal whose change creates a page is
/// accepted like any other — the decision and the apply land together, the page exists.
pub async fn page_proposal_accept_creates_the_page(s: &impl FullStore) {
    let scope = PageScope::WaitingOn {
        value: "money".to_string(),
    };
    let covered = vec![create_item(s, "Buy a telescope", T0).await];
    let mut change = ChangeSet::new(RunKind::Tidy, None);
    change
        .ops
        .push(create("What is waiting on money?", scope.clone(), None));
    let proposal = s
        .add_proposal(
            NewProposal {
                kind: ProposalKind::Page,
                summary: "Keep a page on what waits on money?".to_string(),
                evidence: covered.clone(),
                change,
                sensitivity: Sensitivity::Normal,
                source_run: None,
            },
            ts(T0),
        )
        .await
        .unwrap();
    assert_eq!(proposal.kind, ProposalKind::Page);
    let outcome = s
        .accept_proposal(
            proposal.id,
            ChangeSet {
                run: RunKind::User,
                ..proposal.change
            },
            ts(T1),
            ts(T1),
        )
        .await
        .unwrap();
    assert!(
        matches!(outcome, AcceptOutcome::Applied(_)),
        "the accept applied the create: {outcome:?}"
    );
    let page = s.page_by_scope(&scope).await.unwrap().expect("the page");
    assert_eq!(page.question, "What is waiting on money?");
    // The rejected kind is remembered by the dedupe: the same evidence never goes live
    // twice (the engine reads the rejected scope from the op itself).
    let rejected = s
        .add_proposal(
            NewProposal {
                kind: ProposalKind::Page,
                summary: "Again?".to_string(),
                evidence: covered.clone(),
                change: ChangeSet::new(RunKind::Tidy, None),
                sensitivity: Sensitivity::Normal,
                source_run: None,
            },
            ts(T1),
        )
        .await
        .unwrap();
    s.decide_proposal(rejected.id, ProposalState::Rejected, ts(T1))
        .await
        .unwrap();
    let err = s
        .add_proposal(
            NewProposal {
                kind: ProposalKind::Page,
                summary: "Third time?".to_string(),
                evidence: covered,
                change: ChangeSet::new(RunKind::Tidy, None),
                sensitivity: Sensitivity::Normal,
                source_run: None,
            },
            ts(T2),
        )
        .await
        .unwrap_err();
    assert!(matches!(err, StoreError::Conflict(_)), "{err:?}");
}
