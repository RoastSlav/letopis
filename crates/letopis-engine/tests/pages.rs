//! The pages dream module against the in-memory store, scripted models and a fake clock:
//! the built-in pages, the signals that propose the rest, the delta refresh,
//! the retraction, the archive by state and the sensitivity rule.

// Test code fails loudly on broken preconditions; R6's ban on unwrap/expect/panic is for
// library code (same reason as the testkit's crate-level allow).
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use async_trait::async_trait;
use common::Testbed;
use common::dream;
use jiff::SignedDuration;
use letopis_core::change::{
    ChangeOp, ChangeSet, ItemDraft, ItemPatch, ItemRef, RunKind, UndoTarget,
};
use letopis_core::error::{ModelError, StoreError};
use letopis_core::ids::{ItemId, RunId};
use letopis_core::item::{ItemKind, ItemStatus, Sensitivity, Topic};
use letopis_core::model::{ModelRequest, ModelResponse, ProviderStatus, Role};
use letopis_core::pages::{
    ArchiveBy, BuiltIn, KnowledgePage, ME_OWNER_KEY, PageBlock, PageScope, PageSection,
};
use letopis_core::ports::{
    ChangeLogRead, Clock, KnowledgeWrite, KvStore, Models, PageRead, ProposalRepo, TurnRepo,
};
use letopis_core::proposal::{ProposalDecision, ProposalKind, ProposalState};
use letopis_engine::deps::Deps;
use letopis_engine::dream::Budget;
use letopis_engine::dream::pages::{BuildReport, DropReason, Pages};
use letopis_engine::dream::{Dream, PagesModule};
use letopis_engine::proposals::decide;
use letopis_testkit::fixtures::ts;
use letopis_testkit::{FakeClock, Hook, HookedStore, MemoryStore, ScriptedModels};
use serde_json::json;
use std::str::FromStr;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

/// Runs one pages pass; panics on failure.
async fn run_pages(tb: &Testbed, budget: &Budget) -> BuildReport {
    Pages::new(tb.deps())
        .run(budget, dream::far_future())
        .await
        .unwrap()
}

/// Seeds a Person item titled `title` and returns its id.
async fn seed_person(tb: &Testbed, title: &str) -> ItemId {
    tb.seed(ItemKind::Person, title).await
}

/// Seeds an item about `person` and returns its id.
async fn seed_about(tb: &Testbed, person: ItemId, title: &str) -> ItemId {
    let mut draft = ItemDraft::new(ItemKind::Note, title);
    draft.person = Some(ItemRef::Existing(person));
    tb.seed_draft(draft).await
}

/// Seeds an intention waiting on `waiting_on` and returns its id.
async fn seed_waiting(tb: &Testbed, title: &str, waiting_on: &str) -> ItemId {
    let mut draft = ItemDraft::new(ItemKind::Intention, title);
    draft.waiting_on = Some(waiting_on.to_string());
    tb.seed_draft(draft).await
}

/// Seeds an intention waiting on `waiting_on` and moves the clock one second on, so
/// the next seeded item is newer — the candidate lists its items newest first, so
/// the positions in the candidate stay deterministic.
async fn seed_waiting_newer(tb: &Testbed, title: &str, waiting_on: &str) -> ItemId {
    let id = seed_waiting(tb, title, waiting_on).await;
    tb.clock.advance(SignedDuration::from_secs(1));
    id
}

/// Creates a page on `scope` directly (a create + a fill), returning its id.
async fn make_page(
    tb: &Testbed,
    question: &str,
    scope: PageScope,
    sections: Vec<PageSection>,
) -> letopis_core::ids::PageId {
    let mut set = ChangeSet::new(RunKind::Page, None);
    set.ops.push(ChangeOp::CreatePage {
        question: question.to_string(),
        scope: scope.clone(),
        built_in: None,
        sensitivity: Sensitivity::Normal,
        reason: "test fixture".to_string(),
    });
    tb.store.apply(set, tb.clock.now()).await.unwrap();
    // Read the page back by scope to fill it (an empty page needs no fill: an
    // `UpdatePage` never holds empty sections).
    let page = tb
        .store
        .page_by_scope(&scope)
        .await
        .unwrap()
        .expect("the page");
    if !sections.is_empty() {
        let mut fill = ChangeSet::new(RunKind::Page, None);
        fill.ops.push(ChangeOp::UpdatePage {
            id: page.id,
            question: None,
            sections,
            sensitivity: Sensitivity::Normal,
            archived: false,
            refreshed_at: Some(tb.clock.now()),
            reason: "test fixture".to_string(),
        });
        tb.store.apply(fill, tb.clock.now()).await.unwrap();
    }
    page.id
}

/// The page on `scope`, if any.
async fn page_on(tb: &Testbed, scope: &PageScope) -> Option<KnowledgePage> {
    tb.store.page_by_scope(scope).await.unwrap()
}

/// The open Page proposals, oldest first.
async fn page_proposals(tb: &Testbed) -> Vec<letopis_core::proposal::Proposal> {
    tb.store
        .open_proposals(10, tb.clock.now())
        .await
        .unwrap()
        .into_iter()
        .filter(|p| p.kind == ProposalKind::Page)
        .collect()
}

/// The first night creates the built-in me page — no person, no proposal, no call.
#[tokio::test]
async fn the_first_night_creates_the_me_page() {
    let tb = Testbed::new();
    tb.clock.set(ts(dream::INSIDE_WINDOW));

    let report = run_pages(&tb, &Budget::new(20)).await;

    assert!(report.me_page_created, "the me page is created");
    assert_eq!(report.persons_created, 0);
    assert!(!report.proposed, "nothing is proposed from an empty store");
    let me = page_on(&tb, &PageScope::Me).await.expect("the me page");
    assert_eq!(me.built_in, Some(BuiltIn::Me));
    assert!(
        tb.models.requests().is_empty(),
        "no model call on an empty store"
    );
}

/// "the me page" in the morning line only on the creation night —
/// not every night the page exists.
#[tokio::test]
async fn the_me_page_line_only_shows_on_the_creation_night() {
    let tb = Testbed::new();
    tb.clock.set(ts(dream::INSIDE_WINDOW));

    let report = run_pages(&tb, &Budget::new(20)).await;
    assert!(report.me_page_created);
    assert_eq!(report.detail().as_deref(), Some("the me page"));

    // Night two: the me page exists, nothing else happens — the line says nothing.
    tb.clock.advance(SignedDuration::from_hours(21));
    let report = run_pages(&tb, &Budget::new(20)).await;
    assert!(!report.me_page_created, "the me page is not new anymore");
    assert_eq!(report.detail(), None, "an empty night says nothing");
}

/// A person with three items gets a page without a proposal (built in).
#[tokio::test]
async fn a_person_with_three_items_gets_a_page_without_a_proposal() {
    let tb = Testbed::new();
    tb.clock.set(ts(dream::INSIDE_WINDOW));
    let mira = seed_person(&tb, "Mira").await;
    seed_about(&tb, mira, "Mira likes black coffee").await;
    seed_about(&tb, mira, "Mira's birthday is in March").await;
    seed_about(&tb, mira, "Mira gave me a book").await;
    // The person page is created by signals and built the same night: one build call.
    tb.models
        .answer_json(Role::Tidy, json!({"sections": [{"name": "Likes", "blocks": [{"text": "likes black coffee", "based_on": [1]}]}]}));

    let report = run_pages(&tb, &Budget::new(20)).await;

    assert_eq!(report.persons_created, 1, "Mira's page is created");
    assert!(!report.proposed, "a person page needs no proposal");
    let scope = PageScope::Person { item: mira };
    let page = page_on(&tb, &scope).await.expect("Mira's page");
    assert_eq!(page.built_in, Some(BuiltIn::Person));
    assert_eq!(page.question, "Who is Mira to me?");
    assert_eq!(page_proposals(&tb).await.len(), 0, "no proposal card");
}

/// A sensitive person with three normal items: the page carries their level from the
/// start, and the build request goes out at it — the question holds their name.
#[tokio::test]
async fn a_sensitive_persons_page_carries_their_level() {
    let tb = Testbed::new();
    tb.clock.set(ts(dream::INSIDE_WINDOW));
    let mira = tb
        .seed_item(ItemKind::Person, "Mira", Sensitivity::Sensitive)
        .await;
    seed_about(&tb, mira, "Mira likes black coffee").await;
    seed_about(&tb, mira, "Mira's birthday is in March").await;
    seed_about(&tb, mira, "Mira gave me a book").await;
    tb.models
        .answer_json(Role::Tidy, json!({"sections": [{"name": "Likes", "blocks": [{"text": "likes black coffee", "based_on": [1]}]}]}));

    let report = run_pages(&tb, &Budget::new(20)).await;

    assert_eq!(report.persons_created, 1, "Mira's page is created");
    // The `CreatePage` op itself carries the level: the read raises a page anyway, so
    // only the log's row says what the night stored.
    let stored = stored_create_level(&tb, mira).await;
    assert_eq!(
        stored,
        Some(Sensitivity::Sensitive),
        "the create carries the person's level"
    );
    let scope = PageScope::Person { item: mira };
    let page = page_on(&tb, &scope).await.expect("Mira's page");
    assert_eq!(
        page.sensitivity,
        Sensitivity::Sensitive,
        "the person's level is on the page"
    );
    let tidys = tb.models.requests_for(Role::Tidy);
    let builds: Vec<&ModelRequest> = tidys
        .iter()
        .filter(|request| request.user.contains("Who is Mira to me?"))
        .collect();
    assert_eq!(builds.len(), 1, "one build call for Mira's page");
    assert_eq!(
        builds[0].sensitivity,
        Sensitivity::Sensitive,
        "the build goes out at the page's level"
    );
}

/// The level a `CreatePage` row stored for the page on `PageScope::Person { item }`,
/// read from the change log — the page's own read raises it, so only the row says what
/// the night stored.
async fn stored_create_level(tb: &Testbed, person: ItemId) -> Option<Sensitivity> {
    let mut found = None;
    for run in tb.store.recent_runs(Some(RunKind::Page), 20).await.unwrap() {
        for row in tb.store.run_changes(run.run).await.unwrap() {
            if let ChangeOp::CreatePage {
                scope: PageScope::Person { item },
                sensitivity,
                ..
            } = &row.op
                && *item == person
            {
                found = Some(*sensitivity);
            }
        }
    }
    found
}

/// A sensitive project whose children are normal: the proposal's card and the page it
/// would create carry the project's level, and the phrasing request goes out at it —
/// the candidate's line holds the project's name.
#[tokio::test]
async fn a_sensitive_project_cluster_proposes_at_the_projects_level() {
    let tb = Testbed::new();
    tb.clock.set(ts(dream::INSIDE_WINDOW));
    let project = tb
        .seed_item(ItemKind::Project, "Home lab", Sensitivity::Sensitive)
        .await;
    for title in ["the router", "the nas", "the switch", "the ups"] {
        let mut draft = ItemDraft::new(ItemKind::Intention, title);
        draft.project = Some(ItemRef::Existing(project));
        tb.seed_draft(draft).await;
    }
    tb.models.answer_json(
        Role::Tidy,
        json!({"questions": [{"number": 1, "question": "What is going on with the home lab?"}]}),
    );

    let report = run_pages(&tb, &Budget::new(20)).await;

    assert!(report.proposed, "the project page is proposed");
    let proposals = page_proposals(&tb).await;
    assert_eq!(proposals.len(), 1, "one page proposal");
    assert_eq!(
        proposals[0].sensitivity,
        Sensitivity::Sensitive,
        "the card carries the project's level"
    );
    let tidys = tb.models.requests_for(Role::Tidy);
    let phrasings: Vec<&ModelRequest> = tidys
        .iter()
        .filter(|request| request.user.contains("the project Home lab"))
        .collect();
    assert_eq!(phrasings.len(), 1, "one phrasing call");
    assert_eq!(
        phrasings[0].sensitivity,
        Sensitivity::Sensitive,
        "the phrasing goes out at the project's level"
    );
}

/// A project cluster reads the projects that are not among the open items: a closed project is found in one batched read and its title and level are used,
/// and an id with no row takes no title and no level — the label is "a project".
#[tokio::test]
async fn a_project_cluster_reads_the_projects_beside_the_open_items() {
    let tb = Testbed::new();
    tb.clock.set(ts(dream::INSIDE_WINDOW));
    // An open project: its title is among the open items already.
    let open_project = tb
        .seed_item(ItemKind::Project, "Open lab", Sensitivity::Normal)
        .await;
    // A closed project: not among the open items, so it is read in one batched read.
    let closed_project = tb
        .seed_item(ItemKind::Project, "Closed lab", Sensitivity::Sensitive)
        .await;
    tb.set_status(closed_project, ItemStatus::Done).await;
    // An id with no row: nothing to read.
    let missing = ItemId::new();
    for (project, prefix) in [
        (open_project, "open"),
        (closed_project, "closed"),
        (missing, "missing"),
    ] {
        for index in 0..4 {
            let mut draft = ItemDraft::new(ItemKind::Intention, format!("{prefix} child {index}"));
            draft.project = Some(ItemRef::Existing(project));
            tb.seed_draft(draft).await;
        }
    }

    let candidates = letopis_engine::dream::pages::tonight_candidates(&tb.deps(), tb.clock.now())
        .await
        .unwrap();
    let of = |scope: PageScope| {
        candidates
            .iter()
            .find(|candidate| candidate.scope == scope)
            .map(|candidate| (candidate.label.clone(), candidate.sensitivity))
    };
    assert_eq!(
        of(PageScope::Project { item: open_project }),
        Some(("the project Open lab".to_string(), Sensitivity::Normal)),
        "an open project keeps its own label"
    );
    assert_eq!(
        of(PageScope::Project {
            item: closed_project
        }),
        Some(("the project Closed lab".to_string(), Sensitivity::Sensitive)),
        "a closed project is read and keeps its label and its level"
    );
    assert_eq!(
        of(PageScope::Project { item: missing }),
        Some(("a project".to_string(), Sensitivity::Normal)),
        "an id with no row is \"a project\""
    );
}

