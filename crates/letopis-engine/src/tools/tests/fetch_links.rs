//! The `fetch_links` tool's own tests against the in-memory store: the prices it
//! stores and the ones it only reports, the `"all"` selection's skips and the empty
//! result.

use super::ctx;
use crate::deps::Store;
use crate::tools::{FetchLinks, MAX_FETCHES_PER_ANSWER, Tool};
use async_trait::async_trait;
use letopis_core::change::{ChangeOp, ChangeSet, ItemDraft, ItemPatch, RunKind};
use letopis_core::error::FetchError;
use letopis_core::ids::ItemId;
use letopis_core::item::{ItemKind, ItemStatus, Sensitivity};
use letopis_core::ports::{Clock, PageFetcher};
use letopis_core::web_page::{Page, Price};
use letopis_testkit::FakeClock;
use serde_json::json;
use std::sync::{Arc, Mutex};

/// A fetcher that records every URL and answers each with the same price.
struct PriceFetcher {
    urls: Mutex<Vec<String>>,
    price: Price,
}

impl PriceFetcher {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            urls: Mutex::new(Vec::new()),
            price: Price {
                amount: "21.50".to_string(),
                currency: Some("EUR".to_string()),
            },
        })
    }

    /// The URLs fetched so far, in order.
    fn urls(&self) -> Vec<String> {
        self.urls.lock().unwrap().clone()
    }
}

#[async_trait]
impl PageFetcher for PriceFetcher {
    async fn fetch(&self, url: &str) -> Result<Page, FetchError> {
        self.urls.lock().unwrap().push(url.to_string());
        Ok(Page {
            url: url.to_string(),
            final_url: url.to_string(),
            title: Some("A product page".to_string()),
            description: None,
            site: None,
            price: Some(self.price.clone()),
            brand: None,
            specs: None,
            text: Some("Page text.".to_string()),
        })
    }
}

/// Seeds one task as a filing would: a URL, a stated price, a sensitivity and a
/// closing status, each as given.
async fn seed_linked(
    store: &Arc<dyn Store>,
    title: &str,
    url: Option<&str>,
    price: Option<&str>,
    sensitivity: Sensitivity,
    status: Option<ItemStatus>,
) -> ItemId {
    let mut draft = ItemDraft::new(ItemKind::Task, title);
    draft.url = url.map(str::to_string);
    draft.price = price.map(str::to_string);
    draft.sensitivity = sensitivity;
    let set = ChangeSet {
        run: RunKind::User,
        capture: None,
        ops: vec![ChangeOp::Create {
            draft,
            reason: "test fixture".to_string(),
        }],
        role: None,
        model: None,
    };
    let id = store
        .apply(set, FakeClock::new().now())
        .await
        .unwrap()
        .created(0)
        .expect("a create makes an item");
    let Some(status) = status else {
        return id;
    };
    let close = ChangeSet {
        run: RunKind::User,
        capture: None,
        ops: vec![ChangeOp::Update {
            id,
            patch: ItemPatch {
                status: Some(status),
                ..ItemPatch::default()
            },
            reason: "test fixture".to_string(),
        }],
        role: None,
        model: None,
    };
    store.apply(close, FakeClock::new().now()).await.unwrap();
    id
}

/// A price found for an item that is not live is reported, not stored: the closed
/// item's line ends with its own reason — never with the store's answer, even when
/// another price of the same call is stored — while the live item's price is stored.
#[tokio::test]
async fn a_price_for_a_closed_item_is_reported_not_stored() {
    let mut c = ctx(Err(FetchError::NotFound));
    let fetcher = PriceFetcher::new();
    c.deps.fetcher = fetcher.clone();
    let closed = seed_linked(
        &c.deps.store,
        "Closed task",
        Some("https://shop.example/closed"),
        None,
        Sensitivity::Normal,
        Some(ItemStatus::Done),
    )
    .await;
    let live = seed_linked(
        &c.deps.store,
        "Live task",
        Some("https://shop.example/live"),
        None,
        Sensitivity::Normal,
        None,
    )
    .await;
    *c.numbered_items.lock().unwrap() = vec![closed, live];

    let out = FetchLinks
        .call(&json!({"numbers": "all"}), &c)
        .await
        .unwrap();

    // Both links were fetched and both prices reported...
    assert_eq!(
        fetcher.urls(),
        vec![
            "https://shop.example/closed".to_string(),
            "https://shop.example/live".to_string()
        ],
        "both links were fetched: {out}"
    );
    // ...but the closed item's line ends with its own reason, never with the
    // store's answer, while the live one's says it was stored.
    let closed_line = out
        .lines()
        .find(|line| line.contains("Closed task"))
        .expect("the closed item's line");
    assert_eq!(
        closed_line, "- #1 \"Closed task\" — price 21.50 EUR (not stored, the item is closed)",
        "{out}"
    );
    let live_line = out
        .lines()
        .find(|line| line.contains("Live task"))
        .expect("the live item's line");
    assert_eq!(
        live_line, "- #2 \"Live task\" — price 21.50 EUR (stored)",
        "{out}"
    );
    // The price stands only on the live item.
    let closed_item = c.deps.store.item(closed).await.unwrap().expect("the item");
    assert_eq!(
        closed_item.price, None,
        "the closed item's price is not stored"
    );
    let live_item = c.deps.store.item(live).await.unwrap().expect("the item");
    assert_eq!(
        live_item.price.as_deref(),
        Some("21.50 EUR"),
        "the live item's price is stored"
    );
}

