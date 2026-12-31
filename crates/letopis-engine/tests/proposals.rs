//! Proposals: the queue the user decides — Accept applies the change as a
//! user run (undoable), Reject and Not now change nothing, Not now re-offers after
//! 7 days, a second press is "Already decided.", and evidence or targets that moved on
//! mark the proposal stale.

// Test code fails loudly on broken preconditions; R6's ban on unwrap/expect/panic is for
// library code (same reason as the testkit's crate-level allow).
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use common::Testbed;
use jiff::SignedDuration;
use letopis_core::attention::AskSurface;
use letopis_core::change::{ChangeOp, ChangeSet, ItemDraft, ItemPatch, RunKind, UndoTarget};
use letopis_core::chat::{ButtonAction, ChannelRef, Command};
use letopis_core::error::StoreError;
use letopis_core::ids::{ItemId, JobId, ProposalId};
use letopis_core::item::{ItemKind, ItemStatus, MAX_TITLE_CHARS, Provenance};
use letopis_core::job::{Job, JobKind, NewJob};
use letopis_core::pages::PageScope;
use letopis_core::ports::{
    ChangeLogRead, Clock, ItemRead, JobQueue, KnowledgeWrite, KvStore, PageRead, ProposalRepo,
};
use letopis_core::proposal::{NewProposal, ProposalDecision, ProposalKind, ProposalState};
use letopis_engine::attention;
use letopis_engine::commands::Commands;
use letopis_engine::error::EngineError;
use letopis_engine::proposals::{self, DecisionOutcome, ProposalCardJob, Proposals};
use letopis_engine::undo::Undoer;
use letopis_engine::worker::JobHandler;
use letopis_engine::worker::Worker;
use letopis_testkit::{Hook, HookedStore};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

/// Seeds a note-only proposal of `kind` over `evidence`.
async fn seed_proposal(tb: &Testbed, kind: ProposalKind, evidence: Vec<ItemId>) -> ProposalId {
    tb.store
        .add_proposal(
            NewProposal {
                kind,
                summary: format!("A {} proposal", kind.as_str()),
                evidence,
                change: ChangeSet::new(RunKind::Tidy, None),
                sensitivity: letopis_core::item::Sensitivity::Normal,
                source_run: None,
            },
            tb.clock.now(),
        )
        .await
        .unwrap()
        .id
}

/// A command with no options.
fn cmd(name: &str) -> Command {
    Command {
        name: name.to_string(),
        options: Vec::new(),
    }
}

/// Accept applies the change set as a user run, the reply carries the Undo button,
/// and undoing that run reverts the change.
#[tokio::test]
async fn accept_applies_the_change_and_undo_reverts_it() {
    let tb = Testbed::new();
    let deps = tb.deps();
    let evidence = tb.seed(ItemKind::Task, "Call the dentist").await;
    // The proposal's change: create a note.
    let change = ChangeSet {
        run: RunKind::Tidy,
        capture: None,
        ops: vec![ChangeOp::Create {
            draft: ItemDraft::new(ItemKind::Note, "The dentist called back"),
            reason: "the dream found it".to_string(),
        }],
        role: None,
        model: None,
    };
    let id = tb
        .store
        .add_proposal(
            NewProposal {
                kind: ProposalKind::Link,
                summary: "Note the callback".to_string(),
                evidence: vec![evidence],
                change,
                sensitivity: letopis_core::item::Sensitivity::Normal,
                source_run: None,
            },
            tb.clock.now(),
        )
        .await
        .unwrap()
        .id;
    let reply = proposals::decide(&deps, id, ProposalDecision::Accept)
        .await
        .unwrap();
    assert!(reply.text.ends_with("\n-# ✓ accepted"), "{}", reply.text);
    assert_eq!(reply.buttons.len(), 1, "the reply offers the undo");
    let undo = match &reply.buttons[0].action {
        ButtonAction::Undo(UndoTarget::Run(run)) => *run,
        other => panic!("expected an undo button, got {other:?}"),
    };
    // The proposal is decided, and the change applied as a user run.
    let proposal = tb.store.get_proposal(id).await.unwrap().unwrap();
    assert_eq!(proposal.state, ProposalState::Accepted);
    assert!(proposal.decided_at.is_some());
    let runs = tb.store.recent_runs(Some(RunKind::User), 10).await.unwrap();
    assert!(
        runs.iter().any(|run| run.run == undo && run.changes == 1),
        "the change applied as one user-run change"
    );
    // The created item is there; undoing the run removes it again.
    let live = tb.store.list_items(&Default::default()).await.unwrap();
    assert!(
        live.iter()
            .any(|item| item.title == "The dentist called back"),
        "the change went through"
    );
    let undone = Undoer::new(deps.clone())
        .undo(UndoTarget::Run(undo))
        .await
        .unwrap();
    assert!(undone.starts_with("Undone:"), "{undone}");
    let live = tb.store.list_items(&Default::default()).await.unwrap();
    assert!(
        !live
            .iter()
            .any(|item| item.title == "The dentist called back"),
        "the undo reverted the change"
    );
}

/// One page per scope — a proposal whose scope a page already holds (the scope
/// filled between the signal and the accept) extends that page instead of adding a
/// second one: the page keeps its question, and its sensitivity becomes the strictest
/// of the two.
#[tokio::test]
async fn an_overlapping_page_proposal_extends_the_existing_page() {
    let tb = Testbed::new();
    let deps = tb.deps();
    let scope = PageScope::WaitingOn {
        value: "money".to_string(),
    };
    // The proposal: create the money page, from Sensitive material.
    let change = ChangeSet {
        run: RunKind::Tidy,
        capture: None,
        ops: vec![ChangeOp::CreatePage {
            question: "What is waiting on money?".to_string(),
            scope: scope.clone(),
            built_in: None,
            sensitivity: letopis_core::item::Sensitivity::Sensitive,
            reason: "the signal: a cluster of money waits".to_string(),
        }],
        role: None,
        model: None,
    };
    let id = tb
        .store
        .add_proposal(
            NewProposal {
                kind: ProposalKind::Page,
                summary: "Keep a page on money?".to_string(),
                evidence: Vec::new(),
                change,
                sensitivity: letopis_core::item::Sensitivity::Sensitive,
                source_run: None,
            },
            tb.clock.now(),
        )
        .await
        .unwrap()
        .id;
    // The scope fills first: a Normal page already holds it.
    let mut fill = ChangeSet::new(RunKind::Page, None);
    fill.ops.push(ChangeOp::CreatePage {
        question: "What waits on money?".to_string(),
        scope: scope.clone(),
        built_in: None,
        sensitivity: letopis_core::item::Sensitivity::Normal,
        reason: "test fixture".to_string(),
    });
    tb.store.apply(fill, tb.clock.now()).await.unwrap();

    // Accept: the proposal extends the existing page, it does not add a second one.
    let reply = proposals::decide(&deps, id, ProposalDecision::Accept)
        .await
        .unwrap();
    assert!(reply.text.ends_with("\n-# ✓ accepted"), "{}", reply.text);
    let pages = tb.store.list_pages(true).await.unwrap();
    assert_eq!(pages.len(), 1, "one page per scope: {pages:?}");
    assert_eq!(
        pages[0].question, "What waits on money?",
        "the page keeps its own question"
    );
    assert_eq!(
        pages[0].sensitivity,
        letopis_core::item::Sensitivity::Sensitive,
        "the strictest sensitivity wins"
    );
}

