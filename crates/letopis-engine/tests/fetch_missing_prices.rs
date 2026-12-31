//! The `fetch_links` tool replaces the price prefetch and the
//! "try all links" pre-step: the model decides when links need fetching (the answer
//! prompt's rule), the tool fetches the shown items' links by number (rule R12), the
//! fetches draw from the answer's shared budget of five, and the prices it finds are
//! stored as logged, undoable updates — never overwriting a price the user stated.

// Test code fails loudly on broken preconditions; R6's ban on unwrap/expect/panic is for
// library code (same reason as the testkit's crate-level allow).
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use async_trait::async_trait;
use common::Testbed;
use letopis_core::change::{ChangeOp, ChangeSet, ItemDraft, RunKind, UndoTarget};
use letopis_core::error::FetchError;
use letopis_core::ids::ItemId;
use letopis_core::item::{ItemKind, Sensitivity};
use letopis_core::model::Role;
use letopis_core::ports::{ChangeLogRead, Clock, ItemRead, KnowledgeWrite, PageFetcher};
use letopis_core::web_page::{Page, Price};
use letopis_engine::answer::Bayun;
use serde_json::json;
use std::sync::{Arc, Mutex};

/// A page fetcher that records every URL and answers each product page with its price.
struct PricedFetcher {
    urls: Mutex<Vec<String>>,
}

impl PricedFetcher {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            urls: Mutex::new(Vec::new()),
        })
    }

    /// The URLs fetched so far, in order.
    fn urls(&self) -> Vec<String> {
        self.urls.lock().unwrap().clone()
    }
}

#[async_trait]
impl PageFetcher for PricedFetcher {
    async fn fetch(&self, url: &str) -> Result<Page, FetchError> {
        self.urls.lock().unwrap().push(url.to_string());
        Ok(Page {
            url: url.to_string(),
            final_url: url.to_string(),
            title: Some("The product page".to_string()),
            description: None,
            site: None,
            price: Some(Price {
                amount: "21.50".to_string(),
                currency: Some("EUR".to_string()),
            }),
            brand: None,
            specs: None,
            text: Some("The product page text.".to_string()),
        })
    }
}

/// A page fetcher that fails every URL.
struct FailingFetcher;

#[async_trait]
impl PageFetcher for FailingFetcher {
    async fn fetch(&self, _url: &str) -> Result<Page, FetchError> {
        Err(FetchError::NotFound)
    }
}

/// Seeds one item as a filing would: a URL, an optional price and a sensitivity.
async fn seed_item(
    tb: &Testbed,
    title: &str,
    url: &str,
    price: Option<&str>,
    sensitivity: Sensitivity,
) -> ItemId {
    let mut draft = ItemDraft::new(ItemKind::Intention, title);
    draft.url = Some(url.to_string());
    draft.price = price.map(str::to_string);
    draft.sensitivity = sensitivity;
    tb.seed_draft_in(draft, None, tb.clock.now()).await
}

/// Seeds `count` items with URLs and no price, titled "Gift idea {n}: something".
async fn seed_gifts(tb: &Testbed, count: usize) {
    for n in 1..=count {
        seed_item(
            tb,
            &format!("Gift idea {n}: something"),
            &format!("https://shop.example/gift-{n}"),
            None,
            Sensitivity::Normal,
        )
        .await;
    }
}

/// A model calling `fetch_links {"numbers": "all"}` with seven
/// linked items fetches five (the shared budget), the result says "2 more links not
/// fetched (limit 5)", and the found prices are stored.
#[tokio::test]
async fn fetch_links_all_fetches_up_to_the_budget_and_stores_the_prices() {
    let tb = Testbed::new();
    let fetcher = PricedFetcher::new();
    let mut deps = tb.deps();
    deps.fetcher = fetcher.clone();
    seed_gifts(&tb, 7).await;
    tb.models.answer_json(
        Role::Chat,
        json!({"tool": "fetch_links", "args": {"numbers": "all"}}),
    );
    tb.models
        .answer_json(Role::Chat, json!({"answer": "The first five.", "show": []}));
    let question = "which gift ideas are under 25 €?";
    let id = tb.save_enriched_capture(question).await;

    let answer = Bayun::new(deps)
        .answer_full(&tb.load(id).await, question)
        .await
        .unwrap();

    assert_eq!(answer.text, "The first five.");
    assert_eq!(
        fetcher.urls().len(),
        5,
        "the shared budget of five, whatever the number of links: {:?}",
        fetcher.urls()
    );
    let items = tb
        .store
        .list_items(&letopis_core::ports::ItemQuery::default())
        .await
        .unwrap();
    let priced = items
        .iter()
        .filter(|item| item.price.as_deref() == Some("21.50 EUR"))
        .count();
    assert_eq!(priced, 5, "the five found prices are stored");
    let requests = tb.models.requests_for(Role::Chat);
    assert_eq!(requests.len(), 2);
    assert!(
        requests[1]
            .user
            .contains("2 more links not fetched (limit 5)"),
        "the result says how many links were left: {}",
        requests[1].user
    );
    assert!(
        requests[1].user.contains("price 21.50 EUR (stored)"),
        "the result lists the price per item: {}",
        requests[1].user
    );
}

