//! The proposal inbox: what the user's page reads — the open proposals newest
//! first with their evidence, the plain-words change lines, the card's buttons, the
//! sensitivity answer and nothing written.

// Test code fails loudly on broken preconditions; R6's ban on unwrap/expect/panic is for
// library code (same reason as the testkit's crate-level allow).
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use common::Testbed;
use jiff::SignedDuration;
use letopis_core::change::{ChangeOp, ChangeSet, ItemDraft, ItemPatch, ItemRef, RunKind};
use letopis_core::ids::{ItemId, ProposalId};
use letopis_core::item::{ItemKind, ItemStatus, Sensitivity};
use letopis_core::ports::{ChangeLogRead, Clock, ProposalRepo};
use letopis_core::proposal::{NewProposal, ProposalDecision, ProposalKind, ProposalState};
use letopis_engine::error::EngineError;
use letopis_engine::proposals::{self, EvidenceItem, INBOX_LIMIT};

/// A proposal of `kind` over `evidence` with an empty change set.
async fn seed(tb: &Testbed, kind: ProposalKind, evidence: Vec<ItemId>) -> ProposalId {
    seed_with(
        tb,
        kind,
        evidence,
        ChangeSet::new(RunKind::Tidy, None),
        Sensitivity::Normal,
    )
    .await
}

/// A proposal of `kind` over `evidence` carrying `change` at `sensitivity`.
async fn seed_with(
    tb: &Testbed,
    kind: ProposalKind,
    evidence: Vec<ItemId>,
    change: ChangeSet,
    sensitivity: Sensitivity,
) -> ProposalId {
    tb.store
        .add_proposal(
            NewProposal {
                kind,
                summary: format!("A {} proposal", kind.as_str()),
                evidence,
                change,
                sensitivity,
                source_run: None,
            },
            tb.clock.now(),
        )
        .await
        .unwrap()
        .id
}

/// An open proposal and a deferred one past its week are listed, newest first; a
/// deferred one whose week is not up yet is not.
#[tokio::test]
async fn lists_open_and_returns_deferred_newest_first() {
    let tb = Testbed::new();
    let deps = tb.deps();
    let note = tb.seed(ItemKind::Note, "first note").await;
    let open_id = seed(&tb, ProposalKind::Link, vec![note]).await;
    tb.clock.advance(SignedDuration::from_hours(1));
    let note = tb.seed(ItemKind::Note, "second note").await;
    let deferred_id = seed(&tb, ProposalKind::Link, vec![note]).await;
    proposals::decide(&deps, deferred_id, ProposalDecision::NotNow)
        .await
        .unwrap();
    // The week is up, and a newer open one arrives after it.
    tb.clock.advance(SignedDuration::from_hours(24 * 7));
    let note = tb.seed(ItemKind::Note, "third note").await;
    let new_id = seed(&tb, ProposalKind::Link, vec![note]).await;
    tb.clock.advance(SignedDuration::from_hours(1));
    let note = tb.seed(ItemKind::Note, "fourth note").await;
    let not_yet_id = seed(&tb, ProposalKind::Link, vec![note]).await;
    proposals::decide(&deps, not_yet_id, ProposalDecision::NotNow)
        .await
        .unwrap();

    let inbox = proposals::inbox(&deps).await.unwrap();
    let ids: Vec<_> = inbox.iter().map(|row| row.proposal.id).collect();
    assert_eq!(
        ids,
        vec![new_id, deferred_id, open_id],
        "newest first, by the last decision or the creation"
    );
    assert!(
        !ids.contains(&not_yet_id),
        "a deferred one whose week is not up stays out"
    );
}

/// Evidence the store no longer knows is shown without a title; a `Removed` item keeps
/// its title, marked removed.
#[tokio::test]
async fn evidence_marks_removed_and_unknown() {
    let tb = Testbed::new();
    let live = tb.seed(ItemKind::Task, "Call the dentist").await;
    let gone = tb.seed(ItemKind::Task, "Old note").await;
    tb.set_status(gone, ItemStatus::Removed).await;
    let unknown = ItemId::new();
    seed(&tb, ProposalKind::Link, vec![live, gone, unknown]).await;

    let inbox = proposals::inbox(&tb.deps()).await.unwrap();
    assert_eq!(inbox.len(), 1);
    assert_eq!(
        inbox[0].evidence,
        vec![
            EvidenceItem {
                id: live,
                title: Some("Call the dentist".to_string()),
                removed: false,
                sensitivity: Sensitivity::Normal,
            },
            EvidenceItem {
                id: gone,
                title: Some("Old note".to_string()),
                removed: true,
                sensitivity: Sensitivity::Normal,
            },
            EvidenceItem {
                id: unknown,
                title: None,
                removed: false,
                sensitivity: Sensitivity::Normal,
            },
        ],
        "the evidence is shown as it is, in the proposal's own order"
    );
}