/// A failed accept is a clear failure — the proposal stays `Open`, the
/// owner sees the error (the hub turns it into an "I couldn't decide that" line), and
/// a second press tries again instead of saying "Already decided."
#[tokio::test]
async fn a_failed_accept_leaves_the_proposal_pressable_again() {
    let tb = Testbed::new();
    let deps = tb.deps();
    let item = tb.seed(ItemKind::Task, "Call the dentist").await;
    // A change that cannot apply: the patch makes the item invalid (a title over the
    // cap). The target is live, so the stale check passes and the apply fails.
    let change = ChangeSet {
        run: RunKind::Tidy,
        capture: None,
        ops: vec![ChangeOp::Update {
            id: item,
            patch: ItemPatch {
                title: Some("x".repeat(MAX_TITLE_CHARS + 1)),
                ..ItemPatch::default()
            },
            reason: "the dream found it".to_string(),
        }],
        role: None,
        model: None,
    };
    let id = tb
        .store
        .add_proposal(
            NewProposal {
                kind: ProposalKind::Contradiction,
                summary: "Retitle the task".to_string(),
                evidence: Vec::new(),
                change,
                sensitivity: letopis_core::item::Sensitivity::Normal,
                source_run: None,
            },
            tb.clock.now(),
        )
        .await
        .unwrap()
        .id;
    let err = proposals::decide(&deps, id, ProposalDecision::Accept)
        .await
        .unwrap_err();
    assert!(
        matches!(err, EngineError::Store(StoreError::Invalid(_))),
        "a clear failure, not Already decided.: {err:?}"
    );
    // The proposal is still Open: a second press tries again, not "Already decided."
    let err2 = proposals::decide(&deps, id, ProposalDecision::Accept)
        .await
        .unwrap_err();
    assert!(
        matches!(err2, EngineError::Store(StoreError::Invalid(_))),
        "{err2:?}"
    );
    let proposal = tb.store.get_proposal(id).await.unwrap().unwrap();
    assert_eq!(proposal.state, ProposalState::Open);
}

/// A Conflict from the apply itself (a duplicate collection) is a
/// real failure — the user sees the error line, not "Already decided." — and the
/// proposal stays open.
#[tokio::test]
async fn a_conflict_from_the_apply_is_not_already_decided() {
    let tb = Testbed::new();
    let deps = tb.deps();
    // An existing collection to duplicate.
    tb.store
        .apply(
            ChangeSet {
                run: RunKind::User,
                capture: None,
                ops: vec![ChangeOp::CreateCollection {
                    name: "Errands".to_string(),
                    sensitivity: letopis_core::item::Sensitivity::Normal,
                    reason: "the owner asked".to_string(),
                }],
                role: None,
                model: None,
            },
            tb.clock.now(),
        )
        .await
        .unwrap();
    let item = tb.seed(ItemKind::Task, "Call the dentist").await;
    let id = tb
        .store
        .add_proposal(
            NewProposal {
                kind: ProposalKind::Contradiction,
                summary: "Make an Errands collection".to_string(),
                evidence: vec![item],
                change: ChangeSet {
                    run: RunKind::Tidy,
                    capture: None,
                    ops: vec![ChangeOp::CreateCollection {
                        name: "Errands".to_string(),
                        sensitivity: letopis_core::item::Sensitivity::Normal,
                        reason: "the dream thought so".to_string(),
                    }],
                    role: None,
                    model: None,
                },
                sensitivity: letopis_core::item::Sensitivity::Normal,
                source_run: None,
            },
            tb.clock.now(),
        )
        .await
        .unwrap()
        .id;
    let err = proposals::decide(&deps, id, ProposalDecision::Accept)
        .await
        .unwrap_err();
    assert!(
        matches!(err, EngineError::Store(StoreError::Conflict(_))),
        "the apply's Conflict is an error, not Already decided.: {err:?}"
    );
    // The transaction rolled back: the proposal is still open.
    let proposal = tb.store.get_proposal(id).await.unwrap().unwrap();
    assert_eq!(proposal.state, ProposalState::Open);
}

/// Accept applies even to a `Confirmed` item: the user's approval is what lets the
/// change through, where a model run would be refused.
#[tokio::test]
async fn accept_applies_to_a_confirmed_item() {
    let tb = Testbed::new();
    let deps = tb.deps();
    let item = tb.seed(ItemKind::Task, "Call the dentist").await;
    // Confirm the item (a user run at the clock's time, so not "changed after").
    tb.store
        .apply(
            ChangeSet {
                run: RunKind::User,
                capture: None,
                ops: vec![ChangeOp::Update {
                    id: item,
                    patch: ItemPatch {
                        provenance: Some(Provenance::Confirmed),
                        ..ItemPatch::default()
                    },
                    reason: "the owner confirmed it".to_string(),
                }],
                role: None,
                model: None,
            },
            tb.clock.now(),
        )
        .await
        .unwrap();
    let id = seed_proposal(&tb, ProposalKind::Link, vec![item]).await;
    let reply = proposals::decide(&deps, id, ProposalDecision::Accept)
        .await
        .unwrap();
    assert!(reply.text.ends_with("\n-# ✓ accepted"), "{}", reply.text);
    let proposal = tb.store.get_proposal(id).await.unwrap().unwrap();
    assert_eq!(proposal.state, ProposalState::Accepted);
}

/// Reject records the decision and changes nothing.
#[tokio::test]
async fn reject_changes_nothing() {
    let tb = Testbed::new();
    let deps = tb.deps();
    let evidence = tb.seed(ItemKind::Task, "Call the dentist").await;
    let id = seed_proposal(&tb, ProposalKind::Contradiction, vec![evidence]).await;
    let reply = proposals::decide(&deps, id, ProposalDecision::Reject)
        .await
        .unwrap();
    assert!(reply.text.ends_with("\n-# ✗ rejected"), "{}", reply.text);
    assert!(reply.buttons.is_empty(), "no buttons on a rejection");
    let proposal = tb.store.get_proposal(id).await.unwrap().unwrap();
    assert_eq!(proposal.state, ProposalState::Rejected);
    assert!(proposal.decided_at.is_some());
    // No run was applied by the decision (the seed's own run stays), and the item is
    // untouched.
    let runs = tb.store.recent_runs(None, 10).await.unwrap();
    assert_eq!(runs.len(), 1, "only the seed's run exists");
}

