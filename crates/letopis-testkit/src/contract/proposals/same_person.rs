//! Contract: same-person proposals — the kind the dream's same-person module
//! proposes, its dedupe, and the linked-item staleness the merge rides on.
//! Re-exported by [`super`], the generated tests call them as `proposals::<name>`.

use super::{FullStore, T0, T1, apply_ops, create_one, one_item, proposal};
use crate::fixtures::ts;
use letopis_core::change::{ChangeOp, ChangeSet, ItemDraft, ItemRef, RunKind};
use letopis_core::error::StoreError;
use letopis_core::ids::ItemId;
use letopis_core::item::{ItemKind, ItemStatus, Sensitivity};
use letopis_core::proposal::{AcceptOutcome, NewProposal, ProposalKind, ProposalState};

/// A rejected same-person proposal never comes back — the pair is decided, and
/// the dedupe (open, deferred **and rejected**) holds for this kind like every other
/// (unlike a rejected `project_summary`). The Postgres side is the dedupe
/// index (0006); this is the same rule the memory store checks by hand — and the kind
/// itself rides the store's kind list (migration 0015).
pub async fn a_rejected_same_person_never_comes_back(s: &impl FullStore) {
    let a = ItemId::new();
    let b = ItemId::new();
    let mut pair = proposal(&[a, b]);
    pair.kind = ProposalKind::SamePerson;
    pair.summary = "\"Ivan\" and \"Ivan Petrov\" look like the same person — merge?".to_string();
    let added = s.add_proposal(pair.clone(), ts(T0)).await.unwrap();
    assert_eq!(added.kind, ProposalKind::SamePerson);
    s.decide_proposal(added.id, ProposalState::Rejected, ts(T0))
        .await
        .unwrap();
    // The same pair after the rejection: a Conflict — never proposed again.
    let err = s.add_proposal(pair, ts(T1)).await.unwrap_err();
    assert!(
        matches!(err, StoreError::Conflict(_)),
        "a rejected idea is never offered again: {err:?}"
    );
    // And the rejected one is out of the open list.
    let open = s.open_proposals(10, ts(T1)).await.unwrap();
    assert!(
        open.iter().all(|p| p.id != added.id),
        "the rejected proposal is not offered"
    );
    // The kind round-trips through the store's kind list.
    let undecided = s
        .undecided_proposals(ProposalKind::SamePerson)
        .await
        .unwrap();
    assert!(
        undecided.is_empty(),
        "nothing undecided of this kind: {undecided:?}"
    );
    let rejected = s
        .proposals_about(
            ProposalKind::SamePerson,
            ProposalState::Rejected,
            &[],
            &added.evidence,
        )
        .await
        .unwrap();
    assert_eq!(
        rejected.len(),
        1,
        "the rejection is on record: {rejected:?}"
    );
    assert_eq!(rejected[0].id, added.id);
}

/// A stale proposal is not a rejection — the dedupe does
/// not block on it, so a later night can propose the same kind and evidence again
/// with the fresh set (an open or a deferred one would still block).
pub async fn a_stale_proposal_does_not_block(s: &impl FullStore) {
    let a = one_item(s).await;
    let p = s.add_proposal(proposal(&[a]), ts(T0)).await.unwrap();
    // The target is removed after the proposal: the next accept is out of date.
    apply_ops(
        s,
        RunKind::User,
        vec![ChangeOp::Remove {
            id: a,
            reason: "gone".into(),
        }],
        T1,
    )
    .await;
    let outcome = s
        .accept_proposal(p.id, ChangeSet::new(RunKind::User, None), ts(T1), ts(T1))
        .await
        .unwrap();
    assert_eq!(outcome, AcceptOutcome::Stale);
    // The same kind and evidence after the staleness: no Conflict — the idea can come
    // back with the fresh state.
    let again = s.add_proposal(proposal(&[a]), ts(T1)).await.unwrap();
    assert_ne!(again.id, p.id);
    // But an open one still blocks the same key.
    let err = s.add_proposal(proposal(&[a]), ts(T1)).await.unwrap_err();
    assert!(
        matches!(err, StoreError::Conflict(_)),
        "an open proposal blocks: {err:?}"
    );
}