/// The lines are the plain words of the change with the current titles.
#[tokio::test]
async fn lines_describe_the_change_with_current_titles() {
    let tb = Testbed::new();
    let item = tb.seed(ItemKind::Note, "A").await;
    let change = ChangeSet {
        run: RunKind::Tidy,
        capture: None,
        ops: vec![ChangeOp::Update {
            id: item,
            patch: ItemPatch {
                title: Some("B".to_string()),
                ..ItemPatch::default()
            },
            reason: "the dream found it".to_string(),
        }],
        role: None,
        model: None,
    };
    seed_with(
        &tb,
        ProposalKind::Stale,
        vec![item],
        change,
        Sensitivity::Normal,
    )
    .await;

    let inbox = proposals::inbox(&tb.deps()).await.unwrap();
    assert_eq!(inbox.len(), 1);
    assert_eq!(inbox[0].lines, vec!["rename \"A\" → \"B\""]);
}

/// An item the lines name is gone: the lines fall back to the ops' reasons, never an
/// error — the user still decides.
#[tokio::test]
async fn lines_fall_back_to_op_reasons_when_an_item_is_gone() {
    let tb = Testbed::new();
    let item = tb.seed(ItemKind::Note, "A").await;
    let change = ChangeSet {
        run: RunKind::Tidy,
        capture: None,
        ops: vec![
            ChangeOp::Update {
                id: ItemId::new(),
                patch: ItemPatch {
                    title: Some("B".to_string()),
                    ..ItemPatch::default()
                },
                reason: "the dream found it".to_string(),
            },
            ChangeOp::Update {
                id: item,
                patch: ItemPatch {
                    body: Some("rewritten".to_string()),
                    ..ItemPatch::default()
                },
                reason: "and this one too".to_string(),
            },
        ],
        role: None,
        model: None,
    };
    seed_with(
        &tb,
        ProposalKind::Stale,
        vec![item],
        change,
        Sensitivity::Normal,
    )
    .await;

    let inbox = proposals::inbox(&tb.deps()).await.unwrap();
    assert_eq!(inbox.len(), 1);
    assert_eq!(
        inbox[0].lines,
        vec!["1. the dream found it", "2. and this one too"]
    );
}

/// `ProjectSummary` proposals are listed too: they are not card kinds, but the user
/// decides them here.
#[tokio::test]
async fn project_summary_proposals_are_listed() {
    let tb = Testbed::new();
    let note = tb.seed(ItemKind::Note, "a project note").await;
    seed(&tb, ProposalKind::ProjectSummary, vec![note]).await;

    let inbox = proposals::inbox(&tb.deps()).await.unwrap();
    assert_eq!(inbox.len(), 1, "a project summary is listed");
    assert_eq!(inbox[0].proposal.kind, ProposalKind::ProjectSummary);
}

/// The inbox's buttons are the card's buttons: the same three, in the same order.
#[tokio::test]
async fn the_buttons_are_the_cards_buttons() {
    let tb = Testbed::new();
    let deps = tb.deps();
    let note = tb.seed(ItemKind::Note, "the evidence").await;
    let id = seed(&tb, ProposalKind::Link, vec![note]).await;
    let proposal = tb.store.get_proposal(id).await.unwrap().unwrap();
    let card = proposals::cards(&deps, std::slice::from_ref(&proposal))
        .await
        .unwrap()
        .remove(0);

    let inbox = proposals::inbox(&deps).await.unwrap();
    assert_eq!(inbox.len(), 1);
    assert_eq!(
        inbox[0].buttons, card.buttons,
        "the same buttons as the card"
    );
    let labels: Vec<&str> = inbox[0]
        .buttons
        .iter()
        .map(|button| button.label.as_str())
        .collect();
    assert_eq!(labels, vec!["Accept", "Reject", "Not now"]);
}