/// Runs one pages pass over a hooked store, handing the store back for its query log.
async fn run_pages_hooked(tb: &Testbed, budget: &Budget) -> Arc<HookedStore> {
    let store = Arc::new(HookedStore::new(tb.store.clone(), |_| Hook::Pass));
    let mut deps = tb.deps();
    deps.store = store.clone();
    Pages::new(deps)
        .run(budget, dream::far_future())
        .await
        .unwrap();
    store
}

/// The number of whole-table queries in the log: empty `persons`, empty `kinds` and
/// `limit: 0` — a read of every item.
fn whole_table_reads(store: &HookedStore) -> usize {
    store
        .item_queries()
        .iter()
        .filter(|q| q.persons.is_empty() && q.kinds.is_empty() && q.limit == 0)
        .count()
}

/// No people means no read of every item in the person pages: the person pages ask only
/// for the people without a page yet, and an empty list asks nothing — two runs on
/// otherwise equal data log the same number of whole-table queries (the cluster
/// candidates' one); the run with no Person item no longer logs one more.
#[tokio::test]
async fn no_people_means_no_item_read_in_person_pages() {
    let tb = Testbed::new();
    tb.clock.set(ts(dream::INSIDE_WINDOW));
    let none = run_pages_hooked(&tb, &Budget::new(20)).await;
    let tb = Testbed::new();
    tb.clock.set(ts(dream::INSIDE_WINDOW));
    seed_person(&tb, "Mira").await;
    let one = run_pages_hooked(&tb, &Budget::new(20)).await;
    assert_eq!(
        whole_table_reads(&none),
        whole_table_reads(&one),
        "no Person item reads no more of the table than one Person item with nothing about them"
    );
}

/// The person pages ask only for the people who have no page yet and are not the user:
/// the one items query names exactly those ids.
#[tokio::test]
async fn person_pages_asks_only_for_people_without_a_page() {
    let tb = Testbed::new();
    tb.clock.set(ts(dream::INSIDE_WINDOW));
    let owner = seed_person(&tb, "Owner").await;
    tb.store
        .kv_set(ME_OWNER_KEY, &json!({"item": owner.to_string()}))
        .await
        .unwrap();
    let held = seed_person(&tb, "Held").await;
    make_page(
        &tb,
        "Who is Held to me?",
        PageScope::Person { item: held },
        Vec::new(),
    )
    .await;
    let free = seed_person(&tb, "Free").await;
    let store = run_pages_hooked(&tb, &Budget::new(20)).await;
    let asked: Vec<Vec<ItemId>> = store
        .item_queries()
        .iter()
        .filter(|q| !q.persons.is_empty())
        .map(|q| q.persons.clone())
        .collect();
    assert_eq!(
        asked,
        vec![vec![free]],
        "only the person without a page is asked: {asked:?}"
    );
}

/// A cluster of four money-waiting items is proposed once; accepting creates the
/// page (the user decides).
#[tokio::test]
async fn a_money_cluster_is_proposed_and_accept_creates_the_page() {
    let tb = Testbed::new();
    tb.clock.set(ts(dream::INSIDE_WINDOW));
    seed_waiting(&tb, "Buy a telescope", "money").await;
    seed_waiting(&tb, "Camera upgrade", "money").await;
    seed_waiting(&tb, "New laptop", "money").await;
    seed_waiting(&tb, "Bike tires", "money").await;
    // The phrasing call phrases the candidate's question.
    tb.models.answer_json(
        Role::Tidy,
        json!({"questions": [{"number": 1, "question": "What is waiting on money, and what does each cost?"}]}),
    );

    let report = run_pages(&tb, &Budget::new(20)).await;

    assert!(report.proposed, "the money page is proposed");
    let proposals = page_proposals(&tb).await;
    assert_eq!(proposals.len(), 1, "one page proposal");
    assert!(
        page_on(
            &tb,
            &PageScope::WaitingOn {
                value: "money".to_string()
            }
        )
        .await
        .is_none(),
        "the page does not exist before Accept"
    );
    // The user accepts: the page is created.
    decide(&tb.deps(), proposals[0].id, ProposalDecision::Accept)
        .await
        .unwrap();
    let page = page_on(
        &tb,
        &PageScope::WaitingOn {
            value: "money".to_string(),
        },
    )
    .await
    .expect("the page after Accept");
    assert_eq!(
        page.question,
        "What is waiting on money, and what does each cost?"
    );
    assert_eq!(
        page.built_in, None,
        "a proposed page carries no built-in kind"
    );
}

/// A page proposal made through `Dream::run` with the pages module carries the night's
/// run id as its `source_run` — the id in the night's progress note.
#[tokio::test]
async fn a_proposal_made_through_the_run_carries_its_run_id() {
    let tb = Testbed::new();
    dream::set_quiet_night(&tb).await;
    seed_waiting(&tb, "Buy a telescope", "money").await;
    seed_waiting(&tb, "Camera upgrade", "money").await;
    seed_waiting(&tb, "New laptop", "money").await;
    seed_waiting(&tb, "Bike tires", "money").await;
    tb.save_enriched_capture("wake the night").await;
    tb.models.answer_json(
        Role::Tidy,
        json!({"questions": [{"number": 1, "question": "What is waiting on money?"}]}),
    );

    Dream::new(tb.deps(), dream::dream_settings())
        .with_modules(vec![Arc::new(PagesModule::new())])
        .run(tb.clock.today())
        .await
        .unwrap();

    let proposals = page_proposals(&tb).await;
    assert_eq!(proposals.len(), 1, "one page proposal: {proposals:?}");
    let note = tb
        .store
        .kv_get(&letopis_engine::dream::DoneState::key(tb.clock.today()))
        .await
        .unwrap()
        .expect("the night's progress note");
    let run_id = RunId::from_str(note["run_id"].as_str().expect("the note's run id")).unwrap();
    assert_eq!(
        proposals[0].source_run,
        Some(run_id),
        "the proposal carries the night's run id from the note: {:?}",
        proposals[0]
    );
}

/// A question's `[n]` token becomes the candidate item's title in quotes —
/// the user never sees a bare number on the card.
#[tokio::test]
async fn a_question_token_becomes_the_items_title() {
    let tb = Testbed::new();
    tb.clock.set(ts(dream::INSIDE_WINDOW));
    seed_waiting(&tb, "Buy a telescope", "money").await;
    seed_waiting(&tb, "Camera upgrade", "money").await;
    seed_waiting(&tb, "New laptop", "money").await;
    seed_waiting(&tb, "Bike tires", "money").await;
    tb.models.answer_json(
        Role::Tidy,
        json!({"questions": [{"number": 1, "question": "What does [1] still need?"}]}),
    );

    let report = run_pages(&tb, &Budget::new(20)).await;

    assert!(report.proposed, "the question was phrased");
    let proposals = page_proposals(&tb).await;
    assert_eq!(proposals.len(), 1, "one page proposal");
    assert!(
        !proposals[0].summary.contains("[1]"),
        "the number is gone: {}",
        proposals[0].summary
    );
    assert!(
        proposals[0].summary.contains("\"Buy a telescope\"")
            || proposals[0].summary.contains("\"Camera upgrade\"")
            || proposals[0].summary.contains("\"New laptop\"")
            || proposals[0].summary.contains("\"Bike tires\""),
        "the token became a quoted title: {}",
        proposals[0].summary
    );
}

/// A question naming a number outside the candidate is dropped — the user
/// would see a number that names nothing they were shown.
#[tokio::test]
async fn a_question_number_outside_the_candidate_is_dropped() {
    let tb = Testbed::new();
    tb.clock.set(ts(dream::INSIDE_WINDOW));
    seed_waiting(&tb, "Buy a telescope", "money").await;
    seed_waiting(&tb, "Camera upgrade", "money").await;
    seed_waiting(&tb, "New laptop", "money").await;
    seed_waiting(&tb, "Bike tires", "money").await;
    tb.models.answer_json(
        Role::Tidy,
        json!({"questions": [{"number": 1, "question": "What does [9] still need?"}]}),
    );

    let report = run_pages(&tb, &Budget::new(20)).await;

    assert!(!report.proposed, "the question was dropped");
    assert!(page_proposals(&tb).await.is_empty(), "no card went out");
}

/// A question naming an item the prompt never showed is not proposed: the cluster has
/// 7 items, the candidate line shows at most 5, and the reply names `[6]` — the first
/// number that is not shown — so the candidate waits for the next night and no card
/// goes out. The phrasing request was made before that.
#[tokio::test]
async fn a_question_naming_an_unshown_item_is_not_proposed() {
    let tb = Testbed::new();
    tb.clock.set(ts(dream::INSIDE_WINDOW));
    seed_waiting_newer(&tb, "Buy a telescope", "money").await;
    seed_waiting_newer(&tb, "Camera upgrade", "money").await;
    seed_waiting_newer(&tb, "New laptop", "money").await;
    seed_waiting_newer(&tb, "Bike tires", "money").await;
    seed_waiting_newer(&tb, "Ski boots", "money").await;
    seed_waiting_newer(&tb, "Ski poles", "money").await;
    seed_waiting_newer(&tb, "Ski helmet", "money").await;
    tb.models.answer_json(
        Role::Tidy,
        json!({"questions": [{"number": 1, "question": "What does [6] still need?"}]}),
    );

    let report = run_pages(&tb, &Budget::new(20)).await;

    assert_eq!(
        tb.models.requests_for(Role::Tidy).len(),
        1,
        "the phrasing request was made"
    );
    assert!(!report.proposed, "the question was dropped");
    assert!(page_proposals(&tb).await.is_empty(), "no card went out");
}

/// The cap's other edge: `[5]` is shown (the cap is 5), so it resolves to the fifth
/// item's title and the card carries it. Newest first, the shown positions are the
/// 7th, 6th, 5th, 4th and 3rd seeded items — position 5 is the 3rd seeded one.
#[tokio::test]
async fn a_question_naming_the_fifth_item_becomes_the_cards_title() {
    let tb = Testbed::new();
    tb.clock.set(ts(dream::INSIDE_WINDOW));
    seed_waiting_newer(&tb, "Buy a telescope", "money").await;
    seed_waiting_newer(&tb, "Camera upgrade", "money").await;
    seed_waiting_newer(&tb, "New laptop", "money").await;
    seed_waiting_newer(&tb, "Bike tires", "money").await;
    seed_waiting_newer(&tb, "Ski boots", "money").await;
    seed_waiting_newer(&tb, "Ski poles", "money").await;
    seed_waiting_newer(&tb, "Ski helmet", "money").await;
    tb.models.answer_json(
        Role::Tidy,
        json!({"questions": [{"number": 1, "question": "What does [5] still need?"}]}),
    );

    let report = run_pages(&tb, &Budget::new(20)).await;

    assert_eq!(
        tb.models.requests_for(Role::Tidy).len(),
        1,
        "the phrasing request was made"
    );
    assert!(report.proposed, "the question was phrased");
    let proposals = page_proposals(&tb).await;
    assert_eq!(proposals.len(), 1, "one page proposal");
    assert!(
        proposals[0].summary.contains("\"New laptop\""),
        "the card carries the fifth item's title: {}",
        proposals[0].summary
    );
}

/// A rejected page scope is never proposed again (the user said no).
#[tokio::test]
async fn a_rejected_page_scope_is_never_proposed_again() {
    let tb = Testbed::new();
    tb.clock.set(ts(dream::INSIDE_WINDOW));
    seed_waiting(&tb, "Buy a telescope", "money").await;
    seed_waiting(&tb, "Camera upgrade", "money").await;
    seed_waiting(&tb, "New laptop", "money").await;
    seed_waiting(&tb, "Bike tires", "money").await;
    tb.models.answer_json(
        Role::Tidy,
        json!({"questions": [{"number": 1, "question": "What is waiting on money?"}]}),
    );
    let report = run_pages(&tb, &Budget::new(20)).await;
    assert!(report.proposed);
    let proposals = page_proposals(&tb).await;
    // The user rejects.
    decide(&tb.deps(), proposals[0].id, ProposalDecision::Reject)
        .await
        .unwrap();
    // The next night: the scope is refused, so nothing is proposed and no call is made.
    let calls_before = tb.models.requests().len();
    let report2 = run_pages(&tb, &Budget::new(20)).await;
    assert!(
        !report2.proposed,
        "the rejected scope is not proposed again"
    );
    assert_eq!(
        tb.models.requests().len(),
        calls_before,
        "no model call for the refused scope"
    );
    assert_eq!(page_proposals(&tb).await.len(), 0, "no new card");
}