/// A model that never calls `fetch_links` fetches nothing —
/// whatever the question says. The old price question no longer triggers a prefetch.
#[tokio::test]
async fn a_model_that_never_calls_fetch_links_fetches_nothing() {
    let tb = Testbed::new();
    let fetcher = PricedFetcher::new();
    let mut deps = tb.deps();
    deps.fetcher = fetcher.clone();
    seed_item(
        &tb,
        "Gift idea for Maria: candles",
        "https://shop.example/candles",
        None,
        Sensitivity::Normal,
    )
    .await;
    tb.models.answer_json(
        Role::Chat,
        json!({"answer": "The candles. I don't know the price.", "show": []}),
    );
    let question = "which gift ideas are under 25 €?";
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
    let item = tb
        .store
        .item(
            tb.store
                .list_items(&letopis_core::ports::ItemQuery::default())
                .await
                .unwrap()
                .remove(0)
                .id,
        )
        .await
        .unwrap()
        .unwrap();
    assert_eq!(item.price, None, "no price was stored");
    assert_eq!(tb.models.requests_for(Role::Chat).len(), 1);
}

/// `numbers` outside the shown list — an error result, nothing
/// fetched.
#[tokio::test]
async fn fetch_links_outside_the_shown_list_is_an_error_and_fetches_nothing() {
    let tb = Testbed::new();
    let fetcher = PricedFetcher::new();
    let mut deps = tb.deps();
    deps.fetcher = fetcher.clone();
    seed_item(
        &tb,
        "Gift idea for Maria: candles",
        "https://shop.example/candles",
        None,
        Sensitivity::Normal,
    )
    .await;
    tb.models.answer_json(
        Role::Chat,
        json!({"tool": "fetch_links", "args": {"numbers": [9]}}),
    );
    tb.models
        .answer_json(Role::Chat, json!({"answer": "The candles.", "show": []}));
    let question = "which gift ideas are under 25 €?";
    let id = tb.save_enriched_capture(question).await;

    Bayun::new(deps)
        .answer_full(&tb.load(id).await, question)
        .await
        .unwrap();

    assert!(
        fetcher.urls().is_empty(),
        "nothing was fetched: {:?}",
        fetcher.urls()
    );
    let requests = tb.models.requests_for(Role::Chat);
    assert_eq!(requests.len(), 2);
    assert!(
        requests[1]
            .user
            .contains("TOOL RESULT (fetch_links): error"),
        "the refusal is an error result: {}",
        requests[1].user
    );
    assert!(
        requests[1].user.contains("not in the shown list"),
        "the refusal says why: {}",
        requests[1].user
    );
}

/// A price the user already stated is never overwritten.
#[tokio::test]
async fn fetch_links_never_overwrites_a_user_stated_price() {
    let tb = Testbed::new();
    let fetcher = PricedFetcher::new();
    let mut deps = tb.deps();
    deps.fetcher = fetcher.clone();
    let id = seed_item(
        &tb,
        "Gift for Maria: candles",
        "https://shop.example/candles",
        Some("50 EUR"),
        Sensitivity::Normal,
    )
    .await;
    tb.models.answer_json(
        Role::Chat,
        json!({"tool": "fetch_links", "args": {"numbers": [1]}}),
    );
    tb.models
        .answer_json(Role::Chat, json!({"answer": "The candles.", "show": []}));
    let question = "check the gift links for me";
    let id_capture = tb.save_enriched_capture(question).await;

    Bayun::new(deps)
        .answer_full(&tb.load(id_capture).await, question)
        .await
        .unwrap();

    let item = tb.store.item(id).await.unwrap().unwrap();
    assert_eq!(
        item.price.as_deref(),
        Some("50 EUR"),
        "the stated price stands"
    );
    let requests = tb.models.requests_for(Role::Chat);
    assert!(
        requests[1].user.contains("already has a price, kept"),
        "the result says the stored price was kept: {}",
        requests[1].user
    );
}