/// Not now changes nothing but defers; the proposal is offered again after 7 days
/// with a fake clock, otherwise it would answer "Already decided." forever.
#[tokio::test]
async fn not_now_defers_and_re_offers_after_seven_days() {
    let tb = Testbed::new();
    let deps = tb.deps();
    let id = seed_proposal(&tb, ProposalKind::Stale, Vec::new()).await;
    let reply = proposals::decide(&deps, id, ProposalDecision::NotNow)
        .await
        .unwrap();
    assert!(reply.text.ends_with("\n-# later"), "{}", reply.text);
    let proposal = tb.store.get_proposal(id).await.unwrap().unwrap();
    assert_eq!(proposal.state, ProposalState::Deferred);
    // Not offered while the week is up.
    let open = tb.store.open_proposals(10, tb.clock.now()).await.unwrap();
    assert!(open.is_empty(), "a fresh deferral stays out");
    // Offered again from the 7th day on.
    tb.clock.advance(SignedDuration::from_hours(24 * 7));
    let open = tb.store.open_proposals(10, tb.clock.now()).await.unwrap();
    assert_eq!(open.len(), 1, "seven days re-offers it");
    assert_eq!(open[0].id, id);
}

/// A re-offered "Not now" stays decidable — after the 7-day wait the
/// re-sent card's Accept press goes through and applies the change.
#[tokio::test]
async fn a_re_offered_proposal_can_still_be_accepted() {
    let tb = Testbed::new();
    let deps = tb.deps();
    let evidence = tb.seed(ItemKind::Task, "Call the dentist").await;
    let change = ChangeSet {
        run: RunKind::Tidy,
        capture: None,
        ops: vec![ChangeOp::Create {
            draft: ItemDraft::new(ItemKind::Note, "The dentist called back"),
            reason: "the dream found it".to_string(),
        }],
        role: None,
        model: None,
    };
    let id = tb
        .store
        .add_proposal(
            NewProposal {
                kind: ProposalKind::Link,
                summary: "Note the callback".to_string(),
                evidence: vec![evidence],
                change,
                sensitivity: letopis_core::item::Sensitivity::Normal,
                source_run: None,
            },
            tb.clock.now(),
        )
        .await
        .unwrap()
        .id;
    // Not now: deferred, and not decidable while the week is up.
    let reply = proposals::decide(&deps, id, ProposalDecision::NotNow)
        .await
        .unwrap();
    assert!(reply.text.ends_with("\n-# later"), "{}", reply.text);
    // Seven days on, the card is offered again…
    tb.clock.advance(SignedDuration::from_hours(24 * 7));
    let open = tb.store.open_proposals(10, tb.clock.now()).await.unwrap();
    assert_eq!(open.len(), 1, "the deferred proposal comes back");
    // …and the press on it decides: the change applies, the undo stays.
    let reply = proposals::decide(&deps, id, ProposalDecision::Accept)
        .await
        .unwrap();
    assert!(reply.text.ends_with("\n-# ✓ accepted"), "{}", reply.text);
    assert_eq!(reply.buttons.len(), 1, "the undo stays on Accept");
    let live = tb.store.list_items(&Default::default()).await.unwrap();
    assert!(
        live.iter()
            .any(|item| item.title == "The dentist called back"),
        "the re-offered proposal applied its change"
    );
    let proposal = tb.store.get_proposal(id).await.unwrap().unwrap();
    assert_eq!(proposal.state, ProposalState::Accepted);
}

/// A second press (or an old card) answers "Already decided." and changes nothing
///.
#[tokio::test]
async fn a_second_press_is_already_decided() {
    let tb = Testbed::new();
    let deps = tb.deps();
    let id = seed_proposal(&tb, ProposalKind::Link, Vec::new()).await;
    proposals::decide(&deps, id, ProposalDecision::Reject)
        .await
        .unwrap();
    let reply = proposals::decide(&deps, id, ProposalDecision::Accept)
        .await
        .unwrap();
    assert!(
        reply.text.ends_with("\n-# already decided"),
        "{}",
        reply.text
    );
    assert!(reply.buttons.is_empty());
    let proposal = tb.store.get_proposal(id).await.unwrap().unwrap();
    assert_eq!(
        proposal.state,
        ProposalState::Rejected,
        "the first decision holds"
    );
}

/// An evidence item *touched* after the proposal was made does not mark it stale
/// evidence goes stale only when **removed** — the nightly tidy
/// refiling an evidence item leaves the proposal decidable.
#[tokio::test]
async fn changed_evidence_is_not_stale_only_removed_is() {
    let tb = Testbed::new();
    let deps = tb.deps();
    let item = tb.seed(ItemKind::Task, "Call the dentist").await;
    let id = seed_proposal(&tb, ProposalKind::Link, vec![item]).await;
    // The item moves on after the proposal was made.
    tb.clock.advance(SignedDuration::from_hours(1));
    tb.store
        .apply(
            ChangeSet {
                run: RunKind::User,
                capture: None,
                ops: vec![ChangeOp::Update {
                    id: item,
                    patch: ItemPatch {
                        title: Some("Called the dentist".to_string()),
                        ..ItemPatch::default()
                    },
                    reason: "the owner did it".to_string(),
                }],
                role: None,
                model: None,
            },
            tb.clock.now(),
        )
        .await
        .unwrap();
    let reply = proposals::decide(&deps, id, ProposalDecision::Accept)
        .await
        .unwrap();
    assert!(
        reply.text.contains("-# ✓ accepted"),
        "a touched evidence item is not stale: {}",
        reply.text
    );
    let proposal = tb.store.get_proposal(id).await.unwrap().unwrap();
    assert_eq!(proposal.state, ProposalState::Accepted);
}

/// An evidence item removed after the proposal was made marks it stale too.
#[tokio::test]
async fn removed_evidence_marks_the_proposal_stale() {
    let tb = Testbed::new();
    let deps = tb.deps();
    let item = tb.seed(ItemKind::Task, "Call the dentist").await;
    let id = seed_proposal(&tb, ProposalKind::Link, vec![item]).await;
    tb.set_status(item, ItemStatus::Removed).await;
    let reply = proposals::decide(&deps, id, ProposalDecision::Accept)
        .await
        .unwrap();
    assert!(reply.text.contains("-# out of date"), "{}", reply.text);
    let proposal = tb.store.get_proposal(id).await.unwrap().unwrap();
    assert_eq!(proposal.state, ProposalState::Stale);
}

/// A note-only proposal (no ops) accepts without applying anything.
#[tokio::test]
async fn a_note_only_accept_applies_nothing() {
    let tb = Testbed::new();
    let deps = tb.deps();
    let id = seed_proposal(&tb, ProposalKind::ProjectSummary, Vec::new()).await;
    let reply = proposals::decide(&deps, id, ProposalDecision::Accept)
        .await
        .unwrap();
    assert!(reply.text.ends_with("\n-# ✓ accepted"), "{}", reply.text);
    assert!(reply.buttons.is_empty(), "nothing to undo");
    let runs = tb.store.recent_runs(None, 10).await.unwrap();
    assert!(runs.is_empty(), "a note-only proposal applies nothing");
}