/// A Page proposal creating a page on `scope` over `evidence`, decided `state` by the
/// owner. The change is never applied: for `Accepted` no page exists, so the proposal
/// reads as undone.
async fn decide_page_proposal(
    tb: &Testbed,
    summary: &str,
    scope: PageScope,
    evidence: Vec<ItemId>,
    state: ProposalState,
) {
    let mut set = ChangeSet::new(RunKind::Page, None);
    set.ops.push(ChangeOp::CreatePage {
        question: summary.to_string(),
        scope,
        built_in: None,
        sensitivity: Sensitivity::Normal,
        reason: "test fixture".to_string(),
    });
    let added = tb
        .store
        .add_proposal(
            letopis_core::proposal::NewProposal {
                kind: ProposalKind::Page,
                summary: summary.to_string(),
                evidence,
                change: set,
                sensitivity: Sensitivity::Normal,
                source_run: None,
            },
            tb.clock.now(),
        )
        .await
        .unwrap();
    tb.store
        .decide_proposal(added.id, state, tb.clock.now())
        .await
        .unwrap();
}

/// A Page proposal creating a page on `scope` over `evidence`, rejected by the user.
async fn reject_page_proposal(
    tb: &Testbed,
    summary: &str,
    scope: PageScope,
    evidence: Vec<ItemId>,
) {
    decide_page_proposal(tb, summary, scope, evidence, ProposalState::Rejected).await;
}

/// A Page proposal creating a page on `scope` over `evidence`, accepted by the user.
async fn accept_page_proposal(
    tb: &Testbed,
    summary: &str,
    scope: PageScope,
    evidence: Vec<ItemId>,
) {
    decide_page_proposal(tb, summary, scope, evidence, ProposalState::Accepted).await;
}

/// The screening still refuses a rejected scope among unrelated ones: the bounded read
/// only brings back the proposals about tonight's candidates, so the match refuses its
/// candidate and the unrelated rejected ones touch nothing.
#[tokio::test]
async fn screening_still_refuses_a_rejected_scope_among_unrelated_ones() {
    let tb = Testbed::new();
    tb.clock.set(ts(dream::INSIDE_WINDOW));
    for title in ["Telescope", "Camera", "Laptop", "Bike tires"] {
        let mut draft = ItemDraft::new(ItemKind::Intention, title);
        draft.waiting_on = Some("money".to_string());
        draft.topics = vec![Topic::parse("car").unwrap()];
        tb.seed_draft(draft).await;
    }
    // An unrelated live item: no candidate holds it.
    let unrelated = tb.seed(ItemKind::Note, "A note about nothing").await;
    // The rejected one about the candidate's own scope…
    reject_page_proposal(
        &tb,
        "the car topic",
        PageScope::Topic {
            topic: Topic::parse("car").unwrap(),
        },
        Vec::new(),
    )
    .await;
    // …and two unrelated ones: a near-text scope over the unrelated item, and another
    // scope over an id no item holds.
    reject_page_proposal(
        &tb,
        "unrelated near text",
        PageScope::Query {
            text: "the car".to_string(),
        },
        vec![unrelated],
    )
    .await;
    reject_page_proposal(
        &tb,
        "unrelated bikes",
        PageScope::Query {
            text: "bikes".to_string(),
        },
        vec![ItemId::new()],
    )
    .await;

    assert_eq!(
        candidate_scopes(&tb).await,
        vec![PageScope::WaitingOn {
            value: "money".to_string()
        }],
        "the rejected topic:car scope is refused; the money candidate is not"
    );
    let dropped = letopis_engine::dream::pages::dropped_candidates(&tb.deps(), tb.clock.now())
        .await
        .unwrap();
    assert!(
        dropped.iter().any(|d| d.candidate.scope
            == PageScope::Topic {
                topic: Topic::parse("car").unwrap()
            }
            && d.reason == DropReason::Rejected),
        "the rejected topic:car scope refuses its candidate: {dropped:?}"
    );
    assert!(
        !dropped
            .iter()
            .any(|d| matches!(&d.reason, DropReason::Overlaps(what) if what.contains("unrelated"))),
        "the unrelated rejected proposals touch nothing: {dropped:?}"
    );
}

/// A question the user asked twice is proposed (the repeated-question signal).
#[tokio::test]
async fn a_repeated_question_is_proposed() {
    let tb = Testbed::new();
    tb.clock.set(ts(dream::INSIDE_WINDOW));
    // Two user turns asking the same question, on the user's channel.
    for _ in 0..2 {
        tb.store
            .add_turn(&letopis_core::turn::Turn {
                id: letopis_core::ids::TurnId::new(),
                channel: "discord:1".to_string(),
                speaker: letopis_core::turn::Speaker::User,
                text: "what can I buy for the flat".to_string(),
                capture: None,
                sensitivity: Default::default(),
                at: tb.clock.now(),
            })
            .await
            .unwrap();
    }
    tb.models.answer_json(
        Role::Tidy,
        json!({"questions": [{"number": 1, "question": "What can I buy for the flat?"}]}),
    );

    let report = run_pages(&tb, &Budget::new(20)).await;

    assert!(report.proposed, "the repeated question is proposed");
    let proposals = page_proposals(&tb).await;
    assert_eq!(proposals.len(), 1);
    // The proposal's change creates a Query-scope page.
    let op = &proposals[0].change.ops[0];
    assert!(
        matches!(
            op,
            ChangeOp::CreatePage {
                scope: PageScope::Query { .. },
                ..
            }
        ),
        "the proposal is a Query page: {op:?}"
    );
}

/// The user's question asked once on each of two platforms is a repeat: the candidates
/// read every chat channel, not one.
#[tokio::test]
async fn a_question_asked_on_two_platforms_is_a_repeat() {
    let tb = Testbed::new();
    tb.clock.set(ts(dream::INSIDE_WINDOW));
    for channel in ["discord:1", "telegram:2"] {
        add_question_turn(&tb, channel).await;
    }
    tb.models.answer_json(
        Role::Tidy,
        json!({"questions": [{"number": 1, "question": "What can I buy for the flat?"}]}),
    );
    let report = run_pages(&tb, &Budget::new(20)).await;
    assert!(report.proposed, "the repeat across platforms is proposed");
    assert_eq!(page_proposals(&tb).await.len(), 1);
}

/// API sessions and the eval channel are not the user's conversation: the same question
/// asked there twice is no repeat.
#[tokio::test]
async fn api_and_eval_turns_are_not_candidates() {
    let tb = Testbed::new();
    tb.clock.set(ts(dream::INSIDE_WINDOW));
    for channel in ["api:hermes:one", "api:hermes:two", "eval", "cli"] {
        add_question_turn(&tb, channel).await;
    }
    let report = run_pages(&tb, &Budget::new(20)).await;
    assert!(!report.proposed, "no repeat to propose");
    assert!(tb.models.requests().is_empty(), "no model call");
}

/// One user turn asking the flat question on `channel`, now.
async fn add_question_turn(tb: &Testbed, channel: &str) {
    tb.store
        .add_turn(&letopis_core::turn::Turn {
            id: letopis_core::ids::TurnId::new(),
            channel: channel.to_string(),
            speaker: letopis_core::turn::Speaker::User,
            text: "what can I buy for the flat".to_string(),
            capture: None,
            sensitivity: Default::default(),
            at: tb.clock.now(),
        })
        .await
        .unwrap();
}

/// A page whose scope did not change makes no model call.
#[tokio::test]
async fn no_scope_change_means_no_call() {
    let tb = Testbed::new();
    tb.clock.set(ts(dream::INSIDE_WINDOW));
    // A topic page over a topic with no items: the scope never changes.
    let scope = PageScope::Topic {
        topic: Topic::parse("ghost").unwrap(),
    };
    make_page(&tb, "What is going on with ghosts?", scope, Vec::new()).await;

    let report = run_pages(&tb, &Budget::new(20)).await;

    assert_eq!(report.refreshed, 0, "nothing refreshed");
    assert!(
        tb.models.requests().is_empty(),
        "no model call: {:?}",
        tb.models.requests()
    );
}

/// A new item in a person's scope appends a block; the untouched blocks stay
/// byte-identical (the delta edit).
#[tokio::test]
async fn a_new_item_appends_a_block_and_the_rest_stays() {
    let tb = Testbed::new();
    tb.clock.set(ts(dream::INSIDE_WINDOW));
    let mira = seed_person(&tb, "Mira").await;
    let first = seed_about(&tb, mira, "Mira likes black coffee").await;
    // A person page built from the first item, refreshed two days ago (a delta, not a rebuild).
    let scope = PageScope::Person { item: mira };
    let page_id = make_page(
        &tb,
        "Who is Mira to me?",
        scope.clone(),
        vec![PageSection {
            name: "Likes".to_string(),
            blocks: vec![PageBlock::new("likes black coffee", vec![first])],
        }],
    )
    .await;
    // Move the page's refresh back two days so the delta path runs (not the 20h fold).
    let page = tb.store.page(page_id).await.unwrap().unwrap();
    let mut back = ChangeSet::new(RunKind::Page, None);
    back.ops.push(ChangeOp::UpdatePage {
        id: page.id,
        question: None,
        sections: page.sections.clone(),
        sensitivity: page.sensitivity,
        archived: false,
        refreshed_at: Some(tb.clock.now() - jiff::SignedDuration::from_hours(48)),
        reason: "test fixture".to_string(),
    });
    tb.store.apply(back, tb.clock.now()).await.unwrap();
    // A new item about Mira tonight.
    seed_about(&tb, mira, "Mira started painting").await;
    // The delta appends a block citing the new item (number 1: newest first).
    tb.models.answer_json(
        Role::Tidy,
        json!({"ops": [{"op": "append", "section": "Likes", "text": "started painting", "based_on": [1]}]}),
    );

    let report = run_pages(&tb, &Budget::new(20)).await;

    assert_eq!(report.refreshed, 1, "the page refreshed");
    let page = tb.store.page(page_id).await.unwrap().unwrap();
    assert_eq!(page.sections.len(), 1, "one section");
    assert_eq!(page.sections[0].blocks.len(), 2, "the append landed");
    assert_eq!(
        page.sections[0].blocks[0].text, "likes black coffee",
        "the untouched block is byte-identical"
    );
    assert_eq!(page.sections[0].blocks[0].based_on, vec![first]);
}

/// An unknown block id in the reply drops that one op; the rest apply.
#[tokio::test]
async fn an_unknown_block_id_drops_that_op() {
    let tb = Testbed::new();
    tb.clock.set(ts(dream::INSIDE_WINDOW));
    let mira = seed_person(&tb, "Mira").await;
    let first = seed_about(&tb, mira, "Mira likes black coffee").await;
    let scope = PageScope::Person { item: mira };
    let page_id = make_page(
        &tb,
        "Who is Mira to me?",
        scope.clone(),
        vec![PageSection {
            name: "Likes".to_string(),
            blocks: vec![PageBlock::new("likes black coffee", vec![first])],
        }],
    )
    .await;
    let page = tb.store.page(page_id).await.unwrap().unwrap();
    let mut back = ChangeSet::new(RunKind::Page, None);
    back.ops.push(ChangeOp::UpdatePage {
        id: page.id,
        question: None,
        sections: page.sections.clone(),
        sensitivity: page.sensitivity,
        archived: false,
        refreshed_at: Some(tb.clock.now() - jiff::SignedDuration::from_hours(48)),
        reason: "test fixture".to_string(),
    });
    tb.store.apply(back, tb.clock.now()).await.unwrap();
    seed_about(&tb, mira, "Mira started painting").await;
    // One valid append and one replace naming a block that does not exist (99).
    tb.models.answer_json(
        Role::Tidy,
        json!({"ops": [
            {"op": "append", "section": "Likes", "text": "started painting", "based_on": [1]},
            {"op": "replace", "block": 99, "text": "gone", "based_on": [1]}
        ]}),
    );

    let report = run_pages(&tb, &Budget::new(20)).await;

    assert_eq!(report.refreshed, 1);
    let page = tb.store.page(page_id).await.unwrap().unwrap();
    assert_eq!(
        page.sections[0].blocks.len(),
        2,
        "the append landed, the replace dropped"
    );
    assert_eq!(page.sections[0].blocks[1].text, "started painting");
}