/// Reading the inbox writes nothing: the proposal is still `Open`, undecided, and no
/// run was applied.
#[tokio::test]
async fn nothing_is_written() {
    let tb = Testbed::new();
    let deps = tb.deps();
    let note = tb.seed(ItemKind::Note, "the evidence").await;
    let id = seed(&tb, ProposalKind::Link, vec![note]).await;
    let runs_before = tb.store.recent_runs(None, 10).await.unwrap().len();

    let inbox = proposals::inbox(&deps).await.unwrap();
    assert_eq!(inbox.len(), 1);
    let proposal = tb.store.get_proposal(id).await.unwrap().unwrap();
    assert_eq!(proposal.state, ProposalState::Open);
    assert_eq!(proposal.decided_at, None);
    assert_eq!(
        tb.store.recent_runs(None, 10).await.unwrap().len(),
        runs_before,
        "the read applied nothing"
    );
}

/// A proposal is sensitive when it or any evidence item is: an unknown evidence id
/// counts as `Normal`.
#[tokio::test]
async fn sensitive_is_set_by_the_proposal_or_any_evidence_item() {
    let tb = Testbed::new();
    let plain = tb.seed(ItemKind::Note, "plain").await;
    let secret = tb
        .seed_item(ItemKind::Note, "secret", Sensitivity::Sensitive)
        .await;
    let plain_id = seed(&tb, ProposalKind::Link, vec![plain]).await;
    tb.clock.advance(SignedDuration::from_hours(1));
    let secret_id = seed(&tb, ProposalKind::Link, vec![secret]).await;
    tb.clock.advance(SignedDuration::from_hours(1));
    let own_note = tb.seed(ItemKind::Note, "a sensitive proposal").await;
    let sensitive_id = seed_with(
        &tb,
        ProposalKind::Link,
        vec![own_note],
        ChangeSet::new(RunKind::Tidy, None),
        Sensitivity::Sensitive,
    )
    .await;
    tb.clock.advance(SignedDuration::from_hours(1));
    let unknown_id = seed(&tb, ProposalKind::Link, vec![ItemId::new()]).await;

    let inbox = proposals::inbox(&tb.deps()).await.unwrap();
    let rows: Vec<(ProposalId, bool)> = inbox
        .iter()
        .map(|row| (row.proposal.id, row.sensitive))
        .collect();
    // Newest first: unknown evidence (counts as Normal), the sensitive proposal, the
    // secret evidence, the plain one.
    assert_eq!(rows.len(), 4);
    assert!(!rows[0].1 && rows[0].0 == unknown_id);
    assert!(
        rows[1].1 && rows[1].0 == sensitive_id,
        "the proposal is sensitive"
    );
    assert!(
        rows[2].1 && rows[2].0 == secret_id,
        "the evidence is sensitive"
    );
    assert!(
        !rows[3].1 && rows[3].0 == plain_id,
        "a plain proposal is not"
    );
}

/// `proposal_is_sensitive` answers the same as the inbox for the same proposal, and an
/// unknown id is `Invalid`.
#[tokio::test]
async fn proposal_is_sensitive_agrees_with_inbox() {
    let tb = Testbed::new();
    let deps = tb.deps();
    let plain = tb.seed(ItemKind::Note, "plain").await;
    let secret = tb
        .seed_item(ItemKind::Note, "secret", Sensitivity::Sensitive)
        .await;
    seed(&tb, ProposalKind::Link, vec![plain]).await;
    seed(&tb, ProposalKind::Link, vec![secret]).await;

    let inbox = proposals::inbox(&deps).await.unwrap();
    for row in &inbox {
        assert_eq!(
            proposals::proposal_is_sensitive(&deps, row.proposal.id)
                .await
                .unwrap(),
            row.sensitive
        );
    }
    let err = proposals::proposal_is_sensitive(&deps, ProposalId::new())
        .await
        .unwrap_err();
    assert!(
        matches!(err, EngineError::Invalid(_)),
        "an unknown proposal is Invalid: {err:?}"
    );
}