/// The `proposals` job queues up to 3 open proposals as `proposal_card` jobs
/// (the newest three card kinds; the project summary is not a card kind), and each card job sends its card to the home
/// channel: the summary, the evidence titles and the three decision buttons. The cards
/// are keyed per offer, so the morning job queueing the same cards never doubles one.
#[tokio::test]
async fn the_job_queues_up_to_three_cards() {
    let tb = Testbed::new();
    let deps = tb.deps();
    let ivan = tb.seed(ItemKind::Person, "Ivan").await;
    // Four proposals, one per kind (the dedupe is per kind), all over the same item.
    // The clock moves between them so the created times — and the order they go out
    // in — are defined.
    for kind in [
        ProposalKind::Link,
        ProposalKind::Contradiction,
        ProposalKind::Stale,
        ProposalKind::ProjectSummary,
    ] {
        seed_proposal(&tb, kind, vec![ivan]).await;
        tb.clock.advance(SignedDuration::from_mins(1));
    }
    // The dream night's job, keyed for the day as the night does. The morning job
    // ran earlier: the proposals job only queues once `morning:ran:<date>` is
    // recorded — as `Morning::send` records it — so the test records it; the job does
    // not wait for a morning that already ran.
    tb.store
        .kv_set(
            "morning:ran:2026-12-08",
            &serde_json::json!({ "at": tb.clock.now().to_string(), "sent": true }),
        )
        .await
        .unwrap();
    tb.store
        .enqueue(NewJob {
            kind: JobKind::proposals(),
            payload: serde_json::json!({}),
            run_at: tb.clock.now(),
            unique_key: Some("proposals:2026-12-08".to_string()),
            max_attempts: 3,
        })
        .await
        .unwrap();
    let mut worker = Worker::new(deps.clone());
    worker.register(JobKind::proposals(), Arc::new(Proposals::new(deps.clone())));
    worker.register(
        JobKind::proposal_card(),
        Arc::new(ProposalCardJob::new(deps.clone())),
    );
    // Act: run the queue until it drains — the proposals job, then the three cards.
    while worker.run_once().await.unwrap() {}
    // Assert: three cards went out.
    let sent = tb.chat.sent();
    assert_eq!(sent.len(), 3, "three cards went out");
    for message in &sent {
        assert_eq!(message.channel.0, "dm", "cards go to the home channel");
        assert!(message.text.contains("proposal"), "{}", message.text);
        assert!(
            message.text.contains("\"Ivan\""),
            "the evidence title is on the card: {}",
            message.text
        );
        assert_eq!(message.buttons.len(), 3, "Accept / Reject / Not now");
        for button in &message.buttons {
            assert!(matches!(button.action, ButtonAction::Proposal { .. }));
        }
    }
    assert!(sent.iter().any(|m| m.text.contains("stale proposal")));
    assert!(
        !sent
            .iter()
            .any(|m| m.text.contains("project_summary proposal")),
        "the fourth card waits"
    );
}

/// The cap is per local day and holds across every trigger: the morning queues three,
/// the `proposals` job the same day queues none — the queued cards hold the day's room
/// until they send — and the next day queues three more.
#[tokio::test]
async fn the_day_queues_at_most_three_cards_across_triggers() {
    let tb = Testbed::new();
    let deps = tb.deps();
    // Arrange: six open proposals, each over its own item (the dedupe is per kind and
    // evidence set, so six Links over six items all go in).
    for n in 1..=6 {
        let item = tb.seed(ItemKind::Task, &format!("Task {n}")).await;
        seed_proposal(&tb, ProposalKind::Link, vec![item]).await;
        tb.clock.advance(SignedDuration::from_mins(1));
    }
    // Act 1: the morning's trigger queues the day's three.
    assert_eq!(
        proposals::enqueue_cards(&deps).await.unwrap(),
        3,
        "the morning queues the day's three"
    );
    // Act 2: the `proposals` job the same day — the morning job ran, so the
    // job queues now; the day's room is held by the queued cards, so it queues nothing.
    tb.store
        .kv_set(
            "morning:ran:2026-12-08",
            &serde_json::json!(tb.clock.now().to_string()),
        )
        .await
        .unwrap();
    tb.store
        .enqueue(NewJob {
            kind: JobKind::proposals(),
            payload: serde_json::json!({}),
            run_at: tb.clock.now(),
            unique_key: Some("proposals:2026-12-08".to_string()),
            max_attempts: 3,
        })
        .await
        .unwrap();
    let mut worker = Worker::new(deps.clone());
    worker.register(JobKind::proposals(), Arc::new(Proposals::new(deps.clone())));
    while worker.run_once().await.unwrap() {}
    // Assert: still three card jobs in the queue — the job queued nothing new.
    assert_eq!(
        deps.store
            .queued(&[JobKind::proposal_card()], deps.clock.now())
            .await
            .unwrap(),
        3,
        "the job queued nothing new"
    );
    // Act 3: the next day — the day is fresh (yesterday's queued cards are not today's),
    // the first three offers are seen, so the remaining three queue.
    tb.clock.advance(SignedDuration::from_hours(24));
    assert_eq!(
        proposals::enqueue_cards(&deps).await.unwrap(),
        3,
        "the next day queues three more"
    );
}

/// The card's ask is answered when the button is pressed: the card job
/// records the ask on the way out, and Accept/Reject/Not now stamp the answer.
#[tokio::test]
async fn pressing_a_button_answers_the_card_on_the_ledger() {
    let tb = Testbed::new();
    let deps = tb.deps();
    let item = tb.seed(ItemKind::Task, "Call the dentist").await;
    let id = seed_proposal(&tb, ProposalKind::Link, vec![item]).await;
    // The card goes out through its job: the ask is recorded.
    tb.store
        .enqueue(NewJob {
            kind: JobKind::proposal_card(),
            payload: serde_json::json!({ "proposal": id.to_string() }),
            run_at: tb.clock.now(),
            unique_key: None,
            max_attempts: 3,
        })
        .await
        .unwrap();
    let mut worker = Worker::new(deps.clone());
    worker.register(
        JobKind::proposal_card(),
        Arc::new(ProposalCardJob::new(deps.clone())),
    );
    while worker.run_once().await.unwrap() {}
    assert_eq!(
        attention::asks_today(&deps, std::slice::from_ref(&AskSurface::Proposal))
            .await
            .unwrap(),
        1,
        "the card went out and is on the ledger"
    );
    // Act: Not now.
    let reply = proposals::decide(&deps, id, ProposalDecision::NotNow)
        .await
        .unwrap();
    // Assert: the reply as before, and the ask answered with the button's name.
    assert!(reply.text.ends_with("\n-# later"), "{}", reply.text);
    let asked = attention::recently_asked(&deps, None, Some(id), 7)
        .await
        .unwrap();
    assert_eq!(asked.len(), 1, "the card's ask");
    assert_eq!(asked[0].answer.as_deref(), Some("notnow"));
    assert!(asked[0].answered_at.is_some(), "the press is stamped");
}