/// A page whose scope has no open items left is archived, and comes back when a
/// new open item enters its scope (archive by state, never by time).
#[tokio::test]
async fn a_page_with_no_open_items_is_archived_and_returns() {
    let tb = Testbed::new();
    tb.clock.set(ts(dream::INSIDE_WINDOW));
    let topic = Topic::parse("flat-move").unwrap();
    let scope = PageScope::Topic {
        topic: topic.clone(),
    };
    let item = {
        let mut draft = ItemDraft::new(ItemKind::Task, "Pack the books");
        draft.topics = vec![topic.clone()];
        tb.seed_draft(draft).await
    };
    make_page(
        &tb,
        "What is going on with the flat move?",
        scope.clone(),
        vec![PageSection {
            name: "Tasks".to_string(),
            blocks: vec![PageBlock::new("pack the books", vec![item])],
        }],
    )
    .await;
    // The item is done: the scope has no open items left.
    let mut done = ChangeSet::new(RunKind::User, None);
    done.ops.push(ChangeOp::Update {
        id: item,
        patch: ItemPatch {
            status: Some(ItemStatus::Done),
            ..ItemPatch::default()
        },
        reason: "packed".to_string(),
    });
    tb.store.apply(done, tb.clock.now()).await.unwrap();

    let report = run_pages(&tb, &Budget::new(20)).await;

    assert_eq!(report.archived, 1, "the quiet page is archived");
    let archived = page_on(&tb, &scope).await.unwrap();
    assert!(archived.archived);
    assert_eq!(
        archived.archived_by,
        Some(ArchiveBy::Dream),
        "the dream's own archive"
    );
    // A new open item enters the scope: the page comes back by itself.
    let mut fresh = ItemDraft::new(ItemKind::Task, "Find a mover");
    fresh.topics = vec![topic];
    tb.seed_draft(fresh).await;
    let report2 = run_pages(&tb, &Budget::new(20)).await;
    assert_eq!(report2.unarchived, 1, "the page returns");
    let returned = page_on(&tb, &scope).await.unwrap();
    assert!(!returned.archived);
    assert_eq!(returned.archived_by, None, "no archive, no owner of one");
}

/// The dream un-archives only pages it archived itself — the
/// owner's archive stays until the user says otherwise, even when a new open item
/// enters the scope.
#[tokio::test]
async fn the_dream_never_unarchives_the_owner_page() {
    let tb = Testbed::new();
    tb.clock.set(ts(dream::INSIDE_WINDOW));
    let scope = PageScope::WaitingOn {
        value: "money".to_string(),
    };
    seed_waiting(&tb, "Buy a telescope", "money").await;
    make_page(&tb, "What waits on money?", scope.clone(), vec![]).await;

    // The user archives it — a user run, exactly as `/page archive` does.
    let page = page_on(&tb, &scope).await.unwrap();
    let mut set = ChangeSet::new(RunKind::User, None);
    set.ops.push(ChangeOp::UpdatePage {
        id: page.id,
        question: None,
        sections: page.sections.clone(),
        sensitivity: page.sensitivity,
        archived: true,
        refreshed_at: page.refreshed_at,
        reason: "the owner archived it from /page".to_string(),
    });
    tb.store.apply(set, tb.clock.now()).await.unwrap();
    let archived = page_on(&tb, &scope).await.unwrap();
    assert_eq!(
        archived.archived_by,
        Some(ArchiveBy::Owner),
        "the store keeps who archived it"
    );

    // A new open item enters the scope: the dream would un-archive its own page —
    // but this one is the user's, and stays.
    tb.clock.advance(SignedDuration::from_hours(21));
    seed_waiting(&tb, "Camera upgrade", "money").await;
    let report = run_pages(&tb, &Budget::new(20)).await;
    assert_eq!(report.unarchived, 0, "the owner's archive stays");
    let still = page_on(&tb, &scope).await.unwrap();
    assert!(still.archived, "the page stays archived");
    assert_eq!(still.archived_by, Some(ArchiveBy::Owner));
}

/// A page built from a Sensitive item is Sensitive.
#[tokio::test]
async fn a_sensitive_item_makes_a_sensitive_page() {
    let tb = Testbed::new();
    tb.clock.set(ts(dream::INSIDE_WINDOW));
    let mira = seed_person(&tb, "Mira").await;
    seed_about(&tb, mira, "Mira likes black coffee").await;
    seed_about(&tb, mira, "Mira's birthday is in March").await;
    let mut secret = ItemDraft::new(ItemKind::Note, "Mira's health note");
    secret.person = Some(ItemRef::Existing(mira));
    secret.sensitivity = Sensitivity::Sensitive;
    tb.seed_draft(secret).await;
    tb.models.answer_json(
        Role::Tidy,
        json!({"sections": [{"name": "Notes", "blocks": [{"text": "a note", "based_on": [1]}]}]}),
    );

    let report = run_pages(&tb, &Budget::new(20)).await;

    assert_eq!(report.persons_created, 1);
    let scope = PageScope::Person { item: mira };
    let page = page_on(&tb, &scope).await.unwrap();
    assert_eq!(
        page.sensitivity,
        Sensitivity::Sensitive,
        "the page is as strict as its material"
    );
}

/// Stored data surfaces the pages. The
/// Secret Santa moment (golden seeds 11) — notes about what she likes — gives its
/// person a built-in page without a proposal; the telescope/sensors/Pi moment
/// (golden seeds 2 and 15) — intentions waiting on money — proposes the money page
/// for the user to decide.
#[tokio::test]
async fn stored_moments_surface_their_pages() {
    let tb = Testbed::new();
    tb.clock.set(ts(dream::INSIDE_WINDOW));

    // The Secret Santa moment: a person with notes about what she likes.
    let ana = seed_person(&tb, "Ana").await;
    seed_about(&tb, ana, "Ana likes ceramic mugs").await;
    seed_about(&tb, ana, "Ana once noted a notebook she thought was lovely").await;
    seed_about(
        &tb,
        ana,
        "Gift ideas under 25 euros for Ana: a candle, a notebook",
    )
    .await;

    // The telescope/sensors/Pi moment: intentions waiting on money — a cluster of
    // four sharing the value, so the money page is proposed.
    let telescope = seed_waiting(&tb, "Buy a telescope", "money").await;
    seed_waiting(&tb, "Roseberry Pi sensor kit", "money").await;
    seed_waiting(&tb, "Pi 5 board", "money").await;
    seed_waiting(&tb, "Camera upgrade", "money").await;

    // One call phrases the money candidate (the signals phase), then the person
    // page's first build fills her sections (the refresh phase).
    tb.models.answer_json(
        Role::Tidy,
        json!({"questions": [{"number": 1, "question": "What is waiting on money, and what does each cost?"}]}),
    );
    tb.models.answer_json(
        Role::Tidy,
        json!({"sections": [{"name": "Likes", "blocks": [{"text": "likes ceramic mugs", "based_on": [1]}]}]}),
    );

    let report = run_pages(&tb, &Budget::new(20)).await;

    // The person page: built in, no proposal, built the same night.
    assert_eq!(report.persons_created, 1, "Ana's page is created");
    let page = page_on(&tb, &PageScope::Person { item: ana })
        .await
        .expect("Ana's page");
    assert_eq!(page.built_in, Some(BuiltIn::Person));
    assert_eq!(page.question, "Who is Ana to me?");
    // The money page: proposed, not created — the user decides.
    assert!(report.proposed, "the money page is proposed");
    let proposals = page_proposals(&tb).await;
    assert_eq!(proposals.len(), 1, "one page proposal");
    assert!(
        proposals[0]
            .summary
            .contains("What is waiting on money, and what does each cost?"),
        "the summary names the question: {}",
        proposals[0].summary
    );
    assert!(
        page_on(
            &tb,
            &PageScope::WaitingOn {
                value: "money".to_string()
            }
        )
        .await
        .is_none(),
        "the money page waits for the owner"
    );

    // The user accepts; the next night builds the money page from its scope — the
    // telescope case from the golden seeds appears on it, cited by its real id.
    decide(&tb.deps(), proposals[0].id, ProposalDecision::Accept)
        .await
        .unwrap();
    tb.models.answer_json(
        Role::Tidy,
        json!({"sections": [{"name": "Waiting", "blocks": [{"text": "the telescope, the sensors, the Pi and a camera all wait on money", "based_on": [1, 2, 3, 4]}]}]}),
    );
    let report2 = run_pages(&tb, &Budget::new(20)).await;
    assert_eq!(report2.refreshed, 1, "the money page is built");
    let money = page_on(
        &tb,
        &PageScope::WaitingOn {
            value: "money".to_string(),
        },
    )
    .await
    .expect("the money page");
    assert!(
        money.cited_items().contains(&telescope),
        "the telescope case appears, cited: {:?}",
        money.cited_items()
    );
}

/// A delta that appends past the section's cap is an invalid
/// reply — repaired once, then given up on that page only. The module completes and the
/// page keeps its content; the caps are never a store failure that holds the night.
#[tokio::test]
async fn a_refresh_past_the_page_caps_is_given_up_on_the_page_only() {
    let tb = Testbed::new();
    tb.clock.set(ts(dream::INSIDE_WINDOW));
    // Night one: the person page is created and built with a full section — 20 blocks,
    // the per-section cap.
    let mira = seed_person(&tb, "Mira").await;
    seed_about(&tb, mira, "Mira likes black coffee").await;
    seed_about(&tb, mira, "Mira's birthday is in March").await;
    seed_about(&tb, mira, "Mira gave me a book").await;
    let blocks: Vec<serde_json::Value> = (0..20)
        .map(|i| json!({"text": format!("a fact {i}"), "based_on": [1]}))
        .collect();
    tb.models.answer_json(
        Role::Tidy,
        json!({"sections": [{"name": "Likes", "blocks": blocks}]}),
    );
    let report = run_pages(&tb, &Budget::new(20)).await;
    assert_eq!(report.persons_created, 1);
    assert_eq!(report.refreshed, 1, "the page is built");

    // Night two: a new item in the scope, and a delta that appends past the cap —
    // twice, so the page is given up on.
    tb.clock.advance(SignedDuration::from_hours(21));
    seed_about(&tb, mira, "Mira moved to Lisbon").await;
    let over_cap = || json!({"ops": [{"op": "append", "section": "Likes", "text": "one block too many", "based_on": [1]}]});
    tb.models.answer_json(Role::Tidy, over_cap());
    tb.models.answer_json(Role::Tidy, over_cap());
    let report = run_pages(&tb, &Budget::new(20)).await;

    assert_eq!(report.gave_up, 1, "the page waits for the next night");
    assert_eq!(report.refreshed, 0, "the over-cap delta never lands");
    assert_eq!(report.failed, 0, "an invalid reply is not a failure");
    let page = page_on(&tb, &PageScope::Person { item: mira })
        .await
        .unwrap();
    assert_eq!(
        page.sections[0].blocks.len(),
        20,
        "the page keeps its content"
    );
}

/// One page's failure never stops the other pages — the failed
/// page is logged and counted, and the next page still refreshes the same night.
#[tokio::test]
async fn one_pages_failure_does_not_stop_the_night() {
    let tb = Testbed::new();
    tb.clock.set(ts(dream::INSIDE_WINDOW));
    // Two people, each with a page to build on the first night.
    let mira = seed_person(&tb, "Mira").await;
    seed_about(&tb, mira, "Mira likes black coffee").await;
    seed_about(&tb, mira, "Mira's birthday is in March").await;
    seed_about(&tb, mira, "Mira gave me a book").await;
    let ivan = seed_person(&tb, "Ivan").await;
    seed_about(&tb, ivan, "Ivan fixes bikes").await;
    seed_about(&tb, ivan, "Ivan has a dog").await;
    seed_about(&tb, ivan, "Ivan lives near the park").await;
    // The first build call fails outright; the next one gets a valid build.
    tb.models.fail(
        Role::Tidy,
        ModelError::Unavailable {
            tried: vec!["the scripted outage".to_string()],
            retry_at: None,
            backed_off: true,
        },
    );
    tb.models.answer_json(
        Role::Tidy,
        json!({"sections": [{"name": "About", "blocks": [{"text": "fixes bikes", "based_on": [1]}]}]}),
    );

    let report = run_pages(&tb, &Budget::new(20)).await;

    assert_eq!(report.persons_created, 2);
    assert_eq!(report.failed, 1, "the failed page is counted");
    assert_eq!(report.refreshed, 1, "the other page still refreshed");
    let built = [
        page_on(&tb, &PageScope::Person { item: mira })
            .await
            .unwrap(),
        page_on(&tb, &PageScope::Person { item: ivan })
            .await
            .unwrap(),
    ];
    assert_eq!(
        built
            .iter()
            .filter(|page| !page.sections.is_empty())
            .count(),
        1,
        "exactly one page has its build"
    );
}

/// A models fake that lands a retraction while a page refresh is in flight: on
/// its first call it removes the item the page's block cites — the
/// retraction retracts the block and bumps the page's version — and then answers with
/// the queued reply, so the stale write would land if the refresh did not re-read.
struct RetractingModels {
    inner: Arc<ScriptedModels>,
    store: Arc<MemoryStore>,
    clock: Arc<FakeClock>,
    victim: ItemId,
    landed: AtomicBool,
}

#[async_trait]
impl Models for RetractingModels {
    async fn complete(&self, request: ModelRequest) -> Result<ModelResponse, ModelError> {
        if !self.landed.swap(true, Ordering::SeqCst) {
            let mut set = ChangeSet::new(RunKind::User, None);
            set.ops.push(ChangeOp::Remove {
                id: self.victim,
                reason: "the race test lands it mid-refresh".to_string(),
            });
            self.store.apply(set, self.clock.now()).await.unwrap();
        }
        self.inner.complete(request).await
    }
    async fn status(&self) -> Vec<ProviderStatus> {
        self.inner.status().await
    }
}

