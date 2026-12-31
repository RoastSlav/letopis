//! The items list tests: the filtered, paged list over a memory
//! store with real items applied through the store — newest first, the kind,
//! topic and closed filters, the paging links, the sensitivity rule and the
//! nav. The item page's tests arrive with.

// Test code fails loudly on broken preconditions (same reason as the api tests' allow).
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "test code fails loudly on broken preconditions; R6's ban is for library code"
)]

mod support;

use axum::body::Body;
use axum::extract::Request;
use axum::http::Method;
use axum::http::StatusCode;
use axum::http::header::LOCATION;
use jiff::Timestamp;
use letopis_core::capture::{CaptureKind, CaptureSource, NewCapture};
use letopis_core::change::{
    ChangeOp, ChangeSet, CollectionRef, ItemDraft, ItemPatch, ItemRef, Relation, RunKind,
};
use letopis_core::ids::{CaptureId, CollectionId, ItemId, RunId};
use letopis_core::item::{ItemKind, ItemStatus, Provenance, Sensitivity, Strength};
use letopis_core::ports::{CaptureRepo, Clock, ItemRead, KnowledgeWrite};
use letopis_core::repeat::{Repeat, RepeatRule};
use letopis_testkit::{Hook, HookedStore, fixtures};
use letopis_web::auth::totp::{code_at, step_of};
use letopis_web::labels;
use std::io::Write;
use std::sync::{Arc, Mutex};
use support::{
    App, PASSWORD, app, app_with_store, body_text, cookie_form, form_body, login, login_request,
    seed, send, session_cookie_value,
};

/// The page at `uri` for a session.
async fn page(app: &App, token: &str, uri: &str) -> String {
    body_text(send(&app.router, cookie_form(token, Method::GET, uri, "")).await).await
}

/// One minute of 2026-12-08 from 08:00 UTC — the paging order follows `i`.
fn minute(i: u32) -> Timestamp {
    fixtures::ts(&format!("2026-12-08T08:{i:02}:00Z"))
}

/// A run of `run` at `at` with `ops`; the first created item's id.
async fn filed(app: &App, run: RunKind, ops: Vec<ChangeOp>, at: Timestamp) -> ItemId {
    let mut set = ChangeSet::new(run, None);
    set.ops = ops;
    app.store
        .apply(set, at)
        .await
        .expect("the set applies")
        .created(0)
        .expect("the op created an item")
}

/// File one item of `kind` titled `title` with `topics` at `at`; its id.
async fn file(app: &App, kind: ItemKind, title: &str, topics: &[&str], at: Timestamp) -> ItemId {
    filed(
        app,
        RunKind::Filing,
        vec![fixtures::create(kind, title, topics)],
        at,
    )
    .await
}

/// A sensitive note titled `title` with `topics`, due `2026-12-25` at 10:00
/// when `due` is `Some`, filed at `at`; its id.
async fn file_sensitive(
    app: &App,
    title: &str,
    topics: &[&str],
    due: bool,
    at: Timestamp,
) -> ItemId {
    let mut draft = ItemDraft::new(ItemKind::Note, title);
    draft.sensitivity = Sensitivity::Sensitive;
    draft.topics = topics.iter().map(|topic| fixtures::topic(topic)).collect();
    if due {
        draft.due = Some(fixtures::date("2026-12-25"));
        draft.due_time = Some("10:00".parse().expect("a time of day"));
    }
    filed(
        app,
        RunKind::Filing,
        vec![ChangeOp::Create {
            draft,
            reason: "test".into(),
        }],
        at,
    )
    .await
}

/// Mark `id` done at `at` through a user run.
async fn mark_done(app: &App, id: ItemId, at: Timestamp) {
    let mut set = ChangeSet::new(RunKind::User, None);
    set.ops = vec![ChangeOp::Update {
        id,
        patch: ItemPatch {
            status: Some(ItemStatus::Done),
            ..Default::default()
        },
        reason: "test".into(),
    }];
    app.store.apply(set, at).await.expect("the patch applies");
}

/// Turn the session's "show sensitive" on: `303` to `/items`.
async fn turn_sensitive_on(app: &App, token: &str, csrf: &str) {
    let response = send(
        &app.router,
        cookie_form(
            token,
            Method::POST,
            "/session/sensitive",
            &form_body(&[("csrf", csrf), ("on", "1"), ("next", "/items")]),
        ),
    )
    .await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
}

/// A second login: the code of the next step (the first login claimed it).
async fn second_login(app: &App) -> String {
    let code = code_at(seed().bytes(), step_of(app.clock.now().as_second()) + 1);
    let response = send(&app.router, login_request(PASSWORD, &code, "/")).await;
    session_cookie_value(&response).expect("the login set a cookie")
}

/// The count of item-row links (`href="/items/<uuid>"`) on a list page.
fn item_links(text: &str) -> usize {
    text.matches("href=\"/items/").count()
}

/// 1. The list shows the live items newest first, with the kind, the status,
///    the update time and the count line under the filter.
#[tokio::test]
async fn the_list_shows_live_items_newest_first() {
    let app = app().await;
    file(&app, ItemKind::Note, "Oldest", &["car"], minute(0)).await;
    file(&app, ItemKind::Note, "Middle", &["car"], minute(1)).await;
    let newest = file(&app, ItemKind::Task, "Newest", &["ai"], minute(2)).await;
    let (token, _csrf) = login(&app).await;
    let text = page(&app, &token, "/items").await;
    let pos = |needle: &str| {
        text.find(needle)
            .unwrap_or_else(|| panic!("{needle} is on the page"))
    };
    assert!(
        pos("Newest") < pos("Middle") && pos("Middle") < pos("Oldest"),
        "{text}"
    );
    assert!(text.contains("<p>3 items</p>"), "{text}");
    assert!(
        text.contains(&format!("href=\"/items/{newest}\"")),
        "{text}"
    );
    assert!(text.contains(">Task</td>"), "{text}");
    // the task's usual status (open, the kind's first) stands empty,
    // not repeated.
    assert!(!text.contains(">Open</td>"), "{text}");
    assert!(
        text.contains("<td role=\"cell\" data-label=\"Status\" class=\"list-status\"></td>"),
        "{text}"
    );
    // 08:02 UTC in Sofia is 10:02 — the clock's day reads today.
    assert!(
        text.contains("<time datetime=\"2026-12-08T10:02\">today 10:02</time>"),
        "{text}"
    );
}

/// the empty list shows its sentence and no table; one item
/// shows the list and not the sentence.
#[tokio::test]
async fn an_empty_list_shows_its_sentence_and_one_item_shows_the_list() {
    let app = app().await;
    let (token, _csrf) = login(&app).await;
    let text = page(&app, &token, "/items").await;
    assert!(text.contains("<p class=\"empty\">No items yet."), "{text}");
    assert!(
        text.contains("Send Letopis a message and it files what matters here."),
        "{text}"
    );
    assert!(text.contains(">Chat</a>"), "{text}");
    assert!(!text.contains("<table"), "{text}");
    file(&app, ItemKind::Note, "One", &[], minute(0)).await;
    let text = page(&app, &token, "/items").await;
    assert!(text.contains("<table"), "{text}");
    assert!(!text.contains("No items yet."), "{text}");
}

/// a filtered empty list says "No open items match." and offers
/// the finished ones — "No items match." with "Show all" leading to
/// `/items?closed=1` when the closed filter is already on (the finished ones are in the scan, so "all" keeps them).
#[tokio::test]
async fn a_filtered_empty_list_offers_the_finished_or_all() {
    let app = app().await;
    file(&app, ItemKind::Task, "A task", &[], minute(0)).await;
    let (token, _csrf) = login(&app).await;
    let text = page(&app, &token, "/items?kind=note").await;
    assert!(
        text.contains("<p class=\"empty\">No open items match."),
        "{text}"
    );
    assert!(text.contains(">Include finished ones</a>"), "{text}");
    assert!(!text.contains("<table"), "{text}");
    let text = page(&app, &token, "/items?kind=note&closed=1").await;
    assert!(
        text.contains("<p class=\"empty\">No items match."),
        "{text}"
    );
    assert!(
        text.contains("<a href=\"/items?closed=1\">Show all</a>"),
        "{text}"
    );
    assert!(!text.contains("<table"), "{text}");
}

/// only finished items and no filter — the second read
/// finds them, so the sentence says "No open items match." and the finished
/// ones are the link.
#[tokio::test]
async fn only_finished_items_offer_the_finished_filter() {
    let app = app().await;
    let done = file(&app, ItemKind::Task, "A task", &[], minute(0)).await;
    mark_done(&app, done, minute(1)).await;
    let (token, _csrf) = login(&app).await;
    let text = page(&app, &token, "/items").await;
    assert!(
        text.contains("<p class=\"empty\">No open items match."),
        "{text}"
    );
    assert!(text.contains(">Include finished ones</a>"), "{text}");
    assert!(!text.contains("<table"), "{text}");
}

/// an offset past the end says "No more items." with the
/// way back to the first ones — the filters stay in the link.
#[tokio::test]
async fn an_offset_past_the_end_says_no_more_items() {
    let app = app().await;
    file(&app, ItemKind::Note, "One", &[], minute(0)).await;
    let (token, _csrf) = login(&app).await;
    let text = page(&app, &token, "/items?kind=note&offset=50").await;
    assert!(text.contains("<p class=\"empty\">No more items."), "{text}");
    assert!(
        text.contains("<a href=\"/items?kind=note\">Back to the first ones</a>"),
        "{text}"
    );
    assert!(!text.contains("<table"), "{text}");
}

