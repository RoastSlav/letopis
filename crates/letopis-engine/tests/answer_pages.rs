//! Pages in the answer context against the in-memory store, scripted models and a fake
//! clock: the page of a person the question names rides along at the top
//! (structurally, by id — no word trigger), and a page that does not ride along sits in
//! the PAGES index the model reads with `read_page`.

// Test code fails loudly on broken preconditions; R6's ban on unwrap/expect/panic is for
// library code (same reason as the testkit's crate-level allow).
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use common::Testbed;
use common::dream;
use letopis_core::change::{ChangeOp, ChangeSet, ItemDraft, ItemRef, RunKind};
use letopis_core::item::{ItemKind, Sensitivity};
use letopis_core::model::Role;
use letopis_core::pages::{PageBlock, PageScope, PageSection};
use letopis_core::ports::{Clock, ItemRead, KnowledgeWrite, PageRead};
use letopis_engine::answer::Bayun;
use serde_json::json;

/// Seeds a note about `person` and returns its id.
async fn seed_about(
    tb: &Testbed,
    person: letopis_core::ids::ItemId,
    title: &str,
) -> letopis_core::ids::ItemId {
    let mut draft = ItemDraft::new(ItemKind::Note, title);
    draft.person = Some(ItemRef::Existing(person));
    tb.seed_draft(draft).await
}

/// Creates a page on `scope` at `sensitivity`, filled with one section and block
/// citing `based_on`. The block's text is the page's own — a test that checks the page
/// rode along asserts text only the page holds, never text the cited items bring too.
async fn make_page(
    tb: &Testbed,
    question: &str,
    scope: PageScope,
    block_text: &str,
    based_on: Vec<letopis_core::ids::ItemId>,
    sensitivity: Sensitivity,
) -> letopis_core::ids::PageId {
    let mut set = ChangeSet::new(RunKind::Page, None);
    set.ops.push(ChangeOp::CreatePage {
        question: question.to_string(),
        scope: scope.clone(),
        built_in: None,
        sensitivity,
        reason: "test fixture".to_string(),
    });
    tb.store.apply(set, tb.clock.now()).await.unwrap();
    let page = tb
        .store
        .page_by_scope(&scope)
        .await
        .unwrap()
        .expect("the page");
    let mut fill = ChangeSet::new(RunKind::Page, None);
    fill.ops.push(ChangeOp::UpdatePage {
        id: page.id,
        question: None,
        sections: vec![PageSection {
            name: "Likes".to_string(),
            blocks: vec![PageBlock::new(block_text, based_on)],
        }],
        sensitivity,
        archived: false,
        refreshed_at: Some(tb.clock.now()),
        reason: "test fixture".to_string(),
    });
    tb.store.apply(fill, tb.clock.now()).await.unwrap();
    page.id
}

/// A question naming a person puts that person's page at the top of the answer
/// context — structurally, by id: the page's question and block are in the first
/// request, with no tool call and no word trigger in the code. The block's text is one
/// only the page holds (the note item brings "likes black coffee" on its own, so the
/// assertion checks the page's own words.)
#[tokio::test]
async fn a_named_persons_page_rides_along_at_the_top() {
    let tb = Testbed::new();
    let mira = tb.seed(ItemKind::Person, "Mira").await;
    let note = seed_about(&tb, mira, "Mira likes black coffee").await;
    make_page(
        &tb,
        "Who is Mira to me?",
        PageScope::Person { item: mira },
        "drinks espresso every morning",
        vec![note],
        Sensitivity::Normal,
    )
    .await;
    tb.models.answer_json(
        Role::Chat,
        json!({"answer": "She likes black coffee.", "show": [], "found": true}),
    );
    let question = "What does Mira like?";
    let id = tb.save_enriched_capture(question).await;

    let answer = Bayun::new(tb.deps())
        .answer_full(&tb.load(id).await, question)
        .await
        .unwrap();

    assert_eq!(answer.text, "She likes black coffee.");
    let requests = tb.models.requests_for(Role::Chat);
    assert_eq!(
        requests.len(),
        1,
        "the page rode along; no tool call needed"
    );
    assert!(
        requests[0].user.contains("Who is Mira to me?"),
        "the page's question is at the top: {}",
        requests[0].user
    );
    assert!(
        requests[0].user.contains("drinks espresso every morning"),
        "the page's own block is there, not just the item's words: {}",
        requests[0].user
    );
}