/// A retraction landing between the read and the write is not
/// undone — the page moved under the model call, so the refresh skips it tonight and
/// the retraction survives; the stale delta never lands either.
#[tokio::test]
async fn a_retraction_landing_mid_refresh_is_not_undone() {
    let tb = Testbed::new();
    tb.clock.set(ts(dream::INSIDE_WINDOW));
    // A person page with a block citing the item about to die.
    let mira = seed_person(&tb, "Mira").await;
    let victim = seed_about(&tb, mira, "Mira likes black coffee").await;
    make_page(
        &tb,
        "Who is Mira to me?",
        PageScope::Person { item: mira },
        vec![PageSection {
            name: "Likes".to_string(),
            blocks: vec![PageBlock::new("likes black coffee", vec![victim])],
        }],
    )
    .await;
    // A new item in the scope: the page is a refresh candidate — a delta, it having
    // been refreshed once by the fill above.
    tb.clock.advance(SignedDuration::from_hours(21));
    seed_about(&tb, mira, "Mira lives in Lisbon").await;

    // The delta reply appends a block — but mid-call, the victim dies: the retraction
    // retracts the citing block and bumps the page's version.
    tb.models.answer_json(
        Role::Tidy,
        json!({"ops": [{"op": "append", "section": "Notes", "text": "lives in Lisbon", "based_on": [1]}]}),
    );
    let mut deps = tb.deps();
    deps.models = Arc::new(RetractingModels {
        inner: tb.models.clone(),
        store: tb.store.clone(),
        clock: tb.clock.clone(),
        victim,
        landed: AtomicBool::new(false),
    });

    let report = Pages::new(deps)
        .run(&Budget::new(20), dream::far_future())
        .await
        .unwrap();

    assert_eq!(report.skipped, 1, "the page moved under the call");
    assert_eq!(report.refreshed, 0, "the stale write never lands");
    let page = page_on(&tb, &PageScope::Person { item: mira })
        .await
        .unwrap();
    assert!(
        !page
            .sections
            .iter()
            .any(|s| s.blocks.iter().any(|b| b.text.contains("black coffee"))),
        "the retraction survives: {:?}",
        page.sections
    );
    assert!(
        !page
            .sections
            .iter()
            .any(|s| s.blocks.iter().any(|b| b.text.contains("Lisbon"))),
        "the stale delta never lands either: {:?}",
        page.sections
    );
}

/// A valid reply with no ops means the page is current — the
/// refresh time moves (the same change does not re-trigger), the night counts it as
/// unchanged, not given up on, and the next night makes no call for the page.
#[tokio::test]
async fn a_no_ops_reply_moves_the_refresh_time_and_goes_quiet() {
    let tb = Testbed::new();
    tb.clock.set(ts(dream::INSIDE_WINDOW));
    // Night one: the person page is created and built.
    let mira = seed_person(&tb, "Mira").await;
    seed_about(&tb, mira, "Mira likes black coffee").await;
    seed_about(&tb, mira, "Mira's birthday is in March").await;
    seed_about(&tb, mira, "Mira gave me a book").await;
    tb.models.answer_json(
        Role::Tidy,
        json!({"sections": [{"name": "Likes", "blocks": [{"text": "likes black coffee", "based_on": [1]}]}]}),
    );
    let report = run_pages(&tb, &Budget::new(20)).await;
    assert_eq!(report.refreshed, 1, "the page is built");

    // Night two: a new item enters the scope, and the delta reply says "nothing to
    // change" — a valid reply with no ops.
    tb.clock.advance(SignedDuration::from_hours(21));
    seed_about(&tb, mira, "Mira moved to Lisbon").await;
    // The clock moves on before the night runs, as it does in production: the item
    // predates the refresh, so the refresh time that moves past it goes quiet.
    tb.clock.advance(SignedDuration::from_mins(1));
    let now = tb.clock.now();
    tb.models.answer_json(Role::Tidy, json!({"ops": []}));
    let report = run_pages(&tb, &Budget::new(20)).await;
    assert_eq!(report.unchanged, 1, "counted as unchanged");
    assert_eq!(report.gave_up, 0, "not a give-up");
    let page = page_on(&tb, &PageScope::Person { item: mira })
        .await
        .unwrap();
    assert_eq!(page.refreshed_at, Some(now), "the refresh time moved");

    // Night three (21 h later): nothing changed since — no call for the page.
    tb.clock.advance(SignedDuration::from_hours(21));
    let calls_before = tb.models.requests().len();
    let report = run_pages(&tb, &Budget::new(20)).await;
    assert_eq!(
        tb.models.requests().len(),
        calls_before,
        "no call for a current page"
    );
    assert_eq!(report.refreshed, 0);
    assert_eq!(report.unchanged, 0);
}

/// A candidate the model declines (phrases nothing from it) is
/// remembered by scope key and the next candidate is tried the same night; the declined
/// scope comes back only when its evidence has grown — at least twice the item count it
/// had at the decline.
#[tokio::test]
async fn a_declined_candidate_lets_the_next_one_through() {
    let tb = Testbed::new();
    tb.clock.set(ts(dream::INSIDE_WINDOW));
    // The money cluster: five items — the top candidate (most items first).
    for title in [
        "Buy a telescope",
        "Camera upgrade",
        "New laptop",
        "Bike tires",
        "Winter coat",
    ] {
        seed_waiting(&tb, title, "money").await;
    }
    // The topic cluster: four items — the next candidate.
    let topic = Topic::parse("flat-move").unwrap();
    for title in [
        "Pack the books",
        "Find a mover",
        "Update the address",
        "Cancel the line",
    ] {
        let mut draft = ItemDraft::new(ItemKind::Task, title);
        draft.topics = vec![topic.clone()];
        tb.seed_draft(draft).await;
    }
    // Night one: the model declines the top candidate (an empty question list is a fine
    // answer) and phrases the next one — the topic cluster.
    tb.models.answer_json(Role::Tidy, json!({"questions": []}));
    tb.models.answer_json(
        Role::Tidy,
        json!({"questions": [{"number": 1, "question": "What is going on with the flat move?"}]}),
    );
    let report = run_pages(&tb, &Budget::new(20)).await;
    assert!(report.proposed, "the next candidate went out");
    let proposals = page_proposals(&tb).await;
    assert_eq!(proposals.len(), 1, "one card");
    let scope = match &proposals[0].change.ops[0] {
        ChangeOp::CreatePage { scope, .. } => scope.clone(),
        other => panic!("not a page create: {other:?}"),
    };
    assert_eq!(
        scope,
        PageScope::Topic {
            topic: topic.clone()
        },
        "the card is the topic's, not the declined money scope's"
    );
    // The declined scope is remembered by scope key, with its evidence at the decline.
    let mark = tb
        .store
        .kv_get("pages:declined:waiting:money")
        .await
        .unwrap();
    assert_eq!(mark, Some(json!({"items": 5})), "the decline is remembered");

    // Night two: the declined scope has not grown and the topic's card is undecided —
    // no candidate, no call.
    tb.clock.advance(SignedDuration::from_hours(21));
    let calls_before = tb.models.requests().len();
    let report = run_pages(&tb, &Budget::new(20)).await;
    assert_eq!(
        tb.models.requests().len(),
        calls_before,
        "no call for a declined scope"
    );
    assert!(!report.proposed);

    // The evidence doubles: five more money items. The declined scope comes back.
    for title in [
        "Ski pass",
        "Gym membership",
        "New boots",
        "Train card",
        "Storage unit",
    ] {
        seed_waiting(&tb, title, "money").await;
    }
    tb.clock.advance(SignedDuration::from_hours(21));
    tb.models.answer_json(
        Role::Tidy,
        json!({"questions": [{"number": 1, "question": "What waits on money, and what does each cost?"}]}),
    );
    let report = run_pages(&tb, &Budget::new(20)).await;
    assert!(
        report.proposed,
        "the declined scope came back when its evidence doubled"
    );
    assert_eq!(
        page_proposals(&tb).await.len(),
        2,
        "the topic card and the money card"
    );
}

/// The scope list is capped to the newest 200 items and the
/// prompt says the list is cut — a topic with 250 open items refreshes over the newest
/// 200, and the model knows there is more it does not see.
#[tokio::test]
async fn the_scope_list_is_cut_and_the_prompt_says_so() {
    let tb = Testbed::new();
    let topic = Topic::parse("home").unwrap();
    // The page first (empty, never refreshed): a full rebuild over its scope.
    let scope = PageScope::Topic {
        topic: topic.clone(),
    };
    make_page(&tb, "What is the home topic about?", scope, Vec::new()).await;
    // 250 open items on the topic, a minute apart: the newest are seeds 50..249.
    for i in 0..250 {
        tb.clock.advance(SignedDuration::from_mins(1));
        let mut draft = ItemDraft::new(ItemKind::Note, format!("scope item {i:03}"));
        draft.topics = vec![topic.clone()];
        tb.seed_draft(draft).await;
    }
    // One build reply, citing the first shown item.
    tb.models.answer_json(
        Role::Tidy,
        json!({"sections": [{"name": "Notes", "blocks": [{"text": "a note", "based_on": [1]}]}]}),
    );

    let report = run_pages(&tb, &Budget::new(20)).await;
    assert_eq!(report.refreshed, 1, "the page refreshed over its scope");

    let requests = tb.models.requests_for(Role::Tidy);
    assert_eq!(requests.len(), 1, "one build call");
    let user = &requests[0].user;
    assert!(
        user.contains("(the list is cut to the newest 200 items"),
        "the prompt says the list is cut: {}",
        user
    );
    assert!(
        user.contains("scope item 249"),
        "the newest item is shown: {}",
        user
    );
    assert!(
        !user.contains("scope item 000"),
        "the oldest items are cut: {}",
        user
    );
    assert!(
        !user.contains("scope item 049"),
        "only the newest 200 are shown: {}",
        user
    );
}

/// The weekly cycle — a page whose last refresh is over a week
/// old gets the full rebuild (the model chooses the sections from scratch), not a delta.
/// The scripted reply is a build's: had the delta path run, it would not parse and the
/// page would wait, so a refresh proves the rebuild ran.
#[tokio::test]
async fn a_week_old_page_is_rebuilt_from_scratch() {
    let tb = Testbed::new();
    let mira = seed_person(&tb, "Mira").await;
    let fact = seed_about(&tb, mira, "Mira likes black coffee").await;
    let page_id = make_page(
        &tb,
        "Who is Mira to me?",
        PageScope::Person { item: mira },
        vec![PageSection {
            name: "Likes".to_string(),
            blocks: vec![PageBlock::new("likes black coffee", vec![fact])],
        }],
    )
    .await;
    // The last refresh eight days ago: over the week, so the rebuild path runs.
    let page = tb.store.page(page_id).await.unwrap().unwrap();
    let mut back = ChangeSet::new(RunKind::Page, None);
    back.ops.push(ChangeOp::UpdatePage {
        id: page.id,
        question: None,
        sections: page.sections.clone(),
        sensitivity: page.sensitivity,
        archived: false,
        refreshed_at: Some(tb.clock.now() - SignedDuration::from_hours(24 * 8)),
        reason: "test fixture".to_string(),
    });
    tb.store.apply(back, tb.clock.now()).await.unwrap();
    // A change in the scope: the fact's title moves.
    let mut upd = ChangeSet::new(RunKind::User, None);
    upd.ops.push(ChangeOp::Update {
        id: fact,
        patch: ItemPatch {
            title: Some("Mira likes black coffee, hot".to_string()),
            ..ItemPatch::default()
        },
        reason: "test fixture".to_string(),
    });
    tb.store.apply(upd, tb.clock.now()).await.unwrap();
    // The rebuild reply: sections from scratch, citing the first shown item.
    tb.models.answer_json(
        Role::Tidy,
        json!({"sections": [{"name": "Notes", "blocks": [{"text": "rebuilt", "based_on": [1]}]}]}),
    );

    let report = run_pages(&tb, &Budget::new(20)).await;
    assert_eq!(report.refreshed, 1, "the week-old page refreshed");
    let page = tb.store.page(page_id).await.unwrap().unwrap();
    assert_eq!(
        page.sections[0].name, "Notes",
        "the model chose the sections from scratch: {:?}",
        page.sections
    );
    assert_eq!(page.sections[0].blocks[0].text, "rebuilt");
}

/// A burst folds into one refresh — a page refreshed within
/// MIN_INTERVAL (20h) is not refreshed again, even with a change in its scope. No reply
/// is scripted: a call would fail the night, so the empty queue proves the fold.
#[tokio::test]
async fn a_burst_within_the_interval_folds_into_one_refresh() {
    let tb = Testbed::new();
    let mira = seed_person(&tb, "Mira").await;
    let fact = seed_about(&tb, mira, "Mira likes black coffee").await;
    // make_page refreshes at the clock: the change below lands right after it.
    make_page(
        &tb,
        "Who is Mira to me?",
        PageScope::Person { item: mira },
        vec![PageSection {
            name: "Likes".to_string(),
            blocks: vec![PageBlock::new("likes black coffee", vec![fact])],
        }],
    )
    .await;
    let mut upd = ChangeSet::new(RunKind::User, None);
    upd.ops.push(ChangeOp::Update {
        id: fact,
        patch: ItemPatch {
            title: Some("Mira likes black coffee, hot".to_string()),
            ..ItemPatch::default()
        },
        reason: "test fixture".to_string(),
    });
    tb.store.apply(upd, tb.clock.now()).await.unwrap();

    let report = run_pages(&tb, &Budget::new(20)).await;
    assert_eq!(
        report.refreshed, 0,
        "the burst folded: no second refresh within 20h"
    );
    assert!(
        tb.models.requests_for(Role::Tidy).is_empty(),
        "no call at all: {:?}",
        tb.models.requests()
    );
}