/// the second read runs only over an empty first read —
/// one query when the list has rows, and the empty list's second query carries
/// `include_closed` with `limit: 1`.
#[tokio::test]
async fn the_second_read_runs_only_over_an_empty_first_read() {
    let app = app().await;
    let store = Arc::new(HookedStore::new(app.store.clone(), |_| Hook::Pass));
    let hooked = app_with_store(&app, store.clone());
    let (token, _csrf) = login(&app).await;
    let text = page(&hooked, &token, "/items").await;
    assert!(text.contains("No items yet."), "{text}");
    let queries = store.item_queries();
    assert_eq!(queries.len(), 2, "{queries:?}");
    assert!(queries[1].include_closed, "{:?}", queries[1]);
    assert_eq!(queries[1].limit, 1, "{:?}", queries[1]);
    file(&app, ItemKind::Note, "One", &[], minute(0)).await;
    let text = page(&hooked, &token, "/items").await;
    assert!(text.contains("<table"), "{text}");
    assert_eq!(store.item_queries().len(), 3, "{:?}", store.item_queries());
}

/// 2. The kind filter narrows the list; the options are `All` plus one per
///    [`ItemKind::ALL`] entry (from the enum).
#[tokio::test]
async fn kind_filter_narrows_and_the_options_come_from_the_kinds() {
    let app = app().await;
    file(&app, ItemKind::Task, "A task", &[], minute(0)).await;
    file(&app, ItemKind::Note, "A note", &[], minute(1)).await;
    let (token, _csrf) = login(&app).await;
    let text = page(&app, &token, "/items?kind=task").await;
    for kind in ItemKind::ALL {
        assert!(
            text.contains(&format!("value=\"{}\"", kind.as_str())),
            "{text}"
        );
    }
    // Two `All` options (kind and topic) plus one per kind.
    assert_eq!(
        text.matches("<option").count(),
        ItemKind::ALL.len() + 2,
        "{text}"
    );
    // A bool attribute renders bare or absent, never `selected="false"`.
    assert!(!text.contains("selected=\"false\""), "{text}");
    assert!(text.contains(">A task</a>"), "{text}");
    assert!(!text.contains(">A note</a>"), "{text}");
}

/// the filter options carry the plain label as their text
/// and the raw enum name as their value — the form reads plain words, the query
/// stays raw — and the closed box reads "Include finished ones" like the
/// empty-state link.
#[tokio::test]
async fn the_filter_options_carry_labels_and_raw_values() {
    let app = app().await;
    let (token, _csrf) = login(&app).await;
    let text = page(&app, &token, "/items").await;
    for entry in ItemKind::ALL {
        assert!(
            text.contains(&format!("value=\"{}\"", entry.as_str())),
            "{text}"
        );
        assert!(
            text.contains(&format!(">{}<", labels::item_kind(entry))),
            "{text}"
        );
    }
    assert!(text.contains(">Include finished ones<"), "{text}");
}

/// 3. The topic filter narrows the list to the items carrying the topic.
#[tokio::test]
async fn topic_filter_narrows() {
    let app = app().await;
    file(&app, ItemKind::Note, "On the car", &["car"], minute(0)).await;
    file(&app, ItemKind::Note, "On the bike", &["bike"], minute(1)).await;
    let (token, _csrf) = login(&app).await;
    let text = page(&app, &token, "/items?topic=car").await;
    assert!(text.contains(">On the car</a>"), "{text}");
    assert!(!text.contains(">On the bike</a>"), "{text}");
}

/// 4. The `closed` checkbox (exactly `1`) includes finished items; the default
///    list leaves them out.
#[tokio::test]
async fn closed_includes_done_items() {
    let app = app().await;
    file(&app, ItemKind::Task, "Running", &[], minute(0)).await;
    let done = file(&app, ItemKind::Task, "Finished", &[], minute(1)).await;
    mark_done(&app, done, minute(2)).await;
    let (token, _csrf) = login(&app).await;
    let text = page(&app, &token, "/items").await;
    assert!(text.contains(">Running</a>"), "{text}");
    assert!(!text.contains(">Finished</a>"), "{text}");
    assert!(text.contains("<p>1 item</p>"), "{text}");
    let text = page(&app, &token, "/items?closed=1").await;
    assert!(text.contains(">Finished</a>"), "{text}");
    assert!(text.contains(">Done</td>"), "{text}");
    assert!(
        text.contains("<p>2 items <a href=\"/items\">Clear</a></p>"),
        "{text}"
    );
}

/// 5. The `Newer` and next links keep the current kind, topic and closed.
#[tokio::test]
async fn paging_keeps_the_filters() {
    let app = app().await;
    for i in 0..60 {
        file(
            &app,
            ItemKind::Note,
            &format!("Note {i}"),
            &["car"],
            minute(i),
        )
        .await;
    }
    let (token, _csrf) = login(&app).await;
    let second = page(
        &app,
        &token,
        "/items?kind=note&topic=car&closed=1&offset=50",
    )
    .await;
    assert!(
        second.contains("href=\"/items?kind=note&amp;topic=car&amp;closed=1\">Newer</a>"),
        "{second}"
    );
    let first = page(&app, &token, "/items?kind=note&topic=car&closed=1").await;
    assert!(
        first.contains("href=\"/items?kind=note&amp;topic=car&amp;closed=1&amp;offset=50\""),
        "{first}"
    );
}

/// 6. A non-ASCII topic link is percent-encoded; the encoded filter reads back.
#[tokio::test]
async fn a_non_ascii_topic_link_is_percent_encoded() {
    let app = app().await;
    file(&app, ItemKind::Note, "Колата", &["колата"], minute(0)).await;
    let (token, _csrf) = login(&app).await;
    let text = page(&app, &token, "/items").await;
    assert!(
        text.contains("href=\"/items?topic=%D0%BA%D0%BE%D0%BB%D0%B0%D1%82%D0%B0\""),
        "{text}"
    );
    let filtered = page(
        &app,
        &token,
        "/items?topic=%D0%BA%D0%BE%D0%BB%D0%B0%D1%82%D0%B0",
    )
    .await;
    assert!(filtered.contains(">Колата</a>"), "{filtered}");
}

/// 7. An unknown kind or topic is the 400 of its own: the page carries the
///    handler's fixed sentence as the reason, never the
///    query value.
#[tokio::test]
async fn an_unknown_kind_or_topic_is_400() {
    let app = app().await;
    let (token, _csrf) = login(&app).await;
    let response = send(
        &app.router,
        cookie_form(&token, Method::GET, "/items?kind=nope", ""),
    )
    .await;
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    let text = body_text(response).await;
    assert!(text.contains("That did not work"), "{text}");
    assert!(text.contains("Unknown kind."), "{text}");
    assert!(!text.contains("nope"), "{text}");
    let response = send(
        &app.router,
        cookie_form(&token, Method::GET, "/items?topic=!!!", ""),
    )
    .await;
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    let text = body_text(response).await;
    assert!(text.contains("That did not work"), "{text}");
    assert!(text.contains("Bad topic."), "{text}");
    assert!(!text.contains("!!!"), "{text}");
}

/// 8. A garbage offset reads as 0: the newest page comes back.
#[tokio::test]
async fn garbage_offset_is_zero() {
    let app = app().await;
    file(&app, ItemKind::Note, "Old", &[], minute(0)).await;
    file(&app, ItemKind::Note, "New", &[], minute(1)).await;
    let (token, _csrf) = login(&app).await;
    let text = page(&app, &token, "/items?offset=abc").await;
    assert!(text.contains(">New</a>"), "{text}");
    assert!(text.contains(">Old</a>"), "{text}");
    assert!(text.contains("<p>2 items</p>"), "{text}");
    let text = page(&app, &token, "/items?offset=-5").await;
    assert!(text.contains("<p>2 items</p>"), "{text}");
}

/// 9. The paging: 60 items, page one shows 50 with a next link at offset 50,
///    page two has the 10 left and a `Newer` link at offset 0.
#[tokio::test]
async fn paging_shows_50_then_a_next_link_with_the_offset() {
    let app = app().await;
    for i in 0..60 {
        file(&app, ItemKind::Note, &format!("Note {i}"), &[], minute(i)).await;
    }
    let (token, _csrf) = login(&app).await;
    let first = page(&app, &token, "/items").await;
    assert_eq!(item_links(&first), 50, "{first}");
    assert!(first.contains("<p>50 newest items</p>"), "{first}");
    assert!(first.contains("href=\"/items?offset=50\""), "{first}");
    assert!(first.contains(">Older</a>"), "{first}");
    assert!(!first.contains(">Next</a>"), "{first}");
    let second = page(&app, &token, "/items?offset=50").await;
    assert_eq!(item_links(&second), 10, "{second}");
    assert!(second.contains("<p>Items 51 to 60</p>"), "{second}");
    assert!(second.contains(">Newer</a>"), "{second}");
    assert!(second.contains("<a href=\"/items\">Newer</a>"), "{second}");
    assert!(!second.contains(">Next</a>"), "{second}");
}

