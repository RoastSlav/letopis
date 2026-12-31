//! The inbox count in the menu: the session middleware reads the
//! count only for a `GET` or a `POST` whose `Accept` carries the literal
//! `text/html`; the menu shows it after "Inbox" with a hidden
//! "waiting" — nothing at zero, "99+" above 99; the inbox page's title carries
//! it while something waits and no other page's does; a failed read hides the
//! number and not the page; the chat poll and a HEAD do not read it; the error
//! page shows no number; a press shows the new number; a page answered to a
//! POST carries the badge too.

// Test code fails loudly on broken preconditions (same reason as the api tests' allow).
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "test code fails loudly on broken preconditions; R6's ban is for library code"
)]

mod support;

use axum::http::HeaderValue;
use axum::http::Method;
use axum::http::StatusCode;
use axum::http::header::ACCEPT;
use axum::response::Response;
use jiff::Timestamp;
use letopis_core::attention::AskSurface;
use letopis_core::change::{ChangeOp, ChangeSet, ItemDraft, ItemPatch, RunKind};
use letopis_core::error::StoreError;
use letopis_core::ids::{ItemId, ProposalId};
use letopis_core::item::{ItemKind, Sensitivity};
use letopis_core::ports::{Clock, KnowledgeWrite, ProposalRepo};
use letopis_core::proposal::{NewProposal, ProposalKind};
use letopis_testkit::{Hook, HookedStore};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use support::{App, app, app_with_store, body_text, cookie_form, form_body, login, send};

/// A `GET` with `Accept: text/html` — a request the session middleware reads
/// the count for (a POST whose `Accept` carries it reads too).
async fn html_get(app: &App, token: &str, uri: &str) -> Response {
    let mut request = cookie_form(token, Method::GET, uri, "");
    request
        .headers_mut()
        .insert(ACCEPT, HeaderValue::from_static("text/html"));
    send(&app.router, request).await
}

/// File one item of `kind` titled `title` at `at`; its id.
async fn file(app: &App, kind: ItemKind, title: &str, at: Timestamp) -> ItemId {
    create_draft(app, ItemDraft::new(kind, title), at).await
}

/// File one item from `draft` at `at`; its id.
async fn create_draft(app: &App, draft: ItemDraft, at: Timestamp) -> ItemId {
    let set = ChangeSet {
        run: RunKind::Filing,
        capture: None,
        ops: vec![ChangeOp::Create {
            draft,
            reason: "test fixture".into(),
        }],
        role: None,
        model: None,
    };
    app.store
        .apply(set, at)
        .await
        .expect("the set applies")
        .created(0)
        .expect("the op created an item")
}

/// File one sensitive note titled `title` at `at`; its id.
async fn file_sensitive(app: &App, title: &str, at: Timestamp) -> ItemId {
    let mut draft = ItemDraft::new(ItemKind::Note, title);
    draft.sensitivity = Sensitivity::Sensitive;
    create_draft(app, draft, at).await
}

/// One proposal of `kind` over `evidence` with `change` at `sensitivity`, made at
/// `at`; its id.
async fn proposal(
    app: &App,
    kind: ProposalKind,
    summary: &str,
    evidence: Vec<ItemId>,
    change: ChangeSet,
    sensitivity: Sensitivity,
    at: Timestamp,
) -> ProposalId {
    app.store
        .add_proposal(
            NewProposal {
                kind,
                summary: summary.into(),
                evidence,
                change,
                sensitivity,
                source_run: None,
            },
            at,
        )
        .await
        .expect("the proposal is added")
        .id
}

/// An empty change set — a note-only proposal.
fn no_change() -> ChangeSet {
    ChangeSet::new(RunKind::Tidy, None)
}

/// Record one ask for `item` on `surface` at the clock's time.
async fn ask(app: &App, surface: AskSurface, item: ItemId) {
    letopis_engine::attention::record_ask(&app.state.deps, surface, Some(item), None, None)
        .await
        .expect("the ask is recorded");
}

/// The menu's count for `count`: the small number after the word and the hidden
/// "waiting" word, as the markup carries them.
fn badge(count: u32) -> String {
    format!("nav-count\">{count}<span class=\"nav-count-word\">waiting<")
}

