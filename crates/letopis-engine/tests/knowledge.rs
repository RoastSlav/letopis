//! The knowledge dream module against the in-memory store, scripted models and a fake
//! clock.

// Test code fails loudly on broken preconditions; R6's ban on unwrap/expect/panic is for
// library code (same reason as the testkit's crate-level allow).
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use common::Testbed;
use common::dream;
use common::fakes::RecordingEmbedder;
use jiff::SignedDuration;
use letopis_core::change::{
    ChangeOp, ChangeSet, ItemDraft, ItemPatch, ItemRef, Relation, RunKind, UndoTarget,
};
use letopis_core::chat::ButtonAction;
use letopis_core::ids::{ItemId, RunId};
use letopis_core::item::{ItemKind, ItemStatus, Provenance, Sensitivity};
use letopis_core::model::Role;
use letopis_core::ports::{Clock, ItemRead, KnowledgeWrite, KvStore, ProposalRepo};
use letopis_core::proposal::{NewProposal, Proposal, ProposalDecision, ProposalKind};
use letopis_engine::dream::knowledge::{BuildReport, Knowledge};
use letopis_engine::dream::{Dream, DreamModule, DreamSettings, KnowledgeModule, LAST_RUN_KEY};
use letopis_engine::proposals;
use letopis_engine::undo::Undoer;
use letopis_testkit::fixtures::ts;
use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::str::FromStr;
use std::sync::Arc;

/// The report key of the night the clock sits in.
const TONIGHT: &str = "dream:report:2026-12-09";

/// Seeds one item and moves the clock one second on, so the next seeded item is newer.
/// The shown list is newest first, so the numbers stay deterministic across seeds.
async fn seed_newer(tb: &Testbed, kind: ItemKind, title: &str) -> ItemId {
    let id = tb.seed(kind, title).await;
    tb.clock.advance(SignedDuration::from_secs(1));
    id
}

/// Confirms an item (a user run), as the user's correction would.
async fn confirm(tb: &Testbed, id: ItemId) {
    let set = ChangeSet {
        run: RunKind::User,
        capture: None,
        ops: vec![ChangeOp::Update {
            id,
            patch: ItemPatch {
                provenance: Some(Provenance::Confirmed),
                ..ItemPatch::default()
            },
            reason: "test fixture".to_string(),
        }],
        role: None,
        model: None,
    };
    tb.store.apply(set, tb.clock.now()).await.unwrap();
}

/// Links two items (a user run), as an earlier decision would.
async fn link(tb: &Testbed, from: ItemId, to: ItemId) {
    let set = ChangeSet {
        run: RunKind::User,
        capture: None,
        ops: vec![ChangeOp::Link {
            from: ItemRef::Existing(from),
            to: ItemRef::Existing(to),
            relation: Relation::About,
            reason: "test fixture".to_string(),
        }],
        role: None,
        model: None,
    };
    tb.store.apply(set, tb.clock.now()).await.unwrap();
}

/// One proposal entry of a reply.
fn proposal(kind: &str, items: [usize; 2], summary: &str) -> Value {
    json!({ "kind": kind, "items": items, "summary": summary })
}

/// A whole knowledge reply from its proposal list.
fn reply(proposals: Vec<Value>) -> Value {
    json!({ "proposals": proposals })
}

/// Runs one knowledge pass and panics on failure.
async fn run_knowledge(tb: &Testbed) -> BuildReport {
    Knowledge::new(tb.deps()).run().await.unwrap()
}

/// The open proposal of `kind`, panicking when there is not exactly one.
fn find(proposals: &[Proposal], kind: ProposalKind) -> &Proposal {
    let matching: Vec<&Proposal> = proposals
        .iter()
        .filter(|proposal| proposal.kind == kind)
        .collect();
    assert_eq!(
        matching.len(),
        1,
        "expected exactly one {} proposal, got {}",
        kind.as_str(),
        matching.len()
    );
    matching[0]
}

/// The evidence ids as a set, so the order the reply used does not matter.
fn evidence_set(proposal: &Proposal) -> BTreeSet<ItemId> {
    proposal.evidence.iter().copied().collect()
}

/// A reply with one of each kind stores three proposals with the right changes
/// and evidence — and changes nothing until the user accepts (the items stay as they
/// were).
#[tokio::test]
async fn one_of_each_kind_stores_three_proposals() {
    let tb = Testbed::new();
    // Seeded oldest first; the shown list is newest first, so the numbers are:
    // [1] dentist2, [2] dentist, [3] brakes, [4] service, [5] ivan2, [6] ivan1.
    let ivan1 = seed_newer(&tb, ItemKind::Note, "Ivan: 0898111222").await;
    let ivan2 = seed_newer(&tb, ItemKind::Note, "Ivan: 0877333444").await;
    let service = seed_newer(&tb, ItemKind::Event, "2023 car service").await;
    let brakes = seed_newer(&tb, ItemKind::Task, "Order new brakes").await;
    let dentist = seed_newer(&tb, ItemKind::Task, "Call the dentist").await;
    let dentist2 = seed_newer(&tb, ItemKind::Task, "Call the dentist about the new number").await;
    tb.models.answer_json(
        Role::Tidy,
        reply(vec![
            proposal(
                "link",
                [3, 4],
                "The new brakes belong to the 2023 car service",
            ),
            proposal(
                "contradiction",
                [5, 6],
                "Ivan's number is written twice, differently",
            ),
            proposal(
                "stale",
                [2, 1],
                "The old dentist task is superseded by the new one",
            ),
        ]),
    );

    let report = run_knowledge(&tb).await;

    assert_eq!(
        (
            report.counts.link,
            report.counts.contradiction,
            report.counts.stale
        ),
        (1, 1, 1),
        "one proposal of each kind was stored"
    );
    let open = tb.open_proposals().await;
    assert_eq!(open.len(), 3);

    // The link: a `Link` op between the two items, relation `about` (the database knows
    // no other "belongs together" relation).
    let link = find(&open, ProposalKind::Link);
    assert_eq!(evidence_set(link), BTreeSet::from([brakes, service]));
    assert_eq!(link.sensitivity, Sensitivity::Normal);
    assert_eq!(link.change.ops.len(), 1);
    match &link.change.ops[0] {
        ChangeOp::Link {
            from, to, relation, ..
        } => {
            assert_eq!(*from, ItemRef::Existing(brakes));
            assert_eq!(*to, ItemRef::Existing(service));
            assert_eq!(*relation, Relation::About);
        }
        other => panic!("expected a Link op, got {other:?}"),
    }

    // The contradiction: a note — no operations at all.
    let contradiction = find(&open, ProposalKind::Contradiction);
    assert_eq!(evidence_set(contradiction), BTreeSet::from([ivan2, ivan1]));
    assert!(
        contradiction.change.ops.is_empty(),
        "a contradiction proposal is a note"
    );

    // The stale: the target task closes as `dropped` when accepted; the newer item of
    // the same kind supersedes it.
    let stale = find(&open, ProposalKind::Stale);
    assert_eq!(evidence_set(stale), BTreeSet::from([dentist, dentist2]));
    assert_eq!(stale.change.ops.len(), 1);
    match &stale.change.ops[0] {
        ChangeOp::Update { id, patch, .. } => {
            assert_eq!(*id, dentist);
            assert_eq!(patch.status, Some(ItemStatus::Dropped));
        }
        other => panic!("expected an Update op, got {other:?}"),
    }

    // Nothing changed until the user accepts: the task is still open.
    assert_eq!(
        tb.item_titled("Call the dentist").await.status,
        ItemStatus::Open
    );
}