/// 10. A sensitive item is hidden by default: the marker stands in for the
///     title, no link, no topics, no due date; kind, status and update stay.
#[tokio::test]
async fn a_sensitive_item_is_hidden_in_the_list_by_default() {
    let app = app().await;
    let secret = file_sensitive(&app, "secret title", &["hidden-topic"], true, minute(0)).await;
    file(&app, ItemKind::Note, "visible", &[], minute(1)).await;
    let (token, _csrf) = login(&app).await;
    let text = page(&app, &token, "/items").await;
    assert!(text.contains("[sensitive — hidden]"), "{text}");
    assert!(!text.contains("secret title"), "{text}");
    assert!(
        !text.contains(&format!("href=\"/items/{secret}\"")),
        "{text}"
    );
    assert!(!text.contains("hidden-topic"), "{text}");
    assert!(!text.contains("2026-12-25"), "{text}");
    // The non-content cells stay; the clock's day reads today. the note's usual status (open) stands empty, not repeated.
    assert!(text.contains(">Note</td>"), "{text}");
    assert!(!text.contains(">Open</td>"), "{text}");
    assert!(
        text.contains("<td role=\"cell\" data-label=\"Status\" class=\"list-status\"></td>"),
        "{text}"
    );
    assert!(
        text.contains("<time datetime=\"2026-12-08T10:00\">today 10:00</time>"),
        "{text}"
    );
}

/// 11. The session's toggle reveals the sensitive item for that session only.
#[tokio::test]
async fn shown_when_the_session_turns_it_on() {
    let app = app().await;
    let secret = file_sensitive(&app, "secret title", &["hidden-topic"], true, minute(0)).await;
    let (token, csrf) = login(&app).await;
    turn_sensitive_on(&app, &token, &csrf).await;
    let text = page(&app, &token, "/items").await;
    assert!(text.contains("secret title"), "{text}");
    assert!(
        text.contains(&format!("href=\"/items/{secret}\"")),
        "{text}"
    );
    assert!(text.contains(">hidden-topic</a>"), "{text}");
    assert!(text.contains("2026-12-25 10:00"), "{text}");
    assert!(!text.contains("[sensitive — hidden]"), "{text}");
}

/// 12. No item field reaches the page unescaped: the title's markup is
///     escaped, and the topic normalizes to its slug (`<b>` leaves `b`).
#[tokio::test]
async fn list_fields_are_escaped() {
    let app = app().await;
    file(
        &app,
        ItemKind::Note,
        "<script>alert(1)</script>",
        &["<b>"],
        minute(0),
    )
    .await;
    let (token, _csrf) = login(&app).await;
    let text = page(&app, &token, "/items").await;
    assert!(
        text.contains("&lt;script&gt;alert(1)&lt;/script&gt;"),
        "{text}"
    );
    assert!(!text.contains("<script>"), "{text}");
    assert!(!text.contains("<b>"), "{text}");
    assert!(text.contains(">b</a>"), "{text}");
}

/// 13. The items route needs a session: without a cookie it redirects to the
///     login page (the `PROTECTED` table in `auth_http.rs` lists it too).
#[tokio::test]
async fn items_routes_need_a_session() {
    let app = app().await;
    let request = Request::builder()
        .method(Method::GET)
        .uri("/items")
        .body(Body::empty())
        .unwrap();
    let response = send(&app.router, request).await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    assert!(
        response.headers()[LOCATION]
            .to_str()
            .unwrap()
            .starts_with("/login"),
        "{response:?}"
    );
}

/// 14. The nav carries the Items link: active on the list, a plain link elsewhere.
#[tokio::test]
async fn the_nav_has_an_items_link() {
    let app = app().await;
    file(&app, ItemKind::Note, "One", &[], minute(0)).await;
    let (token, _csrf) = login(&app).await;
    let text = page(&app, &token, "/items").await;
    assert!(
        text.contains("href=\"/items\" aria-current=\"page\""),
        "{text}"
    );
    let status = page(&app, &token, "/").await;
    assert!(status.contains("href=\"/items\""), "{status}");
    assert!(!status.contains("href=\"/items\" aria-current"), "{status}");
}

/// 15. The topic dropdown omits a topic only sensitive items carry while the
///     toggle is off: absent from the options and from the whole body; a topic
///     shared with a normal item is listed.
#[tokio::test]
async fn the_topic_dropdown_omits_topics_only_sensitive_items_carry_while_the_toggle_is_off() {
    let app = app().await;
    file_sensitive(
        &app,
        "secret",
        &["secret-topic", "shared"],
        false,
        minute(0),
    )
    .await;
    file(&app, ItemKind::Note, "normal", &["shared"], minute(1)).await;
    let (token, _csrf) = login(&app).await;
    let text = page(&app, &token, "/items").await;
    assert!(text.contains("value=\"shared\""), "{text}");
    assert!(!text.contains("secret-topic"), "{text}");
    assert!(text.contains("[sensitive — hidden]"), "{text}");
}

/// 16. The topic dropdown lists every topic when the toggle is on — for that
///     session only: a second session still hides the sensitive-only topic.
#[tokio::test]
async fn the_topic_dropdown_lists_every_topic_when_the_toggle_is_on() {
    let app = app().await;
    file_sensitive(
        &app,
        "secret",
        &["secret-topic", "shared"],
        false,
        minute(0),
    )
    .await;
    file(&app, ItemKind::Note, "normal", &["shared"], minute(1)).await;
    let (token, csrf) = login(&app).await;
    turn_sensitive_on(&app, &token, &csrf).await;
    let text = page(&app, &token, "/items").await;
    assert!(text.contains("value=\"secret-topic\""), "{text}");
    let token_b = second_login(&app).await;
    let text_b = page(&app, &token_b, "/items").await;
    assert!(!text_b.contains("secret-topic"), "{text_b}");
}

/// 17. The filter form is the reusable `form.filters` row and the `closed`
///     checkbox sits inside its label — the box before the text on the same
///     line.
#[tokio::test]
async fn the_filter_form_is_a_filters_row_with_the_checkbox_in_its_label() {
    let app = app().await;
    let (token, _csrf) = login(&app).await;
    let text = page(&app, &token, "/items").await;
    assert!(
        text.contains("<form method=\"get\" action=\"/items\" class=\"filters\">"),
        "{text}"
    );
    assert!(
        text.contains("<label><input type=\"checkbox\" name=\"closed\""),
        "{text}"
    );
}

/// One saved capture: `raw` text of `sensitivity`, with `imported_from` when
/// given, said at `at`; its id.
async fn save_capture(
    app: &App,
    raw: &str,
    at: Timestamp,
    sensitivity: Sensitivity,
    imported_from: Option<&str>,
) -> CaptureId {
    app.store
        .save_capture(
            NewCapture {
                source: CaptureSource::Discord,
                kind: CaptureKind::Text,
                raw_text: raw.to_string(),
                files: Vec::new(),
                said_at: at,
                channel: None,
                imported_from: imported_from.map(str::to_string),
                sensitivity,
            },
            at,
        )
        .await
        .expect("the capture saves")
        .id
}

/// One `Create` of `draft` at `at`, the set's capture `capture` attached; the
/// item's id.
async fn filed_draft(
    app: &App,
    draft: ItemDraft,
    capture: Option<CaptureId>,
    at: Timestamp,
) -> ItemId {
    let mut set = ChangeSet::new(RunKind::Filing, capture);
    set.ops = vec![ChangeOp::Create {
        draft,
        reason: "test".into(),
    }];
    app.store
        .apply(set, at)
        .await
        .expect("the set applies")
        .created(0)
        .expect("the op created an item")
}

/// One `Create` of `title` at `at` through a filing run; its run and item ids.
async fn filed_run(app: &App, title: &str, at: Timestamp) -> (RunId, ItemId) {
    let mut set = ChangeSet::new(RunKind::Filing, None);
    set.ops = vec![fixtures::create(ItemKind::Note, title, &[])];
    let applied = app.store.apply(set, at).await.expect("the set applies");
    (
        applied.run,
        applied.created(0).expect("the op created an item"),
    )
}

/// The last 8 hex characters of an id.
fn short_of(id: impl std::fmt::Display) -> String {
    id.to_string().chars().skip(28).collect()
}

/// The page text with every hidden input out: machine fields (csrf, base,
/// `next`), never shown content.
fn without_hidden_inputs(text: &str) -> String {
    let mut out = String::new();
    let mut rest = text;
    while let Some(start) = rest.find("<input type=\"hidden\"") {
        out.push_str(&rest[..start]);
        match rest[start..].find('>') {
            Some(end) => rest = &rest[start + end + 1..],
            None => rest = "",
        }
    }
    out.push_str(rest);
    out
}

