//! "try all links" is the model's call now, not a question trigger:
//! the answer prompt tells the model to call `fetch_links` when the user asks it to
//! check or try links, and the tool fetches the shown items' stored links by number —
//! one tool call whatever the number of links, within the answer's shared budget of
//! five.

// Test code fails loudly on broken preconditions; R6's ban on unwrap/expect/panic is for
// library code (same reason as the testkit's crate-level allow).
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use common::Testbed;
use common::fakes::RecordingFetcher;
use letopis_core::change::ItemDraft;
use letopis_core::item::ItemKind;
use letopis_core::model::Role;
use letopis_core::ports::Clock;
use letopis_core::web_page::Page;
use letopis_engine::answer::Bayun;
use serde_json::json;
use std::sync::Arc;

/// The plain page the recording fetcher answers with.
fn template_page() -> Page {
    Page {
        url: String::new(),
        final_url: String::new(),
        title: Some("A page".to_string()),
        description: None,
        site: None,
        price: None,
        brand: None,
        specs: None,
        text: Some("Page text.".to_string()),
    }
}

/// Seeds one item with a URL, as a filing would.
async fn seed_item_with_url(tb: &Testbed, title: &str, url: &str) {
    let mut draft = ItemDraft::new(ItemKind::Intention, title);
    draft.url = Some(url.to_string());
    tb.seed_draft_in(draft, None, tb.clock.now()).await;
}

/// Four items with links + "try all links": the model calls `fetch_links {"numbers":
/// "all"}` — one tool call — and the tool fetches all four links, reporting each one.
#[tokio::test]
async fn try_all_links_fetches_every_candidates_link() {
    let tb = Testbed::new();
    let fetcher = Arc::new(RecordingFetcher::new(template_page()));
    let mut deps = tb.deps();
    deps.fetcher = fetcher.clone();
    for (title, url) in [
        ("Gift for Maria: candles", "https://shop.example/candles"),
        ("Gift for Ivan: mug", "https://shop.example/mug"),
        ("Gift for Elena: socks", "https://shop.example/socks"),
        ("Gift for Peter: hat", "https://shop.example/hat"),
    ] {
        seed_item_with_url(&tb, title, url).await;
    }
    tb.models.answer_json(
        Role::Chat,
        json!({"tool": "fetch_links", "args": {"numbers": "all"}}),
    );
    tb.models.answer_json(
        Role::Chat,
        json!({"answer": "All four links work.", "show": []}),
    );
    let question = "try all links for the gifts";
    let id = tb.save_enriched_capture(question).await;

    let answer = Bayun::new(deps)
        .answer_full(&tb.load(id).await, question)
        .await
        .unwrap();

    assert_eq!(answer.text, "All four links work.");
    assert_eq!(
        fetcher.urls().len(),
        4,
        "all four links were fetched: {:?}",
        fetcher.urls()
    );
    let requests = tb.models.requests_for(Role::Chat);
    assert_eq!(requests.len(), 2, "one tool call, then the answer");
    assert!(
        requests[1].user.contains("TOOL RESULT (fetch_links)"),
        "the second request carries the tool result: {}",
        requests[1].user
    );
    for word in ["candles", "mug", "socks", "hat"] {
        assert!(
            requests[1].user.contains(word),
            "the tool result carries {word}: {}",
            requests[1].user
        );
    }
}

/// Seven links with a budget of five — five fetched,
/// and the result says the other two were not fetched (limit 5).
#[tokio::test]
async fn seven_links_fetch_five_and_say_what_was_skipped() {
    let tb = Testbed::new();
    let fetcher = Arc::new(RecordingFetcher::new(template_page()));
    let mut deps = tb.deps();
    deps.fetcher = fetcher.clone();
    for n in 1..=7 {
        seed_item_with_url(
            &tb,
            &format!("Gift for guest {n}: something"),
            &format!("https://shop.example/gift-{n}"),
        )
        .await;
    }
    tb.models.answer_json(
        Role::Chat,
        json!({"tool": "fetch_links", "args": {"numbers": "all"}}),
    );
    tb.models
        .answer_json(Role::Chat, json!({"answer": "All fetched.", "show": []}));
    let question = "try all links for the gifts";
    let id = tb.save_enriched_capture(question).await;

    Bayun::new(deps)
        .answer_full(&tb.load(id).await, question)
        .await
        .unwrap();

    assert_eq!(
        fetcher.urls().len(),
        5,
        "five fetches, the budget's limit: {:?}",
        fetcher.urls()
    );
    let requests = tb.models.requests_for(Role::Chat);
    assert!(
        requests[1]
            .user
            .contains("2 more links not fetched (limit 5)"),
        "the result says what was left unfetched: {}",
        requests[1].user
    );
}

/// An ordinary question fetches nothing when the model does not call the tool: there
/// is no question trigger any more — the model decides, like every other tool call.
#[tokio::test]
async fn an_ordinary_question_fetches_nothing() {
    let tb = Testbed::new();
    let fetcher = Arc::new(RecordingFetcher::new(template_page()));
    let mut deps = tb.deps();
    deps.fetcher = fetcher.clone();
    seed_item_with_url(
        &tb,
        "Gift for Maria: candles",
        "https://shop.example/candles",
    )
    .await;
    tb.models
        .answer_json(Role::Chat, json!({"answer": "The candles.", "show": []}));
    let question = "tell me about the gift ideas";
    let id = tb.save_enriched_capture(question).await;

    Bayun::new(deps)
        .answer_full(&tb.load(id).await, question)
        .await
        .unwrap();

    assert!(
        fetcher.urls().is_empty(),
        "no fetch_links call, no fetches: {:?}",
        fetcher.urls()
    );
}
