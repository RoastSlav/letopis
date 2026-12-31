//! The page, image and read tests: `fetch_page` (URLs it was not shown, blocked
//! pages, the capped formatting), `show_images` (the range and the recorded picks)
//! and `read_page` (the cap on a big page).

use super::{ctx, ctx_with, seed};
use crate::tools::fetch_page::PAGE_TEXT_CHARS;
use crate::tools::read_page::MAX_TOOL_PAGE_CHARS;
use crate::tools::{FetchPage, ReadPage, ShowImages, Tool};
use letopis_core::change::{ChangeOp, ChangeSet, RunKind};
use letopis_core::error::FetchError;
use letopis_core::item::{ItemKind, Sensitivity};
use letopis_core::pages::{PageBlock, PageScope, PageSection};
use letopis_core::ports::Clock;
use letopis_core::web_page::Page;
use letopis_testkit::FakeClock;
use serde_json::json;

#[tokio::test]
async fn fetch_page_refuses_urls_it_was_not_shown() {
    let c = ctx(Ok(Page {
        url: "https://example.com".into(),
        final_url: "https://example.com".into(),
        title: Some("Example".into()),
        description: None,
        site: None,
        price: None,
        brand: None,
        specs: None,
        text: Some("hi".into()),
    }));

    let err = FetchPage
        .call(&json!({"url": "https://invented.example/x"}), &c)
        .await
        .unwrap_err();

    assert!(err.contains("was not shown"), "{err}");
}

#[tokio::test]
async fn fetch_page_blocked_says_so_plainly() {
    let c = ctx_with(
        Err(FetchError::Blocked { status: 403 }),
        vec![],
        vec!["https://shop.example/bike"],
    );

    let out = FetchPage
        .call(&json!({"url": "https://shop.example/bike"}), &c)
        .await
        .unwrap();

    assert!(out.contains("blocked"), "{out}");
    assert!(out.contains("403"), "{out}");
}

#[tokio::test]
async fn fetch_page_formats_title_description_price_and_cuts_text() {
    let long = "x".repeat(3000);
    let page = Page {
        url: "https://shop.example/bike".into(),
        final_url: "https://shop.example/bike".into(),
        title: Some("Trail bike".into()),
        description: Some("A light trail bike.".into()),
        site: None,
        price: Some(letopis_core::web_page::Price {
            amount: "799.00".into(),
            currency: Some("EUR".into()),
        }),
        brand: None,
        specs: None,
        text: Some(long),
    };
    let c = ctx_with(Ok(page), vec![], vec!["https://shop.example/bike"]);

    let out = FetchPage
        .call(&json!({"url": "https://shop.example/bike"}), &c)
        .await
        .unwrap();

    assert!(out.contains("title: Trail bike"), "{out}");
    assert!(out.contains("description: A light trail bike."), "{out}");
    assert!(out.contains("price: 799.00 EUR"), "{out}");
    // The text is cut to exactly PAGE_TEXT_CHARS characters, char-safely.
    assert!(
        out.ends_with(&"x".repeat(PAGE_TEXT_CHARS)),
        "the text is cut"
    );
    assert!(
        !out.contains(&"x".repeat(PAGE_TEXT_CHARS + 1)),
        "the text is not longer than the cap"
    );
}

#[tokio::test]
async fn show_images_checks_the_range_and_records_picks() {
    let c = ctx_with(
        Err(FetchError::NotFound),
        vec![("aa", Sensitivity::Normal), ("bb", Sensitivity::Normal)],
        vec![],
    );

    let out = ShowImages
        .call(&json!({"numbers": [1, 2, 2]}), &c)
        .await
        .unwrap();
    assert_eq!(out, "ok");
    assert_eq!(*c.shown.lock().unwrap(), vec![1, 2]);

    let err = ShowImages
        .call(&json!({"numbers": [3]}), &c)
        .await
        .unwrap_err();
    assert!(err.contains("not in the list"), "{err}");
    let err = ShowImages
        .call(&json!({"numbers": [0]}), &c)
        .await
        .unwrap_err();
    assert!(err.contains("not in the list"), "{err}");
    let err = ShowImages
        .call(&json!({"numbers": ["1"]}), &c)
        .await
        .unwrap_err();
    assert!(err.contains("whole numbers"), "{err}");
}

/// The `read_page` result is capped like the structural pages in
/// the answer context — a big page is cut and the cut is marked, so one page never
/// fills the whole answer context.
#[tokio::test]
async fn read_page_cuts_a_big_page_and_says_so() {
    let mut c = ctx(Err(FetchError::NotFound));
    let item = seed(
        &c.deps.store,
        ItemKind::Note,
        "a note",
        "the body",
        Sensitivity::Normal,
    )
    .await;
    // Twelve blocks of 132 chars: well past the cap, within the page's own caps.
    let blocks: Vec<PageBlock> = (0..12)
        .map(|_| PageBlock::new("long block ".repeat(12), vec![item]))
        .collect();
    let mut set = ChangeSet::new(RunKind::Page, None);
    set.ops.push(ChangeOp::CreatePage {
        question: "What is the big thing?".to_string(),
        scope: PageScope::Query {
            text: "big thing".to_string(),
        },
        built_in: None,
        sensitivity: Sensitivity::Normal,
        reason: "test fixture".to_string(),
    });
    c.deps
        .store
        .apply(set, FakeClock::new().now())
        .await
        .unwrap();
    let page = c.deps.store.list_pages(false).await.unwrap().remove(0);
    let mut fill = ChangeSet::new(RunKind::Page, None);
    fill.ops.push(ChangeOp::UpdatePage {
        id: page.id,
        question: None,
        sections: vec![PageSection {
            name: "Notes".to_string(),
            blocks,
        }],
        sensitivity: Sensitivity::Normal,
        archived: false,
        refreshed_at: Some(FakeClock::new().now()),
        reason: "test fixture".to_string(),
    });
    c.deps
        .store
        .apply(fill, FakeClock::new().now())
        .await
        .unwrap();
    c.numbered_pages = vec![page.id];

    let out = ReadPage.call(&json!({"number": 1}), &c).await.unwrap();

    assert!(out.contains("(cut)"), "the cut is marked: {out}");
    assert!(
        out.chars().count() <= MAX_TOOL_PAGE_CHARS + "(cut)\n".chars().count(),
        "the result stays within the cap: {}",
        out.chars().count()
    );
    assert!(out.contains("What is the big thing?"), "{out}");
    // The blocks after the cut are gone: fewer block lines than the page holds.
    let block_lines = out
        .lines()
        .filter(|line| line.starts_with("- [Notes]"))
        .count();
    assert!(block_lines < 12, "only the fitting blocks: {block_lines}");
}