/// 18. The item page shows every set field (order): the title, the one
///     line of kind, the status tag, due with its time, project and person;
///     then the body; then Details with strength, repeat, waiting on, price,
///     link (a real link, shown without the scheme), aliases, the acquired and
///     warranty dates and topics; then the closed record part with provenance,
///     origin, dormant, sensitivity, created and updated.
#[tokio::test]
async fn an_item_page_shows_every_set_field() {
    let app = app().await;
    let project = file(&app, ItemKind::Project, "The car", &[], minute(0)).await;
    let person = file(&app, ItemKind::Person, "Ivan", &[], minute(1)).await;
    let mut draft = ItemDraft::new(ItemKind::Intention, "Learn the bagpipes");
    draft.body = "Three lessons a week.".into();
    draft.url = Some("https://example.com/pipes".into());
    draft.price = Some("79 €".into());
    draft.strength = Some(Strength::Planned);
    draft.due = Some(fixtures::date("2026-12-25"));
    draft.due_time = Some("10:00".parse().expect("a time of day"));
    draft.repeat = Some(Repeat {
        rule: RepeatRule::Yearly,
        end: None,
        lead_days: None,
    });
    draft.acquired = Some(fixtures::date("2024-05-01"));
    draft.warranty_until = Some(fixtures::date("2026-05-01"));
    draft.waiting_on = Some("a quiet room".into());
    draft.aliases = vec!["bagpipe lessons".into()];
    draft.project = Some(ItemRef::Existing(project));
    draft.person = Some(ItemRef::Existing(person));
    draft.topics = vec![fixtures::topic("music")];
    draft.provenance = Provenance::Stated;
    draft.dormant = true;
    let id = filed_draft(&app, draft, None, minute(2)).await;
    let (token, _csrf) = login(&app).await;
    let text = page(&app, &token, &format!("/items/{id}")).await;
    assert!(text.contains("<dl class=\"fields\">"), "{text}");
    assert!(text.contains("<h1>Learn the bagpipes</h1>"), "{text}");
    assert!(
        text.contains("Intention · <span class=\"tag\">Open</span>"),
        "{text}"
    );
    assert!(text.contains(">planned</dd>"), "{text}");
    assert!(text.contains("2026-12-25 10:00"), "{text}");
    assert!(text.contains("rule: yearly"), "{text}");
    assert!(text.contains("2024-05-01"), "{text}");
    assert!(text.contains("2026-05-01"), "{text}");
    assert!(text.contains("a quiet room"), "{text}");
    assert!(text.contains("79 €"), "{text}");
    assert!(
        text.contains("<a href=\"https://example.com/pipes\" rel=\"noopener noreferrer\">example.com/pipes</a>"),
        "{text}"
    );
    assert!(text.contains("bagpipe lessons"), "{text}");
    assert!(text.contains(">stated</dd>"), "{text}");
    assert!(text.contains(">said</dd>"), "{text}");
    assert!(text.contains("<dd>yes</dd>"), "{text}");
    assert!(text.contains(">normal</dd>"), "{text}");
    assert!(
        text.contains(&format!("href=\"/items/{project}\">The car</a>")),
        "{text}"
    );
    assert!(
        text.contains(&format!("href=\"/items/{person}\">Ivan</a>")),
        "{text}"
    );
    assert!(
        text.contains("<a href=\"/items?topic=music\">music</a>"),
        "{text}"
    );
    assert!(text.contains("today 10:02"), "{text}");
    assert!(text.contains("Three lessons a week."), "{text}");
}

/// The one collection in the store, by id.
async fn only_collection(app: &App) -> CollectionId {
    app.store
        .collections()
        .await
        .expect("the collections read")
        .first()
        .expect("one collection")
        .0
        .id
}

/// A `Tidy` run of `ops` at `at`, applied through the store.
async fn tidy(app: &App, at: Timestamp, ops: Vec<ChangeOp>) {
    let mut set = ChangeSet::new(RunKind::Tidy, None);
    set.ops = ops;
    app.store.apply(set, at).await.expect("the set applies");
}

/// 20. The Collections section hides a collection the session does not show: a `Sensitive` member raises the collection, so its name is the
///     marker with the toggle off and the name with it on.
#[tokio::test]
async fn a_collection_the_session_does_not_show_hides_its_name() {
    let app = app().await;
    let item = file(&app, ItemKind::Note, "The car", &[], minute(0)).await;
    tidy(
        &app,
        minute(1),
        vec![
            ChangeOp::CreateCollection {
                name: "Secret things".into(),
                sensitivity: Sensitivity::Normal,
                reason: "they belong together".into(),
            },
            ChangeOp::AddToCollection {
                collection: CollectionRef::New(0),
                item: ItemRef::Existing(item),
                sensitivity: Sensitivity::Sensitive,
                reason: "in it".into(),
            },
        ],
    )
    .await;
    let (token, csrf) = login(&app).await;
    let text = page(&app, &token, &format!("/items/{item}")).await;
    assert!(text.contains("<h2>Collections</h2>"), "{text}");
    assert!(!text.contains("Secret things"), "{text}");
    assert!(text.contains("[sensitive — hidden]"), "{text}");
    turn_sensitive_on(&app, &token, &csrf).await;
    let shown = page(&app, &token, &format!("/items/{item}")).await;
    assert!(shown.contains("Secret things"), "{shown}");
}

/// 21. A collection raised after its rows were written hides too: the
///     collection was `Normal` when the item went in, a `Sensitive` member raises
///     it, and the item's Collections line and history row follow the current
///     level — the marker with the toggle off, the name and the reason with it on.
#[tokio::test]
async fn a_collection_raised_after_the_rows_hide_too() {
    let app = app().await;
    let item = file(&app, ItemKind::Note, "The car", &[], minute(0)).await;
    // A `Normal` collection with the item in it: the rows are written while it is.
    tidy(
        &app,
        minute(1),
        vec![
            ChangeOp::CreateCollection {
                name: "Secret things".into(),
                sensitivity: Sensitivity::Normal,
                reason: "they belong together".into(),
            },
            ChangeOp::AddToCollection {
                collection: CollectionRef::New(0),
                item: ItemRef::Existing(item),
                sensitivity: Sensitivity::Normal,
                reason: "in it".into(),
            },
        ],
    )
    .await;
    let (token, csrf) = login(&app).await;
    let before = page(&app, &token, &format!("/items/{item}")).await;
    assert!(before.contains("Secret things"), "{before}");
    assert!(before.contains("in it"), "{before}");
    // A sensitive member raises the collection: the rows written while it was
    // `Normal` now follow its current level.
    let secret = file_sensitive(&app, "Blood pressure", &[], false, minute(2)).await;
    let held = only_collection(&app).await;
    tidy(
        &app,
        minute(3),
        vec![ChangeOp::AddToCollection {
            collection: CollectionRef::Existing(held),
            item: ItemRef::Existing(secret),
            sensitivity: Sensitivity::Normal,
            reason: "also in it".into(),
        }],
    )
    .await;
    let after = page(&app, &token, &format!("/items/{item}")).await;
    assert!(!after.contains("Secret things"), "{after}");
    assert!(!after.contains("in it"), "{after}");
    turn_sensitive_on(&app, &token, &csrf).await;
    let shown = page(&app, &token, &format!("/items/{item}")).await;
    assert!(shown.contains("Secret things"), "{shown}");
    assert!(shown.contains("in it"), "{shown}");
}

/// 19. A non-uuid or unknown id is the plain 404.
#[tokio::test]
async fn an_unknown_or_malformed_id_is_404() {
    let app = app().await;
    let (token, _csrf) = login(&app).await;
    let response = send(
        &app.router,
        cookie_form(&token, Method::GET, "/items/not-a-uuid", ""),
    )
    .await;
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    let text = body_text(response).await;
    assert!(text.contains("Page not found"), "{text}");
    let unknown = ItemId::new();
    let response = send(
        &app.router,
        cookie_form(&token, Method::GET, &format!("/items/{unknown}"), ""),
    )
    .await;
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    let text = body_text(response).await;
    assert!(text.contains("Page not found"), "{text}");
}

/// 20. The item route needs a session: without a cookie it redirects to the
///     login page (the `PROTECTED` table in `auth_http.rs` lists it too).
#[tokio::test]
async fn item_route_needs_a_session() {
    let app = app().await;
    let request = Request::builder()
        .method(Method::GET)
        .uri(format!("/items/{}", ItemId::new()))
        .body(Body::empty())
        .unwrap();
    let response = send(&app.router, request).await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    assert!(
        response.headers()[LOCATION]
            .to_str()
            .unwrap()
            .starts_with("/login"),
        "{response:?}"
    );
}

/// 21. Links show both directions with their titles: an outgoing link reads
///     `relation → title`, an incoming one `← title`, each linking to the
///     other item's page.
#[tokio::test]
async fn links_show_both_directions_with_titles() {
    let app = app().await;
    let a = file(&app, ItemKind::Note, "Main", &[], minute(0)).await;
    let b = file(&app, ItemKind::Note, "About target", &[], minute(1)).await;
    let c = file(&app, ItemKind::Note, "For source", &[], minute(2)).await;
    let mut set = ChangeSet::new(RunKind::Tidy, None);
    set.ops = vec![
        ChangeOp::Link {
            from: ItemRef::Existing(a),
            to: ItemRef::Existing(b),
            relation: Relation::About,
            reason: "about".into(),
        },
        ChangeOp::Link {
            from: ItemRef::Existing(c),
            to: ItemRef::Existing(a),
            relation: Relation::For,
            reason: "for".into(),
        },
    ];
    app.store
        .apply(set, minute(3))
        .await
        .expect("the links apply");
    let (token, _csrf) = login(&app).await;
    let text = page(&app, &token, &format!("/items/{a}")).await;
    assert!(
        text.contains(&format!("about → <a href=\"/items/{b}\">About target</a>")),
        "{text}"
    );
    // The incoming row keeps its relation word: `for ←`, not a bare arrow.
    assert!(
        text.contains(&format!("for ← <a href=\"/items/{c}\">For source</a>")),
        "{text}"
    );
}