/// The engine-level retraction — undoing the run that made an
/// item takes the page's block citing only that item with it (no model call), while a
/// block citing a live item beside stays.
#[tokio::test]
async fn undoing_the_items_run_takes_its_block_with_it() {
    let tb = Testbed::new();
    let mira = seed_person(&tb, "Mira").await;
    // The two facts, each its own run (so the first can be undone).
    let mut coffee = ItemDraft::new(ItemKind::Note, "Mira likes black coffee");
    coffee.person = Some(ItemRef::Existing(mira));
    let filed = ChangeSet {
        run: RunKind::Filing,
        capture: None,
        ops: vec![ChangeOp::Create {
            draft: coffee,
            reason: "test fixture".to_string(),
        }],
        role: None,
        model: None,
    };
    let run = tb.store.apply(filed, tb.clock.now()).await.unwrap();
    let coffee_item = run.created(0).expect("the fact");
    let tea = seed_about(&tb, mira, "Mira likes green tea").await;
    let page_id = make_page(
        &tb,
        "Who is Mira to me?",
        PageScope::Person { item: mira },
        vec![PageSection {
            name: "Likes".to_string(),
            blocks: vec![
                PageBlock::new("likes black coffee", vec![coffee_item]),
                PageBlock::new("likes green tea", vec![tea]),
            ],
        }],
    )
    .await;

    // Undo the fact's run: the item is gone, and the block citing only it goes with it.
    tb.store
        .undo(UndoTarget::Run(run.run), tb.clock.now())
        .await
        .unwrap();

    let page = tb.store.page(page_id).await.unwrap().unwrap();
    assert_eq!(
        page.sections.len(),
        1,
        "the section stays with its live block: {:?}",
        page.sections
    );
    let texts: Vec<&str> = page.sections[0]
        .blocks
        .iter()
        .map(|block| block.text.as_str())
        .collect();
    assert_eq!(
        texts,
        vec!["likes green tea"],
        "the dead item's block went with it"
    );
}

/// The person page lists the Things linked to the person — the build
/// prompt shows the Thing with its specs, like every other item of the scope.
#[tokio::test]
async fn a_person_page_lists_the_linked_thing() {
    let tb = Testbed::new();
    tb.clock.set(ts(dream::INSIDE_WINDOW));
    let mira = seed_person(&tb, "Mira").await;
    seed_about(&tb, mira, "Mira likes black coffee").await;
    seed_about(&tb, mira, "Mira's birthday is in March").await;
    // The Thing about Mira: the third item, and the page's new material.
    let mut gift = ItemDraft::new(ItemKind::Thing, "Mira's gift: the RTX 4070");
    gift.body = "10 GB, bought in December".to_string();
    gift.person = Some(ItemRef::Existing(mira));
    tb.seed_draft(gift).await;
    tb.models.answer_json(
        Role::Tidy,
        json!({"sections": [{"name": "Things", "blocks": [{"text": "Mira gave an RTX 4070", "based_on": [1]}]}]}),
    );

    let report = run_pages(&tb, &Budget::new(20)).await;

    assert_eq!(report.persons_created, 1, "Mira's page is created");
    let requests = tb.models.requests_for(Role::Tidy);
    let prompt = &requests[0].user;
    assert!(
        prompt.contains("Mira's gift: the RTX 4070"),
        "the Thing is in the page context: {prompt}"
    );
    assert!(
        prompt.contains("10 GB, bought in December"),
        "its specs are shown: {prompt}"
    );
}

/// The me page lists the Things linked to the user.
#[tokio::test]
async fn the_me_page_lists_the_linked_thing() {
    let tb = Testbed::new();
    tb.clock.set(ts(dream::INSIDE_WINDOW));
    let owner = seed_person(&tb, "Me").await;
    tb.store
        .kv_set(ME_OWNER_KEY, &json!({ "item": owner.to_string() }))
        .await
        .unwrap();
    let mut thing = ItemDraft::new(ItemKind::Thing, "The main PC");
    thing.body = "RTX 4070 12 GB".to_string();
    thing.person = Some(ItemRef::Existing(owner));
    tb.seed_draft(thing).await;
    tb.models.answer_json(
        Role::Tidy,
        json!({"sections": [{"name": "Things", "blocks": [{"text": "owns the main PC", "based_on": [1]}]}]}),
    );

    let report = run_pages(&tb, &Budget::new(20)).await;

    assert!(report.me_page_created, "the me page is created");
    let requests = tb.models.requests_for(Role::Tidy);
    let prompt = &requests[0].user;
    assert!(
        prompt.contains("The main PC"),
        "the Thing is in the me page context: {prompt}"
    );
    assert!(
        prompt.contains("RTX 4070 12 GB"),
        "its specs are shown: {prompt}"
    );
}

/// With the live rule: a sold Thing is not the user's any more, so it
/// stays out of the page context while the live one rides in.
#[tokio::test]
async fn a_sold_thing_stays_out_of_the_page_context() {
    let tb = Testbed::new();
    tb.clock.set(ts(dream::INSIDE_WINDOW));
    let mira = seed_person(&tb, "Mira").await;
    seed_about(&tb, mira, "Mira likes black coffee").await;
    seed_about(&tb, mira, "Mira's birthday is in March").await;
    let mut live = ItemDraft::new(ItemKind::Thing, "Mira's keyboard");
    live.person = Some(ItemRef::Existing(mira));
    tb.seed_draft(live).await;
    let mut sold = ItemDraft::new(ItemKind::Thing, "The old laptop");
    sold.person = Some(ItemRef::Existing(mira));
    let sold_id = tb.seed_draft(sold).await;
    tb.set_status(sold_id, ItemStatus::Sold).await;
    tb.models.answer_json(
        Role::Tidy,
        json!({"sections": [{"name": "Notes", "blocks": [{"text": "Mira likes coffee", "based_on": [1]}]}]}),
    );

    let report = run_pages(&tb, &Budget::new(20)).await;

    assert_eq!(
        report.persons_created, 1,
        "the page is created over the three live items"
    );
    let requests = tb.models.requests_for(Role::Tidy);
    let prompt = &requests[0].user;
    assert!(
        prompt.contains("Mira's keyboard"),
        "the live Thing is in: {prompt}"
    );
    assert!(
        !prompt.contains("The old laptop"),
        "the sold Thing stays out: {prompt}"
    );
}

/// A question that becomes over the cap after `[n]` is resolved is cut (or dropped)
/// and never fails the night: the module returns Ok.
#[tokio::test]
async fn a_resolved_question_over_the_cap_is_cut_not_an_error() {
    let tb = Testbed::new();
    tb.clock.set(ts(dream::INSIDE_WINDOW));
    let long_title = "A title that is exactly forty chars long"; // 40 chars
    assert_eq!(long_title.chars().count(), 40);
    // Four waiting-on items form a signal candidate; the 40-char title is seeded
    // last so it resolves as [1] (newest first).
    seed_waiting(&tb, "New laptop", "money").await;
    seed_waiting(&tb, "New chair", "money").await;
    seed_waiting(&tb, "New desk", "money").await;
    seed_waiting(&tb, long_title, "money").await;

    // The model phrases a 280-char question containing [1]; resolving [1] to the
    // 40-char title pushes it over the 300-char page-question cap.
    let mut question = "What is going on with [1] and what should be done next".to_string();
    while question.chars().count() < 280 {
        question.push_str(" more");
    }
    let question: String = question.chars().take(280).collect();
    assert!(question.contains("[1]"));
    assert_eq!(question.chars().count(), 280);

    tb.models.answer_json(
        Role::Tidy,
        json!({"questions": [{"number": 1, "question": question}]}),
    );

    let report = run_pages(&tb, &Budget::new(5)).await;
    // The module must not fail the night.
    let _ = report;
    let proposals = page_proposals(&tb).await;
    assert!(!proposals.is_empty(), "a page proposal exists");
    let op = proposals[0].change.ops.first().unwrap();
    let ChangeOp::CreatePage { question, .. } = op else {
        panic!("expected CreatePage");
    };
    assert!(question.chars().count() <= 300, "question must be capped");
    let last = question.chars().last().unwrap();
    assert!(last.is_alphanumeric(), "ends on a word: {question}");
}

/// A scope whose proposal went Stale is not re-proposed the next night, and is
/// re-proposed after 60 days.
#[tokio::test]
async fn a_stale_scope_is_not_reproposed_until_60_days_pass() {
    let tb = Testbed::new();
    tb.clock.set(ts(dream::INSIDE_WINDOW));
    seed_waiting(&tb, "New laptop", "money").await;
    seed_waiting(&tb, "New chair", "money").await;
    seed_waiting(&tb, "New desk", "money").await;
    seed_waiting(&tb, "Bike tires", "money").await;

    // First night: the model proposes a page.
    tb.models.answer_json(
        Role::Tidy,
        json!({"questions": [{"number": 1, "question": "What is waiting on money?"}]}),
    );
    let report = run_pages(&tb, &Budget::new(20)).await;
    assert!(report.proposed, "first night proposes: {report:?}");
    let id = page_proposals(&tb).await[0].id;

    // Make it old and expire it in the nightly step (end-to-end: sweep records the scope).
    tb.clock.advance(SignedDuration::from_hours(24 * 22));
    letopis_engine::proposals::sweep_stale_proposals(&tb.deps())
        .await
        .unwrap();
    let proposal = letopis_core::ports::ProposalRepo::get_proposal(&*tb.store, id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        proposal.state,
        letopis_core::proposal::ProposalState::Stale,
        "nightly step marks it stale"
    );

    // Next night: same scope should NOT be re-proposed (no hand-written marker).
    tb.clock.advance(SignedDuration::from_hours(24));
    tb.models.answer_json(
        Role::Tidy,
        json!({"questions": [{"number": 1, "question": "What is waiting on money?"}]}),
    );
    let report = run_pages(&tb, &Budget::new(20)).await;
    assert!(
        !report.proposed,
        "stale scope is not re-proposed the next night"
    );

    // After 60 days: it can be proposed again.
    tb.clock.advance(SignedDuration::from_hours(24 * 61));
    tb.models.answer_json(
        Role::Tidy,
        json!({"questions": [{"number": 1, "question": "What is waiting on money?"}]}),
    );
    let report = run_pages(&tb, &Budget::new(20)).await;
    assert!(
        report.proposed,
        "stale scope can be proposed again after 60 days"
    );
}

/// Seeds a money cluster (a page candidate) and a Mira person page last refreshed two
/// days ago with one new item since: tonight has a proposal to make and a page to refresh.
async fn money_cluster_and_a_changed_page(tb: &Testbed) -> letopis_core::ids::PageId {
    tb.clock.set(ts(dream::INSIDE_WINDOW));
    let mira = seed_person(tb, "Mira").await;
    let first = seed_about(tb, mira, "Mira likes black coffee").await;
    let page_id = make_page(
        tb,
        "Who is Mira to me?",
        PageScope::Person { item: mira },
        vec![PageSection {
            name: "Likes".to_string(),
            blocks: vec![PageBlock::new("likes black coffee", vec![first])],
        }],
    )
    .await;
    let page = tb.store.page(page_id).await.unwrap().unwrap();
    let mut back = ChangeSet::new(RunKind::Page, None);
    back.ops.push(ChangeOp::UpdatePage {
        id: page.id,
        question: None,
        sections: page.sections.clone(),
        sensitivity: page.sensitivity,
        archived: false,
        refreshed_at: Some(tb.clock.now() - jiff::SignedDuration::from_hours(48)),
        reason: "test fixture".to_string(),
    });
    tb.store.apply(back, tb.clock.now()).await.unwrap();
    seed_about(tb, mira, "Mira started painting").await;
    for title in [
        "Buy a telescope",
        "Camera upgrade",
        "New laptop",
        "Bike tires",
    ] {
        seed_waiting(tb, title, "money").await;
    }
    page_id
}

/// Backpressure: with 6 proposals waiting no page is proposed (no phrasing call),
/// but a changed page still refreshes.
#[tokio::test]
async fn six_waiting_proposals_stop_page_proposals_but_not_the_refresh() {
    let tb = Testbed::new();
    let page_id = money_cluster_and_a_changed_page(&tb).await;
    tb.seed_open_links(6).await;
    // Only the refresh call has a reply queued.
    tb.models.answer_json(
        Role::Tidy,
        json!({"ops": [{"op": "append", "section": "Likes", "text": "started painting", "based_on": [1]}]}),
    );

    let report = run_pages(&tb, &Budget::new(20)).await;

    assert!(!report.proposed, "no page proposal");
    assert!(page_proposals(&tb).await.is_empty());
    assert_eq!(report.refreshed, 1, "the changed page still refreshed");
    assert_eq!(
        tb.models.requests_for(Role::Tidy).len(),
        1,
        "only the refresh call"
    );
    let page = tb.store.page(page_id).await.unwrap().unwrap();
    assert_eq!(page.sections[0].blocks.len(), 2);
}