/// `/proposals` is exempt from the cap — the user asked — but the
/// asks its cards record count toward the day's budget: the queueing after them
/// sees no room left.
#[tokio::test]
async fn the_proposals_command_is_exempt_but_its_asks_count() {
    let tb = Testbed::new();
    let deps = tb.deps();
    // Arrange: six open proposals, and three asks already on the ledger for today
    // — the day's proposal cap, spent.
    for n in 1..=6 {
        let item = tb.seed(ItemKind::Task, &format!("Task {n}")).await;
        seed_proposal(&tb, ProposalKind::Link, vec![item]).await;
        tb.clock.advance(SignedDuration::from_mins(1));
    }
    for _ in 0..3 {
        attention::record_ask(&deps, AskSurface::Proposal, None, None, None)
            .await
            .unwrap();
    }
    // Act 1: `/proposals` — exempt: it sends its three anyway.
    let commands = Commands::new(deps.clone());
    let reply = commands.run(&cmd("proposals")).await.unwrap();
    assert_eq!(reply.text, "Sent 3 proposal card(s).");
    // Assert: the day's proposal asks are now six.
    assert_eq!(
        attention::asks_today(&deps, std::slice::from_ref(&AskSurface::Proposal))
            .await
            .unwrap(),
        6,
        "the command's asks count toward the day"
    );
    // Act 2: the morning's queueing — the cap is spent, so nothing queues.
    assert_eq!(
        proposals::enqueue_cards(&deps).await.unwrap(),
        0,
        "the cap is spent"
    );
}

/// Accept and Reject record their answers on the ledger, like
/// Not now.
#[tokio::test]
async fn accept_and_reject_record_their_answers() {
    let tb = Testbed::new();
    let deps = tb.deps();
    let item = tb.seed(ItemKind::Task, "Call the dentist").await;
    let accepted = seed_proposal(&tb, ProposalKind::Link, vec![item]).await;
    let rejected = seed_proposal(&tb, ProposalKind::Contradiction, vec![item]).await;
    // The cards' asks on the ledger, as the card job records them.
    for id in [accepted, rejected] {
        attention::record_ask(&deps, AskSurface::Proposal, None, Some(id), None)
            .await
            .unwrap();
    }
    // Act.
    proposals::decide(&deps, accepted, ProposalDecision::Accept)
        .await
        .unwrap();
    proposals::decide(&deps, rejected, ProposalDecision::Reject)
        .await
        .unwrap();
    // Assert.
    for (id, answer) in [(accepted, "accept"), (rejected, "reject")] {
        let asks = attention::recently_asked(&deps, None, Some(id), 7)
            .await
            .unwrap();
        assert_eq!(asks.len(), 1, "the card's ask");
        assert_eq!(asks[0].answer.as_deref(), Some(answer));
        assert!(asks[0].answered_at.is_some(), "the press is stamped");
    }
}

/// A ledger failure is logged, never fails the button — the
/// decision goes through even when the answer cannot be recorded.
#[tokio::test]
async fn a_failing_ledger_write_still_decides_the_proposal() {
    let tb = Testbed::new();
    let deps = tb.deps();
    let id = seed_proposal(&tb, ProposalKind::Link, Vec::new()).await;
    // Arrange: the card's ask is on the ledger, so the press has an answer to
    // record — without it `record_answer` finds nothing and the fault never fires.
    attention::record_ask(&deps, AskSurface::Proposal, None, Some(id), None)
        .await
        .unwrap();
    let calls = Arc::new(AtomicUsize::new(0));
    let counter = calls.clone();
    let store = Arc::new(HookedStore::new(tb.store.clone(), move |name| {
        if name == "record_answer" {
            counter.fetch_add(1, Ordering::SeqCst);
            Hook::Fail(StoreError::Backend(
                "record_answer is down in this test".into(),
            ))
        } else {
            Hook::Pass
        }
    }));
    let mut deps = tb.deps();
    deps.store = store;
    // Act: Reject.
    let reply = proposals::decide(&deps, id, ProposalDecision::Reject)
        .await
        .unwrap();
    // Assert: the answer write was attempted (once) and failed, the proposal is
    // rejected and the reply is the usual one.
    assert_eq!(
        calls.load(Ordering::SeqCst),
        1,
        "the answer write was attempted"
    );
    assert!(reply.text.ends_with("\n-# ✗ rejected"), "{}", reply.text);
    assert_eq!(
        tb.store.get_proposal(id).await.unwrap().unwrap().state,
        ProposalState::Rejected
    );
}

/// A `ProjectSummary` proposal is not offered as a card — the dream refreshes
/// project summaries by itself now; the one that waits stays for `/proposals`.
#[tokio::test]
async fn a_project_summary_proposal_is_not_offered_as_a_card() {
    let tb = Testbed::new();
    let deps = tb.deps();
    let project = tb.seed(ItemKind::Project, "The car").await;
    seed_proposal(&tb, ProposalKind::ProjectSummary, vec![project]).await;
    // Act: the queueing — the morning's trigger and the job's trigger alike.
    assert_eq!(
        proposals::enqueue_cards(&deps).await.unwrap(),
        0,
        "the summary card is not queued"
    );
    // Assert: the proposal stays open, for `/proposals` — the user's own call.
    assert_eq!(
        tb.open_proposals().await.len(),
        1,
        "it stays for /proposals"
    );
}

/// `/proposals` with none says "Nothing to decide."; with some, it
/// sends the cards and says how many went out.
#[tokio::test]
async fn the_proposals_command_lists_or_sends() {
    let tb = Testbed::new();
    let deps = tb.deps();
    let commands = Commands::new(deps.clone());
    let reply = commands.run(&cmd("proposals")).await.unwrap();
    assert_eq!(reply.text, "Nothing to decide.");
    assert!(reply.buttons.is_empty());
    // With one open proposal, the card goes to the home channel.
    seed_proposal(&tb, ProposalKind::Link, Vec::new()).await;
    let reply = commands.run(&cmd("proposals")).await.unwrap();
    assert_eq!(reply.text, "Sent 1 proposal card(s).");
    let sent = tb.chat.sent();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].buttons.len(), 3);
}

/// A card does not list `Removed` evidence items — the user decides
/// a change, not deleted knowledge.
#[tokio::test]
async fn removed_evidence_is_not_listed_on_the_card() {
    let tb = Testbed::new();
    let deps = tb.deps();
    let live = tb.seed(ItemKind::Task, "Call the dentist").await;
    let gone = tb.seed(ItemKind::Task, "Old note").await;
    let id = seed_proposal(&tb, ProposalKind::Link, vec![live, gone]).await;
    tb.set_status(gone, ItemStatus::Removed).await;
    let proposal = tb.store.get_proposal(id).await.unwrap().unwrap();
    let cards = proposals::cards(&deps, &[proposal]).await.unwrap();
    assert_eq!(cards.len(), 1);
    assert!(
        cards[0].text.contains("Call the dentist"),
        "the live evidence is listed: {}",
        cards[0].text
    );
    assert!(
        !cards[0].text.contains("Old note"),
        "removed evidence is not listed: {}",
        cards[0].text
    );
}