/// The linked-item set rides under the basis entry's
/// `fields` map. An item filed for a removed person after the proposal makes the
/// accept out of date on every store — the Postgres read used to look at the top of
/// the entry, never find the set, and let the accept go through.
pub async fn an_item_filed_for_a_removed_person_makes_it_stale(s: &impl FullStore) {
    // A person with nothing filed under them yet.
    let person = create_one(s, ItemKind::Person, "Ivan", T0).await;
    // A proposal that removes the person.
    let ops = vec![ChangeOp::Remove {
        id: person,
        reason: "the merge".to_string(),
    }];
    let p = s
        .add_proposal(
            NewProposal {
                kind: ProposalKind::SamePerson,
                summary: "\"Ivan\" and \"Ivan Petrov\" are one person — merge?".to_string(),
                evidence: vec![person],
                change: ChangeSet {
                    run: RunKind::Tidy,
                    capture: None,
                    ops: ops.clone(),
                    role: None,
                    model: None,
                },
                sensitivity: Sensitivity::Normal,
                source_run: None,
            },
            ts(T0),
        )
        .await
        .unwrap();
    // An item filed for the person after the proposal.
    let mut draft = ItemDraft::new(ItemKind::Task, "Buy the paint");
    draft.person = Some(ItemRef::Existing(person));
    let filed = apply_ops(
        s,
        RunKind::Filing,
        vec![ChangeOp::Create {
            draft,
            reason: "test".to_string(),
        }],
        T1,
    )
    .await
    .created(0)
    .expect("created");
    // Accept: out of date — the removed person gained an item since the proposal.
    let set = ChangeSet {
        run: RunKind::User,
        capture: None,
        ops,
        role: None,
        model: None,
    };
    let outcome = s.accept_proposal(p.id, set, ts(T1), ts(T1)).await.unwrap();
    assert_eq!(outcome, AcceptOutcome::Stale);
    let got = s.get_proposal(p.id).await.unwrap().unwrap();
    assert_eq!(got.state, ProposalState::Stale);
    // Nothing changed: the person is still live, and the filed item stays with them.
    assert_ne!(
        s.item(person).await.unwrap().unwrap().status,
        ItemStatus::Removed,
        "nothing was merged"
    );
    assert_eq!(
        s.item(filed).await.unwrap().unwrap().person,
        Some(person),
        "the new item stays"
    );
}

/// The Postgres basis is built from the same items the
/// memory store sees — a Remove of a person records the full linked-item set, even
/// for the items that are not change set targets, so an accept with nothing changed
/// applies instead of going stale.
pub async fn a_person_remove_with_a_linked_item_outside_the_change_set_applies(s: &impl FullStore) {
    // A person with one item filed under them.
    let person = create_one(s, ItemKind::Person, "Ivan", T0).await;
    let mut draft = ItemDraft::new(ItemKind::Task, "Buy the paint");
    draft.person = Some(ItemRef::Existing(person));
    let linked = apply_ops(
        s,
        RunKind::Filing,
        vec![ChangeOp::Create {
            draft,
            reason: "test".to_string(),
        }],
        T0,
    )
    .await
    .created(0)
    .expect("created");
    // A proposal that removes only the person — the linked item is not a target.
    let ops = vec![ChangeOp::Remove {
        id: person,
        reason: "the merge".to_string(),
    }];
    let p = s
        .add_proposal(
            NewProposal {
                kind: ProposalKind::SamePerson,
                summary: "\"Ivan\" and \"Ivan Petrov\" are one person — merge?".to_string(),
                evidence: vec![person],
                change: ChangeSet {
                    run: RunKind::Tidy,
                    capture: None,
                    ops: ops.clone(),
                    role: None,
                    model: None,
                },
                sensitivity: Sensitivity::Normal,
                source_run: None,
            },
            ts(T0),
        )
        .await
        .unwrap();
    // Nothing changed since the proposal: Accept applies — the recorded linked set
    // includes the item filed under the person, and the current set matches it.
    let set = ChangeSet {
        run: RunKind::User,
        capture: None,
        ops,
        role: None,
        model: None,
    };
    let outcome = s.accept_proposal(p.id, set, ts(T1), ts(T1)).await.unwrap();
    assert!(
        matches!(outcome, AcceptOutcome::Applied(_)),
        "the recorded set matches the current one: {outcome:?}"
    );
    // The person is removed; the linked item still points at them (the merge
    // re-points before removing — this test pins only the stale check).
    assert_eq!(
        s.item(person).await.unwrap().unwrap().status,
        ItemStatus::Removed
    );
    assert_eq!(s.item(linked).await.unwrap().unwrap().person, Some(person));
}
