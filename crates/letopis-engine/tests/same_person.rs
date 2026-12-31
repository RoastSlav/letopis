//! Same-person proposals: the dream's pair scoring proposes that two Person
//! items are the same person — "Ivan" and "Ivan Petrov" sharing a project earn one
//! proposal; Accept merges them as a user run the change log undoes; a rejected pair is
//! never proposed again; and the card shows like every other proposal's.

// Test code fails loudly on broken preconditions; R6's ban on unwrap/expect/panic is for
// library code (same reason as the testkit's crate-level allow).
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use common::Testbed;
use common::dream;
use letopis_core::change::{
    ChangeOp, ChangeSet, ItemDraft, ItemPatch, ItemRef, Relation, RunKind, UndoTarget,
};
use letopis_core::chat::ButtonAction;
use letopis_core::ids::{ItemId, PageId, RunId};
use letopis_core::item::{ItemKind, ItemStatus, Sensitivity};
use letopis_core::pages::{BuiltIn, KnowledgePage, PageScope};
use letopis_core::ports::{Clock, ItemRead, KnowledgeWrite, KvStore, PageRead, ProposalRepo};
use letopis_core::proposal::{ProposalDecision, ProposalKind, ProposalState};
use letopis_engine::dream::pages::Pages;
use letopis_engine::dream::{
    Budget, Dream, DreamModule, LAST_RUN_KEY, SamePerson, SamePersonModule,
};
use letopis_engine::proposals;
use letopis_engine::undo::Undoer;
use letopis_testkit::fixtures::ts;
use letopis_testkit::{Hook, HookedStore};
use std::str::FromStr;
use std::sync::Arc;

/// The report key of the night the clock sits in.
const TONIGHT: &str = "dream:report:2026-12-09";

/// The scenario: "Ivan" and "Ivan Petrov", each with a task in the same project.
/// The two people are seeded more than a week apart, so the close-in-time signal is 0
/// and the proposal appears **only** because of the shared project — name alone is
/// 0.5, under the 0.6 threshold. Ivan is the older one, so a
/// tie on items keeps him; returns the two people and their two tasks.
async fn scenario(tb: &Testbed) -> (ItemId, ItemId, ItemId, ItemId) {
    tb.clock.set(ts("2026-11-30T10:00:00Z"));
    let project = tb.seed(ItemKind::Project, "Home lab").await;
    let ivan = tb.seed(ItemKind::Person, "Ivan").await;
    let mut task_a = ItemDraft::new(ItemKind::Task, "Renovate the kitchen");
    task_a.person = Some(ItemRef::Existing(ivan));
    task_a.project = Some(ItemRef::Existing(project));
    let task_a = tb.seed_draft(task_a).await;
    tb.clock.set(ts("2026-12-08T11:00:00Z"));
    let ivan_petrov = tb.seed(ItemKind::Person, "Ivan Petrov").await;
    let mut task_b = ItemDraft::new(ItemKind::Task, "Buy the paint");
    task_b.person = Some(ItemRef::Existing(ivan_petrov));
    task_b.project = Some(ItemRef::Existing(project));
    let task_b = tb.seed_draft(task_b).await;
    (ivan, ivan_petrov, task_a, task_b)
}

/// A night the gate wakes for: the clock inside the quiet window, a watermark an hour
/// back, and a capture since it.
async fn night(tb: &Testbed) {
    dream::set_quiet_night(tb).await;
    tb.save_enriched_capture("Ivan and Ivan Petrov were both at the site")
        .await;
}