/// A bad proposal drops one by one — an unknown number
/// drops *that* proposal, the reply is still parsed, and no repair call happens.
#[tokio::test]
async fn a_bad_proposal_is_dropped_without_repair() {
    let tb = Testbed::new();
    // [1] "Order the pump" (newer), [2] "Car noise" (older).
    seed_newer(&tb, ItemKind::Note, "Car noise").await;
    seed_newer(&tb, ItemKind::Task, "Order the pump").await;
    tb.models.answer_json(
        Role::Tidy,
        reply(vec![
            proposal("link", [1, 2], "The pump order belongs to the car noise"),
            proposal("link", [99, 1], "names an item that is not in the list"),
            proposal(
                "contradiction",
                [1, 2],
                "the two items contradict each other",
            ),
        ]),
    );

    let report = run_knowledge(&tb).await;

    assert_eq!(report.counts.link, 1);
    assert_eq!(report.counts.contradiction, 1);
    assert_eq!(
        tb.models.requests_for(Role::Tidy).len(),
        1,
        "a dropped proposal does not trigger a repair call"
    );
    let open = tb.open_proposals().await;
    assert_eq!(open.len(), 2);
}

/// A reply that cannot be parsed gets one repair attempt; twice bad and the
/// night moves on — nothing stored, the pass ends quietly (the module reports `Ran`).
#[tokio::test]
async fn an_unparseable_reply_gets_one_repair_then_gives_up() {
    let tb = Testbed::new();
    seed_newer(&tb, ItemKind::Note, "Car noise").await;
    tb.models
        .answer(Role::Tidy, "I am sorry, but I cannot help with that.");
    tb.models.answer(Role::Tidy, "still not json {{{");

    let report = run_knowledge(&tb).await;

    assert_eq!(report.counts.total(), 0, "nothing was stored");
    assert_eq!(report.dropped, 0);
    assert_eq!(
        tb.models.requests_for(Role::Tidy).len(),
        2,
        "one repair attempt, then give up"
    );
    assert!(tb.open_proposals().await.is_empty());
}

///  's other half: a reply that parses but has nothing valid is worth
/// the repair — and a valid second reply is stored.
#[tokio::test]
async fn an_all_invalid_reply_gets_one_repair() {
    let tb = Testbed::new();
    // [1] "Order the pump" (newer), [2] "Car noise" (older).
    seed_newer(&tb, ItemKind::Note, "Car noise").await;
    seed_newer(&tb, ItemKind::Task, "Order the pump").await;
    tb.models.answer_json(
        Role::Tidy,
        reply(vec![proposal("link", [99, 1], "an unknown number")]),
    );
    tb.models.answer_json(
        Role::Tidy,
        reply(vec![proposal(
            "link",
            [1, 2],
            "The pump order belongs to the car noise",
        )]),
    );

    let report = run_knowledge(&tb).await;

    assert_eq!(report.counts.link, 1);
    assert_eq!(tb.models.requests_for(Role::Tidy).len(), 2);
    assert_eq!(tb.open_proposals().await.len(), 1);
}

/// A `Sensitive` item in the window pins the request to `Sensitive` — and the
/// proposal's sensitivity is the strictest of its evidence.
#[tokio::test]
async fn a_sensitive_item_pins_the_request() {
    let tb = Testbed::new();
    // [1] "Order the pump" (Normal, newer), [2] "Green server" (Sensitive, older).
    seed_newer(&tb, ItemKind::Task, "Order the pump").await;
    tb.seed_item(ItemKind::Note, "Green server", Sensitivity::Sensitive)
        .await;
    tb.models.answer_json(
        Role::Tidy,
        reply(vec![proposal(
            "link",
            [1, 2],
            "The pump order concerns the green server",
        )]),
    );

    run_knowledge(&tb).await;

    let requests = tb.models.requests_for(Role::Tidy);
    assert_eq!(requests.len(), 1);
    assert_eq!(
        requests[0].sensitivity,
        Sensitivity::Sensitive,
        "a shown Sensitive item pins the request"
    );
    let open = tb.open_proposals().await;
    assert_eq!(
        open[0].sensitivity,
        Sensitivity::Sensitive,
        "the proposal is as strict as its evidence"
    );
}