/// 22. Project, person and topics are links to their pages and to the topic
///     filter.
#[tokio::test]
async fn project_person_and_topics_are_links() {
    let app = app().await;
    let project = file(&app, ItemKind::Project, "Home lab", &[], minute(0)).await;
    let person = file(&app, ItemKind::Person, "Ivan", &[], minute(1)).await;
    let mut draft = ItemDraft::new(ItemKind::Task, "Fix the pump");
    draft.project = Some(ItemRef::Existing(project));
    draft.person = Some(ItemRef::Existing(person));
    draft.topics = vec![fixtures::topic("car")];
    let id = filed_draft(&app, draft, None, minute(2)).await;
    let (token, _csrf) = login(&app).await;
    let text = page(&app, &token, &format!("/items/{id}")).await;
    assert!(
        text.contains(&format!("<a href=\"/items/{project}\">Home lab</a>")),
        "{text}"
    );
    assert!(
        text.contains(&format!("<a href=\"/items/{person}\">Ivan</a>")),
        "{text}"
    );
    assert!(
        text.contains("<a href=\"/items?topic=car\">car</a>"),
        "{text}"
    );
}

/// 23. The source captures show their text cut to 1000 characters in
///     `<details>`: source, local said time, import origin; the tail beyond
///     the cut is absent.
#[tokio::test]
async fn source_captures_show_their_text_cut_in_details() {
    let app = app().await;
    let long = format!("{}TAIL", "word ".repeat(300));
    let first = save_capture(&app, "car stuff", minute(0), Sensitivity::Normal, None).await;
    let second = save_capture(
        &app,
        &long,
        minute(1),
        Sensitivity::Normal,
        Some("Telegram export"),
    )
    .await;
    let id = filed_draft(
        &app,
        ItemDraft::new(ItemKind::Note, "Car stuff"),
        Some(first),
        minute(2),
    )
    .await;
    let mut set = ChangeSet::new(RunKind::User, Some(second));
    set.ops = vec![ChangeOp::Update {
        id,
        patch: ItemPatch {
            body: Some("checked".into()),
            ..Default::default()
        },
        reason: "checked".into(),
    }];
    app.store
        .apply(set, minute(3))
        .await
        .expect("the update applies");
    let (token, _csrf) = login(&app).await;
    let text = page(&app, &token, &format!("/items/{id}")).await;
    assert_eq!(text.matches("<details>").count(), 2, "{text}");
    assert!(text.contains("Source: discord"), "{text}");
    // 08:00 UTC in Sofia is 10:00.
    assert!(text.contains("2026-12-08 10:00"), "{text}");
    assert!(text.contains("Telegram export"), "{text}");
    assert!(text.contains("word word"), "{text}");
    assert!(text.contains("…"), "{text}");
    assert!(!text.contains("TAIL"), "{text}");
}

/// 24. The item's url is text, never a link: a model-supplied `javascript:`
///     URL appears escaped and no `href` starts with it.
#[tokio::test]
async fn the_url_is_text_not_a_link() {
    let app = app().await;
    let mut draft = ItemDraft::new(ItemKind::Note, "Bad link");
    draft.url = Some("javascript:alert(1)".into());
    let id = filed_draft(&app, draft, None, minute(0)).await;
    let (token, _csrf) = login(&app).await;
    let text = page(&app, &token, &format!("/items/{id}")).await;
    assert!(text.contains("javascript:alert(1)"), "{text}");
    assert!(!text.contains("href=\"javascript"), "{text}");
}

/// 25. The body is rendered Markdown in a `div.md`: bold becomes `<strong>`,
///     the script tag stays escaped text, the page `<title>` never holds the
///     body and the served stylesheet carries the `.md` rules; a sensitive
///     item shows only the notice until the toggle is on, then the rendered
///     body.
#[tokio::test]
async fn the_body_is_rendered_markdown_and_escaped() {
    let app = app().await;
    let mut draft = ItemDraft::new(ItemKind::Note, "Body test");
    draft.body = "**bold** <script>x</script>".into();
    let id = filed_draft(&app, draft, None, minute(0)).await;
    let (token, csrf) = login(&app).await;
    let text = page(&app, &token, &format!("/items/{id}")).await;
    assert!(text.contains("<div class=\"md\">"), "{text}");
    assert!(text.contains("<strong>bold</strong>"), "{text}");
    assert!(text.contains("&lt;script&gt;"), "{text}");
    assert!(!text.contains("<script>x</script>"), "{text}");
    let title = text
        .split_once("<title>")
        .and_then(|(_, rest)| rest.split_once("</title>"))
        .map(|(title, _)| title)
        .unwrap_or("");
    assert!(
        !title.contains("bold") && !title.contains("script"),
        "{text}"
    );
    let css = body_text(
        send(
            &app.router,
            Request::builder()
                .method(Method::GET)
                .uri("/static/app.css")
                .body(Body::empty())
                .unwrap(),
        )
        .await,
    )
    .await;
    assert!(css.contains(".md pre"), "{css}");
    assert!(css.contains(".md code"), "{css}");
    assert!(css.contains(".md blockquote"), "{css}");
    // The sensitive item: the notice alone with the toggle off, the rendered
    // body with it on.
    let mut secret = ItemDraft::new(ItemKind::Note, "secret title");
    secret.sensitivity = Sensitivity::Sensitive;
    secret.body = "**secret bold** <script>y</script>".into();
    let secret_id = filed_draft(&app, secret, None, minute(1)).await;
    let off = page(&app, &token, &format!("/items/{secret_id}")).await;
    assert!(off.contains("<h1>A sensitive item</h1>"), "{off}");
    assert!(!off.contains("secret title"), "{off}");
    assert!(!off.contains("secret bold"), "{off}");
    turn_sensitive_on(&app, &token, &csrf).await;
    let on = page(&app, &token, &format!("/items/{secret_id}")).await;
    assert!(on.contains("<strong>secret bold</strong>"), "{on}");
    assert!(!on.contains("<script>y</script>"), "{on}");
}

/// 25b. No item text is in the `<title>` tag: the item page's title is
///     the fixed "Item · Letopis" — the secret item's title never enters it,
///     with the switch off and with it on, because it would stay in the
///     browser's history after the switch is off.
#[tokio::test]
async fn no_item_text_is_in_the_title_tag() {
    let app = app().await;
    let secret = file_sensitive(&app, "secret title", &[], false, minute(0)).await;
    let (token, csrf) = login(&app).await;
    let uri = format!("/items/{secret}");
    let title_of = |page: &str| {
        page.split_once("<title>")
            .and_then(|(_, rest)| rest.split_once("</title>"))
            .map(|(title, _)| title.to_string())
            .unwrap_or_default()
    };
    let off = page(&app, &token, &uri).await;
    assert_eq!(title_of(&off), "Item · Letopis", "{off}");
    assert!(!off.contains("secret title"), "{off}");
    turn_sensitive_on(&app, &token, &csrf).await;
    let on = page(&app, &token, &uri).await;
    assert_eq!(title_of(&on), "Item · Letopis", "{on}");
    assert!(!title_of(&on).contains("secret"), "{on}");
}

/// 26. The history lists changes newest first with links to the run pages:
///     the update row before the create row, each linking to its run.
#[tokio::test]
async fn history_lists_changes_newest_first_with_links_to_the_run() {
    let app = app().await;
    let (first_run, id) = filed_run(&app, "Widget", minute(0)).await;
    let mut set = ChangeSet::new(RunKind::User, None);
    set.ops = vec![ChangeOp::Update {
        id,
        patch: ItemPatch {
            title: Some("Gadget".into()),
            ..Default::default()
        },
        reason: "renamed".into(),
    }];
    let second_run = app
        .store
        .apply(set, minute(1))
        .await
        .expect("the update applies")
        .run;
    let (token, _csrf) = login(&app).await;
    let text = page(&app, &token, &format!("/items/{id}")).await;
    let pos = |needle: &str| {
        text.find(needle)
            .unwrap_or_else(|| panic!("{needle} is on the page"))
    };
    assert!(
        pos(&format!("/log/{second_run}")) < pos(&format!("/log/{first_run}")),
        "{text}"
    );
    assert!(
        text.contains(&format!(
            "Changed · renamed · <a href=\"/log/{second_run}\">See the change</a>"
        )),
        "{text}"
    );
    assert!(
        text.contains(&format!(
            "Created · test · <a href=\"/log/{first_run}\">See the change</a>"
        )),
        "{text}"
    );
}

/// 27. A sensitive item page shows only the notice until the toggle is on: the inbox's words — the heading "A sensitive item" and the
///     button that turns the switch on and comes back to this page — nothing
///     of the item named: no title, no topics, no history, no kind, no id.
#[tokio::test]
async fn a_sensitive_item_page_shows_only_the_notice_until_the_toggle_is_on() {
    let app = app().await;
    let secret = file_sensitive(&app, "secret title", &["hidden-topic"], false, minute(0)).await;
    let (token, csrf) = login(&app).await;
    let text = page(&app, &token, &format!("/items/{secret}")).await;
    assert!(text.contains("<h1>A sensitive item</h1>"), "{text}");
    assert!(text.contains("Show sensitive things"), "{text}");
    assert!(
        text.contains(&format!("value=\"/items/{secret}\"")),
        "the button comes back to this page: {text}"
    );
    assert!(!text.contains("Note · "), "{text}");
    // No short id stands on the page: the uuid only rides the hidden `next`.
    assert!(
        !without_hidden_inputs(&text).contains(&short_of(secret)),
        "{text}"
    );
    assert!(!text.contains("secret title"), "{text}");
    assert!(!text.contains("hidden-topic"), "{text}");
    assert!(!text.contains(&format!("/items/{secret}/edit")), "{text}");
    // The item's own history section is absent (the nav's History link is not).
    assert!(!text.contains("<h2>History</h2>"), "{text}");
    turn_sensitive_on(&app, &token, &csrf).await;
    let shown = page(&app, &token, &format!("/items/{secret}")).await;
    assert!(shown.contains("<h1>secret title</h1>"), "{shown}");
    assert!(shown.contains("<h2>History</h2>"), "{shown}");
    assert!(!shown.contains("A sensitive item"), "{shown}");
}