/// A losing race on Reject or Not now — the proposal was decided
/// between the pre-check and the store's write — answers "Already decided." instead
/// of surfacing a store error, like Accept's race mapping. The race changes nothing:
/// the proposals stay open and the next real press decides them. The store: its first
/// `decide_proposal` loses the race — the proposal was decided between the engine's
/// pre-check and the store's write (a second press arriving concurrently); everything
/// else delegates to the inner memory store.
#[tokio::test]
async fn a_losing_race_on_reject_or_not_now_is_already_decided() {
    let tb = Testbed::new();
    // Reject loses the race.
    let raced = Arc::new(AtomicBool::new(false));
    let store = Arc::new(HookedStore::new(tb.store.clone(), move |name| {
        if name == "decide_proposal" && !raced.swap(true, Ordering::SeqCst) {
            return Hook::Fail(StoreError::Conflict("proposal is already decided".into()));
        }
        Hook::Pass
    }));
    let mut deps = tb.deps();
    deps.store = store;
    let a = seed_proposal(&tb, ProposalKind::Link, Vec::new()).await;
    let reply = proposals::decide(&deps, a, ProposalDecision::Reject)
        .await
        .unwrap();
    assert!(
        reply.text.ends_with("\n-# already decided"),
        "{}",
        reply.text
    );
    // Not now loses a race too, on a fresh store.
    let raced = Arc::new(AtomicBool::new(false));
    let store = Arc::new(HookedStore::new(tb.store.clone(), move |name| {
        if name == "decide_proposal" && !raced.swap(true, Ordering::SeqCst) {
            return Hook::Fail(StoreError::Conflict("proposal is already decided".into()));
        }
        Hook::Pass
    }));
    let mut deps = tb.deps();
    deps.store = store;
    let item = tb.seed(ItemKind::Task, "Call the dentist").await;
    let b = seed_proposal(&tb, ProposalKind::Contradiction, vec![item]).await;
    let reply = proposals::decide(&deps, b, ProposalDecision::NotNow)
        .await
        .unwrap();
    assert!(
        reply.text.ends_with("\n-# already decided"),
        "{}",
        reply.text
    );
    // The race changed nothing: both proposals are still open…
    for id in [a, b] {
        let proposal = tb.store.get_proposal(id).await.unwrap().unwrap();
        assert_eq!(proposal.state, ProposalState::Open, "{id} is untouched");
    }
    // …and the next real press decides them (the race flag is spent).
    let reply = proposals::decide(&deps, b, ProposalDecision::NotNow)
        .await
        .unwrap();
    assert!(reply.text.ends_with("\n-# later"), "{}", reply.text);
    let proposal = tb.store.get_proposal(b).await.unwrap().unwrap();
    assert_eq!(proposal.state, ProposalState::Deferred);
}

/// A 22-day-old open proposal expires to Stale in the nightly step, not in the morning render.
#[tokio::test]
async fn an_old_open_proposal_expires_to_stale_and_is_not_counted() {
    let tb = Testbed::new();
    let deps = tb.deps();
    // Create the proposal 22 days ago.
    let old = tb
        .clock
        .now()
        .checked_sub(SignedDuration::from_hours(24 * 22))
        .unwrap();
    let id = tb
        .store
        .add_proposal(
            NewProposal {
                kind: ProposalKind::Link,
                summary: "Old idea".to_string(),
                evidence: Vec::new(),
                change: ChangeSet::new(RunKind::Tidy, None),
                sensitivity: letopis_core::item::Sensitivity::Normal,
                source_run: None,
            },
            old,
        )
        .await
        .unwrap()
        .id;

    // The morning render does not write: the proposal is still Open.
    let _ = letopis_engine::morning::Morning::new(deps.clone())
        .render(letopis_testkit::fixtures::date("2026-12-08"))
        .await
        .unwrap();
    let proposal = tb.store.get_proposal(id).await.unwrap().unwrap();
    assert_eq!(
        proposal.state,
        ProposalState::Open,
        "morning render must not expire"
    );

    // The nightly proposals step marks it stale.
    tb.store
        .kv_set(
            "morning:ran:2026-12-08",
            &serde_json::json!("2026-12-08T10:00:00Z"),
        )
        .await
        .unwrap();
    let job = letopis_core::job::Job {
        id: letopis_core::ids::JobId::new(),
        kind: JobKind::proposals(),
        payload: serde_json::json!({}),
        attempt: 1,
        max_attempts: 3,
        unique_key: Some("proposals:2026-12-08".to_string()),
    };
    letopis_engine::proposals::Proposals::new(deps.clone())
        .run(&job)
        .await
        .unwrap();
    let proposal = tb.store.get_proposal(id).await.unwrap().unwrap();
    assert_eq!(proposal.state, ProposalState::Stale);
}

/// A proposal deferred on day 18 is still offered on day 25 (age from the decision).
#[tokio::test]
async fn a_proposal_deferred_on_day_18_is_still_offered_on_day_25() {
    let tb = Testbed::new();
    let deps = tb.deps();
    let created = tb.clock.now();
    let id = tb
        .store
        .add_proposal(
            NewProposal {
                kind: ProposalKind::Link,
                summary: "Later idea".to_string(),
                evidence: Vec::new(),
                change: ChangeSet::new(RunKind::Tidy, None),
                sensitivity: letopis_core::item::Sensitivity::Normal,
                source_run: None,
            },
            created,
        )
        .await
        .unwrap()
        .id;
    // Defer on day 18.
    tb.clock.advance(SignedDuration::from_hours(24 * 18));
    let day18 = tb.clock.now();
    tb.store
        .decide_proposal(id, ProposalState::Deferred, day18)
        .await
        .unwrap();
    // On day 25 (7 days after deferral) it becomes offerable again, not expired.
    tb.clock.advance(SignedDuration::from_hours(24 * 7));
    tb.store
        .kv_set(
            "morning:ran:2026-01-02",
            &serde_json::json!("2026-01-02T10:00:00Z"),
        )
        .await
        .unwrap();
    let job = letopis_core::job::Job {
        id: letopis_core::ids::JobId::new(),
        kind: JobKind::proposals(),
        payload: serde_json::json!({}),
        attempt: 1,
        max_attempts: 3,
        unique_key: Some("proposals:2026-01-02".to_string()),
    };
    letopis_engine::proposals::Proposals::new(deps.clone())
        .run(&job)
        .await
        .unwrap();
    let proposal = tb.store.get_proposal(id).await.unwrap().unwrap();
    assert_ne!(
        proposal.state,
        ProposalState::Stale,
        "deferred on day 18 should not expire on day 25"
    );
}

/// A 22-day-old proposal is not in the morning count, even when the night didn't run.
#[tokio::test]
async fn an_old_proposal_is_not_in_the_morning_count_without_night_run() {
    let tb = Testbed::new();
    let deps = tb.deps();
    let old = tb
        .clock
        .now()
        .checked_sub(SignedDuration::from_hours(24 * 22))
        .unwrap();
    let item = tb.seed(ItemKind::Note, "old evidence").await;
    tb.store
        .add_proposal(
            NewProposal {
                kind: ProposalKind::Link,
                summary: "Old idea".to_string(),
                evidence: vec![item],
                change: ChangeSet::new(RunKind::Tidy, None),
                sensitivity: letopis_core::item::Sensitivity::Normal,
                source_run: None,
            },
            old,
        )
        .await
        .unwrap();
    // No night sweep. The morning count (read-only filter) must not include it.
    let morning = letopis_engine::morning::Morning::new(deps.clone());
    let msg = morning
        .render(letopis_testkit::fixtures::date("2026-12-08"))
        .await
        .unwrap();
    assert!(
        msg.is_none(),
        "expired proposal must not make the morning: {msg:?}"
    );
}

