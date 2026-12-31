//! The tools' sensitivity raises: reading `Sensitive` material — a searched item,
//! the user's images, a standing page — raises the answer's sensitivity, so the next
//! request is at least this strict.

use super::tests::{ctx, ctx_with, seed};
use super::{LookUp, ReadPage, ShowImages, Tool};
use letopis_core::change::{ChangeOp, ChangeSet, RunKind};
use letopis_core::error::FetchError;
use letopis_core::item::{ItemKind, Sensitivity};
use letopis_core::pages::PageScope;
use letopis_core::ports::Clock;
use letopis_testkit::FakeClock;
use serde_json::json;

#[tokio::test]
async fn look_up_raises_the_sensitivity_of_sensitive_items() {
    let c = ctx(Err(FetchError::NotFound));
    seed(
        &c.deps.store,
        ItemKind::Note,
        "Garage code",
        "4321",
        Sensitivity::Sensitive,
    )
    .await;

    LookUp.call(&json!({"query": "garage"}), &c).await.unwrap();

    assert_eq!(*c.sensitivity.lock().unwrap(), Sensitivity::Sensitive);
}

#[tokio::test]
async fn look_up_keeps_normal_sensitivity_for_normal_items() {
    let c = ctx(Err(FetchError::NotFound));
    seed(
        &c.deps.store,
        ItemKind::Note,
        "Milk",
        "two litres",
        Sensitivity::Normal,
    )
    .await;

    LookUp.call(&json!({"query": "milk"}), &c).await.unwrap();

    assert_eq!(*c.sensitivity.lock().unwrap(), Sensitivity::Normal);
}

#[tokio::test]
async fn show_images_raises_the_sensitivity_of_the_image_capture() {
    let c = ctx_with(
        Err(FetchError::NotFound),
        vec![("sha-of-secret-photo", Sensitivity::Sensitive)],
        vec![],
    );

    ShowImages.call(&json!({"numbers": [1]}), &c).await.unwrap();

    assert_eq!(*c.sensitivity.lock().unwrap(), Sensitivity::Sensitive);
}

/// Reading a `Sensitive` page raises the answer's sensitivity — the page's text goes into the next request, which must then be at least
/// this strict.
#[tokio::test]
async fn read_page_raises_the_sensitivity_of_a_sensitive_page() {
    let mut c = ctx(Err(FetchError::NotFound));
    let mut set = ChangeSet::new(RunKind::Page, None);
    set.ops.push(ChangeOp::CreatePage {
        question: "What is my private thing?".to_string(),
        scope: PageScope::Query {
            text: "private thing".to_string(),
        },
        built_in: None,
        sensitivity: Sensitivity::Sensitive,
        reason: "test fixture".to_string(),
    });
    c.deps
        .store
        .apply(set, FakeClock::new().now())
        .await
        .unwrap();
    let pages = c.deps.store.list_pages(false).await.unwrap();
    assert_eq!(pages.len(), 1, "the page is there");
    c.numbered_pages = vec![pages[0].id];

    let out = ReadPage.call(&json!({"number": 1}), &c).await.unwrap();

    assert!(out.contains("What is my private thing?"), "{out}");
    assert_eq!(
        *c.sensitivity.lock().unwrap(),
        Sensitivity::Sensitive,
        "the read raised the answer's sensitivity"
    );
}