/// With more than [`INBOX_LIMIT`] open proposals, cutting before the newest-first
/// sort would lose the newest. The scan reads
/// enough to sort, then cuts: the newest of 51 leads, and the page shows 50.
#[tokio::test]
async fn the_newest_of_51_open_proposals_is_listed() {
    let tb = Testbed::new();
    let mut ids = Vec::new();
    for i in 0..51 {
        let note = tb.seed(ItemKind::Note, &format!("Backlog note {i}")).await;
        let id = tb
            .store
            .add_proposal(
                NewProposal {
                    kind: ProposalKind::Link,
                    summary: format!("Backlog link {i}"),
                    evidence: vec![note],
                    change: ChangeSet::new(RunKind::Tidy, None),
                    sensitivity: Sensitivity::Normal,
                    source_run: None,
                },
                tb.clock.now(),
            )
            .await
            .unwrap()
            .id;
        ids.push(id);
        tb.clock.advance(SignedDuration::from_mins(1));
    }

    let inbox = proposals::inbox(&tb.deps()).await.unwrap();
    assert_eq!(
        inbox.len(),
        INBOX_LIMIT as usize,
        "the inbox cuts to the limit after sorting"
    );
    assert_eq!(
        inbox.first().map(|row| row.proposal.id),
        Some(ids[50]),
        "the newest proposal leads"
    );
    assert_eq!(
        inbox.last().map(|row| row.proposal.id),
        Some(ids[1]),
        "the oldest of the 50 shown is the second newest"
    );
}

/// The flag looks beyond the evidence. A proposal whose
/// op updates a `Sensitive` item that is **not** in its evidence is sensitive —
/// the inbox row and `proposal_is_sensitive` both say so.
#[tokio::test]
async fn an_op_touching_a_sensitive_item_outside_the_evidence_is_sensitive() {
    let tb = Testbed::new();
    let deps = tb.deps();
    let plain = tb.seed(ItemKind::Note, "plain evidence").await;
    let secret = tb
        .seed_item(ItemKind::Note, "secret target", Sensitivity::Sensitive)
        .await;
    let change = ChangeSet {
        run: RunKind::Tidy,
        capture: None,
        ops: vec![ChangeOp::Update {
            id: secret,
            patch: ItemPatch {
                title: Some("secret renamed".to_string()),
                ..ItemPatch::default()
            },
            reason: "the dream found it".to_string(),
        }],
        role: None,
        model: None,
    };
    let id = seed_with(
        &tb,
        ProposalKind::Stale,
        vec![plain],
        change,
        Sensitivity::Normal,
    )
    .await;

    let inbox = proposals::inbox(&deps).await.unwrap();
    assert_eq!(inbox.len(), 1);
    assert!(
        inbox[0].sensitive,
        "the op's target is sensitive, so the row is"
    );
    assert!(
        proposals::proposal_is_sensitive(&deps, id).await.unwrap(),
        "the press route answers the same"
    );
}

/// A create draft's own sensitivity makes the proposal sensitive too: the draft
/// names an item the ops will make, and it may be `Sensitive`.
#[tokio::test]
async fn a_sensitive_create_draft_is_sensitive() {
    let tb = Testbed::new();
    let plain = tb.seed(ItemKind::Note, "plain evidence").await;
    let mut draft = ItemDraft::new(ItemKind::Note, "a secret note");
    draft.sensitivity = Sensitivity::Sensitive;
    let change = ChangeSet {
        run: RunKind::Tidy,
        capture: None,
        ops: vec![ChangeOp::Create {
            draft,
            reason: "the dream found it".to_string(),
        }],
        role: None,
        model: None,
    };
    let id = seed_with(
        &tb,
        ProposalKind::Stale,
        vec![plain],
        change,
        Sensitivity::Normal,
    )
    .await;

    let inbox = proposals::inbox(&tb.deps()).await.unwrap();
    assert_eq!(inbox.len(), 1);
    assert!(inbox[0].sensitive, "the create draft is sensitive");
    assert!(
        proposals::proposal_is_sensitive(&tb.deps(), id)
            .await
            .unwrap()
    );
}