/// The night run (sweep) marks an old undecided proposal Stale.
#[tokio::test]
async fn the_night_run_marks_old_proposal_stale() {
    let tb = Testbed::new();
    let deps = tb.deps();
    let old = tb
        .clock
        .now()
        .checked_sub(SignedDuration::from_hours(24 * 22))
        .unwrap();
    let item = tb.seed(ItemKind::Note, "old evidence").await;
    let id = tb
        .store
        .add_proposal(
            NewProposal {
                kind: ProposalKind::Link,
                summary: "Old idea".to_string(),
                evidence: vec![item],
                change: ChangeSet::new(RunKind::Tidy, None),
                sensitivity: letopis_core::item::Sensitivity::Normal,
                source_run: None,
            },
            old,
        )
        .await
        .unwrap()
        .id;
    // No morning render, no enqueue: run the nightly sweep step.
    letopis_engine::proposals::sweep_stale_proposals(&deps)
        .await
        .unwrap();
    let proposal = tb.store.get_proposal(id).await.unwrap().unwrap();
    assert_eq!(proposal.state, ProposalState::Stale);
}

/// 60 old open proposals plus 1 live one: the live one is offered.
#[tokio::test]
async fn sixty_old_proposals_do_not_hide_a_live_one() {
    let tb = Testbed::new();
    let deps = tb.deps();
    let old = tb
        .clock
        .now()
        .checked_sub(SignedDuration::from_hours(24 * 22))
        .unwrap();
    for i in 0..60 {
        let item = tb.seed(ItemKind::Note, &format!("old evidence {i}")).await;
        tb.store
            .add_proposal(
                NewProposal {
                    kind: ProposalKind::Link,
                    summary: format!("Old idea {i}"),
                    evidence: vec![item],
                    change: ChangeSet::new(RunKind::Tidy, None),
                    sensitivity: letopis_core::item::Sensitivity::Normal,
                    source_run: None,
                },
                old,
            )
            .await
            .unwrap();
    }
    // One live proposal.
    let live_item = tb.seed(ItemKind::Note, "live evidence").await;
    let live = tb
        .store
        .add_proposal(
            NewProposal {
                kind: ProposalKind::Link,
                summary: "Live idea".to_string(),
                evidence: vec![live_item],
                change: ChangeSet::new(RunKind::Tidy, None),
                sensitivity: letopis_core::item::Sensitivity::Normal,
                source_run: None,
            },
            tb.clock.now(),
        )
        .await
        .unwrap()
        .id;
    let queued = letopis_engine::proposals::enqueue_cards(&deps)
        .await
        .unwrap();
    assert_eq!(queued, 1, "only the live proposal is offered");
    let proposal = tb.store.get_proposal(live).await.unwrap().unwrap();
    assert_ne!(proposal.state, ProposalState::Stale);
}

/// Fresh first: three open proposals made on days 1, 2 and 3 are offered 3, 2, 1.
#[tokio::test]
async fn the_offers_go_newest_first() {
    let tb = Testbed::new();
    let note = tb.seed(ItemKind::Note, "Shared evidence").await;
    let mut made = Vec::new();
    for kind in [
        ProposalKind::Link,
        ProposalKind::Contradiction,
        ProposalKind::Stale,
    ] {
        made.push(seed_proposal(&tb, kind, vec![note]).await);
        tb.clock.advance(SignedDuration::from_hours(24));
    }

    let order: Vec<ProposalId> = proposals::open_offerable(&tb.deps())
        .await
        .unwrap()
        .iter()
        .map(|p| p.id)
        .collect();

    assert_eq!(
        order,
        vec![made[2], made[1], made[0]],
        "day 3, day 2, day 1"
    );
    let offers: Vec<ProposalId> = proposals::next_offers(&tb.deps())
        .await
        .unwrap()
        .iter()
        .map(|(p, _)| p.id)
        .collect();
    assert_eq!(offers, order, "the cards go out in the same order");
}

/// A deferred proposal sits where its `decided_at` puts it, not at its `created_at`: of
/// two deferred ones, the one deferred later comes first even though it was made earlier.
#[tokio::test]
async fn a_deferred_proposal_keeps_its_place_by_the_deferral() {
    let tb = Testbed::new();
    let note = tb.seed(ItemKind::Note, "Shared evidence").await;
    let older = seed_proposal(&tb, ProposalKind::Link, vec![note]).await;
    tb.clock.advance(SignedDuration::from_hours(1));
    let newer = seed_proposal(&tb, ProposalKind::Contradiction, vec![note]).await;
    tb.clock.advance(SignedDuration::from_hours(24));
    // "Not now" on the newer one first, then on the older one a day later.
    tb.store
        .decide_proposal(newer, ProposalState::Deferred, tb.clock.now())
        .await
        .unwrap();
    tb.clock.advance(SignedDuration::from_hours(24));
    tb.store
        .decide_proposal(older, ProposalState::Deferred, tb.clock.now())
        .await
        .unwrap();
    // Both come back after the 7-day wait.
    tb.clock.advance(SignedDuration::from_hours(24 * 7));

    let order: Vec<ProposalId> = proposals::open_offerable(&tb.deps())
        .await
        .unwrap()
        .iter()
        .map(|p| p.id)
        .collect();

    assert_eq!(order, vec![older, newer], "deferred last, offered first");
}

/// A proposal 8 days old is not offered, and the night sweep marks it Stale.
#[tokio::test]
async fn an_eight_day_old_proposal_lapses() {
    let tb = Testbed::new();
    let note = tb.seed(ItemKind::Note, "Shared evidence").await;
    let old = seed_proposal(&tb, ProposalKind::Link, vec![note]).await;
    tb.clock.advance(SignedDuration::from_hours(24 * 6));
    let fresh = seed_proposal(&tb, ProposalKind::Contradiction, vec![note]).await;
    tb.clock.advance(SignedDuration::from_hours(48));

    let offered: Vec<ProposalId> = proposals::open_offerable(&tb.deps())
        .await
        .unwrap()
        .iter()
        .map(|p| p.id)
        .collect();
    assert_eq!(offered, vec![fresh], "the 8-day-old one is not offered");

    proposals::sweep_stale_proposals(&tb.deps()).await.unwrap();

    let state = tb.store.get_proposal(old).await.unwrap().unwrap().state;
    assert_eq!(state, ProposalState::Stale, "the sweep marked it Stale");
    let state = tb.store.get_proposal(fresh).await.unwrap().unwrap().state;
    assert_eq!(state, ProposalState::Open, "the fresh one stays");
}