/// 28. A sensitive linked item's title is hidden on a normal page: the
///     project link keeps its href with the marker in its place; the toggle
///     reveals the title.
#[tokio::test]
async fn a_sensitive_linked_item_title_is_hidden_on_a_normal_page() {
    let app = app().await;
    let secret = file_sensitive(&app, "secret project", &[], false, minute(0)).await;
    let mut draft = ItemDraft::new(ItemKind::Task, "Fix the pump");
    draft.project = Some(ItemRef::Existing(secret));
    let id = filed_draft(&app, draft, None, minute(1)).await;
    let (token, csrf) = login(&app).await;
    let text = page(&app, &token, &format!("/items/{id}")).await;
    assert!(!text.contains("secret project"), "{text}");
    assert!(text.contains("[sensitive — hidden]"), "{text}");
    assert!(
        text.contains(&format!("href=\"/items/{secret}\"")),
        "{text}"
    );
    turn_sensitive_on(&app, &token, &csrf).await;
    let shown = page(&app, &token, &format!("/items/{id}")).await;
    assert!(shown.contains("secret project"), "{shown}");
}

/// 29. A sensitive capture is hidden under a normal item: the `<details>`
///     keeps its place with the marker, the raw text is absent; the toggle
///     reveals it.
#[tokio::test]
async fn a_sensitive_capture_is_hidden_under_a_normal_item() {
    let app = app().await;
    let cap = save_capture(
        &app,
        "secret capture words",
        minute(0),
        Sensitivity::Sensitive,
        None,
    )
    .await;
    let id = filed_draft(
        &app,
        ItemDraft::new(ItemKind::Note, "Normal note"),
        Some(cap),
        minute(1),
    )
    .await;
    let (token, csrf) = login(&app).await;
    let text = page(&app, &token, &format!("/items/{id}")).await;
    assert_eq!(text.matches("<details>").count(), 1, "{text}");
    assert!(!text.contains("secret capture words"), "{text}");
    assert!(text.contains("[sensitive — hidden]"), "{text}");
    turn_sensitive_on(&app, &token, &csrf).await;
    let shown = page(&app, &token, &format!("/items/{id}")).await;
    assert!(shown.contains("secret capture words"), "{shown}");
}

/// 30. A sensitive before-image hides the history row: the item is normal now,
///     but the create row (its op marks sensitive) and the update row (its
///     before-image was sensitive) hide like the run page's rows do; the
///     toggle reveals the reasons.
#[tokio::test]
async fn a_sensitive_before_image_hides_the_history_row() {
    let app = app().await;
    let secret = file_sensitive(&app, "secret title", &[], false, minute(0)).await;
    let mut set = ChangeSet::new(RunKind::User, None);
    set.ops = vec![ChangeOp::Update {
        id: secret,
        patch: ItemPatch {
            title: Some("Public note".into()),
            sensitivity: Some(Sensitivity::Normal),
            ..Default::default()
        },
        reason: "lowered".into(),
    }];
    app.store
        .apply(set, minute(1))
        .await
        .expect("the update applies");
    let (token, csrf) = login(&app).await;
    let text = page(&app, &token, &format!("/items/{secret}")).await;
    assert!(!text.contains("secret title"), "{text}");
    assert_eq!(text.matches("[sensitive — hidden]").count(), 2, "{text}");
    turn_sensitive_on(&app, &token, &csrf).await;
    let shown = page(&app, &token, &format!("/items/{secret}")).await;
    assert!(shown.contains("Created · test · <a href="), "{shown}");
    assert!(shown.contains("Changed · lowered · <a href="), "{shown}");
    assert!(!shown.contains("[sensitive — hidden]"), "{shown}");
}

/// 31. Every text field is escaped: the title, body, url, price, waiting on,
///     alias, capture text and import origin all carry markup that stays text;
///     the topic normalizes to its slug.
#[tokio::test]
async fn all_text_fields_are_escaped() {
    let app = app().await;
    let bomb = "<img src=x onerror=1>";
    let cap = save_capture(&app, bomb, minute(0), Sensitivity::Normal, Some(bomb)).await;
    let mut draft = ItemDraft::new(ItemKind::Note, bomb);
    draft.body = bomb.to_string();
    draft.url = Some(bomb.to_string());
    draft.price = Some(bomb.to_string());
    draft.waiting_on = Some(bomb.to_string());
    draft.aliases = vec![bomb.to_string()];
    draft.topics = vec![fixtures::topic("<b>")];
    let id = filed_draft(&app, draft, Some(cap), minute(1)).await;
    let (token, _csrf) = login(&app).await;
    let text = page(&app, &token, &format!("/items/{id}")).await;
    assert!(
        text.contains("<h1>&lt;img src=x onerror=1&gt;</h1>"),
        "{text}"
    );
    assert!(text.contains("&lt;img src=x onerror=1&gt;"), "{text}");
    assert!(!text.contains("<img src=x"), "{text}");
    assert!(text.contains(">b</a>"), "{text}");
    assert!(text.contains("Source: discord"), "{text}");
}

/// 32. Thirty links render in one page: every other end shown with its title,
///     from one batched read.
#[tokio::test]
async fn thirty_links_render_in_one_page() {
    let app = app().await;
    let main = file(&app, ItemKind::Note, "Main", &[], minute(0)).await;
    let mut ops = Vec::new();
    for i in 0..30 {
        let other = file(
            &app,
            ItemKind::Note,
            &format!("Other {i}"),
            &[],
            minute(1 + i),
        )
        .await;
        ops.push(ChangeOp::Link {
            from: ItemRef::Existing(main),
            to: ItemRef::Existing(other),
            relation: Relation::About,
            reason: "related".into(),
        });
    }
    let mut set = ChangeSet::new(RunKind::Tidy, None);
    set.ops = ops;
    app.store
        .apply(set, minute(40))
        .await
        .expect("the links apply");
    let (token, _csrf) = login(&app).await;
    let text = page(&app, &token, &format!("/items/{main}")).await;
    assert_eq!(text.matches("about → ").count(), 30, "{text}");
    for i in 0..30 {
        assert!(text.contains(&format!("Other {i}")), "{text}");
    }
}

/// 33. Created and updated are the user's local time, the way every other
///     page shows time ([`fmt::date_cell`]): 10:00 UTC reads today
///     12:00 in Sofia under both, and the raw UTC text is nowhere on the page
///     once the hidden `base` inputs are out.
#[tokio::test]
async fn created_and_updated_show_local_time() {
    let app = app().await;
    let id = filed_draft(
        &app,
        ItemDraft::new(ItemKind::Note, "Timed"),
        None,
        fixtures::ts("2026-12-08T10:00:00Z"),
    )
    .await;
    let (token, _csrf) = login(&app).await;
    let text = page(&app, &token, &format!("/items/{id}")).await;
    assert!(
        text.contains(
            "<dt>Created</dt><dd><time datetime=\"2026-12-08T12:00\">today 12:00</time></dd>"
        ),
        "{text}"
    );
    assert!(
        text.contains(
            "<dt>Updated</dt><dd><time datetime=\"2026-12-08T12:00\">today 12:00</time></dd>"
        ),
        "{text}"
    );
    // The raw UTC text is nowhere on the page once the machine fields are out:
    // the hidden `base` inputs are the only place it rides.
    assert!(
        !without_hidden_inputs(&text).contains("T10:00:00Z"),
        "{text}"
    );
}

/// 34. The item page leads to its editor: the Edit link
///     closes the action row for a visible item, and a hidden sensitive item's
///     notice page carries no link at all — the page's own rule decides.
#[tokio::test]
async fn the_item_page_links_to_its_editor() {
    let app = app().await;
    let plain = file(&app, ItemKind::Note, "Plain note", &[], minute(0)).await;
    let secret = file_sensitive(&app, "secret title", &[], false, minute(1)).await;
    let (token, _csrf) = login(&app).await;
    let text = page(&app, &token, &format!("/items/{plain}")).await;
    assert!(
        text.contains(&format!(
            "class=\"btn btn-secondary\" href=\"/items/{plain}/edit\">Edit</a>"
        )),
        "{text}"
    );
    let hidden = page(&app, &token, &format!("/items/{secret}")).await;
    assert!(
        !hidden.contains(&format!("href=\"/items/{secret}/edit\"")),
        "{hidden}"
    );
    assert!(!hidden.contains(">Edit</a>"), "{hidden}");
    assert!(hidden.contains("<h1>A sensitive item</h1>"), "{hidden}");
}

/// The title cell carries the Title role's class (after):
/// a long unbroken title wraps inside the column by its role.
#[tokio::test]
async fn the_title_cell_wraps_by_its_role() {
    let app = app().await;
    file(
        &app,
        ItemKind::Note,
        "a-long-unbroken-title",
        &[],
        minute(0),
    )
    .await;
    let (token, _csrf) = login(&app).await;
    let text = page(&app, &token, "/items").await;
    assert!(
        text.contains(
            "<td role=\"cell\" data-label=\"Title\" class=\"list-title\"><a href=\"/items/"
        ),
        "{text}"
    );
}