/// The me page does not ride along (its scope is the user, not a shown item):
/// it sits in the PAGES index, and the model reads it with `read_page` — the tool result
/// carries the page into the second request.
#[tokio::test]
async fn the_me_page_is_read_with_read_page() {
    let tb = Testbed::new();
    // The user and a fact about them, via the filing's self step.
    tb.models.answer_json(
        Role::QuickPass,
        json!({
            "intent": "capture", "question": null,
            "items": [], "people": [], "projects": [], "updates": [], "verdicts": [],
            "met": [], "preferences": [], "word_fixes": [],
            "self": { "name": "Georgi", "facts": ["likes black coffee"] }
        }),
    );
    tb.file("My name is Georgi and I like black coffee").await;
    // The me page, built by the dream: one build call citing the fact's note.
    tb.models.answer_json(
        Role::Tidy,
        json!({"sections": [{"name": "About you", "blocks": [{"text": "likes black coffee", "based_on": [1]}]}]}),
    );
    let report = letopis_engine::dream::pages::Pages::new(tb.deps())
        .run(&letopis_engine::dream::Budget::new(20), dream::far_future())
        .await
        .unwrap();
    assert!(report.me_page_created);
    // The question: the model reads the indexed page with `read_page`, then answers.
    tb.models.answer_json(
        Role::Chat,
        json!({"tool": "read_page", "args": {"number": 1}}),
    );
    tb.models.answer_json(
        Role::Chat,
        json!({"answer": "You are Georgi — you like black coffee.", "show": [], "found": true}),
    );
    let question = "Who am I?";
    let id = tb.save_enriched_capture(question).await;

    let answer = Bayun::new(tb.deps())
        .answer_full(&tb.load(id).await, question)
        .await
        .unwrap();

    assert_eq!(answer.text, "You are Georgi — you like black coffee.");
    let requests = tb.models.requests_for(Role::Chat);
    assert_eq!(requests.len(), 2, "one tool call, then the answer");
    assert!(
        requests[0].user.contains("PAGES YOU CAN READ"),
        "the index is in the first request: {}",
        requests[0].user
    );
    assert!(
        requests[0].user.contains("1. Who am I?"),
        "the me page is listed by its question, numbered: {}",
        requests[0].user
    );
    assert!(
        requests[1].user.contains("TOOL RESULT (read_page)"),
        "the tool ran: {}",
        requests[1].user
    );
    assert!(
        requests[1].user.contains("likes black coffee"),
        "the tool result carried the page: {}",
        requests[1].user
    );
}

/// A `Sensitive` page's question never enters the PAGES index of
/// a Normal request — the question itself can be personal, and the index is plain
/// text. The Normal page still lists.
#[tokio::test]
async fn a_sensitive_page_is_not_in_a_normal_requests_index() {
    let tb = Testbed::new();
    let private_item = tb.seed(ItemKind::Task, "private task").await;
    make_page(
        &tb,
        "What is my private thing?",
        PageScope::Query {
            text: "private thing".to_string(),
        },
        "likes black coffee",
        vec![private_item],
        Sensitivity::Sensitive,
    )
    .await;
    let open_item = tb.seed(ItemKind::Task, "open task").await;
    make_page(
        &tb,
        "What is the open thing?",
        PageScope::Query {
            text: "open thing".to_string(),
        },
        "likes black coffee",
        vec![open_item],
        Sensitivity::Normal,
    )
    .await;
    tb.models.answer_json(
        Role::Chat,
        json!({"answer": "Hello!", "show": [], "found": true}),
    );
    // A question that names neither page: no structural ride-along.
    let question = "Hello there";
    let id = tb.save_enriched_capture(question).await;

    let answer = Bayun::new(tb.deps())
        .answer_full(&tb.load(id).await, question)
        .await
        .unwrap();

    assert_eq!(answer.text, "Hello!");
    let requests = tb.models.requests_for(Role::Chat);
    assert_eq!(requests.len(), 1, "no tool call for a greeting");
    assert!(
        requests[0].user.contains("What is the open thing?"),
        "the Normal page lists: {}",
        requests[0].user
    );
    assert!(
        !requests[0].user.contains("What is my private thing?"),
        "the Sensitive page's question stays out of the index: {}",
        requests[0].user
    );
}