/// "Ivan" and "Ivan Petrov" sharing a project — one proposal over the two
/// people, carrying the merge change set.
#[tokio::test]
async fn the_unit_pair_earns_one_proposal() {
    let tb = Testbed::new();
    let (ivan, ivan_petrov, _task_a, _task_b) = scenario(&tb).await;
    night(&tb).await;

    Dream::new(tb.deps(), dream::dream_settings())
        .with_modules(vec![Arc::new(SamePersonModule::new())])
        .run(tb.clock.today())
        .await
        .unwrap();

    let open = tb.store.open_proposals(10, tb.clock.now()).await.unwrap();
    assert_eq!(open.len(), 1, "one proposal for the pair: {open:?}");
    let proposal = &open[0];
    assert_eq!(proposal.kind, ProposalKind::SamePerson);
    let mut evidence = proposal.evidence.clone();
    evidence.sort();
    let mut people = vec![ivan, ivan_petrov];
    people.sort();
    assert_eq!(evidence, people, "the evidence is the pair");
    assert!(
        proposal.summary.contains("Ivan") && proposal.summary.contains("Ivan Petrov"),
        "the card names both: {}",
        proposal.summary
    );
    // The change set is the merge: re-point, alias, same-as link, remove — and valid.
    proposal.change.validate().unwrap();
    assert_eq!(proposal.change.ops.len(), 4, "{:?}", proposal.change.ops);
    assert!(
        matches!(
            proposal.change.ops[3],
            letopis_core::change::ChangeOp::Remove { .. }
        ),
        "the merge ends with the other person removed"
    );
    // The night's report carries the module's line.
    let report = tb.store.kv_get(TONIGHT).await.unwrap().expect("the report");
    assert_eq!(
        report["modules"],
        serde_json::json!([
            {
                "name": "same_person",
                "status": "ran",
                "reason": "proposed 1 same-person proposal"
            }
        ]),
        "the module ran and said what it did"
    );
    // No model call: the scoring is code.
    assert!(
        tb.models.requests().is_empty(),
        "no model call: {:?}",
        tb.models.requests()
    );
}