/// "all" spends no fetch on an item that already has a price — the fetcher sees
/// only the unpriced link — while naming the priced number fetches it anyway.
#[tokio::test]
async fn fetch_all_skips_priced_items() {
    let mut c = ctx(Err(FetchError::NotFound));
    let fetcher = PriceFetcher::new();
    c.deps.fetcher = fetcher.clone();
    // The priced item is #1, the unpriced #2 — the order the lines come in.
    let priced = seed_linked(
        &c.deps.store,
        "Priced task",
        Some("https://shop.example/priced"),
        Some("50 EUR"),
        Sensitivity::Normal,
        None,
    )
    .await;
    let unpriced = seed_linked(
        &c.deps.store,
        "Unpriced task",
        Some("https://shop.example/unpriced"),
        None,
        Sensitivity::Normal,
        None,
    )
    .await;
    *c.numbered_items.lock().unwrap() = vec![priced, unpriced];

    let out = FetchLinks
        .call(&json!({"numbers": "all"}), &c)
        .await
        .unwrap();

    assert_eq!(
        fetcher.urls(),
        vec!["https://shop.example/unpriced".to_string()],
        "the fetcher saw only the unpriced link: {out}"
    );
    assert!(
        out.contains("- #1 \"Priced task\" — skipped, already has a price"),
        "the skip names the item: {out}"
    );
    assert!(
        out.contains("- #2 \"Unpriced task\" — price 21.50 EUR (stored)"),
        "the unpriced link was fetched and stored: {out}"
    );

    // Naming the priced number fetches it anyway.
    let named = FetchLinks.call(&json!({"numbers": [1]}), &c).await.unwrap();
    assert_eq!(
        fetcher.urls(),
        vec![
            "https://shop.example/unpriced".to_string(),
            "https://shop.example/priced".to_string()
        ],
        "the named number was fetched: {named}"
    );
    assert!(
        named.contains("- #1 \"Priced task\" — already has a price, kept"),
        "the fetch kept the stated price: {named}"
    );
    let priced_item = c.deps.store.item(priced).await.unwrap().expect("the item");
    assert_eq!(
        priced_item.price.as_deref(),
        Some("50 EUR"),
        "the stated price stands"
    );
}

/// With nothing shown there are no lines to give: the result says so plainly.
#[tokio::test]
async fn fetch_all_with_nothing_shown_says_so() {
    let c = ctx(Err(FetchError::NotFound));
    let out = FetchLinks
        .call(&json!({"numbers": "all"}), &c)
        .await
        .unwrap();
    assert_eq!(out, "nothing to fetch");
}

/// "all" spends no budget on the priced item: it is first and five unpriced items
/// follow — the whole budget goes to the unpriced links and no line says a link was
/// left unfetched.
#[tokio::test]
async fn fetch_all_spends_no_budget_on_the_priced_item() {
    let mut c = ctx(Err(FetchError::NotFound));
    let fetcher = PriceFetcher::new();
    c.deps.fetcher = fetcher.clone();
    let mut ids = vec![
        seed_linked(
            &c.deps.store,
            "Priced task",
            Some("https://shop.example/priced"),
            Some("50 EUR"),
            Sensitivity::Normal,
            None,
        )
        .await,
    ];
    for n in 1..=MAX_FETCHES_PER_ANSWER {
        ids.push(
            seed_linked(
                &c.deps.store,
                &format!("Unpriced task {n}"),
                Some(&format!("https://shop.example/unpriced-{n}")),
                None,
                Sensitivity::Normal,
                None,
            )
            .await,
        );
    }
    *c.numbered_items.lock().unwrap() = ids;

    let out = FetchLinks
        .call(&json!({"numbers": "all"}), &c)
        .await
        .unwrap();

    assert_eq!(
        fetcher.urls().len(),
        MAX_FETCHES_PER_ANSWER,
        "the five unpriced links, the whole budget: {out}"
    );
    assert!(
        !out.contains("not fetched"),
        "no line says a link was left unfetched: {out}"
    );
    assert!(
        out.contains("- #1 \"Priced task\" — skipped, already has a price"),
        "the priced item is skipped without spending: {out}"
    );
}

/// The reasons keep their order: a priced item that is sensitive, or has no link,
/// gives that reason — the priced skip comes after them.
#[tokio::test]
async fn the_priced_skip_comes_after_the_other_reasons() {
    let mut c = ctx(Err(FetchError::NotFound));
    let fetcher = PriceFetcher::new();
    c.deps.fetcher = fetcher.clone();
    let sensitive = seed_linked(
        &c.deps.store,
        "Sensitive priced",
        Some("https://shop.example/sensitive"),
        Some("50 EUR"),
        Sensitivity::Sensitive,
        None,
    )
    .await;
    let no_link = seed_linked(
        &c.deps.store,
        "Priced, no link",
        None,
        Some("70 GBP"),
        Sensitivity::Normal,
        None,
    )
    .await;
    let plain = seed_linked(
        &c.deps.store,
        "Plain unpriced",
        Some("https://shop.example/plain"),
        None,
        Sensitivity::Normal,
        None,
    )
    .await;
    *c.numbered_items.lock().unwrap() = vec![sensitive, no_link, plain];

    let out = FetchLinks
        .call(&json!({"numbers": "all"}), &c)
        .await
        .unwrap();

    assert!(
        out.contains("- #1 \"Sensitive priced\" — skipped, the item is sensitive"),
        "the sensitive reason comes first: {out}"
    );
    assert!(
        out.contains("- #2 \"Priced, no link\" — skipped, no link stored"),
        "the no-link reason comes next: {out}"
    );
    assert_eq!(
        fetcher.urls(),
        vec!["https://shop.example/plain".to_string()],
        "only the plain link was fetched: {out}"
    );
    assert!(
        out.contains("- #3 \"Plain unpriced\" — price 21.50 EUR (stored)"),
        "the plain item was fetched and stored: {out}"
    );
}