/// A Normal page about a `Sensitive` person stays out of a Normal request: the read
/// raises it to their level, so neither its question nor its block reaches the context. The Normal page about the open task still lists.
#[tokio::test]
async fn a_page_about_a_sensitive_person_stays_out_of_a_normal_request() {
    let tb = Testbed::new();
    let mira = tb
        .seed_item(ItemKind::Person, "Mira", Sensitivity::Sensitive)
        .await;
    let note = seed_about(&tb, mira, "Mira likes black coffee").await;
    make_page(
        &tb,
        "Who is Mira to me?",
        PageScope::Person { item: mira },
        "drinks espresso every morning",
        vec![note],
        Sensitivity::Normal,
    )
    .await;
    let open_item = tb.seed(ItemKind::Task, "open task").await;
    make_page(
        &tb,
        "What is the open thing?",
        PageScope::Query {
            text: "open thing".to_string(),
        },
        "likes black coffee",
        vec![open_item],
        Sensitivity::Normal,
    )
    .await;
    tb.models.answer_json(
        Role::Chat,
        json!({"answer": "Hello!", "show": [], "found": true}),
    );
    // A question that names neither page: no structural ride-along.
    let question = "Hello there";
    let id = tb.save_enriched_capture(question).await;

    let answer = Bayun::new(tb.deps())
        .answer_full(&tb.load(id).await, question)
        .await
        .unwrap();

    assert_eq!(answer.text, "Hello!");
    let requests = tb.models.requests_for(Role::Chat);
    assert_eq!(requests.len(), 1, "no tool call for a greeting");
    assert!(
        requests[0].user.contains("What is the open thing?"),
        "the Normal page lists: {}",
        requests[0].user
    );
    assert!(
        !requests[0].user.contains("Who is Mira to me?"),
        "the page about a sensitive person stays out: {}",
        requests[0].user
    );
    assert!(
        !requests[0].user.contains("drinks espresso every morning"),
        "its block stays out too: {}",
        requests[0].user
    );
}

/// The PAGES index counts against the answer's token budget like
/// the structural pages. With a tight budget the index's lines eat it, so the first
/// item is still shown (an empty context answers nothing) and the rest wait — without
/// the index counting, all three plain items would fit in 100 tokens.
#[tokio::test]
async fn the_pages_index_counts_against_the_token_budget() {
    let tb = Testbed::new();
    // Three plain items the question's words find; none rides along structurally.
    tb.seed(ItemKind::Note, "coffee beans").await;
    tb.seed(ItemKind::Note, "coffee grinder").await;
    tb.seed(ItemKind::Note, "coffee filter").await;
    // Twenty pages with long questions: the index alone runs past a tight budget.
    let beans = tb
        .store
        .list_items(&letopis_core::ports::ItemQuery {
            kinds: vec![ItemKind::Note],
            limit: 1,
            ..Default::default()
        })
        .await
        .unwrap()
        .remove(0)
        .id;
    for i in 0..20 {
        make_page(
            &tb,
            &format!("What is the long standing question number {i} about the thing?"),
            PageScope::Query {
                text: format!("thing {i}"),
            },
            "likes black coffee",
            vec![beans],
            Sensitivity::Normal,
        )
        .await;
    }
    tb.models.answer_json(
        Role::Chat,
        json!({"answer": "Hello!", "show": [], "found": true}),
    );
    let question = "What coffee do I have?";
    let id = tb.save_enriched_capture(question).await;

    let answer = Bayun::with_tokens(tb.deps(), 100)
        .answer_full(&tb.load(id).await, question)
        .await
        .unwrap();

    assert_eq!(answer.text, "Hello!");
    let requests = tb.models.requests_for(Role::Chat);
    assert_eq!(requests.len(), 1, "no tool call for the greeting");
    assert!(
        requests[0].user.contains("PAGES YOU CAN READ"),
        "the index is there: {}",
        requests[0].user
    );
    assert!(
        requests[0].user.contains("[1] note \""),
        "the first item is always shown: {}",
        requests[0].user
    );
    assert!(
        !requests[0].user.contains("[2] note \""),
        "the index ate the budget, the rest of the items wait: {}",
        requests[0].user
    );
}
