//! The proposals contract's later tests: atomic accept,
//! the basis rule, the project/person refs an Update records, and a store Conflict
//! from the apply. The same-person tests live in [`same_person`]. Registered
//! under the `proposals` group (re-exported by [`super`]); the generated tests call
//! them as `proposals::<name>`.

use super::{FullStore, T0, T1, apply_ops, create_one, one_item, proposal};
use crate::fixtures::ts;
use letopis_core::change::{ChangeOp, ChangeSet, ItemPatch, ItemRef, RunKind};
use letopis_core::error::StoreError;
use letopis_core::ids::ItemId;
use letopis_core::item::{ItemKind, ItemStatus, MAX_TITLE_CHARS, Sensitivity};
use letopis_core::proposal::{AcceptOutcome, NewProposal, ProposalKind, ProposalState};

/// Accepting is atomic — a failed apply leaves the proposal `Open` and
/// decidable, because the decision and the apply share one transaction.
pub async fn a_failed_apply_leaves_the_proposal_decidable(s: &impl FullStore) {
    let a = one_item(s).await;
    let p = s.add_proposal(proposal(&[a]), ts(T0)).await.unwrap();
    // A change set that cannot apply: the patch makes the item invalid (a title over
    // the cap). The target exists and is live, so the stale check passes and the
    // apply is what fails.
    let set = ChangeSet {
        run: RunKind::User,
        capture: None,
        ops: vec![ChangeOp::Update {
            id: a,
            patch: ItemPatch {
                title: Some("x".repeat(MAX_TITLE_CHARS + 1)),
                ..ItemPatch::default()
            },
            reason: "test".into(),
        }],
        role: None,
        model: None,
    };
    let err = s
        .accept_proposal(p.id, set, ts(T1), ts(T1))
        .await
        .unwrap_err();
    assert!(
        matches!(err, StoreError::Invalid(_)),
        "the failed apply surfaces: {err:?}"
    );
    // The proposal is still `Open` — and decidable, so the user can press again.
    let got = s.get_proposal(p.id).await.unwrap().unwrap();
    assert_eq!(got.state, ProposalState::Open);
    assert!(got.is_decidable_at(ts(T1)));
    // And nothing was applied: the item keeps its title.
    assert_eq!(s.item(a).await.unwrap().unwrap().title, "Call the dentist");
}

/// A retitle proposal over `target`, with `evidence` as evidence, plus the change set
/// Accept applies (the same ops, as a user run).
fn retitle(target: ItemId, evidence: ItemId) -> (NewProposal, ChangeSet) {
    let ops = vec![ChangeOp::Update {
        id: target,
        patch: ItemPatch {
            title: Some("Called the dentist".to_string()),
            ..ItemPatch::default()
        },
        reason: "tidy".to_string(),
    }];
    let new = NewProposal {
        kind: ProposalKind::Contradiction,
        summary: "Retitle the task".to_string(),
        evidence: vec![evidence],
        change: ChangeSet {
            run: RunKind::Tidy,
            capture: None,
            ops: ops.clone(),
            role: None,
            model: None,
        },
        sensitivity: Sensitivity::Normal,
        source_run: None,
    };
    let set = ChangeSet {
        run: RunKind::User,
        capture: None,
        ops,
        role: None,
        model: None,
    };
    (new, set)
}

/// The basis rule. A tidy that touches the evidence item and the
/// target's *unrelated* field after the proposal was made does **not** go stale —
/// only a removed evidence item or a changed recorded target field does.
pub async fn the_basis_rule_ignores_unrelated_tidy_changes(s: &impl FullStore) {
    let evidence = one_item(s).await;
    let target = one_item(s).await;
    let (p, set) = retitle(target, evidence);
    let p = s.add_proposal(p, ts(T0)).await.unwrap();
    // The nightly tidy touches both items after `created_at`: the evidence's body and
    // the target's unrelated field (its body). Under the old rule either would go stale.
    apply_ops(
        s,
        RunKind::Tidy,
        vec![
            ChangeOp::Update {
                id: evidence,
                patch: ItemPatch {
                    body: Some("now by email".to_string()),
                    ..ItemPatch::default()
                },
                reason: "tidy".to_string(),
            },
            ChangeOp::Update {
                id: target,
                patch: ItemPatch {
                    body: Some("rescheduled".to_string()),
                    ..ItemPatch::default()
                },
                reason: "tidy".to_string(),
            },
        ],
        T1,
    )
    .await;
    // Accept still applies: the recorded basis field (the title) is unchanged and
    // nothing was removed.
    let outcome = s.accept_proposal(p.id, set, ts(T1), ts(T1)).await.unwrap();
    assert!(
        matches!(outcome, AcceptOutcome::Applied(_)),
        "an unrelated tidy is not stale: {outcome:?}"
    );
    assert_eq!(
        s.item(target).await.unwrap().unwrap().title,
        "Called the dentist"
    );
}