/// Each window item's search runs at *its own* sensitivity, so one
/// `Sensitive` item must not turn off vector search for the others. The embedder is
/// called with the `Normal` item's text and never with the `Sensitive` item's.
#[tokio::test]
async fn a_sensitive_item_does_not_stop_the_others_vector_search() {
    let tb = Testbed::new();
    // One Sensitive and one Normal window item, sharing no words.
    tb.seed_item(
        ItemKind::Note,
        "Green server secret",
        Sensitivity::Sensitive,
    )
    .await;
    tb.seed_item(ItemKind::Note, "Public note", Sensitivity::Normal)
        .await;
    let embedder = Arc::new(RecordingEmbedder::new("recording", vec![0.0, 1.0]));
    let mut deps = tb.deps();
    deps.embedder = Some(embedder.clone());
    tb.models.answer_json(Role::Tidy, reply(vec![]));

    Knowledge::new(deps).run().await.unwrap();

    let texts = embedder.texts();
    assert!(
        texts.iter().any(|t| t.contains("Public note")),
        "the Normal item's text is embedded for its search: {texts:?}"
    );
    assert!(
        !texts.iter().any(|t| t.contains("Green server secret")),
        "the Sensitive item's text never reaches the embedder: {texts:?}"
    );
}

/// With: a `Sensitive` item that arrives only through the related-items
/// search — it is not a window item itself — still pins the request to `Sensitive`.
#[tokio::test]
async fn a_sensitive_item_arriving_only_via_search_pins_the_request() {
    let tb = Testbed::new();
    // An older Sensitive item sharing the word "zebra" with the window item.
    tb.clock.set(ts("2026-12-01T10:00:00Z"));
    tb.seed_item(ItemKind::Note, "Zebra secret", Sensitivity::Sensitive)
        .await;
    // The window item, eight days later, Normal.
    tb.clock.set(ts("2026-12-09T10:00:00Z"));
    tb.seed_item(ItemKind::Note, "New zebra stripes", Sensitivity::Normal)
        .await;
    tb.models.answer_json(Role::Tidy, reply(vec![]));

    run_knowledge(&tb).await;

    let request = &tb.models.requests_for(Role::Tidy)[0];
    assert_eq!(
        request.sensitivity,
        Sensitivity::Sensitive,
        "the searched Sensitive item pins the request even though it is not a window item"
    );
}

/// With: only a `Sensitive` project's title is shown (the project itself
/// is not a window item and shares no words with the note), but the title still pins the
/// request to `Sensitive`.
#[tokio::test]
async fn a_sensitive_project_title_pins_the_request() {
    let tb = Testbed::new();
    // An older Sensitive project.
    tb.clock.set(ts("2026-12-01T10:00:00Z"));
    let project = tb
        .seed_item(ItemKind::Project, "Secret project", Sensitivity::Sensitive)
        .await;
    // A Normal window note in that project, eight days later.
    tb.clock.set(ts("2026-12-09T10:00:00Z"));
    let mut draft = ItemDraft::new(ItemKind::Note, "Public note");
    draft.project = Some(ItemRef::Existing(project));
    tb.seed_draft(draft).await;
    tb.models.answer_json(Role::Tidy, reply(vec![]));

    run_knowledge(&tb).await;

    let request = &tb.models.requests_for(Role::Tidy)[0];
    assert_eq!(
        request.sensitivity,
        Sensitivity::Sensitive,
        "the Sensitive project title pins the request"
    );
}

/// With: the embedder is never called with a `Sensitive` item's text —
/// even when `Sensitive` and `Normal` window items sit side by side.
#[tokio::test]
async fn the_embedder_never_sees_sensitive_text() {
    let tb = Testbed::new();
    seed_newer(&tb, ItemKind::Note, "Public note one").await;
    tb.seed_item(
        ItemKind::Note,
        "Green server secret",
        Sensitivity::Sensitive,
    )
    .await;
    tb.clock.advance(SignedDuration::from_secs(1));
    seed_newer(&tb, ItemKind::Note, "Public note two").await;
    let embedder = Arc::new(RecordingEmbedder::new("recording", vec![0.0, 1.0]));
    let mut deps = tb.deps();
    deps.embedder = Some(embedder.clone());
    tb.models.answer_json(Role::Tidy, reply(vec![]));

    Knowledge::new(deps).run().await.unwrap();

    let texts = embedder.texts();
    assert!(
        !texts.iter().any(|t| t.contains("Green server secret")),
        "the Sensitive item's text never reaches the embedder: {texts:?}"
    );
    assert!(
        texts.iter().any(|t| t.contains("Public note one")),
        "the Normal items' text is embedded for their searches: {texts:?}"
    );
}

/// A stale proposal on a `Confirmed` item is stored as a note only — the
/// confirmed item is never changed without asking, but the finding is still
/// surfaced.
#[tokio::test]
async fn a_stale_on_a_confirmed_item_is_note_only() {
    let tb = Testbed::new();
    // [1] "New plan" (newer task), [2] "Old plan" (older task, confirmed).
    let old = seed_newer(&tb, ItemKind::Task, "Old plan").await;
    seed_newer(&tb, ItemKind::Task, "New plan").await;
    confirm(&tb, old).await;
    tb.models.answer_json(
        Role::Tidy,
        reply(vec![proposal(
            "stale",
            [2, 1],
            "The old plan is superseded by the new one",
        )]),
    );

    let report = run_knowledge(&tb).await;

    assert_eq!(report.counts.stale, 1);
    let open = tb.open_proposals().await;
    assert_eq!(open.len(), 1);
    assert!(
        open[0].change.ops.is_empty(),
        "a confirmed item is never changed: the proposal is a note"
    );
    assert_eq!(tb.item_titled("Old plan").await.status, ItemStatus::Open);
}