/// A deferred proposal lapses 7 days after it returns (14 days after "Not now"), not 7 days
/// after the deferral: counted from `decided_at` it would be gone on day 10.
#[tokio::test]
async fn a_deferred_proposal_lapses_seven_days_after_it_returns() {
    let tb = Testbed::new();
    let note = tb.seed(ItemKind::Note, "Shared evidence").await;
    let id = seed_proposal(&tb, ProposalKind::Link, vec![note]).await;
    tb.store
        .decide_proposal(id, ProposalState::Deferred, tb.clock.now())
        .await
        .unwrap();

    // Day 10: it came back on day 7 and is still inside its 7 days.
    tb.clock.advance(SignedDuration::from_hours(24 * 10));
    let offered = proposals::open_offerable(&tb.deps()).await.unwrap();
    assert_eq!(offered.len(), 1, "still offered on day 10");
    proposals::sweep_stale_proposals(&tb.deps()).await.unwrap();
    let state = tb.store.get_proposal(id).await.unwrap().unwrap().state;
    assert_eq!(state, ProposalState::Deferred, "the sweep leaves it alone");

    // Day 15: past day 14, it lapses.
    tb.clock.advance(SignedDuration::from_hours(24 * 5));
    assert!(
        proposals::open_offerable(&tb.deps())
            .await
            .unwrap()
            .is_empty(),
        "not offered on day 15"
    );
    proposals::sweep_stale_proposals(&tb.deps()).await.unwrap();
    let state = tb.store.get_proposal(id).await.unwrap().unwrap().state;
    assert_eq!(state, ProposalState::Stale, "the sweep marks it Stale");
}

/// A decided card keeps what it was about: accepting a link proposal answers with the
/// summary, the `With:` line, a small accepted line, and one Undo button.
#[tokio::test]
async fn an_accepted_card_keeps_its_summary_and_with_line() {
    let tb = Testbed::new();
    let deps = tb.deps();
    let one = tb.seed(ItemKind::Task, "Call the dentist").await;
    let two = tb.seed(ItemKind::Note, "Dentist number").await;
    let change = ChangeSet {
        run: RunKind::Tidy,
        capture: None,
        ops: vec![ChangeOp::Create {
            draft: ItemDraft::new(ItemKind::Note, "The dentist called back"),
            reason: "the dream found it".to_string(),
        }],
        role: None,
        model: None,
    };
    let id = tb
        .store
        .add_proposal(
            NewProposal {
                kind: ProposalKind::Link,
                summary: "A link proposal".to_string(),
                evidence: vec![one, two],
                change,
                sensitivity: letopis_core::item::Sensitivity::Normal,
                source_run: None,
            },
            tb.clock.now(),
        )
        .await
        .unwrap()
        .id;

    let reply = proposals::decide(&deps, id, ProposalDecision::Accept)
        .await
        .unwrap();

    assert_eq!(
        reply.text,
        "A link proposal\nWith: \"Call the dentist\", \"Dentist number\"\n-# ✓ accepted"
    );
    assert_eq!(reply.buttons.len(), 1, "{:?}", reply.buttons);
    assert_eq!(reply.buttons[0].label, "Undo");
}

/// Proposal cards go to the second home when the first is down: the direct send
/// of `/proposals` and the per-card job both use the list.
#[tokio::test]
async fn proposal_cards_fall_through_to_the_next_home() {
    let tb = Testbed::new();
    let id = seed_proposal(&tb, ProposalKind::Link, Vec::new()).await;
    tb.chat.fail_channel("down:owner");
    let mut deps = tb.deps();
    deps.home = vec![
        ChannelRef("down:owner".to_string()),
        ChannelRef("dm".to_string()),
    ];
    let reply = Commands::new(deps.clone())
        .run(&cmd("proposals"))
        .await
        .unwrap();
    assert_eq!(reply.text, "Sent 1 proposal card(s).");
    let job = Job {
        id: JobId::new(),
        kind: JobKind::proposal_card(),
        payload: serde_json::json!({ "proposal": id.to_string() }),
        attempt: 1,
        max_attempts: 3,
        unique_key: None,
    };
    ProposalCardJob::new(deps).run(&job).await.unwrap();
    let sent = tb.chat.sent();
    assert_eq!(sent.len(), 2, "one card from each sender");
    assert!(sent.iter().all(|m| m.channel.0 == "dm"));
}

/// Every press carries the outcome a page shows: `DecisionOutcome::label()` is the
/// plain words of the small status line the card already carries, and the card text
/// stays as it was.
#[tokio::test]
async fn every_decision_carries_its_outcome_label() {
    let tb = Testbed::new();
    let deps = tb.deps();
    let evidence = tb.seed(ItemKind::Task, "Call the dentist").await;
    let change = ChangeSet {
        run: RunKind::Tidy,
        capture: None,
        ops: vec![ChangeOp::Create {
            draft: ItemDraft::new(ItemKind::Note, "The dentist called back"),
            reason: "the dream found it".to_string(),
        }],
        role: None,
        model: None,
    };
    let id = tb
        .store
        .add_proposal(
            NewProposal {
                kind: ProposalKind::Link,
                summary: "Note the callback".to_string(),
                evidence: vec![evidence],
                change,
                sensitivity: letopis_core::item::Sensitivity::Normal,
                source_run: None,
            },
            tb.clock.now(),
        )
        .await
        .unwrap()
        .id;
    let reply = proposals::decide(&deps, id, ProposalDecision::Accept)
        .await
        .unwrap();
    assert_eq!(reply.outcome, DecisionOutcome::Accepted);
    assert_eq!(reply.outcome.label(), "✓ accepted");
    assert_eq!(reply.buttons.len(), 1, "the undo button stays on an accept");
    assert!(matches!(
        reply.buttons[0].action,
        ButtonAction::Undo(UndoTarget::Run(_))
    ));
    assert_eq!(
        reply.text, "Note the callback\nWith: \"Call the dentist\"\n-# ✓ accepted",
        "the card text is unchanged"
    );

    let rejected = seed_proposal(&tb, ProposalKind::Contradiction, Vec::new()).await;
    let reply = proposals::decide(&deps, rejected, ProposalDecision::Reject)
        .await
        .unwrap();
    assert_eq!(reply.outcome, DecisionOutcome::Rejected);
    assert_eq!(reply.outcome.label(), "✗ rejected");
    assert!(reply.text.ends_with("\n-# ✗ rejected"));

    let later = seed_proposal(&tb, ProposalKind::Stale, Vec::new()).await;
    let reply = proposals::decide(&deps, later, ProposalDecision::NotNow)
        .await
        .unwrap();
    assert_eq!(reply.outcome, DecisionOutcome::Later);
    assert_eq!(reply.outcome.label(), "later");
    assert!(reply.text.ends_with("\n-# later"));
}

/// An evidence item removed after the proposal was made answers `OutOfDate`, and a
/// second press answers `AlreadyDecided` — both with their own label.
#[tokio::test]
async fn out_of_date_and_already_decided_carry_their_labels() {
    let tb = Testbed::new();
    let deps = tb.deps();
    let evidence = tb.seed(ItemKind::Task, "Call the dentist").await;
    let id = seed_proposal(&tb, ProposalKind::Link, vec![evidence]).await;
    tb.set_status(evidence, ItemStatus::Removed).await;
    let reply = proposals::decide(&deps, id, ProposalDecision::Accept)
        .await
        .unwrap();
    assert_eq!(reply.outcome, DecisionOutcome::OutOfDate);
    assert_eq!(reply.outcome.label(), "out of date — nothing changed");
    assert!(reply.text.ends_with("\n-# out of date — nothing changed"));
    let reply = proposals::decide(&deps, id, ProposalDecision::Accept)
        .await
        .unwrap();
    assert_eq!(reply.outcome, DecisionOutcome::AlreadyDecided);
    assert_eq!(reply.outcome.label(), "already decided");
    assert!(reply.text.ends_with("\n-# already decided"));
}