/// The nav's "Sensitive" toggle posts back to the request's own path and query: on a filtered list the hidden `next` holds the
/// full query, so the filters survive the flip.
#[tokio::test]
async fn the_toggle_posts_back_the_full_query() {
    let app = app().await;
    let (token, _csrf) = login(&app).await;
    let text = page(&app, &token, "/items?kind=task").await;
    assert!(
        text.contains("name=\"next\" value=\"/items?kind=task\""),
        "{text}"
    );
}

/// the item's history hides a link reason naming a sensitive end —
/// the marker in the history line with the switch off, the reason with it on.
/// The two items are filed in earlier runs and the link in a run of its own,
/// so only the history line can name the title.
#[tokio::test]
async fn history_hides_a_link_reason_naming_a_sensitive_end() {
    let app = app().await;
    let note = file(&app, ItemKind::Note, "Gift idea", &[], minute(0)).await;
    let secret = file_sensitive(&app, "secret person", &[], false, minute(1)).await;
    let mut set = ChangeSet::new(RunKind::Filing, None);
    set.ops = vec![ChangeOp::Link {
        from: ItemRef::Existing(note),
        to: ItemRef::Existing(secret),
        relation: Relation::About,
        reason: "the gift idea is about secret person".into(),
    }];
    app.store
        .apply(set, minute(2))
        .await
        .expect("the link applies");
    let (token, csrf) = login(&app).await;
    let text = page(&app, &token, &format!("/items/{note}")).await;
    assert!(
        !text.contains("the gift idea is about secret person"),
        "{text}"
    );
    assert!(!text.contains("secret person"), "{text}");
    assert!(text.contains("[sensitive — hidden]"), "{text}");
    turn_sensitive_on(&app, &token, &csrf).await;
    let shown = page(&app, &token, &format!("/items/{note}")).await;
    assert!(
        shown.contains("the gift idea is about secret person"),
        "{shown}"
    );
}

/// a removed item offers no actions and no Edit — the editor and
/// the status route answer 404 for it, so the page does not lead there. The
/// rest of the page stays.
#[tokio::test]
async fn a_removed_item_has_no_edit_link() {
    let app = app().await;
    let id = file(&app, ItemKind::Note, "Gone", &[], minute(0)).await;
    let mut set = ChangeSet::new(RunKind::User, None);
    set.ops = vec![ChangeOp::Remove {
        id,
        reason: "done with it".into(),
    }];
    app.store
        .apply(set, minute(1))
        .await
        .expect("the remove applies");
    let (token, _csrf) = login(&app).await;
    let text = page(&app, &token, &format!("/items/{id}")).await;
    assert!(
        !text.contains(&format!("href=\"/items/{id}/edit\"")),
        "{text}"
    );
    assert!(
        !text.contains(&format!("action=\"/items/{id}/status\"")),
        "{text}"
    );
    // The item page still renders the item itself.
    assert!(text.contains("<h1>Gone</h1>"), "{text}");
}

/// the search finds the title and body words, best match first.
#[tokio::test]
async fn a_search_finds_by_title_and_body_words() {
    let app = app().await;
    file_with_body(
        &app,
        ItemKind::Task,
        "Fix the pump",
        "the pump rattles",
        minute(0),
    )
    .await;
    file_with_body(
        &app,
        ItemKind::Note,
        "Car note",
        "the pump is broken",
        minute(1),
    )
    .await;
    file_with_body(&app, ItemKind::Note, "Unrelated", "nothing here", minute(2)).await;
    let (token, _csrf) = login(&app).await;
    let text = page(&app, &token, "/items?q=pump").await;
    let pos = |needle: &str| {
        text.find(needle)
            .unwrap_or_else(|| panic!("{needle} is on the page"))
    };
    assert!(pos(">Fix the pump</a>") < pos(">Car note</a>"), "{text}");
    assert!(!text.contains(">Unrelated</a>"), "{text}");
    assert!(text.contains("2 matches for “pump”"), "{text}");
}

/// with the switch off a search neither lists nor counts a
/// sensitive item — no row, no marker, no hint in the count; with it on the
/// session sees the item.
#[tokio::test]
async fn a_search_with_the_switch_off_neither_lists_nor_counts_sensitive_ones() {
    let app = app().await;
    let secret = file_sensitive(&app, "Secret pump schedule", &[], false, minute(0)).await;
    file_with_body(&app, ItemKind::Note, "Public pump note", "pump", minute(1)).await;
    let (token, csrf) = login(&app).await;
    let off = page(&app, &token, "/items?q=pump").await;
    assert!(!off.contains("Secret pump schedule"), "{off}");
    assert!(!off.contains("[sensitive — hidden]"), "{off}");
    assert!(!off.contains(&format!("href=\"/items/{secret}\"")), "{off}");
    assert!(off.contains("1 match for “pump”"), "{off}");
    assert!(off.contains(">Public pump note</a>"), "{off}");
    turn_sensitive_on(&app, &token, &csrf).await;
    let on = page(&app, &token, "/items?q=pump").await;
    assert!(on.contains("Secret pump schedule"), "{on}");
    assert!(on.contains("2 matches for “pump”"), "{on}");
}

/// The search keeps the kind and topic filters —
/// a Task on `bike` and a Note on `car`, both matching "pump", are not listed;
/// the finished one joins only when the box is checked.
#[tokio::test]
async fn search_and_filters_work_together() {
    let app = app().await;
    file(&app, ItemKind::Task, "Fix the pump", &["car"], minute(0)).await;
    file(&app, ItemKind::Task, "Pump chore", &["bike"], minute(1)).await;
    file(&app, ItemKind::Note, "Pump guide", &["car"], minute(2)).await;
    let done = file(&app, ItemKind::Task, "Pump task done", &["car"], minute(3)).await;
    mark_done(&app, done, minute(4)).await;
    let (token, _csrf) = login(&app).await;
    let text = page(&app, &token, "/items?q=pump&kind=task&topic=car").await;
    assert!(text.contains(">Fix the pump</a>"), "{text}");
    assert!(!text.contains(">Pump chore</a>"), "{text}");
    assert!(!text.contains(">Pump guide</a>"), "{text}");
    assert!(!text.contains(">Pump task done</a>"), "{text}");
    assert!(text.contains("1 match for “pump”"), "{text}");
    let text = page(&app, &token, "/items?q=pump&kind=task&topic=car&closed=1").await;
    assert!(text.contains(">Pump task done</a>"), "{text}");
    assert!(text.contains("2 matches for “pump”"), "{text}");
}

/// File one item of `kind` titled `title` with `body` at `at`; its id.
async fn file_with_body(
    app: &App,
    kind: ItemKind,
    title: &str,
    body: &str,
    at: Timestamp,
) -> ItemId {
    let mut draft = ItemDraft::new(kind, title);
    draft.body = body.into();
    filed_draft(app, draft, None, at).await
}

/// The query is the user's text — it stands on
/// the page (the field, the line) escaped and nowhere else: no log line (the
/// listener catches every level, TRACE up), no flash, no `<title>`; markup in
/// it stays escaped.
#[tokio::test]
async fn the_query_is_not_logged() {
    let app = app().await;
    file_with_body(&app, ItemKind::Note, "Pump note", "pump", minute(0)).await;
    let (token, _csrf) = login(&app).await;
    let buffer = LogBuffer::default();
    let writer = buffer.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_writer(move || writer.clone())
        .with_max_level(tracing::Level::TRACE)
        .finish();
    let _guard = tracing::subscriber::set_default(subscriber);
    let text = page(&app, &token, "/items?q=pump").await;
    drop(_guard);
    assert!(
        !buffer.lines().iter().any(|line| line.contains("pump")),
        "{:?}",
        buffer.lines()
    );
    let title = text
        .split_once("<title>")
        .and_then(|(_, rest)| rest.split_once("</title>"))
        .map(|(title, _)| title)
        .unwrap_or("");
    assert!(!title.contains("pump"), "{text}");
    assert!(!text.contains("msg-"), "{text}");
    assert!(text.contains("value=\"pump\""), "{text}");
    assert!(text.contains("1 match for “pump”"), "{text}");
    let marked = page(&app, &token, "/items?q=%3Cb%3E").await;
    assert!(!marked.contains("<b>"), "{marked}");
    assert!(
        marked.contains("Nothing found for “&lt;b&gt;”."),
        "{marked}"
    );
}

/// A buffer a tracing subscriber writes into: collects every
/// line the request sees.
#[derive(Clone, Default)]
struct LogBuffer(Arc<Mutex<Vec<u8>>>);