/// A link over a `Confirmed` item is also a note only.
#[tokio::test]
async fn a_confirmed_link_is_note_only() {
    let tb = Testbed::new();
    // [1] "Order the pump" (newer), [2] "Car noise" (older, confirmed).
    let noise = seed_newer(&tb, ItemKind::Note, "Car noise").await;
    seed_newer(&tb, ItemKind::Task, "Order the pump").await;
    confirm(&tb, noise).await;
    tb.models.answer_json(
        Role::Tidy,
        reply(vec![proposal(
            "link",
            [1, 2],
            "The pump order belongs to the car noise",
        )]),
    );

    let report = run_knowledge(&tb).await;

    assert_eq!(report.counts.link, 1);
    let open = tb.open_proposals().await;
    assert_eq!(open.len(), 1);
    assert!(open[0].change.ops.is_empty(), "the link is a note only");
}

/// A proposal that is already open is not added twice — the store's dedupe
/// (Conflict) reads as "already proposed", and the night moves on.
#[tokio::test]
async fn an_open_duplicate_is_not_added_twice() {
    let tb = Testbed::new();
    // [1] "Order the pump" (newer), [2] "Car noise" (older).
    let noise = seed_newer(&tb, ItemKind::Note, "Car noise").await;
    let pump = seed_newer(&tb, ItemKind::Task, "Order the pump").await;
    // The same link proposal is already live.
    tb.store
        .add_proposal(
            NewProposal {
                kind: ProposalKind::Link,
                summary: "The pump order belongs to the car noise".to_string(),
                evidence: vec![pump, noise],
                change: ChangeSet::new(RunKind::Tidy, None),
                sensitivity: Sensitivity::Normal,
                source_run: None,
            },
            tb.clock.now(),
        )
        .await
        .unwrap();
    tb.models.answer_json(
        Role::Tidy,
        reply(vec![proposal(
            "link",
            [1, 2],
            "The pump order belongs to the car noise",
        )]),
    );

    let report = run_knowledge(&tb).await;

    assert_eq!(report.counts.link, 0, "the duplicate was not stored again");
    assert_eq!(report.already, 1, "the store already had it live");
    let open = tb.open_proposals().await;
    assert_eq!(open.len(), 1, "still exactly one proposal");
}

///  's high bar for Stale: the engine checks the named newer item
/// really is newer (`created_at`) and fits (same kind, or same person or project). When
/// it does not, the proposal is stored as a note only — a guess hides real information.
#[tokio::test]
async fn a_stale_needs_a_newer_fitting_item() {
    let tb = Testbed::new();
    // Seeded oldest first; the shown list is newest first:
    // [1] "Another thing" (task), [2] "Another fact" (note), [3] "New thing" (task),
    // [4] "Old fact" (note).
    seed_newer(&tb, ItemKind::Note, "Old fact").await;
    seed_newer(&tb, ItemKind::Task, "New thing").await;
    seed_newer(&tb, ItemKind::Note, "Another fact").await;
    seed_newer(&tb, ItemKind::Task, "Another thing").await;
    tb.models.answer_json(
        Role::Tidy,
        reply(vec![
            // The "newer" item is newer but does not fit: a different kind, and no
            // shared person or project.
            proposal(
                "stale",
                [4, 3],
                "The old fact is superseded by the new thing",
            ),
            // The "newer" item is older than the target.
            proposal(
                "stale",
                [1, 2],
                "The new thing is superseded by the old fact",
            ),
        ]),
    );

    let report = run_knowledge(&tb).await;

    assert_eq!(report.counts.stale, 2);
    let open = tb.open_proposals().await;
    assert_eq!(open.len(), 2);
    for stored in &open {
        assert!(
            stored.change.ops.is_empty(),
            "a stale proposal that does not qualify is a note only"
        );
    }
}

/// The stale bar's "fits" branch through the same person: two notes of different
/// substance that share a person still fit — the older one closes as `done` when
/// accepted.
#[tokio::test]
async fn a_stale_fits_through_the_same_person() {
    let tb = Testbed::new();
    // Seeded oldest first; the shown list is newest first:
    // [1] "Ivan's new number", [2] "Ivan's old number", [3] "Ivan".
    let ivan = seed_newer(&tb, ItemKind::Person, "Ivan").await;
    let mut old_draft = ItemDraft::new(ItemKind::Note, "Ivan's old number");
    old_draft.person = Some(ItemRef::Existing(ivan));
    let old = tb.seed_draft(old_draft).await;
    tb.clock.advance(SignedDuration::from_secs(1));
    let mut new_draft = ItemDraft::new(ItemKind::Note, "Ivan's new number");
    new_draft.person = Some(ItemRef::Existing(ivan));
    tb.seed_draft(new_draft).await;
    tb.models.answer_json(
        Role::Tidy,
        reply(vec![proposal(
            "stale",
            [2, 1],
            "Ivan's old number is superseded by the new one",
        )]),
    );

    let report = run_knowledge(&tb).await;

    assert_eq!(report.counts.stale, 1);
    let open = tb.open_proposals().await;
    assert_eq!(open.len(), 1);
    assert_eq!(open[0].change.ops.len(), 1);
    match &open[0].change.ops[0] {
        ChangeOp::Update { id, patch, .. } => {
            assert_eq!(*id, old);
            assert_eq!(
                patch.status,
                Some(ItemStatus::Done),
                "a note closes as done"
            );
        }
        other => panic!("expected an Update op, got {other:?}"),
    }
}