/// A same-person proposal made through `Dream::run` carries the night's run id as its
/// `source_run` — the id in the night's progress note.
#[tokio::test]
async fn a_proposal_made_through_the_run_carries_its_run_id() {
    let tb = Testbed::new();
    let (_ivan, _ivan_petrov, _task_a, _task_b) = scenario(&tb).await;
    night(&tb).await;

    Dream::new(tb.deps(), dream::dream_settings())
        .with_modules(vec![Arc::new(SamePersonModule::new())])
        .run(tb.clock.today())
        .await
        .unwrap();

    let open = tb.store.open_proposals(10, tb.clock.now()).await.unwrap();
    assert_eq!(open.len(), 1, "one proposal: {open:?}");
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

/// The module's contract with the run: named `same_person`, and it needs no model call.
#[test]
fn the_module_needs_no_calls() {
    let module = SamePersonModule::new();
    let module: &dyn DreamModule = &module;
    assert_eq!(module.name(), "same_person");
    assert_eq!(module.min_calls(), 0);
}

/// A night with the pair proposed: the scenario, the night, and the one open
/// proposal's id.
async fn proposed_night(tb: &Testbed) -> (ItemId, ItemId, ItemId, ItemId) {
    let ids = scenario(tb).await;
    night(tb).await;
    Dream::new(tb.deps(), dream::dream_settings())
        .with_modules(vec![Arc::new(SamePersonModule::new())])
        .run(tb.clock.today())
        .await
        .unwrap();
    ids
}

/// The one open proposal of the testbed, panicking when there is not exactly one.
async fn only_proposal(tb: &Testbed) -> letopis_core::proposal::Proposal {
    let open = tb.store.open_proposals(10, tb.clock.now()).await.unwrap();
    assert_eq!(open.len(), 1, "one proposal: {open:?}");
    open.into_iter().next().unwrap()
}

/// Accept merges the pair as a user run — the other person's task re-points to
/// the kept person, the other title becomes an alias, the other person is removed — and
/// undoing that run restores both people and their links.
#[tokio::test]
async fn accept_merges_and_undo_restores_both_people_and_links() {
    let tb = Testbed::new();
    let (ivan, ivan_petrov, task_a, task_b) = proposed_night(&tb).await;
    let proposal = only_proposal(&tb).await;

    // Accept: the merge applies as a user run, the reply carries the Undo button.
    let reply = proposals::decide(&tb.deps(), proposal.id, ProposalDecision::Accept)
        .await
        .unwrap();
    assert!(reply.text.ends_with("\n-# ✓ accepted"), "{}", reply.text);
    let undo = match &reply.buttons[0].action {
        ButtonAction::Undo(UndoTarget::Run(run)) => *run,
        other => panic!("expected an undo button, got {other:?}"),
    };
    assert_eq!(
        tb.store
            .get_proposal(proposal.id)
            .await
            .unwrap()
            .unwrap()
            .state,
        letopis_core::proposal::ProposalState::Accepted
    );

    // Merged: Ivan keeps (tied on items, older). His task stays his, the other's task
    // re-points to him, his title is an alias, the other person is removed — and the
    // merge keeps the same-as relation between them.
    let kept = tb.store.item(ivan).await.unwrap().unwrap();
    assert!(
        kept.aliases.contains(&"Ivan Petrov".to_string()),
        "the other title became an alias: {:?}",
        kept.aliases
    );
    let removed = tb.store.item(ivan_petrov).await.unwrap().unwrap();
    assert_eq!(
        removed.status,
        ItemStatus::Removed,
        "the other person is removed"
    );
    let a = tb.store.item(task_a).await.unwrap().unwrap();
    assert_eq!(a.person, Some(ivan), "the kept person's task stays");
    let b = tb.store.item(task_b).await.unwrap().unwrap();
    assert_eq!(
        b.person,
        Some(ivan),
        "the other person's task re-points to the kept one"
    );
    let links = tb.store.links(ivan).await.unwrap();
    assert!(
        links.iter().any(|l| l.relation == Relation::SameAs),
        "the merge keeps the same-as relation: {links:?}"
    );

    // Undo: both people and their links come back.
    let undone = Undoer::new(tb.deps())
        .undo(UndoTarget::Run(undo))
        .await
        .unwrap();
    assert!(undone.starts_with("Undone:"), "{undone}");
    let kept = tb.store.item(ivan).await.unwrap().unwrap();
    assert!(
        kept.aliases.is_empty(),
        "the alias is back to none: {:?}",
        kept.aliases
    );
    let removed = tb.store.item(ivan_petrov).await.unwrap().unwrap();
    assert_eq!(
        removed.status,
        ItemStatus::Open,
        "the removed person is back"
    );
    let a = tb.store.item(task_a).await.unwrap().unwrap();
    assert_eq!(a.person, Some(ivan));
    let b = tb.store.item(task_b).await.unwrap().unwrap();
    assert_eq!(
        b.person,
        Some(ivan_petrov),
        "the task points at its own person again"
    );
    let links = tb.store.links(ivan).await.unwrap();
    assert!(
        !links.iter().any(|l| l.relation == Relation::SameAs),
        "the merge's link is undone: {links:?}"
    );
}

/// Creates a built-in person page on `person` directly (a page run, as the signals do).
async fn make_person_page(tb: &Testbed, person: ItemId) -> PageId {
    let mut set = ChangeSet::new(RunKind::Page, None);
    set.ops.push(ChangeOp::CreatePage {
        question: "Who is this person to me?".to_string(),
        scope: PageScope::Person { item: person },
        built_in: Some(BuiltIn::Person),
        sensitivity: Sensitivity::Normal,
        reason: "test fixture".to_string(),
    });
    letopis_core::ports::KnowledgeWrite::apply(&*tb.store, set, tb.clock.now())
        .await
        .unwrap();
    tb.store
        .page_by_scope(&PageScope::Person { item: person })
        .await
        .unwrap()
        .expect("the page")
        .id
}

/// One pages pass (the archive phase included), far future deadline, plenty of budget.
async fn run_pages(tb: &Testbed) -> letopis_engine::dream::pages::BuildReport {
    Pages::new(tb.deps())
        .run(&Budget::new(20), ts("2027-01-01T00:00:00Z"))
        .await
        .unwrap()
}

/// After a merge, the kept person's page refreshes at
/// the next night (the refresh phase picks the changed scope up — no code here), and
/// the removed person's page is archived **by state** — its person is gone — not
/// deleted; undoing the merge brings the person back and the page comes back too.
#[tokio::test]
async fn the_removed_person_page_is_archived_by_state_and_comes_back() {
    let tb = Testbed::new();
    let (ivan, ivan_petrov, _task_a, _task_b) = scenario(&tb).await;
    // The removed person has a page (the signals would have created it with three
    // items; the test makes it directly).
    let page_id = make_person_page(&tb, ivan_petrov).await;
    night(&tb).await;
    Dream::new(tb.deps(), dream::dream_settings())
        .with_modules(vec![Arc::new(SamePersonModule::new())])
        .run(tb.clock.today())
        .await
        .unwrap();
    let proposal = only_proposal(&tb).await;
    let reply = proposals::decide(&tb.deps(), proposal.id, ProposalDecision::Accept)
        .await
        .unwrap();
    let undo = match &reply.buttons[0].action {
        ButtonAction::Undo(UndoTarget::Run(run)) => *run,
        other => panic!("expected an undo button, got {other:?}"),
    };

    // The next night's pages pass: the removed person's page is archived by state.
    let report = run_pages(&tb).await;
    assert!(report.archived >= 1, "the page is archived: {report:?}");
    let page: Option<KnowledgePage> = tb.store.page(page_id).await.unwrap();
    let page = page.expect("the page is kept, not deleted");
    assert!(page.archived, "the page is archived");
    assert_eq!(
        page.archived_by,
        Some(letopis_core::pages::ArchiveBy::Dream),
        "the dream archived it by its own state rule"
    );

    // Undoing the merge brings the person back; the next pass un-archives the page.
    Undoer::new(tb.deps())
        .undo(UndoTarget::Run(undo))
        .await
        .unwrap();
    let report = run_pages(&tb).await;
    assert!(report.unarchived >= 1, "the page comes back: {report:?}");
    let page = tb.store.page(page_id).await.unwrap().expect("the page");
    assert!(!page.archived, "the page is live again");
    // And the kept person's item is there for the kept person's page to refresh over.
    assert!(tb.store.item(ivan).await.unwrap().is_some());
}

/// Reject — the pair is decided and never proposed again. The next night the
/// pair still looks alike, the module runs, and the store's dedupe refuses the same
/// evidence: nothing new goes out, the rejection stands.
#[tokio::test]
async fn a_rejected_pair_is_never_proposed_again() {
    let tb = Testbed::new();
    proposed_night(&tb).await;
    let proposal = only_proposal(&tb).await;
    let reply = proposals::decide(&tb.deps(), proposal.id, ProposalDecision::Reject)
        .await
        .unwrap();
    assert!(reply.text.ends_with("\n-# ✗ rejected"), "{}", reply.text);

    // The next night: the clock moves, the gate wakes for a new capture, and the same
    // module runs over the same (still alike) pair.
    tb.clock.set(ts("2026-12-09T23:30:00Z"));
    tb.store
        .kv_set(LAST_RUN_KEY, &serde_json::json!("2026-12-09T22:30:00Z"))
        .await
        .unwrap();
    tb.save_enriched_capture("Ivan was at the site again").await;
    Dream::new(tb.deps(), dream::dream_settings())
        .with_modules(vec![Arc::new(SamePersonModule::new())])
        .run(tb.clock.today())
        .await
        .unwrap();

    // Nothing new: the rejected pair is the store's to refuse, and the rejection is
    // the only record of it.
    let open = tb.store.open_proposals(10, tb.clock.now()).await.unwrap();
    assert!(open.is_empty(), "no new proposal: {open:?}");
    let rejected = tb
        .store
        .proposals_about(
            ProposalKind::SamePerson,
            ProposalState::Rejected,
            &[],
            &proposal.evidence,
        )
        .await
        .unwrap();
    assert_eq!(rejected.len(), 1, "the rejection stands: {rejected:?}");
    assert_eq!(rejected[0].id, proposal.id);
    // The night's report carries the module: it ran, and had nothing new to say.
    let tonight = format!("dream:report:{}", tb.clock.today());
    let report = tb
        .store
        .kv_get(&tonight)
        .await
        .unwrap()
        .expect("the report");
    assert_eq!(
        report["modules"],
        serde_json::json!([
            { "name": "same_person", "status": "ran" }
        ]),
        "the module ran with nothing to report"
    );
}

/// The proposal shows like other proposals — no new wording rules. The card is
/// the summary plus the evidence titles and the three decision buttons whatever the
/// kind (a Link proposal with the same summary and evidence renders the same text),
/// and the morning's Overnight count carries it like any waiting proposal.
#[tokio::test]
async fn the_proposal_shows_like_every_other_proposal() {
    let tb = Testbed::new();
    proposed_night(&tb).await;
    let same = only_proposal(&tb).await;
    // The same summary and evidence as a Link proposal: the card comes out with the
    // same text — the rendering knows nothing of the kind.
    let mut link = same.clone();
    link.id = letopis_core::ids::ProposalId::new();
    link.kind = ProposalKind::Link;
    let cards = proposals::cards(&tb.deps(), &[same.clone(), link])
        .await
        .unwrap();
    assert_eq!(cards.len(), 2);
    assert_eq!(
        cards[0].text, cards[1].text,
        "the same summary and evidence render the same card"
    );
    assert!(
        cards[0].text.starts_with(&same.summary),
        "the card carries the summary: {}",
        cards[0].text
    );
    for card in &cards {
        let labels: Vec<&str> = card.buttons.iter().map(|b| b.label.as_str()).collect();
        assert_eq!(
            labels,
            vec!["Accept", "Reject", "Not now"],
            "the decision buttons"
        );
    }
    // The morning no longer counts waiting proposals.
    // Add an anchor so the morning is not quiet (quiet mornings send nothing).
    let mut draft =
        letopis_core::change::ItemDraft::new(letopis_core::item::ItemKind::Task, "Anchor");
    draft.due = Some(tb.clock.today());
    let mut set = letopis_core::change::ChangeSet::new(letopis_core::change::RunKind::User, None);
    set.ops.push(letopis_core::change::ChangeOp::Create {
        draft,
        reason: "test".to_string(),
    });
    letopis_core::ports::KnowledgeWrite::apply(&*tb.store, set, tb.clock.now())
        .await
        .unwrap();
    let outbound = letopis_engine::morning::Morning::new(tb.deps())
        .message(tb.clock.today())
        .await
        .unwrap()
        .expect("the anchor makes the morning");
    assert!(
        !outbound.text.contains("waiting"),
        "the morning does not count proposals: {}",
        outbound.text
    );
}

/// The user is never merged away. Owner "Nikolai" with three
/// self facts, and the contact "Nikolai Ivanov" with four items sharing a project —
/// the alike name and the closeness alone would pass the threshold — but the user is
/// out of the pairs entirely: no proposal.
#[tokio::test]
async fn the_owner_is_never_a_candidate() {
    let tb = Testbed::new();
    let owner = tb.seed(ItemKind::Person, "Nikolai").await;
    for i in 0..3 {
        let mut draft = ItemDraft::new(ItemKind::Note, format!("Self fact {i}"));
        draft.person = Some(ItemRef::Existing(owner));
        tb.seed_draft(draft).await;
    }
    // The user marker, as the filing step's SetOwner writes it.
    tb.store
        .kv_set(
            letopis_core::pages::ME_OWNER_KEY,
            &serde_json::json!({ "item": owner.to_string() }),
        )
        .await
        .unwrap();
    let project = tb.seed(ItemKind::Project, "Home lab").await;
    let contact = tb.seed(ItemKind::Person, "Nikolai Ivanov").await;
    for i in 0..4 {
        let mut draft = ItemDraft::new(ItemKind::Task, format!("Contact task {i}"));
        draft.person = Some(ItemRef::Existing(contact));
        draft.project = Some(ItemRef::Existing(project));
        tb.seed_draft(draft).await;
    }
    night(&tb).await;
    Dream::new(tb.deps(), dream::dream_settings())
        .with_modules(vec![Arc::new(SamePersonModule::new())])
        .run(tb.clock.today())
        .await
        .unwrap();
    let open = tb.store.open_proposals(10, tb.clock.now()).await.unwrap();
    assert!(open.is_empty(), "the owner is not merged away: {open:?}");
}

/// Accept sees the alias list. The proposal's basis records the
/// kept person's aliases; an alias added to them after the proposal makes Accept say
/// out of date — the newer aliases are not overwritten, nothing changes.
#[tokio::test]
async fn an_alias_added_after_the_proposal_makes_accept_stale() {
    let tb = Testbed::new();
    let (ivan, ivan_petrov, _task_a, task_b) = proposed_night(&tb).await;
    let proposal = only_proposal(&tb).await;
    // An alias the user taught the kept person after the proposal was made.
    let mut taught = ChangeSet::new(RunKind::User, None);
    taught.ops.push(ChangeOp::Update {
        id: ivan,
        patch: ItemPatch {
            aliases: Some(vec!["Brother".to_string()]),
            ..ItemPatch::default()
        },
        reason: "the owner taught it".to_string(),
    });
    tb.store.apply(taught, tb.clock.now()).await.unwrap();
    // Accept: out of date — the kept person's aliases moved on since the proposal.
    let reply = proposals::decide(&tb.deps(), proposal.id, ProposalDecision::Accept)
        .await
        .unwrap();
    assert!(
        reply.text.ends_with("\n-# out of date — nothing changed"),
        "{}",
        reply.text
    );
    // Nothing changed: the merge did not apply.
    let kept = tb.store.item(ivan).await.unwrap().unwrap();
    assert_eq!(
        kept.aliases,
        vec!["Brother".to_string()],
        "the newer aliases stand"
    );
    let removed = tb.store.item(ivan_petrov).await.unwrap().unwrap();
    assert_eq!(removed.status, ItemStatus::Open, "the other person stands");
    let b = tb.store.item(task_b).await.unwrap().unwrap();
    assert_eq!(b.person, Some(ivan_petrov), "the task was not re-pointed");
    let decided = tb.store.get_proposal(proposal.id).await.unwrap().unwrap();
    assert_eq!(decided.state, ProposalState::Stale);
}

/// The ids the proposal's re-point ops name: the `Update` ops whose patch sets the
/// person — the removed person's items at the time the change set was built.
fn re_point_ops(proposal: &letopis_core::proposal::Proposal) -> Vec<ItemId> {
    proposal
        .change
        .ops
        .iter()
        .filter_map(|op| match op {
            ChangeOp::Update { id, patch, .. } if matches!(&patch.person, Some(Some(_))) => {
                Some(*id)
            }
            _ => None,
        })
        .collect()
}

/// A lopsided pair: "Ivan" (older) with two tasks, "Ivan Petrov" with one, all in the
/// same project — Ivan keeps on the count, and the night proposes removing Ivan Petrov.
/// Returns the two people, Ivan's tasks and Ivan Petrov's task.
async fn lopsided_pair(tb: &Testbed) -> (ItemId, ItemId, Vec<ItemId>, ItemId) {
    let project = tb.seed(ItemKind::Project, "Home lab").await;
    let ivan = tb.seed(ItemKind::Person, "Ivan").await;
    let mut ivan_tasks = Vec::new();
    for title in ["Renovate the kitchen", "Fix the wiring"] {
        let mut draft = ItemDraft::new(ItemKind::Task, title);
        draft.person = Some(ItemRef::Existing(ivan));
        draft.project = Some(ItemRef::Existing(project));
        ivan_tasks.push(tb.seed_draft(draft).await);
    }
    tb.clock.set(ts("2026-12-08T11:00:00Z"));
    let ivan_petrov = tb.seed(ItemKind::Person, "Ivan Petrov").await;
    let mut draft = ItemDraft::new(ItemKind::Task, "Buy the paint");
    draft.person = Some(ItemRef::Existing(ivan_petrov));
    draft.project = Some(ItemRef::Existing(project));
    let petrov_task = tb.seed_draft(draft).await;
    (ivan, ivan_petrov, ivan_tasks, petrov_task)
}

/// Accept sees the current state. A task filed with the removed
/// person after the proposal makes it stale — the re-point ops come from the
/// proposal-time snapshot and would leave the new item behind on the removed person.
/// The next night proposes again (a stale proposal is not a rejection) with the fresh
/// set, the new item among the re-points.
#[tokio::test]
async fn items_filed_after_the_proposal_make_it_stale_and_the_night_re_proposes() {
    let tb = Testbed::new();
    let (_ivan, ivan_petrov, _ivan_tasks, petrov_task) = lopsided_pair(&tb).await;
    night(&tb).await;
    Dream::new(tb.deps(), dream::dream_settings())
        .with_modules(vec![Arc::new(SamePersonModule::new())])
        .run(tb.clock.today())
        .await
        .unwrap();
    let proposal = only_proposal(&tb).await;
    // The proposal re-points exactly the removed person's items at proposal time.
    assert_eq!(
        re_point_ops(&proposal),
        vec![petrov_task],
        "the snapshot at proposal time"
    );

    // A task filed with the removed person after the proposal.
    let mut draft = ItemDraft::new(ItemKind::Task, "Late paint run");
    draft.person = Some(ItemRef::Existing(ivan_petrov));
    let late = tb.seed_draft(draft).await;

    // Accept: out of date — the removed person gained an item since the proposal.
    let reply = proposals::decide(&tb.deps(), proposal.id, ProposalDecision::Accept)
        .await
        .unwrap();
    assert!(
        reply.text.ends_with("\n-# out of date — nothing changed"),
        "{}",
        reply.text
    );
    let removed = tb.store.item(ivan_petrov).await.unwrap().unwrap();
    assert_eq!(removed.status, ItemStatus::Open, "nothing was merged");
    let late_item = tb.store.item(late).await.unwrap().unwrap();
    assert_eq!(late_item.person, Some(ivan_petrov), "the new item stays");
    let decided = tb.store.get_proposal(proposal.id).await.unwrap().unwrap();
    assert_eq!(decided.state, ProposalState::Stale);

    // The next night: the pair is not rejected, so it is proposed again — with the
    // fresh set: the new item among the re-points.
    tb.clock.set(ts("2026-12-09T23:30:00Z"));
    tb.store
        .kv_set(LAST_RUN_KEY, &serde_json::json!("2026-12-09T22:30:00Z"))
        .await
        .unwrap();
    tb.save_enriched_capture("Ivan was at the site again").await;
    Dream::new(tb.deps(), dream::dream_settings())
        .with_modules(vec![Arc::new(SamePersonModule::new())])
        .run(tb.clock.today())
        .await
        .unwrap();
    let open = tb.store.open_proposals(10, tb.clock.now()).await.unwrap();
    assert_eq!(open.len(), 1, "the pair is proposed again: {open:?}");
    let mut expected = vec![petrov_task, late];
    expected.sort();
    let mut got = re_point_ops(&open[0]);
    got.sort();
    assert_eq!(got, expected, "the fresh set, the new item included");
}

/// The merged title is never dropped silently. The kept person
/// is at the alias cap; after Accept the removed person's title is on them — the
/// oldest existing alias went first — so the title resolves to the kept person.
#[tokio::test]
async fn the_incoming_title_survives_the_alias_cap() {
    let tb = Testbed::new();
    let project = tb.seed(ItemKind::Project, "Home lab").await;
    // The kept person at the cap: "Petrov" first (oldest), then fifteen more.
    let mut kept_aliases = vec!["Petrov".to_string()];
    for i in 0..15 {
        kept_aliases.push(format!("Alias{i}"));
    }
    let mut draft = ItemDraft::new(ItemKind::Person, "Ivan");
    draft.aliases = kept_aliases;
    let ivan = tb.seed_draft(draft).await;
    let mut task_a = ItemDraft::new(ItemKind::Task, "Renovate the kitchen");
    task_a.person = Some(ItemRef::Existing(ivan));
    task_a.project = Some(ItemRef::Existing(project));
    tb.seed_draft(task_a).await;
    let ivan_petrov = tb.seed(ItemKind::Person, "Ivan Petrov").await;
    let mut task_b = ItemDraft::new(ItemKind::Task, "Buy the paint");
    task_b.person = Some(ItemRef::Existing(ivan_petrov));
    task_b.project = Some(ItemRef::Existing(project));
    let task_b = tb.seed_draft(task_b).await;
    night(&tb).await;
    Dream::new(tb.deps(), dream::dream_settings())
        .with_modules(vec![Arc::new(SamePersonModule::new())])
        .run(tb.clock.today())
        .await
        .unwrap();
    let proposal = only_proposal(&tb).await;
    let reply = proposals::decide(&tb.deps(), proposal.id, ProposalDecision::Accept)
        .await
        .unwrap();
    assert!(reply.text.ends_with("\n-# ✓ accepted"), "{}", reply.text);
    let kept = tb.store.item(ivan).await.unwrap().unwrap();
    assert!(
        kept.aliases.iter().any(|a| a == "Ivan Petrov"),
        "the removed title resolves to the kept person: {:?}",
        kept.aliases
    );
    assert_eq!(
        kept.aliases.len(),
        letopis_core::aliases::MAX_ALIASES,
        "the cap holds: {:?}",
        kept.aliases
    );
    assert!(
        !kept.aliases.iter().any(|a| a == "Petrov"),
        "the oldest existing alias went first, not the incoming title: {:?}",
        kept.aliases
    );
    // The other person is gone and their task re-pointed.
    let removed = tb.store.item(ivan_petrov).await.unwrap().unwrap();
    assert_eq!(removed.status, ItemStatus::Removed);
    let b = tb.store.item(task_b).await.unwrap().unwrap();
    assert_eq!(b.person, Some(ivan));
}

/// The negative case — the same alike names, seeded more than a
/// week apart (the close-in-time signal is 0) and sharing no project: the name alone
/// is 0.5, under the 0.6 threshold, so no proposal. Together with the item-1 test
/// this proves the proposal there appears because of the shared project, not the name.
#[tokio::test]
async fn alike_names_without_a_shared_project_earn_nothing() {
    let tb = Testbed::new();
    tb.clock.set(ts("2026-11-30T10:00:00Z"));
    let ivan = tb.seed(ItemKind::Person, "Ivan").await;
    let mut task_a = ItemDraft::new(ItemKind::Task, "Renovate the kitchen");
    task_a.person = Some(ItemRef::Existing(ivan));
    tb.seed_draft(task_a).await;
    tb.clock.set(ts("2026-12-08T11:00:00Z"));
    let ivan_petrov = tb.seed(ItemKind::Person, "Ivan Petrov").await;
    let mut task_b = ItemDraft::new(ItemKind::Task, "Buy the paint");
    task_b.person = Some(ItemRef::Existing(ivan_petrov));
    // No project on either task: the two share no project.
    tb.seed_draft(task_b).await;
    night(&tb).await;
    Dream::new(tb.deps(), dream::dream_settings())
        .with_modules(vec![Arc::new(SamePersonModule::new())])
        .run(tb.clock.today())
        .await
        .unwrap();
    let open = tb.store.open_proposals(10, tb.clock.now()).await.unwrap();
    assert!(
        open.is_empty(),
        "the alike name alone is under the threshold: {open:?}"
    );
}

/// No people means no read of every item: the same-person step asks only for the Person
/// items' ids, and an empty list asks nothing — run alone on a store with no Person
/// items, no whole-table query with `include_closed` lands in the log.
#[tokio::test]
async fn no_people_means_no_item_read_for_same_person() {
    let tb = Testbed::new();
    tb.clock.set(ts("2026-12-09T22:30:00Z"));
    let store = Arc::new(HookedStore::new(tb.store.clone(), |_| Hook::Pass));
    let mut deps = tb.deps();
    deps.store = store.clone();
    SamePerson::new(deps).run(tb.clock.now()).await.unwrap();
    let queries = store.item_queries();
    assert!(
        !queries.iter().any(|q| q.persons.is_empty()
            && q.kinds.is_empty()
            && q.limit == 0
            && q.include_closed),
        "no whole-table query for the items about people: {queries:?}"
    );
}