/// The line builder names the move's "from"
/// project too, so a Normal task moved out of a Sensitive project is sensitive —
/// the flag must see what the lines name, not only the evidence and the targets.
#[tokio::test]
async fn moving_a_task_out_of_a_sensitive_project_is_sensitive() {
    let tb = Testbed::new();
    let deps = tb.deps();
    let secret_project = tb
        .seed_item(ItemKind::Project, "secret project", Sensitivity::Sensitive)
        .await;
    let plain_project = tb.seed(ItemKind::Project, "plain project").await;
    let mut draft = ItemDraft::new(ItemKind::Task, "the task");
    draft.project = Some(ItemRef::Existing(secret_project));
    let task = tb.seed_draft(draft).await;
    let change = ChangeSet {
        run: RunKind::Tidy,
        capture: None,
        ops: vec![ChangeOp::Update {
            id: task,
            patch: ItemPatch {
                project: Some(Some(ItemRef::Existing(plain_project))),
                ..ItemPatch::default()
            },
            reason: "the dream found it".to_string(),
        }],
        role: None,
        model: None,
    };
    let id = seed_with(
        &tb,
        ProposalKind::Link,
        vec![task],
        change,
        Sensitivity::Normal,
    )
    .await;

    let inbox = proposals::inbox(&deps).await.unwrap();
    assert_eq!(inbox.len(), 1);
    assert!(
        inbox[0].sensitive,
        "the move names the sensitive from-project in its line"
    );
    assert!(
        proposals::proposal_is_sensitive(&deps, id).await.unwrap(),
        "the press route answers the same"
    );
}

/// An op carrying its own `Sensitive` level
/// — a collection create here — makes the proposal sensitive, even though the
/// evidence is plain and no item is touched.
#[tokio::test]
async fn an_op_with_its_own_sensitive_level_is_sensitive() {
    let tb = Testbed::new();
    let deps = tb.deps();
    let plain = tb.seed(ItemKind::Note, "plain evidence").await;
    let change = ChangeSet {
        run: RunKind::Tidy,
        capture: None,
        ops: vec![ChangeOp::CreateCollection {
            name: "a secret collection".to_string(),
            sensitivity: Sensitivity::Sensitive,
            reason: "the dream found it".to_string(),
        }],
        role: None,
        model: None,
    };
    let id = seed_with(
        &tb,
        ProposalKind::Page,
        vec![plain],
        change,
        Sensitivity::Normal,
    )
    .await;

    let inbox = proposals::inbox(&deps).await.unwrap();
    assert_eq!(inbox.len(), 1);
    assert!(inbox[0].sensitive, "the op's own level is sensitive");
    assert!(proposals::proposal_is_sensitive(&deps, id).await.unwrap());
}

/// The lines' fallback must not drop the sensitive-target check —
/// op 2 names an item the store does not know, so the lines fall back to the ops'
/// reasons, and the proposal stays sensitive through op 1's target.
#[tokio::test]
async fn a_sensitive_target_stays_sensitive_when_the_lines_fall_back() {
    let tb = Testbed::new();
    let deps = tb.deps();
    let plain = tb.seed(ItemKind::Note, "plain evidence").await;
    let secret = tb
        .seed_item(ItemKind::Note, "secret target", Sensitivity::Sensitive)
        .await;
    let change = ChangeSet {
        run: RunKind::Tidy,
        capture: None,
        ops: vec![
            ChangeOp::Update {
                id: secret,
                patch: ItemPatch {
                    title: Some("secret renamed".to_string()),
                    ..ItemPatch::default()
                },
                reason: "the dream found it".to_string(),
            },
            ChangeOp::Update {
                id: ItemId::new(),
                patch: ItemPatch {
                    title: Some("x".to_string()),
                    ..ItemPatch::default()
                },
                reason: "and this one too".to_string(),
            },
        ],
        role: None,
        model: None,
    };
    let id = seed_with(
        &tb,
        ProposalKind::Stale,
        vec![plain],
        change,
        Sensitivity::Normal,
    )
    .await;

    let inbox = proposals::inbox(&deps).await.unwrap();
    assert_eq!(inbox.len(), 1);
    assert_eq!(
        inbox[0].lines.len(),
        2,
        "the lines fell back to the ops' reasons"
    );
    assert!(
        inbox[0].sensitive,
        "the fallback keeps the sensitive-target check"
    );
    assert!(proposals::proposal_is_sensitive(&deps, id).await.unwrap());
}