/// A stale **Project** only fits through the same person or project —
/// "a newer project exists" is not enough, since two projects may be unrelated. The
/// unrelated newer project leaves the target a note; the same-person item closes it.
#[tokio::test]
async fn a_stale_project_needs_a_person_or_project_link() {
    let tb = Testbed::new();
    // Seeded oldest first; the shown list is newest first:
    // [1] "Ivan's new number", [2] "The boat", [3] "The car", [4] "Ivan".
    let ivan = seed_newer(&tb, ItemKind::Person, "Ivan").await;
    let mut car_draft = ItemDraft::new(ItemKind::Project, "The car");
    car_draft.person = Some(ItemRef::Existing(ivan));
    let car = tb.seed_draft(car_draft).await;
    tb.clock.advance(SignedDuration::from_secs(1));
    let boat = tb.seed(ItemKind::Project, "The boat").await;
    tb.clock.advance(SignedDuration::from_secs(1));
    let mut ivan_new_draft = ItemDraft::new(ItemKind::Note, "Ivan's new number");
    ivan_new_draft.person = Some(ItemRef::Existing(ivan));
    let ivan_new = tb.seed_draft(ivan_new_draft).await;
    tb.models.answer_json(
        Role::Tidy,
        reply(vec![
            // The boat is a newer project but unrelated to The car: no shared person or
            // project, so The car stays a note.
            proposal("stale", [3, 2], "The car is superseded by The boat"),
            // Ivan's new number shares the person with The car, so it fits.
            proposal(
                "stale",
                [3, 1],
                "The car is superseded by Ivan's new number",
            ),
        ]),
    );

    let report = run_knowledge(&tb).await;

    assert_eq!(report.counts.stale, 2);
    let open = tb.open_proposals().await;
    assert_eq!(open.len(), 2);
    let unrelated = open
        .iter()
        .find(|p| evidence_set(p) == BTreeSet::from([car, boat]))
        .expect("the unrelated-project proposal");
    assert!(
        unrelated.change.ops.is_empty(),
        "a newer unrelated project does not close the target"
    );
    let fitting = open
        .iter()
        .find(|p| evidence_set(p) == BTreeSet::from([car, ivan_new]))
        .expect("the same-person proposal");
    assert_eq!(fitting.change.ops.len(), 1);
    match &fitting.change.ops[0] {
        ChangeOp::Update { id, patch, .. } => {
            assert_eq!(*id, car);
            assert_eq!(patch.status, Some(ItemStatus::Done));
        }
        other => panic!("expected an Update op, got {other:?}"),
    }
}

/// "you already have it" — an open want beside a live Thing the model
/// names as the same object is one stale proposal whose Accept drops the want: the
/// Thing is the proof, so the newer-and-fits bar does not apply. The drop applies as a
/// user run and is undoable.
#[tokio::test]
async fn a_live_thing_drops_an_open_want_on_accept() {
    let tb = Testbed::new();
    // Seeded oldest first; the shown list is newest first:
    // [1] the Thing "Roseberry Pi 5" (newer), [2] the open intention.
    let want = seed_newer(&tb, ItemKind::Intention, "Buy a Roseberry Pi 5").await;
    let thing = seed_newer(&tb, ItemKind::Thing, "Roseberry Pi 5").await;
    tb.models.answer_json(
        Role::Tidy,
        reply(vec![proposal(
            "stale",
            [2, 1],
            "The owner already has the Roseberry Pi 5 — the want is stale",
        )]),
    );

    let report = run_knowledge(&tb).await;

    assert_eq!(report.counts.stale, 1, "one stale proposal was stored");
    let open = tb.open_proposals().await;
    let stale = find(&open, ProposalKind::Stale);
    assert_eq!(evidence_set(stale), BTreeSet::from([want, thing]));
    assert_eq!(stale.change.ops.len(), 1);
    match &stale.change.ops[0] {
        ChangeOp::Update { id, patch, .. } => {
            assert_eq!(*id, want, "the want is the target");
            assert_eq!(patch.status, Some(ItemStatus::Dropped), "the want drops");
        }
        other => panic!("expected an Update op, got {other:?}"),
    }
    // Nothing changes until the user accepts.
    assert_eq!(
        tb.store.item(want).await.unwrap().expect("the want").status,
        ItemStatus::Open
    );

    // Accept: the want drops, in one logged user run with an undo button…
    let reply = proposals::decide(&tb.deps(), stale.id, ProposalDecision::Accept)
        .await
        .unwrap();
    assert!(reply.text.ends_with("\n-# ✓ accepted"), "{}", reply.text);
    let undo = match &reply.buttons[0].action {
        ButtonAction::Undo(UndoTarget::Run(run)) => *run,
        other => panic!("expected an undo button, got {other:?}"),
    };
    assert_eq!(
        tb.store.item(want).await.unwrap().expect("the want").status,
        ItemStatus::Dropped,
        "Accept dropped the want"
    );

    // …and the drop is undoable: one logged run back.
    Undoer::new(tb.deps())
        .undo(UndoTarget::Run(undo))
        .await
        .unwrap();
    assert_eq!(
        tb.store.item(want).await.unwrap().expect("the want").status,
        ItemStatus::Open,
        "undo restores the want"
    );
}

/// The Thing was created **before** the want, so the older-is-newer bar
/// would fail it — but the live Thing is the proof, so Accept still drops the want.
#[tokio::test]
async fn a_thing_created_before_the_want_still_drops_it_on_accept() {
    let tb = Testbed::new();
    // The Thing first (older), the want after (newer): the shown list is newest first,
    // so [1] is the want and [2] the Thing.
    let thing = seed_newer(&tb, ItemKind::Thing, "Roseberry Pi 5").await;
    let want = seed_newer(&tb, ItemKind::Intention, "Buy a Roseberry Pi 5").await;
    tb.models.answer_json(
        Role::Tidy,
        reply(vec![proposal(
            "stale",
            [1, 2],
            "The owner already has the Roseberry Pi 5 — the want is stale",
        )]),
    );

    let report = run_knowledge(&tb).await;

    assert_eq!(report.counts.stale, 1, "one stale proposal was stored");
    let open = tb.open_proposals().await;
    let stale = find(&open, ProposalKind::Stale);
    assert_eq!(evidence_set(stale), BTreeSet::from([want, thing]));
    assert_eq!(
        stale.change.ops.len(),
        1,
        "not a note: the live Thing proves the want stale"
    );
    // Accept drops the want even though the Thing predates it.
    let reply = proposals::decide(&tb.deps(), stale.id, ProposalDecision::Accept)
        .await
        .unwrap();
    assert!(reply.text.ends_with("\n-# ✓ accepted"), "{}", reply.text);
    assert_eq!(
        tb.store.item(want).await.unwrap().expect("the want").status,
        ItemStatus::Dropped,
        "Accept dropped the want although the Thing predates it"
    );
}