impl Write for LogBuffer {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        // A poisoned lock still holds the bytes written before the panic.
        self.0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl LogBuffer {
    /// The captured log, one entry per line.
    fn lines(&self) -> Vec<String> {
        String::from_utf8_lossy(&self.0.lock().unwrap_or_else(|e| e.into_inner()))
            .lines()
            .map(str::to_string)
            .collect()
    }
}

/// with a topic filter and the switch off the hidden rows under
/// `?topic=health` do not tell that such items exist — the read takes the
/// normal items only, so no marker stands; the toggle brings the item back.
#[tokio::test]
async fn a_topic_filter_lists_no_hidden_rows() {
    let app = app().await;
    file_sensitive(&app, "Blood pressure", &["health"], false, minute(0)).await;
    file(&app, ItemKind::Note, "Groceries", &["health"], minute(1)).await;
    let (token, csrf) = login(&app).await;
    let off = page(&app, &token, "/items?topic=health").await;
    assert!(!off.contains("Blood pressure"), "{off}");
    assert!(!off.contains("[sensitive — hidden]"), "{off}");
    assert!(off.contains(">Groceries</a>"), "{off}");
    turn_sensitive_on(&app, &token, &csrf).await;
    let on = page(&app, &token, "/items?topic=health").await;
    assert!(on.contains("Blood pressure"), "{on}");
}

/// the kind's first status is not repeated — the cell stands
/// empty for it; any other status says its word.
#[tokio::test]
async fn the_usual_status_is_not_repeated() {
    let app = app().await;
    file(&app, ItemKind::Task, "Open task", &[], minute(0)).await;
    let done = file(&app, ItemKind::Task, "Done task", &[], minute(1)).await;
    mark_done(&app, done, minute(2)).await;
    let (token, _csrf) = login(&app).await;
    let text = page(&app, &token, "/items?kind=task&closed=1").await;
    assert!(
        text.contains("<td role=\"cell\" data-label=\"Status\" class=\"list-status\"></td>"),
        "{text}"
    );
    assert!(!text.contains(">Open</td>"), "{text}");
    assert!(text.contains(">Done</td>"), "{text}");
    assert_eq!(
        text.matches("class=\"list-status\"></td>").count(),
        1,
        "{text}"
    );
}

/// an overdue open task stands in the bad colour — an event's
/// past date, a repeating date and a finished one do not.
#[tokio::test]
async fn an_overdue_open_task_is_marked() {
    let app = app().await;
    let mut draft = ItemDraft::new(ItemKind::Task, "Late task");
    draft.due = Some(fixtures::date("2026-12-07"));
    filed_draft(&app, draft, None, minute(0)).await;
    let mut event = ItemDraft::new(ItemKind::Event, "Past event");
    event.due = Some(fixtures::date("2026-12-07"));
    filed_draft(&app, event, None, minute(1)).await;
    let mut repeating = ItemDraft::new(ItemKind::Task, "Recurring task");
    repeating.due = Some(fixtures::date("2026-12-07"));
    repeating.repeat = Some(Repeat {
        rule: RepeatRule::Yearly,
        end: None,
        lead_days: None,
    });
    filed_draft(&app, repeating, None, minute(2)).await;
    let mut finished = ItemDraft::new(ItemKind::Task, "Late done");
    finished.due = Some(fixtures::date("2026-12-07"));
    let late_done = filed_draft(&app, finished, None, minute(3)).await;
    mark_done(&app, late_done, minute(4)).await;
    let (token, _csrf) = login(&app).await;
    let text = page(&app, &token, "/items").await;
    assert_eq!(text.matches("<span class=\"is-bad\">").count(), 1, "{text}");
    assert!(
        text.contains("<span class=\"is-bad\">2026-12-07</span>"),
        "{text}"
    );
}

/// the removed items are left out always — even with the
/// finished ones included.
#[tokio::test]
async fn removed_items_are_not_listed() {
    let app = app().await;
    file(&app, ItemKind::Note, "Kept", &[], minute(0)).await;
    let gone = file(&app, ItemKind::Note, "Gone", &[], minute(1)).await;
    let mut set = ChangeSet::new(RunKind::User, None);
    set.ops = vec![ChangeOp::Remove {
        id: gone,
        reason: "done with it".into(),
    }];
    app.store
        .apply(set, minute(2))
        .await
        .expect("the remove applies");
    let (token, _csrf) = login(&app).await;
    let text = page(&app, &token, "/items?closed=1").await;
    assert!(text.contains(">Kept</a>"), "{text}");
    assert!(!text.contains(">Gone</a>"), "{text}");
}

/// the line's exact forms — the later page says the rows
/// it holds ("Items 51 to 53"), the first page with more pages says the page's
/// size ("50 newest items"), the small page counts its rows, and the topic is
/// named in every plain form. Never a total.
#[tokio::test]
async fn the_count_line_names_the_filter() {
    let app = app().await;
    for i in 0..51 {
        file(
            &app,
            ItemKind::Note,
            &format!("Kitchen {i}"),
            &["kitchen"],
            minute(i),
        )
        .await;
    }
    file(&app, ItemKind::Note, "Bike", &["bike"], minute(51)).await;
    file(&app, ItemKind::Note, "Plain", &[], minute(52)).await;
    let (token, _csrf) = login(&app).await;
    let text = page(&app, &token, "/items").await;
    assert!(text.contains("<p>50 newest items</p>"), "{text}");
    assert!(!text.contains("Clear"), "{text}");
    let text = page(&app, &token, "/items?offset=50").await;
    assert!(text.contains("<p>Items 51 to 53</p>"), "{text}");
    let text = page(&app, &token, "/items?topic=kitchen").await;
    assert!(
        text.contains("<p>50 newest items about kitchen <a href=\"/items\">Clear</a></p>"),
        "{text}"
    );
    let text = page(&app, &token, "/items?topic=kitchen&offset=50").await;
    assert!(
        text.contains("<p>Item 51 about kitchen <a href=\"/items\">Clear</a></p>"),
        "{text}"
    );
    let text = page(&app, &token, "/items?topic=bike").await;
    assert!(
        text.contains("<p>1 item about bike <a href=\"/items\">Clear</a></p>"),
        "{text}"
    );
}

/// a store of only removed items says "No items yet." —
/// the second read takes `without_removed`, so the removed ones do not keep
/// the "No open items match." sentence alive and lead to an empty page.
#[tokio::test]
async fn only_removed_items_say_no_items_yet() {
    let app = app().await;
    let gone = file(&app, ItemKind::Note, "Gone", &[], minute(0)).await;
    let mut set = ChangeSet::new(RunKind::User, None);
    set.ops = vec![ChangeOp::Remove {
        id: gone,
        reason: "done with it".into(),
    }];
    app.store
        .apply(set, minute(1))
        .await
        .expect("the remove applies");
    let (token, _csrf) = login(&app).await;
    let text = page(&app, &token, "/items").await;
    assert!(text.contains("<p class=\"empty\">No items yet."), "{text}");
    assert!(!text.contains("No open items match."), "{text}");
}

/// a `q` blank after trimming is the plain list, with
/// its own line.
#[tokio::test]
async fn a_blank_query_is_the_plain_list() {
    let app = app().await;
    file(&app, ItemKind::Note, "One", &[], minute(0)).await;
    file(&app, ItemKind::Note, "Two", &[], minute(1)).await;
    let (token, _csrf) = login(&app).await;
    let text = page(&app, &token, "/items?q=%20%20").await;
    assert!(text.contains("<p>2 items</p>"), "{text}");
    assert!(
        text.contains(">One</a>") && text.contains(">Two</a>"),
        "{text}"
    );
    assert!(!text.contains("matches for"), "{text}");
}

/// a `q` with no search words matches nothing — the page
/// says what was searched for and lists no row.
#[tokio::test]
async fn a_query_without_words_finds_nothing() {
    let app = app().await;
    file(&app, ItemKind::Note, "One", &[], minute(0)).await;
    let (token, _csrf) = login(&app).await;
    let text = page(&app, &token, "/items?q=%21%21%21").await;
    assert!(text.contains("Nothing found for “!!!”."), "{text}");
    assert_eq!(item_links(&text), 0, "{text}");
    assert!(!text.contains("<table"), "{text}");
}

/// a search with the closed box never lists a removed
/// match — the removed ones are left out always.
#[tokio::test]
async fn a_search_with_closed_never_lists_a_removed_match() {
    let app = app().await;
    file(&app, ItemKind::Note, "Pump kept", &[], minute(0)).await;
    let gone = file(&app, ItemKind::Note, "Pump gone", &[], minute(1)).await;
    let mut set = ChangeSet::new(RunKind::User, None);
    set.ops = vec![ChangeOp::Remove {
        id: gone,
        reason: "done with it".into(),
    }];
    app.store
        .apply(set, minute(2))
        .await
        .expect("the remove applies");
    let (token, _csrf) = login(&app).await;
    let text = page(&app, &token, "/items?q=pump&closed=1").await;
    assert!(text.contains(">Pump kept</a>"), "{text}");
    assert!(!text.contains(">Pump gone</a>"), "{text}");
    assert!(text.contains("1 match for “pump”"), "{text}");
}

/// the overdue day follows the user's zone — at a moment
/// when UTC still has the day before, a task due today (in Sofia) is not marked
/// and one due yesterday in the user's zone is.
#[tokio::test]
async fn the_overdue_day_follows_the_owner_zone() {
    let app = app().await;
    // 23:30 UTC on 2026-12-08 is 01:30 on 2026-12-09 in Sofia: the user's day
    // is already the next one, the UTC date is not.
    app.clock.set(fixtures::ts("2026-12-08T23:30:00Z"));
    let mut today = ItemDraft::new(ItemKind::Task, "Due today");
    today.due = Some(fixtures::date("2026-12-09"));
    filed_draft(&app, today, None, minute(0)).await;
    let mut yesterday = ItemDraft::new(ItemKind::Task, "Due yesterday");
    yesterday.due = Some(fixtures::date("2026-12-08"));
    filed_draft(&app, yesterday, None, minute(1)).await;
    let (token, _csrf) = login(&app).await;
    let text = page(&app, &token, "/items").await;
    assert_eq!(text.matches("<span class=\"is-bad\">").count(), 1, "{text}");
    assert!(
        text.contains("<span class=\"is-bad\">2026-12-08</span>"),
        "{text}"
    );
    assert!(
        !text.contains("<span class=\"is-bad\">2026-12-09</span>"),
        "{text}"
    );
}