/// (kept): a `Sensitive` item's link never leaves the machine — it is skipped,
/// while an ordinary item's link is fetched.
#[tokio::test]
async fn fetch_links_skips_a_sensitive_items_link() {
    let tb = Testbed::new();
    let fetcher = PricedFetcher::new();
    let mut deps = tb.deps();
    deps.fetcher = fetcher.clone();
    seed_item(
        &tb,
        "Gift idea, local edition",
        "https://shop.example/local",
        None,
        Sensitivity::Sensitive,
    )
    .await;
    seed_item(
        &tb,
        "Gift for Ivan: mug",
        "https://shop.example/mug",
        None,
        Sensitivity::Normal,
    )
    .await;
    tb.models.answer_json(
        Role::Chat,
        json!({"tool": "fetch_links", "args": {"numbers": "all"}}),
    );
    tb.models
        .answer_json(Role::Chat, json!({"answer": "The mug.", "show": []}));
    let question = "check the gift links for me";
    let id = tb.save_enriched_capture(question).await;

    Bayun::new(deps)
        .answer_full(&tb.load(id).await, question)
        .await
        .unwrap();

    assert_eq!(
        fetcher.urls(),
        vec!["https://shop.example/mug".to_string()],
        "only the ordinary item's link was fetched: {:?}",
        fetcher.urls()
    );
    let requests = tb.models.requests_for(Role::Chat);
    assert!(
        requests[1].user.contains("sensitive"),
        "the skip is said plainly: {}",
        requests[1].user
    );
}

/// The price run is the engine's — it is logged as kind
/// `answer` and tied to the capture, and undoing it clears the price again.
#[tokio::test]
async fn undoing_the_price_run_clears_the_price() {
    let tb = Testbed::new();
    let fetcher = PricedFetcher::new();
    let mut deps = tb.deps();
    deps.fetcher = fetcher.clone();
    let id = seed_item(
        &tb,
        "Gift idea for Maria: candles",
        "https://shop.example/candles",
        None,
        Sensitivity::Normal,
    )
    .await;
    tb.models.answer_json(
        Role::Chat,
        json!({"tool": "fetch_links", "args": {"numbers": "all"}}),
    );
    tb.models.answer_json(
        Role::Chat,
        json!({"answer": "The candles, 21.50 EUR.", "show": []}),
    );
    let question = "which gift ideas are under 25 €?";
    let cid = tb.save_enriched_capture(question).await;

    Bayun::new(deps)
        .answer_full(&tb.load(cid).await, question)
        .await
        .unwrap();

    let item = tb.store.item(id).await.unwrap().unwrap();
    assert_eq!(
        item.price.as_deref(),
        Some("21.50 EUR"),
        "the price was found and stored"
    );
    let runs = tb
        .store
        .recent_runs(Some(RunKind::Answer), 10)
        .await
        .unwrap();
    assert_eq!(runs.len(), 1, "one answer run: the stored prices");
    assert_eq!(
        runs[0].capture,
        Some(cid),
        "the run is tied to the capture being answered"
    );
    tb.store
        .undo(UndoTarget::Run(runs[0].run), tb.clock.now())
        .await
        .unwrap();
    let item = tb.store.item(id).await.unwrap().unwrap();
    assert_eq!(item.price, None, "undoing the run clears the price");
}