/// A Confirmed want with a live Thing stays a note — the live Thing
/// proves it stale, but a confirmed item is never changed without asking.
#[tokio::test]
async fn a_confirmed_want_with_a_live_thing_is_note_only() {
    let tb = Testbed::new();
    let want = seed_newer(&tb, ItemKind::Intention, "Buy a Roseberry Pi 5").await;
    confirm(&tb, want).await;
    let thing = seed_newer(&tb, ItemKind::Thing, "Roseberry Pi 5").await;
    tb.models.answer_json(
        Role::Tidy,
        reply(vec![proposal(
            "stale",
            [2, 1],
            "The owner already has the Roseberry Pi 5 — the want is stale",
        )]),
    );

    let report = run_knowledge(&tb).await;

    assert_eq!(report.counts.stale, 1, "one stale proposal was stored");
    let open = tb.open_proposals().await;
    let stale = find(&open, ProposalKind::Stale);
    assert_eq!(
        evidence_set(stale),
        BTreeSet::from([want, thing]),
        "the proposal is about the want and the Thing"
    );
    assert!(
        stale.change.ops.is_empty(),
        "a confirmed want is never changed: the proposal is a note"
    );
    assert_eq!(
        tb.store.item(want).await.unwrap().expect("the want").status,
        ItemStatus::Open,
        "the confirmed want is untouched"
    );
}

/// A sold Thing proves nothing — the user does not have it any more, so the open
/// want stays and the proposal is a note. The Thing is closed after the search and
/// before the items read (the hook), so it reaches the shown list closed, the way
/// the live system can close it mid-run.
#[tokio::test]
async fn a_sold_thing_does_not_make_an_open_want_stale() {
    let tb = Testbed::new();
    let want = seed_newer(&tb, ItemKind::Intention, "Buy a Roseberry Pi 5").await;
    let thing = seed_newer(&tb, ItemKind::Thing, "Roseberry Pi 5").await;
    tb.models.answer_json(
        Role::Tidy,
        reply(vec![proposal(
            "stale",
            [2, 1],
            "The owner already has the Roseberry Pi 5 — the want is stale",
        )]),
    );

    let store = common::close_between_search_and_items(
        tb.store.clone(),
        thing,
        ItemStatus::Sold,
        tb.clock.now(),
    );
    let mut deps = tb.deps();
    deps.store = store;
    let report = Knowledge::new(deps).run().await.unwrap();

    assert_eq!(report.counts.stale, 1, "one stale proposal was stored");
    let open = tb.open_proposals().await;
    let stale = find(&open, ProposalKind::Stale);
    assert!(
        stale.change.ops.is_empty(),
        "a sold Thing proves nothing: the proposal is a note"
    );
    assert_eq!(
        tb.store.item(want).await.unwrap().expect("the want").status,
        ItemStatus::Open,
        "the open want is untouched"
    );
}

/// A link proposal is skipped when the two items are already
/// linked — the user is not asked about the same pair twice.
#[tokio::test]
async fn a_link_between_already_linked_items_is_skipped() {
    let tb = Testbed::new();
    // [1] "Order the pump" (newer), [2] "Car noise" (older).
    let noise = seed_newer(&tb, ItemKind::Note, "Car noise").await;
    let pump = seed_newer(&tb, ItemKind::Task, "Order the pump").await;
    link(&tb, pump, noise).await;
    tb.models.answer_json(
        Role::Tidy,
        reply(vec![proposal(
            "link",
            [1, 2],
            "The pump order belongs to the car noise",
        )]),
    );

    let report = run_knowledge(&tb).await;

    assert_eq!(
        report.counts.total(),
        0,
        "the already linked pair was skipped"
    );
    assert_eq!(report.dropped, 1);
    assert!(tb.open_proposals().await.is_empty());
}

/// One item is the other's project: the link proposal is dropped — the database
/// already knows the membership, and the user is not asked about what is true.
#[tokio::test]
async fn a_link_to_its_own_project_is_skipped() {
    let tb = Testbed::new();
    // [1] "Order new brakes" (newer), [2] "The car" (older) — the task is in the
    // project, so the pair is already known.
    let project = seed_newer(&tb, ItemKind::Project, "The car").await;
    let mut draft = ItemDraft::new(ItemKind::Task, "Order new brakes");
    draft.project = Some(ItemRef::Existing(project));
    tb.seed_draft(draft).await;
    tb.models.answer_json(
        Role::Tidy,
        reply(vec![proposal(
            "link",
            [1, 2],
            "The brake task belongs to the car project",
        )]),
    );

    let report = run_knowledge(&tb).await;

    assert_eq!(report.counts.total(), 0, "the own-project pair was dropped");
    assert_eq!(report.dropped, 1);
    assert!(tb.open_proposals().await.is_empty());
}

/// A summary's `[n]` tokens become the items' titles in quotes — the user
/// never sees a bare number on the card.
#[tokio::test]
async fn summary_tokens_become_the_items_titles() {
    let tb = Testbed::new();
    // [1] "Order the pump" (newer), [2] "Car noise" (older).
    seed_newer(&tb, ItemKind::Note, "Car noise").await;
    seed_newer(&tb, ItemKind::Task, "Order the pump").await;
    tb.models.answer_json(
        Role::Tidy,
        reply(vec![proposal(
            "link",
            [1, 2],
            "The pump order [1] belongs to the car noise [2]",
        )]),
    );

    let report = run_knowledge(&tb).await;

    assert_eq!(report.counts.link, 1, "the proposal stores");
    let open = tb.open_proposals().await;
    assert_eq!(open.len(), 1);
    assert_eq!(
        open[0].summary,
        "The pump order \"Order the pump\" belongs to the car noise \"Car noise\""
    );
}