/// A target's recorded field changing after the proposal is stale —
/// the user edited the very thing the proposal wanted to change, so the change is
/// out of date and nothing is applied.
pub async fn a_changed_target_field_makes_the_proposal_stale(s: &impl FullStore) {
    let evidence = one_item(s).await;
    let target = one_item(s).await;
    let (p, set) = retitle(target, evidence);
    let p = s.add_proposal(p, ts(T0)).await.unwrap();
    // The user retitles the target themselves — the recorded field moves.
    apply_ops(
        s,
        RunKind::User,
        vec![ChangeOp::Update {
            id: target,
            patch: ItemPatch {
                title: Some("Dentist called".to_string()),
                ..ItemPatch::default()
            },
            reason: "the owner did it".to_string(),
        }],
        T1,
    )
    .await;
    let outcome = s.accept_proposal(p.id, set, ts(T1), ts(T1)).await.unwrap();
    assert_eq!(outcome, AcceptOutcome::Stale);
    let got = s.get_proposal(p.id).await.unwrap().unwrap();
    assert_eq!(got.state, ProposalState::Stale);
    // Nothing was applied: the user's title stands.
    assert_eq!(
        s.item(target).await.unwrap().unwrap().title,
        "Dentist called"
    );
}

/// An Update that files an item under a project or person records
/// those refs in the basis too (they must exist and not be removed at Accept, like
/// a link end). A project removed after the proposal makes Accept say out of date,
/// and nothing is applied.
pub async fn an_update_under_a_removed_project_is_stale(s: &impl FullStore) {
    // A project and a task to file under it.
    let project = create_one(s, ItemKind::Project, "Errands", T0).await;
    let task = one_item(s).await;
    // A proposal that files the task under the project.
    let ops = vec![ChangeOp::Update {
        id: task,
        patch: ItemPatch {
            project: Some(Some(ItemRef::Existing(project))),
            ..ItemPatch::default()
        },
        reason: "tidy".to_string(),
    }];
    let p = s
        .add_proposal(
            NewProposal {
                kind: ProposalKind::Stale,
                summary: "File the task under Errands".to_string(),
                evidence: vec![task],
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
    // The project is removed after the proposal was made.
    apply_ops(
        s,
        RunKind::User,
        vec![ChangeOp::Update {
            id: project,
            patch: ItemPatch {
                status: Some(ItemStatus::Removed),
                ..ItemPatch::default()
            },
            reason: "the owner gave up on it".to_string(),
        }],
        T1,
    )
    .await;
    // Accept says out of date — the recorded project ref was removed.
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
    // Nothing was applied: the task keeps no project.
    assert_eq!(s.item(task).await.unwrap().unwrap().project, None);
}

/// A [`StoreError::Conflict`] from the apply itself (a duplicate
/// collection) is an error, not "Already decided." — and the proposal stays decidable.
/// A proposal that is no longer decidable is a dedicated outcome,
/// [`AcceptOutcome::NotDecidable`], not a Conflict.
pub async fn a_conflict_from_the_apply_is_an_error_not_already_decided(s: &impl FullStore) {
    let a = one_item(s).await;
    // An existing collection to duplicate.
    apply_ops(
        s,
        RunKind::User,
        vec![ChangeOp::CreateCollection {
            name: "Errands".to_string(),
            sensitivity: Sensitivity::Normal,
            reason: "the owner asked".to_string(),
        }],
        T0,
    )
    .await;
    // A proposal whose change creates a collection that already exists.
    let dup = ChangeOp::CreateCollection {
        name: "Errands".to_string(),
        sensitivity: Sensitivity::Normal,
        reason: "the dream thought so".to_string(),
    };
    let p = s
        .add_proposal(
            NewProposal {
                kind: ProposalKind::Contradiction,
                summary: "Make an Errands collection".to_string(),
                evidence: vec![a],
                change: ChangeSet {
                    run: RunKind::Tidy,
                    capture: None,
                    ops: vec![dup.clone()],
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
    let set = ChangeSet {
        run: RunKind::User,
        capture: None,
        ops: vec![dup],
        role: None,
        model: None,
    };
    // The Conflict comes from the apply, not from the decision: it surfaces as an
    // error, and the transaction rolled back — the proposal is still decidable.
    let err = s
        .accept_proposal(p.id, set.clone(), ts(T1), ts(T1))
        .await
        .unwrap_err();
    assert!(
        matches!(err, StoreError::Conflict(_)),
        "the apply's Conflict surfaces: {err:?}"
    );
    let got = s.get_proposal(p.id).await.unwrap().unwrap();
    assert_eq!(got.state, ProposalState::Open);
    assert!(got.is_decidable_at(ts(T1)));
    // And a decided proposal is the dedicated outcome, not a Conflict: reject it,
    // then accept says NotDecidable.
    s.decide_proposal(p.id, ProposalState::Rejected, ts(T1))
        .await
        .unwrap();
    let outcome = s.accept_proposal(p.id, set, ts(T1), ts(T1)).await.unwrap();
    assert_eq!(outcome, AcceptOutcome::NotDecidable);
}