/// The filing of the capture being answered was undone, so the price
/// run is refused — `store_prices` logs it and reports that it did not store, the
/// tool tells the model `(not stored)` (never `(stored)`), and no `Answer` run is
/// written.
#[tokio::test]
async fn fetch_links_on_an_undone_filing_reports_the_price_but_stores_no_run() {
    let tb = Testbed::new();
    let fetcher = PricedFetcher::new();
    let mut deps = tb.deps();
    deps.fetcher = fetcher.clone();
    let gift = seed_item(
        &tb,
        "Gift for Maria: candles",
        "https://shop.example/candles",
        None,
        Sensitivity::Normal,
    )
    .await;
    // A capture with a filing run that gets undone before the answer.
    let question = "check the gift links for me";
    let cid = tb.save_enriched_capture(question).await;
    let filing = tb
        .store
        .apply(
            ChangeSet {
                run: RunKind::Filing,
                capture: Some(cid),
                ops: vec![ChangeOp::Create {
                    draft: ItemDraft::new(ItemKind::Note, "A filed note"),
                    reason: "test".into(),
                }],
                role: None,
                model: None,
            },
            tb.clock.now(),
        )
        .await
        .unwrap();
    tb.store
        .undo(UndoTarget::Run(filing.run), tb.clock.now())
        .await
        .unwrap();
    tb.models.answer_json(
        Role::Chat,
        json!({"tool": "fetch_links", "args": {"numbers": "all"}}),
    );
    tb.models
        .answer_json(Role::Chat, json!({"answer": "The candles.", "show": []}));

    Bayun::new(deps)
        .answer_full(&tb.load(cid).await, question)
        .await
        .unwrap();

    // The price is reported to the model, with the true ending...
    let requests = tb.models.requests_for(Role::Chat);
    assert!(
        requests[1].user.contains("price 21.50 EUR (not stored)"),
        "the result lists the price as not stored: {}",
        requests[1].user
    );
    assert!(
        !requests[1].user.contains("(stored)"),
        "the model is never told the price was stored: {}",
        requests[1].user
    );
    // ...but the refused run wrote nothing and the price is not stored.
    assert!(
        tb.store
            .recent_runs(Some(RunKind::Answer), 10)
            .await
            .unwrap()
            .is_empty(),
        "the refused price run wrote nothing"
    );
    assert_eq!(
        tb.store.item(gift).await.unwrap().unwrap().price,
        None,
        "the price was not stored"
    );
}

/// A failed fetch is reported per item and stores nothing: the item stands exactly as
/// it was.
#[tokio::test]
async fn a_failed_fetch_is_reported_per_item_and_stores_nothing() {
    let tb = Testbed::new();
    let mut deps = tb.deps();
    deps.fetcher = Arc::new(FailingFetcher);
    let item_id = seed_item(
        &tb,
        "Sensor for the garage",
        "https://shop.example/gone",
        None,
        Sensitivity::Normal,
    )
    .await;
    tb.models.answer_json(
        Role::Chat,
        json!({"tool": "fetch_links", "args": {"numbers": "all"}}),
    );
    tb.models.answer_json(
        Role::Chat,
        json!({"answer": "I don't have a price for it.", "show": []}),
    );
    let question = "check the gift links for me";
    let cid = tb.save_enriched_capture(question).await;

    Bayun::new(deps)
        .answer_full(&tb.load(cid).await, question)
        .await
        .unwrap();

    let item = tb
        .store
        .item(item_id)
        .await
        .unwrap()
        .expect("the item is there");
    assert_eq!(item.title, "Sensor for the garage", "the title stands");
    assert_eq!(item.price, None, "no price was invented or stored");
    let requests = tb.models.requests_for(Role::Chat);
    assert!(
        requests[1].user.contains("Sensor for the garage"),
        "the result lists the item: {}",
        requests[1].user
    );
    assert!(
        requests[1].user.contains("could not fetch"),
        "the fetch error is reported per item: {}",
        requests[1].user
    );
}

/// The wider pass never fetches a URL twice — the second
/// `fetch_links` call skips what the first one already tried, and the budget stays
/// spent.
#[tokio::test]
async fn the_wider_pass_fetches_no_url_twice() {
    let tb = Testbed::new();
    let fetcher = PricedFetcher::new();
    let mut deps = tb.deps();
    deps.fetcher = fetcher.clone();
    seed_gifts(&tb, 7).await;
    tb.models.answer_json(
        Role::Chat,
        json!({"tool": "fetch_links", "args": {"numbers": "all"}}),
    );
    tb.models.answer_json(
        Role::Chat,
        json!({"answer": "nothing fits", "show": [], "found": false}),
    );
    tb.models.answer_json(
        Role::Chat,
        json!({"tool": "fetch_links", "args": {"numbers": "all"}}),
    );
    tb.models
        .answer_json(Role::Chat, json!({"answer": "The first five.", "show": []}));
    let question = "which gift ideas are under 25 €?";
    let id = tb.save_enriched_capture(question).await;

    Bayun::new(deps)
        .answer_full(&tb.load(id).await, question)
        .await
        .unwrap();

    let urls = fetcher.urls();
    assert_eq!(
        urls.len(),
        5,
        "one budget of five fetches per answer, even across the wider pass: {:?}",
        urls
    );
    let mut unique = urls.clone();
    unique.sort();
    unique.dedup();
    assert_eq!(unique.len(), 5, "no URL was fetched again: {:?}", urls);
}