/// A summary naming a number outside the proposal's two items is dropped —
/// the user would see a number that names nothing they were shown.
#[tokio::test]
async fn a_summary_number_outside_the_pair_is_dropped() {
    let tb = Testbed::new();
    seed_newer(&tb, ItemKind::Note, "Car noise").await;
    seed_newer(&tb, ItemKind::Task, "Order the pump").await;
    tb.models.answer_json(
        Role::Tidy,
        reply(vec![proposal(
            "link",
            [1, 2],
            "Item [3] mentions the pump order",
        )]),
    );

    let report = run_knowledge(&tb).await;

    assert_eq!(report.counts.total(), 0, "the proposal dropped");
    assert_eq!(report.dropped, 1);
    assert!(tb.open_proposals().await.is_empty());
}

/// The cap: at most 3 proposals a night — the reply's extra proposals drop, the first
/// three (the most useful first) store.
#[tokio::test]
async fn at_most_three_proposals_a_night() {
    let tb = Testbed::new();
    // Six notes, [1] newest … [6] oldest; ten valid distinct pairs.
    for title in [
        "Note one",
        "Note two",
        "Note three",
        "Note four",
        "Note five",
        "Note six",
    ] {
        seed_newer(&tb, ItemKind::Note, title).await;
    }
    let proposals: Vec<Value> = [
        [1, 2],
        [1, 3],
        [1, 4],
        [1, 5],
        [1, 6],
        [2, 3],
        [2, 4],
        [2, 5],
        [2, 6],
        [3, 4],
    ]
    .into_iter()
    .map(|pair| proposal("link", pair, "two notes that belong together"))
    .collect();
    tb.models.answer_json(Role::Tidy, reply(proposals));

    let report = run_knowledge(&tb).await;

    assert_eq!(report.counts.link, 3, "the fourth to tenth dropped");
    assert_eq!(tb.open_proposals().await.len(), 3);
    assert_eq!(tb.models.requests_for(Role::Tidy).len(), 1);
}

/// An over-cap summary drops that proposal; the valid ones still store.
#[tokio::test]
async fn an_over_cap_summary_drops_that_proposal() {
    let tb = Testbed::new();
    // [1] "Order the pump" (newer), [2] "Car noise" (older).
    seed_newer(&tb, ItemKind::Note, "Car noise").await;
    seed_newer(&tb, ItemKind::Task, "Order the pump").await;
    tb.models.answer_json(
        Role::Tidy,
        reply(vec![
            proposal("link", [1, 2], &"x".repeat(301)),
            proposal("link", [2, 1], "The pump order belongs to the car noise"),
        ]),
    );

    let report = run_knowledge(&tb).await;

    assert_eq!(report.counts.link, 1, "the over-cap summary dropped");
    assert_eq!(tb.models.requests_for(Role::Tidy).len(), 1);
}

/// The related-items search used to find mostly the item itself (it is its
/// own top hit), so a window item with 3 similar older items showed only 2. Now the search
/// asks for more and counts only the new older items, so all 3 are shown.
#[tokio::test]
async fn the_search_shows_all_three_similar_older_items() {
    let tb = Testbed::new();
    // Three older items sharing the word "widget", seeded well outside the 7-day window.
    tb.clock.set(ts("2026-12-01T10:00:00Z"));
    tb.seed(ItemKind::Note, "Widget alpha").await;
    tb.seed(ItemKind::Note, "Widget beta").await;
    tb.seed(ItemKind::Note, "Widget gamma").await;
    // Eight days later, the window item that should pull them in.
    tb.clock.set(ts("2026-12-09T10:00:00Z"));
    tb.seed(ItemKind::Task, "Order widget parts").await;
    tb.models.answer_json(Role::Tidy, reply(vec![]));

    run_knowledge(&tb).await;

    let request = &tb.models.requests_for(Role::Tidy)[0];
    assert!(request.user.contains("Order widget parts"));
    for title in ["Widget alpha", "Widget beta", "Widget gamma"] {
        assert!(
            request.user.contains(title),
            "{title:?} should be shown next to the window item"
        );
    }
}

/// A proposal must anchor to at least one window item. Two older items
/// found only by the search are not tonight's news, so the proposal drops.
#[tokio::test]
async fn a_proposal_of_two_older_items_is_not_tonights_news() {
    let tb = Testbed::new();
    // Two older items sharing "widget", outside the 7-day window.
    tb.clock.set(ts("2026-12-01T10:00:00Z"));
    tb.seed(ItemKind::Note, "Widget alpha").await;
    tb.clock.advance(SignedDuration::from_secs(1));
    tb.seed(ItemKind::Note, "Widget beta").await;
    // The window item, eight days later.
    tb.clock.set(ts("2026-12-09T10:00:00Z"));
    tb.seed(ItemKind::Task, "Order widget parts").await;
    // The model proposes a link between the two older items — shown as [2] and [3] next
    // to the window item [1], but neither is tonight's news.
    tb.models.answer_json(
        Role::Tidy,
        reply(vec![proposal(
            "link",
            [2, 3],
            "Widget alpha and Widget beta belong together",
        )]),
    );

    let report = run_knowledge(&tb).await;

    assert_eq!(
        report.counts.total(),
        0,
        "the proposal is not tonight's news"
    );
    assert_eq!(report.dropped, 1);
    assert!(tb.open_proposals().await.is_empty());
}