/// With 5 proposals waiting both the page proposal and the refresh run.
#[tokio::test]
async fn five_waiting_proposals_let_both_page_phases_run() {
    let tb = Testbed::new();
    money_cluster_and_a_changed_page(&tb).await;
    tb.seed_open_links(5).await;
    tb.models.answer_json(
        Role::Tidy,
        json!({"questions": [{"number": 1, "question": "What is waiting on money, and what does each cost?"}]}),
    );
    tb.models.answer_json(
        Role::Tidy,
        json!({"ops": [{"op": "append", "section": "Likes", "text": "started painting", "based_on": [1]}]}),
    );

    let report = run_pages(&tb, &Budget::new(20)).await;

    assert!(report.proposed, "the page is proposed");
    assert_eq!(report.refreshed, 1, "the page refreshed");
}

/// Seeds a Project item, then `n` tasks in it of which the first `with_topic` also carry
/// `topic`; returns the project id.
async fn seed_project_with_topic(tb: &Testbed, n: usize, with_topic: usize, topic: &str) -> ItemId {
    let project = tb.seed(ItemKind::Project, "The car").await;
    for i in 0..n {
        let mut draft = ItemDraft::new(ItemKind::Task, format!("Car task {i}"));
        draft.project = Some(ItemRef::Existing(project));
        if i < with_topic {
            draft.topics = vec![Topic::parse(topic).unwrap()];
        }
        tb.seed_draft(draft).await;
    }
    project
}

/// Seeds `n` loose tasks with `topic`.
async fn seed_topic_tasks(tb: &Testbed, n: usize, topic: &str) {
    for i in 0..n {
        let mut draft = ItemDraft::new(ItemKind::Task, format!("Loose {topic} task {i}"));
        draft.topics = vec![Topic::parse(topic).unwrap()];
        tb.seed_draft(draft).await;
    }
}

/// Tonight's candidate scopes, best first.
async fn candidate_scopes(tb: &Testbed) -> Vec<PageScope> {
    letopis_engine::dream::pages::tonight_candidates(&tb.deps(), tb.clock.now())
        .await
        .unwrap()
        .into_iter()
        .map(|candidate| candidate.scope)
        .collect()
}

/// The live car case: a project page holds ten car items; the topic `car` would cover
/// the same ten but one — a second page for the same subject, so it is dropped.
#[tokio::test]
async fn a_candidate_over_the_items_of_a_held_page_is_dropped() {
    let tb = Testbed::new();
    tb.clock.set(ts(dream::INSIDE_WINDOW));
    // Ten items in the project, nine of them with the topic; one more loose with the topic.
    let project = seed_project_with_topic(&tb, 10, 9, "car").await;
    seed_topic_tasks(&tb, 1, "car").await;
    make_page(
        &tb,
        "What's going on with the car?",
        PageScope::Project { item: project },
        Vec::new(),
    )
    .await;

    assert!(
        candidate_scopes(&tb).await.is_empty(),
        "the topic would duplicate the project page"
    );
    let dropped = letopis_engine::dream::pages::dropped_candidates(&tb.deps(), tb.clock.now())
        .await
        .unwrap();
    assert!(
        dropped.iter().any(|d| matches!(
            (&d.candidate.scope, &d.reason),
            (PageScope::Topic { .. }, DropReason::Overlaps(what)) if what.contains("What's going on with the car?")
        )),
        "the topic is dropped for overlapping the page: {dropped:?}"
    );
}

/// A candidate that shares only a few of its items with a page is its own subject.
#[tokio::test]
async fn a_candidate_sharing_few_items_with_a_page_is_kept() {
    let tb = Testbed::new();
    tb.clock.set(ts(dream::INSIDE_WINDOW));
    // The project holds three items with the topic; seven more with it are loose.
    let project = seed_project_with_topic(&tb, 3, 3, "car").await;
    seed_topic_tasks(&tb, 7, "car").await;
    make_page(
        &tb,
        "What's going on with the car?",
        PageScope::Project { item: project },
        Vec::new(),
    )
    .await;

    assert_eq!(
        candidate_scopes(&tb).await,
        vec![PageScope::Topic {
            topic: Topic::parse("car").unwrap()
        }],
        "3 of 10 shared is a different subject"
    );
}

/// An undecided proposal's evidence blocks a second candidate over the same items.
#[tokio::test]
async fn an_undecided_proposals_evidence_blocks_an_overlapping_candidate() {
    let tb = Testbed::new();
    tb.clock.set(ts(dream::INSIDE_WINDOW));
    // Four items that are both waiting on money and on one topic: two scopes, one subject.
    for title in ["Telescope", "Camera", "Laptop", "Bike tires"] {
        let mut draft = ItemDraft::new(ItemKind::Intention, title);
        draft.waiting_on = Some("money".to_string());
        draft.topics = vec![Topic::parse("wishlist").unwrap()];
        tb.seed_draft(draft).await;
    }
    assert_eq!(candidate_scopes(&tb).await.len(), 2, "both scopes qualify");
    tb.models.answer_json(
        Role::Tidy,
        json!({"questions": [{"number": 1, "question": "What do I want to buy?"}]}),
    );
    let report = run_pages(&tb, &Budget::new(20)).await;
    assert!(report.proposed, "one of the two goes out");

    // The other scope names the same items: it is dropped, not offered as a second card.
    assert!(
        candidate_scopes(&tb).await.is_empty(),
        "the second scope duplicates the waiting card"
    );
}

/// Seeds `n` intentions waiting on money that also carry the topic `wishlist` (two
/// scopes over the same items).
async fn seed_wishes(tb: &Testbed, n: usize, tag: &str) {
    for i in 0..n {
        let mut draft = ItemDraft::new(ItemKind::Intention, format!("{tag} wish {i}"));
        draft.waiting_on = Some("money".to_string());
        draft.topics = vec![Topic::parse("wishlist").unwrap()];
        tb.seed_draft(draft).await;
    }
}

/// An accepted page the user then undid counts as a no: its scope and an overlapping one
/// stay out, the decline mark is written with the evidence count, and the scope returns
/// only after its items have doubled.
#[tokio::test]
async fn an_undone_page_counts_as_a_no_until_its_items_double() {
    let tb = Testbed::new();
    tb.clock.set(ts(dream::INSIDE_WINDOW));
    seed_wishes(&tb, 4, "first").await;
    tb.models.answer_json(
        Role::Tidy,
        json!({"questions": [{"number": 1, "question": "What do I want to buy?"}]}),
    );
    assert!(run_pages(&tb, &Budget::new(20)).await.proposed);
    let proposal = page_proposals(&tb).await.remove(0);
    let scope = match &proposal.change.ops[0] {
        ChangeOp::CreatePage { scope, .. } => scope.clone(),
        other => panic!("not a page create: {other:?}"),
    };
    // The user accepts, then undoes the page.
    let reply = decide(&tb.deps(), proposal.id, ProposalDecision::Accept)
        .await
        .unwrap();
    let run = match &reply.buttons[0].action {
        letopis_core::chat::ButtonAction::Undo(UndoTarget::Run(run)) => *run,
        other => panic!("expected an undo button, got {other:?}"),
    };
    tb.store
        .undo(UndoTarget::Run(run), tb.clock.now())
        .await
        .unwrap();
    assert!(
        page_on(&tb, &scope).await.is_none(),
        "the undo took the page"
    );

    // The next night: no candidate, no call — neither the scope nor the overlapping one.
    tb.clock.advance(SignedDuration::from_hours(21));
    let calls_before = tb.models.requests().len();
    let report = run_pages(&tb, &Budget::new(20)).await;
    assert!(!report.proposed);
    assert_eq!(tb.models.requests().len(), calls_before, "no call");
    assert!(candidate_scopes(&tb).await.is_empty());
    let reasons = letopis_engine::dream::pages::dropped_candidates(&tb.deps(), tb.clock.now())
        .await
        .unwrap();
    assert!(
        reasons
            .iter()
            .any(|d| d.candidate.scope == scope && d.reason == DropReason::UndoneBefore),
        "the undone scope says why: {reasons:?}"
    );
    // The decline mark carries the evidence count.
    let mark = tb
        .store
        .kv_get(&format!("pages:declined:{}", scope.scope_key()))
        .await
        .unwrap();
    assert_eq!(mark, Some(json!({"items": 4})), "an undo is remembered");

    // The items double: the scope may come back.
    seed_wishes(&tb, 4, "second").await;
    assert!(
        candidate_scopes(&tb).await.contains(&scope),
        "the undone scope returns once its items doubled"
    );
}

/// An undone page's mark takes the newest count, and only for scopes that are candidates
/// tonight: two accepted and undone proposals for one scope, only the older one sharing
/// an item with a candidate of another scope — no mark on that night (the older count
/// would be wrong), and the newer count once the scope is a candidate itself.
#[tokio::test]
async fn an_undone_mark_takes_the_newest_count_for_candidate_scopes_only() {
    let tb = Testbed::new();
    tb.clock.set(ts(dream::INSIDE_WINDOW));
    // The shared item: topic bike (tonight's candidate) and car (not a candidate yet).
    let mut shared = ItemDraft::new(ItemKind::Intention, "Shared wish");
    shared.topics = vec![Topic::parse("bike").unwrap(), Topic::parse("car").unwrap()];
    let shared = tb.seed_draft(shared).await;
    for i in 0..3 {
        let mut draft = ItemDraft::new(ItemKind::Intention, format!("Bike wish {i}"));
        draft.topics = vec![Topic::parse("bike").unwrap()];
        tb.seed_draft(draft).await;
    }
    // The older proposal for scope car: four items, the shared one among them — it
    // comes back by evidence; the newer one, eight items none shared, does not.
    let mut older_evidence = vec![shared];
    for i in 0..3 {
        older_evidence.push(tb.seed(ItemKind::Note, &format!("Old note {i}")).await);
    }
    accept_page_proposal(
        &tb,
        "Old car page",
        PageScope::Topic {
            topic: Topic::parse("car").unwrap(),
        },
        older_evidence,
    )
    .await;
    let mut newer_evidence = Vec::new();
    for i in 0..8 {
        newer_evidence.push(tb.seed(ItemKind::Note, &format!("New note {i}")).await);
    }
    accept_page_proposal(
        &tb,
        "New car page",
        PageScope::Topic {
            topic: Topic::parse("car").unwrap(),
        },
        newer_evidence,
    )
    .await;

    tb.models.answer_json(
        Role::Tidy,
        json!({"questions": [{"number": 1, "question": "What do I want to ride?"}]}),
    );
    let report = run_pages(&tb, &Budget::new(20)).await;
    assert!(report.proposed, "the bike candidate is proposed");
    let mark_key = format!(
        "pages:declined:{}",
        PageScope::Topic {
            topic: Topic::parse("car").unwrap()
        }
        .scope_key()
    );
    assert_eq!(
        tb.store.kv_get(&mark_key).await.unwrap(),
        None,
        "no mark for a scope that is not a candidate tonight"
    );

    // Later night: car becomes a candidate — four items with the topic.
    tb.clock.advance(SignedDuration::from_hours(21));
    for i in 0..3 {
        let mut draft = ItemDraft::new(ItemKind::Intention, format!("Car wish {i}"));
        draft.topics = vec![Topic::parse("car").unwrap()];
        tb.seed_draft(draft).await;
    }
    let report2 = run_pages(&tb, &Budget::new(20)).await;
    assert!(
        !report2.proposed,
        "bike is undecided and car is held by its mark"
    );
    assert_eq!(
        tb.store.kv_get(&mark_key).await.unwrap(),
        Some(json!({"items": 8})),
        "the mark carries the newer count"
    );
}

/// A page proposal that lapsed (Stale) with ten items: a candidate under another scope key
/// sharing six of them is the same subject; one sharing four is not.
#[tokio::test]
async fn a_lapsed_proposals_items_count_as_taken() {
    for (shared, dropped) in [(6usize, true), (4, false)] {
        let tb = Testbed::new();
        tb.clock.set(ts(dream::INSIDE_WINDOW));
        // Ten items with the topic `old`; the lapsed proposal cites all ten.
        let mut evidence = Vec::new();
        for i in 0..10 {
            let mut draft = ItemDraft::new(ItemKind::Task, format!("Old task {i}"));
            draft.topics = vec![Topic::parse("old").unwrap()];
            // The first `shared` also wait on money: the candidate under another scope key.
            if i < shared {
                draft.waiting_on = Some("money".to_string());
            }
            evidence.push(tb.seed_draft(draft).await);
        }
        // Enough other money-waiters that the candidate has exactly 10 items.
        for i in 0..(10 - shared) {
            let mut draft = ItemDraft::new(ItemKind::Task, format!("New wish {i}"));
            draft.waiting_on = Some("money".to_string());
            tb.seed_draft(draft).await;
        }
        let mut set = ChangeSet::new(RunKind::Page, None);
        set.ops.push(ChangeOp::CreatePage {
            question: "What about the old things?".to_string(),
            scope: PageScope::Topic {
                topic: Topic::parse("old").unwrap(),
            },
            built_in: None,
            sensitivity: Sensitivity::Normal,
            reason: "test fixture".to_string(),
        });
        let added = tb
            .store
            .add_proposal(
                letopis_core::proposal::NewProposal {
                    kind: ProposalKind::Page,
                    summary: "A page for the old things".to_string(),
                    evidence,
                    change: set,
                    sensitivity: Sensitivity::Normal,
                    source_run: None,
                },
                tb.clock.now(),
            )
            .await
            .unwrap();
        tb.store
            .decide_proposal(
                added.id,
                letopis_core::proposal::ProposalState::Stale,
                tb.clock.now(),
            )
            .await
            .unwrap();

        let money = PageScope::WaitingOn {
            value: "money".to_string(),
        };
        let kept = candidate_scopes(&tb).await.contains(&money);
        assert_eq!(kept, !dropped, "{shared} of 10 shared");
        if dropped {
            let reasons =
                letopis_engine::dream::pages::dropped_candidates(&tb.deps(), tb.clock.now())
                    .await
                    .unwrap();
            assert!(
                reasons.iter().any(|d| d.candidate.scope == money
                    && d.reason
                        == DropReason::Overlaps(
                            "the lapsed proposal \"A page for the old things\"".to_string()
                        )),
                "{reasons:?}"
            );
        }
    }
}