/// 1. The menu counts what waits: two proposals (the sensitive one included —
///    the total covers the hidden cards, because `/inbox` shows a line for each)
///    and one ask stand as one number on every page's menu; the inbox page's
///    title carries it; another page's title stays its own; nothing stands at
///    zero.
#[tokio::test]
async fn the_menu_counts_what_waits() {
    let app = app().await;
    let (token, _csrf) = login(&app).await;
    let now = app.clock.now();
    let plain = file(&app, ItemKind::Note, "plain note", now).await;
    proposal(
        &app,
        ProposalKind::Link,
        "a plain proposal",
        vec![plain],
        no_change(),
        Sensitivity::Normal,
        now,
    )
    .await;
    let secret = file_sensitive(&app, "secret note", now).await;
    proposal(
        &app,
        ProposalKind::Link,
        "a secret proposal",
        vec![secret],
        no_change(),
        Sensitivity::Sensitive,
        now,
    )
    .await;
    let asked = file(&app, ItemKind::Task, "asked task", now).await;
    ask(&app, AskSurface::Review, asked).await;

    let items = body_text(html_get(&app, &token, "/items").await).await;
    assert!(
        items.contains(&badge(3)),
        "the count stands in the menu: {items}"
    );
    assert!(
        !items.contains("<title>("),
        "another page's title stays its own: {items}"
    );

    let inbox = body_text(html_get(&app, &token, "/inbox").await).await;
    assert!(
        inbox.contains("<title>(3) Inbox · Letopis</title>"),
        "the inbox page's title carries it: {inbox}"
    );

    let empty = support::app().await;
    let (token, _csrf) = login(&empty).await;
    let page = body_text(html_get(&empty, &token, "/items").await).await;
    assert!(
        !page.contains("nav-count"),
        "nothing stands at zero: {page}"
    );
}

/// 2. A failed count read hides the number and not the page: the hooked store
///    fails the count's read, the page stands whole without the number.
#[tokio::test]
async fn a_failed_count_hides_the_number_and_not_the_page() {
    let app = app().await;
    let (token, _csrf) = login(&app).await;
    let now = app.clock.now();
    let plain = file(&app, ItemKind::Note, "plain note", now).await;
    proposal(
        &app,
        ProposalKind::Link,
        "a plain proposal",
        vec![plain],
        no_change(),
        Sensitivity::Normal,
        now,
    )
    .await;
    let store = Arc::new(HookedStore::new(app.store.clone(), |name| {
        if name == "open_proposals" {
            Hook::Fail(StoreError::Backend("down in this test".into()))
        } else {
            Hook::Pass
        }
    }));
    let hooked = app_with_store(&app, store);

    let response = html_get(&hooked, &token, "/items").await;
    assert_eq!(response.status(), StatusCode::OK);
    let text = body_text(response).await;
    assert!(!text.contains("nav-count"), "the number hides: {text}");
    assert!(text.contains("Items"), "the page stands: {text}");
}

/// 3. The chat poll and a HEAD do not read the count: the poll
///    carries `*/*` alone and HEAD carries `text/html` — neither reads the
///    ledger (the calls are counted per kind). The positive control at the end:
///    one HTML GET does read — exactly one read of each kind.
#[tokio::test]
async fn the_chat_poll_and_a_head_do_not_read_the_count() {
    let app = app().await;
    let (token, _csrf) = login(&app).await;
    let proposals = Arc::new(AtomicUsize::new(0));
    let asks = Arc::new(AtomicUsize::new(0));
    let proposal_reads = proposals.clone();
    let ask_reads = asks.clone();
    let store = Arc::new(HookedStore::new(app.store.clone(), move |name| {
        if name == "open_proposals" {
            proposal_reads.fetch_add(1, Ordering::SeqCst);
        } else if name == "asks_since" {
            ask_reads.fetch_add(1, Ordering::SeqCst);
        }
        Hook::Pass
    }));
    let hooked = app_with_store(&app, store);

    // The chat poll: a GET carrying `*/*` alone.
    let mut poll = cookie_form(&token, Method::GET, "/chat/messages?after=0&wait=1", "");
    poll.headers_mut()
        .insert(ACCEPT, HeaderValue::from_static("*/*"));
    let _ = send(&hooked.router, poll).await;

    // HEAD: never reads, whatever Accept says.
    let mut head = cookie_form(&token, Method::HEAD, "/items", "");
    head.headers_mut()
        .insert(ACCEPT, HeaderValue::from_static("text/html"));
    let _ = send(&hooked.router, head).await;

    assert_eq!(
        proposals.load(Ordering::SeqCst),
        0,
        "the poll and HEAD did not read the proposals"
    );
    assert_eq!(
        asks.load(Ordering::SeqCst),
        0,
        "neither of them read the asks"
    );

    // The positive control: one HTML GET does read, one read of each kind.
    let _ = html_get(&hooked, &token, "/items").await;
    assert_eq!(
        proposals.load(Ordering::SeqCst),
        1,
        "the HTML GET read the proposals once"
    );
    assert_eq!(
        asks.load(Ordering::SeqCst),
        1,
        "the HTML GET read the asks once"
    );
}