/// The module's contract with the run: named `knowledge`, and it needs two calls — the
/// call plus its repair.
#[test]
fn the_module_needs_two_calls() {
    let module = KnowledgeModule::new();
    let module: &dyn DreamModule = &module;
    assert_eq!(module.name(), "knowledge");
    assert_eq!(module.min_calls(), 2);
}

/// In the run: the module needs room for its repair —
/// with only one call left the run skips it with reason `budget`, and the night does
/// not complete (the watermark stays).
#[tokio::test]
async fn the_module_is_skipped_without_room_for_the_repair() {
    let tb = dream::night().await;
    tb.seed(ItemKind::Note, "A note from tonight").await;
    tb.save_enriched_capture("remember the milk").await;
    let dream = Dream::new(
        tb.deps(),
        DreamSettings {
            max_model_calls: 1,
            ..dream::dream_settings()
        },
    )
    .with_modules(vec![Arc::new(KnowledgeModule::new())]);

    dream.run(tb.clock.today()).await.unwrap();

    assert!(
        tb.models.requests().is_empty(),
        "the module never called: {:?}",
        tb.models.requests()
    );
    let report = tb.store.kv_get(TONIGHT).await.unwrap().expect("the report");
    assert_eq!(
        report["modules"],
        json!([{"name": "knowledge", "status": "skipped", "reason": "budget"}])
    );
    assert_eq!(
        tb.store.kv_get(LAST_RUN_KEY).await.unwrap(),
        Some(json!(dream::AN_HOUR_AGO)),
        "the night did not complete; the watermark stays"
    );
}

/// Twice-bad reply at the dream level: the module gives up for the night but reports
/// `Ran` — the night completes, the watermark moves, and the `proposals` job is queued.
#[tokio::test]
async fn a_bad_night_continues_and_the_module_reports_ran() {
    let tb = dream::night().await;
    tb.seed(ItemKind::Note, "A note from tonight").await;
    tb.save_enriched_capture("remember the milk").await;
    tb.models.answer(Role::Tidy, "not json");
    tb.models.answer(Role::Tidy, "still not json");

    Dream::new(tb.deps(), dream::dream_settings())
        .with_modules(vec![Arc::new(KnowledgeModule::new())])
        .run(tb.clock.today())
        .await
        .unwrap();

    let report = tb.store.kv_get(TONIGHT).await.unwrap().expect("the report");
    assert_eq!(
        report["modules"],
        json!([
            {"name": "knowledge", "status": "ran", "reason": "knowledge: no proposals"}
        ])
    );
    assert_eq!(
        tb.store.kv_get(LAST_RUN_KEY).await.unwrap(),
        Some(json!(dream::INSIDE_WINDOW)),
        "the night completed; the watermark moved"
    );
}

/// Backpressure: with 6 proposals waiting the module makes no model call (the
/// scripted model has no reply queued, and it was never asked) and says why.
#[tokio::test]
async fn six_waiting_proposals_stop_the_module_without_a_call() {
    let tb = dream::night().await;
    tb.seed_open_links(6).await;
    tb.save_enriched_capture("remember the milk").await;

    Dream::new(tb.deps(), dream::dream_settings())
        .with_modules(vec![Arc::new(KnowledgeModule::new())])
        .run(tb.clock.today())
        .await
        .unwrap();

    assert!(
        tb.models.requests().is_empty(),
        "the model was never asked: {:?}",
        tb.models.requests()
    );
    let report = tb.store.kv_get(TONIGHT).await.unwrap().expect("the report");
    assert_eq!(report["modules"][0]["name"], json!("knowledge"));
    assert_eq!(report["modules"][0]["reason"], json!("6 proposals wait"));
}

/// With 5 proposals waiting the module still runs: one call, no backlog stop.
#[tokio::test]
async fn five_waiting_proposals_do_not_stop_the_module() {
    let tb = dream::night().await;
    tb.seed_open_links(5).await;
    tb.save_enriched_capture("remember the milk").await;
    tb.models.answer_json(Role::Tidy, reply(vec![]));

    Dream::new(tb.deps(), dream::dream_settings())
        .with_modules(vec![Arc::new(KnowledgeModule::new())])
        .run(tb.clock.today())
        .await
        .unwrap();

    assert_eq!(
        tb.models.requests_for(Role::Tidy).len(),
        1,
        "the model was asked"
    );
    let report = tb.store.kv_get(TONIGHT).await.unwrap().expect("the report");
    assert_ne!(report["modules"][0]["reason"], json!("6 proposals wait"));
}

/// A proposal made through `Dream::run` with the knowledge module carries the night's
/// run id as its `source_run` — the id in the night's progress note.
#[tokio::test]
async fn a_proposal_made_through_the_run_carries_its_run_id() {
    let tb = dream::night().await;
    // Two window items, so the link proposal anchors to tonight's news.
    seed_newer(&tb, ItemKind::Note, "Car noise").await;
    seed_newer(&tb, ItemKind::Task, "Order the pump").await;
    tb.save_enriched_capture("wake the night").await;
    tb.models.answer_json(
        Role::Tidy,
        reply(vec![proposal(
            "link",
            [1, 2],
            "The pump order belongs to the car noise",
        )]),
    );

    Dream::new(tb.deps(), dream::dream_settings())
        .with_modules(vec![Arc::new(KnowledgeModule::new())])
        .run(tb.clock.today())
        .await
        .unwrap();

    let open = tb.open_proposals().await;
    assert_eq!(open.len(), 1, "one proposal stored: {open:?}");
    let note = tb
        .store
        .kv_get(&letopis_engine::dream::DoneState::key(tb.clock.today()))
        .await
        .unwrap()
        .expect("the night's progress note");
    let run_id = RunId::from_str(note["run_id"].as_str().expect("the note's run id")).unwrap();
    assert_eq!(
        open[0].source_run,
        Some(run_id),
        "the proposal carries the night's run id from the note: {:?}",
        open[0]
    );
}