/// Seeds `n` notes about `person`, the first `with_topic` also carrying the topic `topic`.
async fn seed_about_with_topic(
    tb: &Testbed,
    person: ItemId,
    n: usize,
    with_topic: usize,
    topic: &str,
) {
    for i in 0..n {
        let mut draft = ItemDraft::new(ItemKind::Note, format!("About note {i}"));
        draft.person = Some(ItemRef::Existing(person));
        if i < with_topic {
            draft.topics = vec![Topic::parse(topic).unwrap()];
        }
        tb.seed_draft(draft).await;
    }
}

/// The me page and a person page are about a person, not a subject: a topic whose six
/// items are all among their eight is its own candidate, not a duplicate.
#[tokio::test]
async fn the_me_and_person_pages_are_not_subjects_to_overlap() {
    for me in [true, false] {
        let tb = Testbed::new();
        tb.clock.set(ts(dream::INSIDE_WINDOW));
        let person = seed_person(&tb, "Mira").await;
        seed_about_with_topic(&tb, person, 8, 6, "trip").await;
        let scope = if me {
            tb.store
                .kv_set(ME_OWNER_KEY, &json!({"item": person.to_string()}))
                .await
                .unwrap();
            PageScope::Me
        } else {
            PageScope::Person { item: person }
        };
        make_page(&tb, "Who is this?", scope, Vec::new()).await;

        assert_eq!(
            candidate_scopes(&tb).await,
            vec![PageScope::Topic {
                topic: Topic::parse("trip").unwrap()
            }],
            "me page: {me}"
        );
    }
}

/// A lapsed proposal blocks its items for 60 days after it lapsed: at 30 days a candidate
/// sharing six of its ten is still dropped, at 61 days it is kept.
#[tokio::test]
async fn a_lapsed_proposal_blocks_its_items_for_60_days() {
    for (days, dropped) in [(30i64, true), (61, false)] {
        let tb = Testbed::new();
        tb.clock.set(ts(dream::INSIDE_WINDOW));
        let lapsed_at = tb.clock.now() - SignedDuration::from_hours(24 * days);
        let mut evidence = Vec::new();
        for i in 0..10 {
            let mut draft = ItemDraft::new(ItemKind::Task, format!("Old task {i}"));
            draft.topics = vec![Topic::parse("old").unwrap()];
            if i < 6 {
                draft.waiting_on = Some("money".to_string());
            }
            evidence.push(tb.seed_draft(draft).await);
        }
        for i in 0..4 {
            let mut draft = ItemDraft::new(ItemKind::Task, format!("New wish {i}"));
            draft.waiting_on = Some("money".to_string());
            tb.seed_draft(draft).await;
        }
        let mut set = ChangeSet::new(RunKind::Page, None);
        set.ops.push(ChangeOp::CreatePage {
            question: "What about the old things?".to_string(),
            scope: PageScope::Topic {
                topic: Topic::parse("old").unwrap(),
            },
            built_in: None,
            sensitivity: Sensitivity::Normal,
            reason: "test fixture".to_string(),
        });
        let added = tb
            .store
            .add_proposal(
                letopis_core::proposal::NewProposal {
                    kind: ProposalKind::Page,
                    summary: "A page for the old things".to_string(),
                    evidence,
                    change: set,
                    sensitivity: Sensitivity::Normal,
                    source_run: None,
                },
                lapsed_at,
            )
            .await
            .unwrap();
        tb.store
            .decide_proposal(
                added.id,
                letopis_core::proposal::ProposalState::Stale,
                lapsed_at,
            )
            .await
            .unwrap();

        let money = PageScope::WaitingOn {
            value: "money".to_string(),
        };
        assert_eq!(
            candidate_scopes(&tb).await.contains(&money),
            !dropped,
            "lapsed {days} days ago"
        );
    }
}

/// The morning line counts in the right number: one page is "1 page", not "1 pages".
#[test]
fn the_report_line_says_page_for_one_and_pages_for_many() {
    let one = BuildReport {
        persons_created: 1,
        refreshed: 1,
        unarchived: 1,
        ..BuildReport::default()
    };
    assert_eq!(
        one.detail().as_deref(),
        Some("1 person page, refreshed 1 page, unarchived 1 page")
    );
    let many = BuildReport {
        persons_created: 2,
        refreshed: 3,
        archived_questions: vec!["a".to_string(), "b".to_string()],
        unarchived: 2,
        ..BuildReport::default()
    };
    assert_eq!(
        many.detail().as_deref(),
        Some("2 person pages, refreshed 3 pages, archived 2 pages, unarchived 2 pages")
    );
}

/// A repeated question asked in a `Sensitive` turn is a `Sensitive` candidate: the phrasing
/// request and the proposal both carry it.
#[tokio::test]
async fn a_repeated_question_from_a_sensitive_turn_is_sensitive() {
    let tb = Testbed::new();
    tb.clock.set(ts(dream::INSIDE_WINDOW));
    for level in [Sensitivity::Normal, Sensitivity::Sensitive] {
        tb.store
            .add_turn(&letopis_core::turn::Turn {
                id: letopis_core::ids::TurnId::new(),
                channel: "dm".to_string(),
                speaker: letopis_core::turn::Speaker::User,
                text: "how is my blood pressure".to_string(),
                capture: None,
                sensitivity: level,
                at: tb.clock.now(),
            })
            .await
            .unwrap();
    }
    tb.models.answer_json(
        Role::Tidy,
        json!({"questions": [{"number": 1, "question": "How is my blood pressure?"}]}),
    );
    let report = run_pages(&tb, &Budget::new(20)).await;
    assert!(report.proposed);
    let requests = tb.models.requests_for(Role::Tidy);
    assert_eq!(requests[0].sensitivity, Sensitivity::Sensitive);
    let proposals = page_proposals(&tb).await;
    assert_eq!(proposals[0].sensitivity, Sensitivity::Sensitive);
}

/// A hooked store that refuses every version-checked page write: the engine's
/// three page writers go through `apply_if_unchanged`, and this is the store saying
/// "the page moved under you".
fn refusing_pages(tb: &Testbed) -> Deps {
    let mut deps = tb.deps();
    deps.store = Arc::new(HookedStore::new(tb.store.clone(), |name| {
        if name == "apply_if_unchanged" {
            Hook::Fail(StoreError::Conflict("page changed just now".into()))
        } else {
            Hook::Pass
        }
    }));
    deps
}

/// A refresh whose write the store refuses counts as skipped, never as refreshed: the
/// page keeps what it had and the night goes on.
#[tokio::test]
async fn a_refresh_the_store_refuses_is_counted_skipped() {
    let tb = Testbed::new();
    tb.clock.set(ts(dream::INSIDE_WINDOW));
    let mira = seed_person(&tb, "Mira").await;
    let first = seed_about(&tb, mira, "Mira likes black coffee").await;
    let page_id = make_page(
        &tb,
        "Who is Mira to me?",
        PageScope::Person { item: mira },
        vec![PageSection {
            name: "Likes".to_string(),
            blocks: vec![PageBlock::new("likes black coffee", vec![first])],
        }],
    )
    .await;
    // Back two days so the delta path runs, and a new item in the scope: the page is a
    // refresh candidate.
    let before = tb.store.page(page_id).await.unwrap().unwrap();
    let mut back = ChangeSet::new(RunKind::Page, None);
    back.ops.push(ChangeOp::UpdatePage {
        id: before.id,
        question: None,
        sections: before.sections.clone(),
        sensitivity: before.sensitivity,
        archived: false,
        refreshed_at: Some(tb.clock.now() - SignedDuration::from_hours(48)),
        reason: "test fixture".to_string(),
    });
    tb.store.apply(back, tb.clock.now()).await.unwrap();
    seed_about(&tb, mira, "Mira started painting").await;
    tb.models.answer_json(
        Role::Tidy,
        json!({"ops": [{"op": "append", "section": "Likes", "text": "started painting", "based_on": [1]}]}),
    );

    let report = Pages::new(refusing_pages(&tb))
        .run(&Budget::new(20), dream::far_future())
        .await
        .unwrap();

    assert_eq!(report.refreshed, 0, "the refused refresh did not land");
    assert_eq!(report.skipped, 1, "the store's Conflict is a skip");
    let page = tb.store.page(page_id).await.unwrap().unwrap();
    assert_eq!(
        page.version,
        before.version + 1,
        "only the fixture's write moved it"
    );
    assert!(
        !page
            .sections
            .iter()
            .any(|s| s.blocks.iter().any(|b| b.text == "started painting")),
        "the stale delta never landed: {:?}",
        page.sections
    );
}

/// An archive whose write the store refuses counts as skipped and the loop goes on:
/// the page stays as it was.
#[tokio::test]
async fn an_archive_the_store_refuses_is_counted_skipped() {
    let tb = Testbed::new();
    tb.clock.set(ts(dream::INSIDE_WINDOW));
    let topic = Topic::parse("flat-move").unwrap();
    let scope = PageScope::Topic {
        topic: topic.clone(),
    };
    let item = {
        let mut draft = ItemDraft::new(ItemKind::Task, "Pack the books");
        draft.topics = vec![topic.clone()];
        tb.seed_draft(draft).await
    };
    let page_id = make_page(
        &tb,
        "What is going on with the flat move?",
        scope.clone(),
        vec![PageSection {
            name: "Tasks".to_string(),
            blocks: vec![PageBlock::new("pack the books", vec![item])],
        }],
    )
    .await;
    // The item is done: the scope has no open items left, so the page goes quiet.
    let mut done = ChangeSet::new(RunKind::User, None);
    done.ops.push(ChangeOp::Update {
        id: item,
        patch: ItemPatch {
            status: Some(ItemStatus::Done),
            ..ItemPatch::default()
        },
        reason: "packed".to_string(),
    });
    tb.store.apply(done, tb.clock.now()).await.unwrap();

    let report = Pages::new(refusing_pages(&tb))
        .run(&Budget::new(20), dream::far_future())
        .await
        .unwrap();

    assert_eq!(report.archived, 0, "the refused archive did not land");
    assert_eq!(report.skipped, 1, "the store's Conflict is a skip");
    assert!(report.archived_questions.is_empty());
    let page = tb.store.page(page_id).await.unwrap().unwrap();
    assert!(!page.archived, "the page stays live");
}

/// An un-archive whose write the store refuses counts as skipped and the page stays
/// archived.
#[tokio::test]
async fn an_unarchive_the_store_refuses_is_counted_skipped() {
    let tb = Testbed::new();
    tb.clock.set(ts(dream::INSIDE_WINDOW));
    let topic = Topic::parse("flat-move").unwrap();
    let scope = PageScope::Topic {
        topic: topic.clone(),
    };
    let item = {
        let mut draft = ItemDraft::new(ItemKind::Task, "Pack the books");
        draft.topics = vec![topic.clone()];
        tb.seed_draft(draft).await
    };
    let page_id = make_page(
        &tb,
        "What is going on with the flat move?",
        scope.clone(),
        vec![PageSection {
            name: "Tasks".to_string(),
            blocks: vec![PageBlock::new("pack the books", vec![item])],
        }],
    )
    .await;
    // The item is done: the page goes quiet and the dream archives it.
    let mut done = ChangeSet::new(RunKind::User, None);
    done.ops.push(ChangeOp::Update {
        id: item,
        patch: ItemPatch {
            status: Some(ItemStatus::Done),
            ..ItemPatch::default()
        },
        reason: "packed".to_string(),
    });
    tb.store.apply(done, tb.clock.now()).await.unwrap();
    let archived = run_pages(&tb, &Budget::new(20)).await;
    assert_eq!(archived.archived, 1, "the quiet page is archived first");
    // A new open item enters the scope: the dream would un-archive its own page.
    let mut fresh = ItemDraft::new(ItemKind::Task, "Find a mover");
    fresh.topics = vec![topic];
    tb.seed_draft(fresh).await;

    let report = Pages::new(refusing_pages(&tb))
        .run(&Budget::new(20), dream::far_future())
        .await
        .unwrap();

    assert_eq!(report.unarchived, 0, "the refused un-archive did not land");
    assert_eq!(report.skipped, 1, "the store's Conflict is a skip");
    let page = tb.store.page(page_id).await.unwrap().unwrap();
    assert!(page.archived, "the page stays archived");
    assert_eq!(
        page.archived_by,
        Some(ArchiveBy::Dream),
        "the dream's own archive stands"
    );
}