/// 3b. A page answered to a POST carries the badge too: the
///    client add answers 200 with the token page, its `Accept` carries
///    `text/html` as a browser form's does, and the menu counts what waits.
#[tokio::test]
async fn a_page_answered_to_a_post_carries_the_badge() {
    let app = app().await;
    let (token, csrf) = login(&app).await;
    let now = app.clock.now();
    let plain = file(&app, ItemKind::Note, "plain note", now).await;
    proposal(
        &app,
        ProposalKind::Link,
        "a plain proposal",
        vec![plain],
        no_change(),
        Sensitivity::Normal,
        now,
    )
    .await;

    let mut post = cookie_form(
        &token,
        Method::POST,
        "/clients/add",
        &form_body(&[("csrf", &csrf), ("name", "hermes"), ("scope", "read")]),
    );
    post.headers_mut()
        .insert(ACCEPT, HeaderValue::from_static("text/html"));
    let response = send(&app.router, post).await;
    assert_eq!(response.status(), StatusCode::OK);
    let text = body_text(response).await;
    assert!(text.contains("Client hermes added"), "{text}");
    assert!(
        text.contains(&badge(1)),
        "the token page carries the count: {text}"
    );
}

/// 4. The error page carries the session's count: something
///    waits, the read ran, and the 404's menu shows the number every other
///    page shows. The title stays its own and the session's menu stands.
#[tokio::test]
async fn the_error_page_carries_the_session_count() {
    let app = app().await;
    let (token, _csrf) = login(&app).await;
    let now = app.clock.now();
    let plain = file(&app, ItemKind::Note, "plain note", now).await;
    proposal(
        &app,
        ProposalKind::Link,
        "a plain proposal",
        vec![plain],
        no_change(),
        Sensitivity::Normal,
        now,
    )
    .await;

    let response = html_get(&app, &token, "/definitely/not/here").await;
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    let text = body_text(response).await;
    assert!(
        text.contains(&badge(1)),
        "the 404's menu carries the number: {text}"
    );
    assert!(!text.contains("<title>("), "{text}");
    assert!(
        text.contains("action=\"/logout\""),
        "the session's menu stands: {text}"
    );
}

/// 4b. A failed count read leaves the 404 whole without its number: the hooked store fails the count's read, the page
///      still answers 404 with its heading and the session's menu.
#[tokio::test]
async fn a_failed_count_read_leaves_the_404_whole() {
    let app = app().await;
    let (token, _csrf) = login(&app).await;
    let now = app.clock.now();
    let plain = file(&app, ItemKind::Note, "plain note", now).await;
    proposal(
        &app,
        ProposalKind::Link,
        "a plain proposal",
        vec![plain],
        no_change(),
        Sensitivity::Normal,
        now,
    )
    .await;
    let store = Arc::new(HookedStore::new(app.store.clone(), |name| {
        if name == "open_proposals" {
            Hook::Fail(StoreError::Backend("down in this test".into()))
        } else {
            Hook::Pass
        }
    }));
    let hooked = app_with_store(&app, store);

    let response = html_get(&hooked, &token, "/definitely/not/here").await;
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    let text = body_text(response).await;
    assert!(!text.contains("nav-count"), "the number hides: {text}");
    assert!(text.contains("Page not found"), "the page stands: {text}");
    assert!(
        text.contains("action=\"/logout\""),
        "the session's menu stands: {text}"
    );
}

/// 5. A press shows the new number: two wait, Accept takes one away, and the
///    re-rendered page — GET and POST alike — shows one less in the menu and in
///    the title.
#[tokio::test]
async fn a_press_shows_the_new_number() {
    let app = app().await;
    let (token, csrf) = login(&app).await;
    let now = app.clock.now();
    let plain = file(&app, ItemKind::Note, "plain note", now).await;
    let task = file(&app, ItemKind::Task, "a task", now).await;
    let mut change = no_change();
    change.ops.push(ChangeOp::Update {
        id: task,
        patch: ItemPatch {
            title: Some("a renamed task".into()),
            ..ItemPatch::default()
        },
        reason: "the dream found it".into(),
    });
    let first = proposal(
        &app,
        ProposalKind::Stale,
        "the first proposal",
        vec![plain],
        change,
        Sensitivity::Normal,
        now,
    )
    .await;
    proposal(
        &app,
        ProposalKind::Link,
        "the second proposal",
        vec![plain],
        no_change(),
        Sensitivity::Normal,
        now,
    )
    .await;

    let before =
        body_text(send(&app.router, cookie_form(&token, Method::GET, "/inbox", "")).await).await;
    assert!(
        before.contains(&badge(2)),
        "two wait before the press: {before}"
    );
    assert!(
        before.contains("<title>(2) Inbox · Letopis</title>"),
        "{before}"
    );

    let response = send(
        &app.router,
        cookie_form(
            &token,
            Method::POST,
            "/inbox/press",
            &form_body(&[("csrf", &csrf), ("button", &format!("p:{first}:accept"))]),
        ),
    )
    .await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    // the press redirects; the landed page carries the count.
    let after =
        body_text(send(&app.router, cookie_form(&token, Method::GET, "/inbox", "")).await).await;
    assert!(
        after.contains(&badge(1)),
        "one waits after the press: {after}"
    );
    assert!(
        after.contains("<title>(1) Inbox · Letopis</title>"),
        "{after}"
    );
}
