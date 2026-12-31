//! The item edit page tests: the GET form with the item's values,
//! the escaping of every field, the sensitivity refusal, the 404s, the
//! textarea newline round trip and the fixed page title. Also preview, save and
//! the conflict page.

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
use axum::http::header::{COOKIE, HOST, LOCATION, ORIGIN, SET_COOKIE};
use axum::response::Response;
use jiff::Timestamp;
use letopis_core::change::{ChangeOp, ChangeSet, ItemDraft, ItemPatch, RunKind};
use letopis_core::ids::{ItemId, RunId};
use letopis_core::item::{ItemKind, ItemStatus, Provenance, Sensitivity};
use letopis_core::ports::{ChangeLogRead, ItemRead, KnowledgeWrite};
use letopis_core::repeat::{Repeat, RepeatRule};
use letopis_engine::item_edit::MAX_BODY_CHARS;
use letopis_testkit::{Hook, HookedStore, fixtures};
use letopis_web::undo::UndoId;
use std::str::FromStr;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use support::{
    App, app, app_with_store, body_text, cookie_form, form_body, login, send, send_bare,
};

/// The page at `uri` for a session.
async fn page(app: &App, token: &str, uri: &str) -> String {
    body_text(send(&app.router, cookie_form(token, Method::GET, uri, "")).await).await
}

/// File one item from `draft` at `at`; its id.
async fn filed(app: &App, draft: ItemDraft, at: Timestamp) -> ItemId {
    let mut set = ChangeSet::new(RunKind::Filing, None);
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

/// A task draft with the given title, body, anchor and topics.
fn draft(kind: ItemKind, title: &str) -> ItemDraft {
    ItemDraft::new(kind, title)
}

/// The value of the hidden (or any) input named `name`.
fn hidden(page: &str, name: &str) -> Option<String> {
    let rest = page.split_once(&format!("name=\"{name}\" value=\""))?.1;
    Some(rest.split_once('"')?.0.to_string())
}

/// The markup from `from` up to the first `to` after it; empty when `from` is
/// not there.
fn between(page: &str, from: &str, to: &str) -> String {
    let rest = match page.split_once(from) {
        Some((_, rest)) => rest,
        None => return String::new(),
    };
    match rest.split_once(to) {
        Some((head, _)) => head.to_string(),
        None => rest.to_string(),
    }
}

/// The number of runs in the store.
async fn run_count(app: &App) -> usize {
    app.store.recent_runs(None, 1000).await.unwrap().len()
}

/// 1. The form holds the item's current values: the status select lists the
///    kind's statuses and no `removed`, the hidden `base` is the item's
///    `updated_at` and the CSRF field is there.
#[tokio::test]
async fn shows_the_form_with_current_values_and_the_base() {
    let app = app().await;
    let mut item = draft(ItemKind::Task, "Fix the sink");
    item.body = "With the plumber.".into();
    item.due = Some(fixtures::date("2026-12-25"));
    item.due_time = Some("10:00".parse().unwrap());
    item.waiting_on = Some("money".into());
    item.url = Some("https://example.test/sink".into());
    item.price = Some("79 €".into());
    item.topics = vec![fixtures::topic("home-lab")];
    let id = filed(&app, item, fixtures::ts("2026-12-20T10:00:00Z")).await;
    let stored = app.store.item(id).await.unwrap().unwrap();
    let (token, csrf) = login(&app).await;
    let text = page(&app, &token, &format!("/items/{id}/edit")).await;
    assert!(text.contains("value=\"Fix the sink\""), "{text}");
    assert!(text.contains("With the plumber."), "{text}");
    assert!(text.contains("value=\"2026-12-25\""), "{text}");
    assert!(text.contains("value=\"10:00:00\""), "{text}");
    assert!(text.contains("value=\"money\""), "{text}");
    assert!(
        text.contains("value=\"https://example.test/sink\""),
        "{text}"
    );
    assert!(text.contains("value=\"79 €\""), "{text}");
    assert!(text.contains("value=\"home-lab\""), "{text}");
    // The task's statuses, minus removed.
    for status in ["open", "done", "dropped"] {
        assert!(text.contains(&format!("value=\"{status}\"")), "{text}");
    }
    assert!(!text.contains("value=\"removed\""), "{text}");
    assert_eq!(
        hidden(&text, "base").as_deref(),
        Some(stored.updated_at.to_string().as_str())
    );
    assert!(hidden(&text, "csrf").is_some());
    assert_eq!(hidden(&text, "csrf").as_deref(), Some(csrf.as_str()));
}

/// 2. Every field is escaped: the hostile title, body, waiting_on, url, price
///    and topic reach the page only as escaped text — no `<script`, no broken
///    out of the textarea, no injected attribute.
#[tokio::test]
async fn every_field_is_escaped() {
    let app = app().await;
    let mut item = draft(ItemKind::Note, "\"><script>x</script>");
    item.body = "</textarea><script>x</script>".into();
    item.waiting_on = Some("\" onfocus=\"x".into());
    item.url = Some("\"><script>y</script>".into());
    item.price = Some("\" onfocus=\"y".into());
    item.topics = vec![fixtures::topic("car")];
    let id = filed(&app, item, fixtures::ts("2026-12-20T10:00:00Z")).await;
    let (token, _csrf) = login(&app).await;
    let text = page(&app, &token, &format!("/items/{id}/edit")).await;
    assert!(!text.contains("<script>x</script>"), "{text}");
    assert!(!text.contains("</textarea><script>"), "{text}");
    assert!(!text.contains("\" onfocus=\"x"), "{text}");
    assert!(!text.contains("\" onfocus=\"y"), "{text}");
    assert!(text.contains("&lt;script&gt;x&lt;/script&gt;"), "{text}");
    assert!(text.contains("&quot; onfocus=&quot;x"), "{text}");
    assert!(text.contains("&lt;/textarea&gt;"), "{text}");
}

/// 3. A sensitive item with the toggle off: 403, and the page carries neither
///    the item's title nor its body.
#[tokio::test]
async fn a_sensitive_item_is_refused_with_the_toggle_off() {
    let app = app().await;
    let mut item = draft(ItemKind::Note, "Private diary entry");
    item.body = "secret body text".into();
    item.sensitivity = Sensitivity::Sensitive;
    let id = filed(&app, item, fixtures::ts("2026-12-20T10:00:00Z")).await;
    let (token, _csrf) = login(&app).await;
    let response = send(
        &app.router,
        cookie_form(&token, Method::GET, &format!("/items/{id}/edit"), ""),
    )
    .await;
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    let text = body_text(response).await;
    assert!(!text.contains("Private diary entry"), "{text}");
    assert!(!text.contains("secret body text"), "{text}");
    assert!(
        text.contains(
            "This item is sensitive. Turn on “Sensitive” at the top of the page to edit it."
        ),
        "{text}"
    );
}

/// 4. An id that is not an `ItemId`, or names no item: the plain 404.
#[tokio::test]
async fn unknown_or_malformed_id_is_404() {
    let app = app().await;
    let (token, _csrf) = login(&app).await;
    for uri in [
        "/items/not-a-uuid/edit",
        &format!("/items/{}/edit", ItemId::new()),
    ] {
        let response = send(&app.router, cookie_form(&token, Method::GET, uri, "")).await;
        assert_eq!(response.status(), StatusCode::NOT_FOUND, "{uri}");
    }
}

/// 5. A removed item: 404 with the settled sentence, on GET and POST alike.
#[tokio::test]
async fn a_removed_item_is_404_on_get_and_post() {
    let app = app().await;
    let id = filed(
        &app,
        draft(ItemKind::Note, "Old note"),
        fixtures::ts("2026-12-20T10:00:00Z"),
    )
    .await;
    let mut set = ChangeSet::new(RunKind::User, None);
    set.ops = vec![ChangeOp::Update {
        id,
        patch: ItemPatch {
            status: Some(ItemStatus::Removed),
            ..Default::default()
        },
        reason: "test".into(),
    }];
    app.store
        .apply(set, fixtures::ts("2026-12-20T11:00:00Z"))
        .await
        .unwrap();
    let (token, csrf) = login(&app).await;
    let response = send(
        &app.router,
        cookie_form(&token, Method::GET, &format!("/items/{id}/edit"), ""),
    )
    .await;
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    let text = body_text(response).await;
    assert!(
        text.contains("That item is removed and cannot be edited."),
        "{text}"
    );
    let request: Request = cookie_form(
        &token,
        Method::POST,
        &format!("/items/{id}/edit"),
        &form_body(&[("csrf", &csrf), ("do", "save")]),
    );
    let response = send(&app.router, request).await;
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    let text = body_text(response).await;
    assert!(
        text.contains("That item is removed and cannot be edited."),
        "{text}"
    );
}

/// 6. A body starting with a newline survives a round trip: the view writes
///    one extra newline (the browser eats one right after `<textarea>`), and
///    posting the body back unchanged answers `Unchanged`.
#[tokio::test]
async fn a_body_starting_with_a_newline_survives_a_round_trip() {
    let app = app().await;
    let mut item = draft(ItemKind::Note, "Leading newline");
    item.body = "\nhello".into();
    let id = filed(&app, item, fixtures::ts("2026-12-20T10:00:00Z")).await;
    let stored = app.store.item(id).await.unwrap().unwrap();
    let (token, csrf) = login(&app).await;
    let text = page(&app, &token, &format!("/items/{id}/edit")).await;
    let tag = "<textarea name=\"body\" id=\"edit-body\" rows=\"6\">";
    let rest = text.split_once(tag).expect("the textarea opens").1;
    let head: String = rest.chars().take(3).collect();
    assert_eq!(head, "\n\nh", "{rest:?}");
    let before = run_count(&app).await;
    let request: Request = cookie_form(
        &token,
        Method::POST,
        &format!("/items/{id}/edit"),
        &form_body(&[
            ("title", "Leading newline"),
            ("body", "\nhello"),
            ("status", "open"),
            ("due", ""),
            ("due_time", ""),
            ("waiting_on", ""),
            ("url", ""),
            ("price", ""),
            ("topics", ""),
            ("base", &stored.updated_at.to_string()),
            ("do", "save"),
            ("csrf", &csrf),
        ]),
    );
    let response = send(&app.router, request).await;
    assert_eq!(response.status(), StatusCode::OK);
    let text = body_text(response).await;
    assert!(text.contains("Nothing changed."), "{text}");
    assert_eq!(run_count(&app).await, before, "nothing was written");
}

/// 7. The page `<title>` is the fixed "Edit item" — never the item's title.
#[tokio::test]
async fn the_page_title_is_fixed() {
    let app = app().await;
    let id = filed(
        &app,
        draft(ItemKind::Note, "Secret plan"),
        fixtures::ts("2026-12-20T10:00:00Z"),
    )
    .await;
    let (token, _csrf) = login(&app).await;
    let text = page(&app, &token, &format!("/items/{id}/edit")).await;
    assert!(
        text.contains("<title>Edit item · Letopis</title>"),
        "{text}"
    );
    assert!(!text.contains("<title>Secret plan"), "{text}");
}

/// the leave guard compares with what the server sent —
/// `defaultValue` (and `defaultChecked` for a box), not the values found at
/// load — and every form on the stored page is marked `data-guard="clean"`,
/// the sensitivity part's form included.
#[tokio::test]
async fn the_leave_guard_reads_what_the_server_sent() {
    let script = letopis_web::assets::ASSETS
        .iter()
        .find(|(name, _, _)| *name == "app.js")
        .map(|(_, _, body)| *body)
        .expect("app.js is served");
    assert!(script.contains("beforeunload"), "{script}");
    assert!(script.contains("defaultValue"), "{script}");
    assert!(script.contains("defaultChecked"), "{script}");
    // the select reads its options' `selected` against
    // their `defaultSelected`, and the `defaultValue` fallback only stands
    // for a control that actually has one — a select and a button do not.
    assert!(script.contains("defaultSelected"), "{script}");
    assert!(script.contains("\"defaultValue\" in field"), "{script}");
    let app = app().await;
    let id = filed(
        &app,
        draft(ItemKind::Note, "Guard"),
        fixtures::ts("2026-12-20T10:00:00Z"),
    )
    .await;
    let (token, _csrf) = login(&app).await;
    let text = page(&app, &token, &format!("/items/{id}/edit")).await;
    assert!(text.contains("data-guard=\"clean\""), "{text}");
    assert!(!text.contains("data-guard=\"dirty\""), "{text}");
    assert!(
        text.contains(&format!(
            "action=\"/items/{id}/sensitivity\" data-guard=\"clean\""
        )),
        "{text}"
    );
    // Every select in a guarded form carries exactly one `selected` option —
    // one whose options carry none shows its first with `defaultSelected`
    // false and reads as changed.
    let status = between(&text, "<select name=\"status\"", "</select>");
    assert_eq!(status.matches("selected").count(), 1, "{status}");
    let level = between(&text, "<select name=\"level\"", "</select>");
    assert_eq!(level.matches("selected").count(), 1, "{level}");
}

/// the status options read as labels — "Open", "Done",
/// "Dropped" — while `value=` stays the raw name the form posts.
#[tokio::test]
async fn the_status_options_read_as_labels() {
    let app = app().await;
    let id = filed(
        &app,
        draft(ItemKind::Task, "Labels"),
        fixtures::ts("2026-12-20T10:00:00Z"),
    )
    .await;
    let (token, _csrf) = login(&app).await;
    let text = page(&app, &token, &format!("/items/{id}/edit")).await;
    assert!(
        text.contains("<option value=\"open\" selected>Open</option>"),
        "{text}"
    );
    assert!(
        text.contains("<option value=\"done\">Done</option>"),
        "{text}"
    );
    assert!(
        text.contains("<option value=\"dropped\">Dropped</option>"),
        "{text}"
    );
}

/// the "More" part's summary stands first in the part and
/// reads "More: waiting on, link, price" — without it the browser shows its
/// fallback word "Details".
#[tokio::test]
async fn the_more_part_summary_reads_its_fields() {
    let app = app().await;
    let id = filed(
        &app,
        draft(ItemKind::Note, "More summary"),
        fixtures::ts("2026-12-20T10:00:00Z"),
    )
    .await;
    let (token, _csrf) = login(&app).await;
    let text = page(&app, &token, &format!("/items/{id}/edit")).await;
    assert!(
        text.contains(
            "<details class=\"system\"><summary><h2>More: waiting on, link, price</h2></summary>"
        ),
        "{text}"
    );
}

/// the "More" part opens when one of its fields holds a value —
/// Waiting on, Link, Price — and stands closed, like the item page's closed
/// parts, when they are all empty.
#[tokio::test]
async fn more_opens_when_it_holds_something() {
    let app = app().await;
    let mut item = draft(ItemKind::Note, "More me");
    item.waiting_on = Some("money".into());
    let id = filed(&app, item, fixtures::ts("2026-12-20T10:00:00Z")).await;
    let plain = filed(
        &app,
        draft(ItemKind::Note, "Plain"),
        fixtures::ts("2026-12-20T10:00:00Z"),
    )
    .await;
    let (token, _csrf) = login(&app).await;
    let open = page(&app, &token, &format!("/items/{id}/edit")).await;
    assert!(open.contains("<details class=\"system\" open>"), "{open}");
    assert!(open.contains("value=\"money\""), "{open}");
    let closed = page(&app, &token, &format!("/items/{plain}/edit")).await;
    assert!(
        !closed.contains("<details class=\"system\" open>"),
        "{closed}"
    );
    assert!(closed.contains("<details class=\"system\">"), "{closed}");
}

/// the order and the markup moved, the posted names did not —
/// the form still posts every field under its own name.
#[tokio::test]
async fn the_fields_keep_their_names() {
    let app = app().await;
    let id = filed(
        &app,
        draft(ItemKind::Task, "Names"),
        fixtures::ts("2026-12-20T10:00:00Z"),
    )
    .await;
    let (token, _csrf) = login(&app).await;
    let text = page(&app, &token, &format!("/items/{id}/edit")).await;
    for name in [
        "title",
        "body",
        "status",
        "due",
        "due_time",
        "waiting_on",
        "url",
        "price",
        "topics",
        "base",
        "csrf",
        "do",
    ] {
        assert!(text.contains(&format!("name=\"{name}\"")), "{text}");
    }
}

/// Enter in a field presses the form's first submit button —
/// Save stands first in the HTML, Preview after it, so Enter saves.
#[tokio::test]
async fn the_save_button_stands_first() {
    let app = app().await;
    let id = filed(
        &app,
        draft(ItemKind::Note, "Order"),
        fixtures::ts("2026-12-20T10:00:00Z"),
    )
    .await;
    let (token, _csrf) = login(&app).await;
    let text = page(&app, &token, &format!("/items/{id}/edit")).await;
    let save = text.find("value=\"save\"").expect("the save button");
    let preview = text.find("value=\"preview\"").expect("the preview button");
    assert!(save < preview, "{text}");
}

/// The leave guard rides the form's `data-guard` — clean on
/// the stored page, dirty on every render that holds text that is not saved:
/// a preview, a 422, a 409.
#[tokio::test]
async fn the_form_marks_its_guard_on_every_render() {
    let app = app().await;
    let id = filed(
        &app,
        draft(ItemKind::Note, "Guard me"),
        fixtures::ts("2026-12-20T10:00:00Z"),
    )
    .await;
    let (token, csrf) = login(&app).await;
    let clean = page(&app, &token, &format!("/items/{id}/edit")).await;
    assert!(clean.contains("data-guard=\"clean\""), "{clean}");
    let preview = post_edit(&app, &token, &csrf, id, &[("do", "preview")]).await;
    assert_eq!(preview.status(), StatusCode::OK);
    assert!(
        body_text(preview).await.contains("data-guard=\"dirty\""),
        "the preview holds unsaved text"
    );
    let bad = post_edit(&app, &token, &csrf, id, &[("due", "2026-13-45")]).await;
    assert_eq!(bad.status(), StatusCode::UNPROCESSABLE_ENTITY);
    assert!(
        body_text(bad).await.contains("data-guard=\"dirty\""),
        "the 422 holds unsaved text"
    );
    let opened = page(&app, &token, &format!("/items/{id}/edit")).await;
    let old_base = hidden(&opened, "base").expect("the base");
    retitled(
        &app,
        id,
        "Changed elsewhere",
        fixtures::ts("2026-12-20T11:00:00Z"),
    )
    .await;
    let conflict = post_edit(
        &app,
        &token,
        &csrf,
        id,
        &[("base", &old_base), ("title", "Mine")],
    )
    .await;
    assert_eq!(conflict.status(), StatusCode::CONFLICT);
    assert!(
        body_text(conflict).await.contains("data-guard=\"dirty\""),
        "the 409 holds unsaved text"
    );
}

/// a bad date is told at the date — the input carries
/// `aria-invalid` and `aria-describedby` pointing at the message under it, the
/// message stands in the bad colour with the alert icon, and the one message
/// above counts the fields and links to the first.
#[tokio::test]
async fn a_bad_date_is_told_at_the_date() {
    let app = app().await;
    let id = filed(
        &app,
        draft(ItemKind::Note, "Bad date"),
        fixtures::ts("2026-12-20T10:00:00Z"),
    )
    .await;
    let (token, csrf) = login(&app).await;
    let response = post_edit(&app, &token, &csrf, id, &[("due", "2026-13-45")]).await;
    assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY);
    let text = body_text(response).await;
    let due = between(&text, "name=\"due\"", ">");
    assert!(due.contains("aria-invalid=\"true\""), "{due}");
    assert!(due.contains("aria-describedby=\"edit-due-error\""), "{due}");
    assert!(due.contains("autofocus"), "{due}");
    let line = "<p class=\"is-bad\" id=\"edit-due-error\">";
    assert!(text.contains(line), "{text}");
    let err = between(&text, line, "</p>");
    assert!(err.contains("<svg"), "{err}");
    assert!(
        err.contains("This is not a date. Use the picker or YYYY-MM-DD."),
        "{err}"
    );
    assert!(text.contains("1 field needs a look."), "{text}");
    assert!(text.contains("href=\"#edit-due\""), "{text}");
}

/// what was typed stays — a blank title and a bad date answer
/// 422 with both errors at their fields, the typed text kept in the form, the
/// form marked dirty and the summary counting two fields and linking to the
/// first wrong one.
#[tokio::test]
async fn typed_text_survives_an_error() {
    let app = app().await;
    let id = filed(
        &app,
        draft(ItemKind::Note, "Typed"),
        fixtures::ts("2026-12-20T10:00:00Z"),
    )
    .await;
    let (token, csrf) = login(&app).await;
    let response = post_edit(
        &app,
        &token,
        &csrf,
        id,
        &[
            ("title", ""),
            ("due", "2026-13-45"),
            ("waiting_on", "money"),
        ],
    )
    .await;
    assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY);
    let text = body_text(response).await;
    assert!(text.contains("value=\"money\""), "{text}");
    assert!(text.contains("value=\"2026-13-45\""), "{text}");
    assert!(text.contains("data-guard=\"dirty\""), "{text}");
    assert!(text.contains("2 fields need a look."), "{text}");
    let title = between(&text, "name=\"title\"", ">");
    assert!(title.contains("autofocus"), "{title}");
    assert!(
        title.contains("aria-describedby=\"edit-title-error\""),
        "{title}"
    );
    assert!(text.contains("href=\"#edit-title\""), "{text}");
    assert!(text.contains("The title is empty."), "{text}");
}

/// A POST of the editor with the item's current values, the given overrides
/// replacing (or adding) fields, and the CSRF token.
async fn post_edit(
    app: &App,
    token: &str,
    csrf: &str,
    id: ItemId,
    overrides: &[(&str, &str)],
) -> Response {
    let stored = app.store.item(id).await.unwrap().unwrap();
    let mut fields: Vec<(String, String)> = vec![
        ("title".into(), stored.title.clone()),
        ("body".into(), stored.body.clone()),
        ("status".into(), stored.status.as_str().to_string()),
        (
            "due".into(),
            stored.due.map(|date| date.to_string()).unwrap_or_default(),
        ),
        (
            "due_time".into(),
            stored
                .due_time
                .map(|time| time.to_string())
                .unwrap_or_default(),
        ),
        (
            "waiting_on".into(),
            stored.waiting_on.clone().unwrap_or_default(),
        ),
        ("url".into(), stored.url.clone().unwrap_or_default()),
        ("price".into(), stored.price.clone().unwrap_or_default()),
        (
            "topics".into(),
            stored
                .topics
                .iter()
                .map(|topic| topic.as_str())
                .collect::<Vec<_>>()
                .join(", "),
        ),
        ("base".into(), stored.updated_at.to_string()),
        ("do".into(), "save".into()),
        ("csrf".into(), csrf.to_string()),
    ];
    for (name, value) in overrides {
        match fields.iter_mut().find(|(field, _)| field == name) {
            Some(slot) => slot.1 = value.to_string(),
            None => fields.push((name.to_string(), value.to_string())),
        }
    }
    let body = form_body(
        &fields
            .iter()
            .map(|(name, value)| (name.as_str(), value.as_str()))
            .collect::<Vec<_>>(),
    );
    send(
        &app.router,
        cookie_form(token, Method::POST, &format!("/items/{id}/edit"), &body),
    )
    .await
}

/// The run id of a save's flash cookie: the undo part carries
/// it — `change:<change>:<run>` or `run:<run>` — parsed the way the item page
/// reads it.
fn run_of(response: &Response) -> String {
    let flash = flash_cookie(response);
    let undo = flash.split_once('!').map_or("", |(_, undo)| undo);
    match UndoId::parse(undo).expect("the flash carries the undo") {
        UndoId::Change { run, .. } => run.to_string(),
        UndoId::Run(run) => run.to_string(),
        UndoId::Setting(_) => panic!("a save never carries a settings undo"),
    }
}

/// The flash cookie's value of a redirect response: the saved
/// edit's message and undo ride it.
fn flash_cookie(response: &Response) -> String {
    response
        .headers()
        .get_all(SET_COOKIE)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .find_map(|value| value.strip_prefix("__Host-letopis_flash="))
        .expect("the redirect carries the flash cookie")
        .split(';')
        .next()
        .expect("a value")
        .to_string()
}

/// The page at `uri` carrying the session and the flash cookie.
async fn page_with_flash(app: &App, token: &str, flash: &str, uri: &str) -> String {
    body_text(
        send(
            &app.router,
            Request::builder()
                .method(Method::GET)
                .uri(uri)
                .header(
                    COOKIE,
                    format!("__Host-letopis_session={token}; __Host-letopis_flash={flash}"),
                )
                .body(Body::from(""))
                .unwrap(),
        )
        .await,
    )
    .await
}

/// The change log row's id of a run that holds exactly one change: the saved page's Undo posts it.
async fn the_one_change(app: &App, run: &str) -> String {
    let run = RunId::from_str(run).expect("the run id parses");
    let records = app.store.run_changes(run).await.expect("the rows read");
    assert_eq!(records.len(), 1, "the run holds one change");
    records[0].id.to_string()
}

/// The number of user runs in the store.
async fn user_run_count(app: &App) -> usize {
    app.store
        .recent_runs(None, 1000)
        .await
        .unwrap()
        .iter()
        .filter(|run| run.kind == RunKind::User)
        .count()
}

/// 8. Preview renders the body as Markdown below the form and writes nothing:
///    `**x**` becomes `<strong>`, a script tag stays escaped text.
#[tokio::test]
async fn preview_renders_markdown_and_writes_nothing() {
    let app = app().await;
    let mut item = draft(ItemKind::Note, "Preview me");
    item.body = "**x** <script>".into();
    let id = filed(&app, item, fixtures::ts("2026-12-20T10:00:00Z")).await;
    let (token, csrf) = login(&app).await;
    let before = run_count(&app).await;
    let response = post_edit(&app, &token, &csrf, id, &[("do", "preview")]).await;
    assert_eq!(response.status(), StatusCode::OK);
    let text = body_text(response).await;
    assert!(text.contains("<strong>x</strong>"), "{text}");
    assert!(text.contains("&lt;script&gt;"), "{text}");
    let stored = app.store.item(id).await.unwrap().unwrap();
    assert_eq!(stored.body, "**x** <script>");
    assert_eq!(run_count(&app).await, before, "nothing was written");
}

/// 9. saving goes straight back to the item with "Saved." and
///    the undo — the flash carries the run's one change, the item page shows
///    the message and the undo form, and the stored item has the new values.
#[tokio::test]
async fn saving_returns_to_the_item_with_undo() {
    let app = app().await;
    let mut item = draft(ItemKind::Task, "Build the NAS");
    item.body = "With the 4TB disks.".into();
    let id = filed(&app, item, fixtures::ts("2026-12-20T10:00:00Z")).await;
    let (token, csrf) = login(&app).await;
    let before = user_run_count(&app).await;
    let response = post_edit(
        &app,
        &token,
        &csrf,
        id,
        &[
            ("title", "Build the NAS server"),
            ("body", "With the 8TB disks."),
        ],
    )
    .await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    let location = response.headers().get(LOCATION).unwrap().to_str().unwrap();
    assert_eq!(location, format!("/items/{id}"));
    let run = run_of(&response);
    let stored = app.store.item(id).await.unwrap().unwrap();
    assert_eq!(stored.title, "Build the NAS server");
    assert_eq!(stored.body, "With the 8TB disks.");
    assert_eq!(stored.provenance, Provenance::Confirmed);
    assert_eq!(user_run_count(&app).await, before + 1, "one new user run");
    // The flash: the fixed "Saved." — never the title — and the run's one
    // change as the undo.
    let flash = flash_cookie(&response);
    assert!(flash.starts_with("o.Saved.!change:"), "{flash}");
    let change = the_one_change(&app, &run).await;
    assert!(flash.contains(&format!("change:{change}:{run}")), "{flash}");
    let page = page_with_flash(&app, &token, &flash, &format!("/items/{id}")).await;
    assert!(page.contains("Saved."), "{page}");
    assert!(
        page.contains(&format!("action=\"/log/change/{change}/undo\"")),
        "{page}"
    );
}

/// 10. the saved page is gone — its address redirects to the
///     item, with or without a run; a malformed item id is the plain 404.
#[tokio::test]
async fn the_old_saved_address_redirects() {
    let app = app().await;
    let id = filed(
        &app,
        draft(ItemKind::Note, "Undo me"),
        fixtures::ts("2026-12-20T10:00:00Z"),
    )
    .await;
    let (token, _csrf) = login(&app).await;
    let with_run = send(
        &app.router,
        cookie_form(
            &token,
            Method::GET,
            &format!("/items/{id}/edit/saved?run=nope"),
            "",
        ),
    )
    .await;
    assert_eq!(with_run.status(), StatusCode::SEE_OTHER);
    assert_eq!(with_run.headers()[LOCATION], format!("/items/{id}"));
    let plain = send(
        &app.router,
        cookie_form(&token, Method::GET, &format!("/items/{id}/edit/saved"), ""),
    )
    .await;
    assert_eq!(plain.status(), StatusCode::SEE_OTHER);
    assert_eq!(plain.headers()[LOCATION], format!("/items/{id}"));
    let bad = send(
        &app.router,
        cookie_form(&token, Method::GET, "/items/not-a-uuid/edit/saved", ""),
    )
    .await;
    assert_eq!(bad.status(), StatusCode::NOT_FOUND);
}

/// 10b. the save's undo works — pressing the flash's Undo on
///      the run's one change takes the item back as it was.
#[tokio::test]
async fn a_saved_edit_offers_undo_and_it_works() {
    let app = app().await;
    let id = filed(
        &app,
        draft(ItemKind::Note, "Undo me"),
        fixtures::ts("2026-12-20T10:00:00Z"),
    )
    .await;
    let (token, csrf) = login(&app).await;
    let response = post_edit(&app, &token, &csrf, id, &[("title", "Undo me now")]).await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    let run = run_of(&response);
    let change = the_one_change(&app, &run).await;
    let undo = send(
        &app.router,
        cookie_form(
            &token,
            Method::POST,
            &format!("/log/change/{change}/undo"),
            &form_body(&[("csrf", csrf.as_str()), ("run", run.as_str())]),
        ),
    )
    .await;
    assert_eq!(undo.status(), StatusCode::SEE_OTHER);
    let stored = app.store.item(id).await.unwrap().unwrap();
    assert_eq!(stored.title, "Undo me", "the item is as before");
}

/// 11. An edit equal to the stored item: 200 with the note, nothing written.
#[tokio::test]
async fn unchanged_says_nothing_changed_and_writes_nothing() {
    let app = app().await;
    let id = filed(
        &app,
        draft(ItemKind::Note, "Same same"),
        fixtures::ts("2026-12-20T10:00:00Z"),
    )
    .await;
    let (token, csrf) = login(&app).await;
    let before = run_count(&app).await;
    let response = post_edit(&app, &token, &csrf, id, &[]).await;
    assert_eq!(response.status(), StatusCode::OK);
    let text = body_text(response).await;
    assert!(text.contains("Nothing changed."), "{text}");
    assert_eq!(run_count(&app).await, before, "nothing was written");
}

/// 12. Invalid input is 422 and keeps what was typed: a blank title, a due
///    date that does not exist, a status the kind refuses, five topics — each
///    writes nothing.
#[tokio::test]
async fn invalid_input_is_422_and_keeps_what_was_typed() {
    let app = app().await;
    let mut item = draft(ItemKind::Note, "Invalid me");
    item.topics = vec![fixtures::topic("car")];
    let id = filed(&app, item, fixtures::ts("2026-12-20T10:00:00Z")).await;
    let (token, csrf) = login(&app).await;
    let before = run_count(&app).await;
    struct Case {
        overrides: Vec<(&'static str, &'static str)>,
        name: &'static str,
        kept: Vec<&'static str>,
    }
    let cases = vec![
        Case {
            overrides: vec![("title", "")],
            name: "blank title",
            kept: vec![],
        },
        Case {
            overrides: vec![("due", "2026-13-45")],
            name: "due date",
            kept: vec!["2026-13-45"],
        },
        Case {
            overrides: vec![("status", "decided")],
            name: "status the kind refuses",
            kept: vec!["This status does not fit this kind of item."],
        },
        Case {
            overrides: vec![("topics", "a,b,c,d,e")],
            name: "five topics",
            kept: vec!["a,b,c,d,e", "at most 3 topics"],
        },
    ];
    for case in &cases {
        let response = post_edit(&app, &token, &csrf, id, &case.overrides).await;
        assert_eq!(
            response.status(),
            StatusCode::UNPROCESSABLE_ENTITY,
            "{}",
            case.name
        );
        let text = body_text(response).await;
        for needle in &case.kept {
            assert!(text.contains(needle), "{}: {needle} missing", case.name);
        }
        assert!(text.contains("name=\"base\""), "{}", case.name);
    }
    assert_eq!(run_count(&app).await, before, "nothing was written");
    let stored = app.store.item(id).await.unwrap().unwrap();
    assert_eq!(stored.title, "Invalid me");
}

/// 13. A `sensitivity` field in the posted edit form is ignored: the item
///    keeps its level and the rest of the edit saves.
#[tokio::test]
async fn a_sensitivity_field_in_the_edit_post_is_ignored() {
    let app = app().await;
    let id = filed(
        &app,
        draft(ItemKind::Note, "Level stays"),
        fixtures::ts("2026-12-20T10:00:00Z"),
    )
    .await;
    let (token, csrf) = login(&app).await;
    let response = post_edit(
        &app,
        &token,
        &csrf,
        id,
        &[("title", "Level stays now"), ("sensitivity", "sensitive")],
    )
    .await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    let stored = app.store.item(id).await.unwrap().unwrap();
    assert_eq!(stored.title, "Level stays now");
    assert_eq!(stored.sensitivity, Sensitivity::Normal);
    assert_eq!(stored.provenance, Provenance::Confirmed);
}

/// 14. A POST without the CSRF token is 403 and writes nothing; so is one
///    from a foreign Origin.
#[tokio::test]
async fn a_post_without_a_csrf_token_is_403_and_writes_nothing() {
    let app = app().await;
    let id = filed(
        &app,
        draft(ItemKind::Note, "No token"),
        fixtures::ts("2026-12-20T10:00:00Z"),
    )
    .await;
    let (token, _csrf) = login(&app).await;
    let before = run_count(&app).await;
    let stored = app.store.item(id).await.unwrap().unwrap();
    let body = form_body(&[
        ("title", "No token now"),
        ("body", stored.body.as_str()),
        ("status", stored.status.as_str()),
        ("base", stored.updated_at.to_string().as_str()),
        ("do", "save"),
    ]);
    let response = send(
        &app.router,
        cookie_form(&token, Method::POST, &format!("/items/{id}/edit"), &body),
    )
    .await;
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    // The same form from a foreign origin: the layer refuses before the session.
    let foreign: Request = Request::builder()
        .method(Method::POST)
        .uri(format!("/items/{id}/edit"))
        .header("content-type", "application/x-www-form-urlencoded")
        .header(HOST, "letopis.test")
        .header(ORIGIN, "http://evil.test")
        .header(COOKIE, format!("__Host-letopis_session={token}"))
        .body(Body::from(body))
        .unwrap();
    let response = send_bare(&app.router, foreign).await;
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    assert_eq!(run_count(&app).await, before, "nothing was written");
    let stored = app.store.item(id).await.unwrap().unwrap();
    assert_eq!(stored.title, "No token");
}

/// 15. A sensitive item cannot be posted with the toggle off: 403, the item
///    unchanged, no run.
#[tokio::test]
async fn a_sensitive_item_cannot_be_posted_with_the_toggle_off() {
    let app = app().await;
    let mut item = draft(ItemKind::Note, "Hidden post");
    item.sensitivity = Sensitivity::Sensitive;
    let id = filed(&app, item, fixtures::ts("2026-12-20T10:00:00Z")).await;
    let (token, csrf) = login(&app).await;
    let before = run_count(&app).await;
    let response = post_edit(&app, &token, &csrf, id, &[("title", "Changed anyway")]).await;
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    let text = body_text(response).await;
    assert!(!text.contains("Hidden post"), "{text}");
    assert_eq!(run_count(&app).await, before, "nothing was written");
    let stored = app.store.item(id).await.unwrap().unwrap();
    assert_eq!(stored.title, "Hidden post");
}

/// 16. A body of 20 000 `é` (about 120 KB form-encoded, far over the global
///    16 KiB) saves past it: 303 and the stored body is whole; the same body
///    previews with 200.
#[tokio::test]
async fn a_large_body_saves_past_the_global_limit() {
    let app = app().await;
    let mut item = draft(ItemKind::Note, "Long body");
    item.body = "x".repeat(100);
    let id = filed(&app, item, fixtures::ts("2026-12-20T10:00:00Z")).await;
    let (token, csrf) = login(&app).await;
    let big = "é".repeat(20_000);
    let preview = post_edit(
        &app,
        &token,
        &csrf,
        id,
        &[("body", &big), ("do", "preview")],
    )
    .await;
    assert_eq!(preview.status(), StatusCode::OK);
    let response = post_edit(&app, &token, &csrf, id, &[("body", &big)]).await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    let stored = app.store.item(id).await.unwrap().unwrap();
    assert_eq!(stored.body, big);
}

/// The cap counts what the engine counts — the posted body
/// with CRLF and lone CR normalised to LF — and only where the engine stands
/// it, on a body that differs from the stored one: a CRLF body exactly at the
/// limit after the normalisation (one over it raw — the raw count is what a
/// wrong check reads) saves, and the engine's own normalisation leaves the
/// stored body with the LF.
#[tokio::test]
async fn a_crlf_body_at_the_limit_saves() {
    let app = app().await;
    let mut item = draft(ItemKind::Note, "At the limit");
    item.body = "x".repeat(100);
    let id = filed(&app, item, fixtures::ts("2026-12-20T10:00:00Z")).await;
    let (token, csrf) = login(&app).await;
    let at_limit = format!("{}{}", "a".repeat(MAX_BODY_CHARS - 1), "\r\n");
    let response = post_edit(&app, &token, &csrf, id, &[("body", &at_limit)]).await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    let stored = app.store.item(id).await.unwrap().unwrap();
    assert_eq!(
        stored.body,
        format!("{}{}", "a".repeat(MAX_BODY_CHARS - 1), "\n")
    );
}

/// An old over-long body never blocks a title edit — the
/// cap stands only on a body that changes. The over-long body goes in through
/// the store: the cap is the engine's edit rule, not the store's.
#[tokio::test]
async fn an_unchanged_over_long_body_with_a_new_title_saves() {
    let app = app().await;
    let mut set = ChangeSet::new(RunKind::Filing, None);
    set.ops = vec![ChangeOp::Create {
        draft: ItemDraft {
            body: "x".repeat(MAX_BODY_CHARS + 1),
            ..draft(ItemKind::Note, "Old body")
        },
        reason: "test".into(),
    }];
    let id = app
        .store
        .apply(set, fixtures::ts("2026-12-20T10:00:00Z"))
        .await
        .expect("the set applies")
        .created(0)
        .expect("the op created an item");
    let (token, csrf) = login(&app).await;
    let response = post_edit(&app, &token, &csrf, id, &[("title", "New title")]).await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    let stored = app.store.item(id).await.unwrap().unwrap();
    assert_eq!(stored.title, "New title");
    assert_eq!(stored.body, "x".repeat(MAX_BODY_CHARS + 1));
}

/// an edit that conflicts on an item that became
/// sensitive meanwhile answers 409 with the hidden page — the engine's `item`
/// read (the second one) is gated, so the item turns sensitive while the POST
/// is in flight; the answer carries no item text and no form of its own.
#[tokio::test]
async fn an_edit_conflict_on_a_sensitive_item_answers_409_with_the_hidden_page() {
    let app = app().await;
    let id = filed(
        &app,
        draft(ItemKind::Note, "Fix the pump"),
        fixtures::ts("2026-12-20T10:00:00Z"),
    )
    .await;
    let (token, csrf) = login(&app).await;
    let opened = page(&app, &token, &format!("/items/{id}/edit")).await;
    let old_base = hidden(&opened, "base").expect("the form carries the base");
    retitled(
        &app,
        id,
        "Changed elsewhere",
        fixtures::ts("2026-12-20T11:00:00Z"),
    )
    .await;
    let store = app.store.clone();
    let reads = Arc::new(AtomicUsize::new(0));
    let (tx, rx) = tokio::sync::oneshot::channel::<()>();
    let gate = Arc::new(Mutex::new(Some(rx)));
    let reads_hook = Arc::clone(&reads);
    let gate_hook = Arc::clone(&gate);
    let hooked = Arc::new(HookedStore::new(store.clone(), move |name| {
        if name == "item"
            && reads_hook.fetch_add(1, Ordering::SeqCst) == 1
            && let Some(rx) = gate_hook.lock().unwrap().take()
        {
            return Hook::Run(Box::pin(async move {
                let _ = rx.await;
            }));
        }
        Hook::Pass
    }));
    let app = app_with_store(&app, hooked);
    let router = app.router.clone();
    let handle = tokio::spawn(async move {
        send(
            &router,
            cookie_form(
                &token,
                Method::POST,
                &format!("/items/{id}/edit"),
                &form_body(&[
                    ("csrf", &csrf),
                    ("title", "My title"),
                    ("body", ""),
                    ("status", "open"),
                    ("due", ""),
                    ("due_time", ""),
                    ("waiting_on", ""),
                    ("url", ""),
                    ("price", ""),
                    ("topics", ""),
                    ("base", &old_base),
                    ("do", "save"),
                ]),
            ),
        )
        .await
    });
    // Wait until the POST is at the engine's read, then mark the item
    // sensitive with a fresh updated_at.
    while reads.load(Ordering::SeqCst) < 2 {
        tokio::task::yield_now().await;
    }
    let mut set = ChangeSet::new(RunKind::User, None);
    set.ops = vec![ChangeOp::Update {
        id,
        patch: ItemPatch {
            sensitivity: Some(Sensitivity::Sensitive),
            ..Default::default()
        },
        reason: "marked".into(),
    }];
    store
        .apply(set, fixtures::ts("2026-12-20T12:00:00Z"))
        .await
        .expect("the mark applies");
    tx.send(()).expect("the gate opens");
    let response = handle.await.expect("the request answers");
    assert_eq!(response.status(), StatusCode::CONFLICT);
    let text = body_text(response).await;
    assert!(text.contains("This item is sensitive"), "{text}");
    assert!(!text.contains("Fix the pump"), "{text}");
    assert!(!text.contains("Changed elsewhere"), "{text}");
    assert!(
        !text.contains(&format!("action=\"/items/{id}/edit\"")),
        "{text}"
    );
}

/// the error message stands outside the `<label>` — the
/// label's name is not the error — in the field's own box under it, with the
/// icon and the words on one line.
#[tokio::test]
async fn the_error_message_stands_outside_its_label() {
    let app = app().await;
    let id = filed(
        &app,
        draft(ItemKind::Note, "Outside"),
        fixtures::ts("2026-12-20T10:00:00Z"),
    )
    .await;
    let (token, csrf) = login(&app).await;
    let response = post_edit(&app, &token, &csrf, id, &[("due", "2026-13-45")]).await;
    assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY);
    let text = body_text(response).await;
    // The field's box holds the label, then the message after its close.
    assert!(
        text.contains("<div class=\"edit-field\"><label>Due"),
        "{text}"
    );
    assert!(
        text.contains("</label><p class=\"is-bad\" id=\"edit-due-error\">"),
        "{text}"
    );
    // The icon rides the words, in the message's own line.
    let line = between(&text, "<p class=\"is-bad\" id=\"edit-due-error\">", "</p>");
    assert!(line.contains("<svg"), "{line}");
    assert!(
        line.contains("This is not a date. Use the picker or YYYY-MM-DD."),
        "{line}"
    );
}

/// the bad-time sentence has its test — a time that is
/// not a time answers 422 with the settled sentence at the time field, the
/// input pointing at it with `aria-describedby`.
#[tokio::test]
async fn a_bad_time_is_told_at_the_time() {
    let app = app().await;
    let id = filed(
        &app,
        draft(ItemKind::Note, "Bad time"),
        fixtures::ts("2026-12-20T10:00:00Z"),
    )
    .await;
    let (token, csrf) = login(&app).await;
    let response = post_edit(
        &app,
        &token,
        &csrf,
        id,
        &[("due", "2026-12-25"), ("due_time", "25:00")],
    )
    .await;
    assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY);
    let text = body_text(response).await;
    let line = "<p class=\"is-bad\" id=\"edit-due-time-error\">";
    assert!(text.contains(line), "{text}");
    let err = between(&text, line, "</p>");
    assert!(err.contains("This is not a time. Use HH:MM."), "{err}");
    let time = between(&text, "name=\"due_time\"", ">");
    assert!(
        time.contains("aria-describedby=\"edit-due-time-error\""),
        "{time}"
    );
}

/// The field rules stand as tests — an over-long title, an
/// over-long body and a time without a date each answer 422 with their message
/// at their field, the input pointing at it with `aria-describedby`.
#[tokio::test]
async fn the_field_rules_answer_at_their_fields() {
    let app = app().await;
    let id = filed(
        &app,
        draft(ItemKind::Note, "Rules"),
        fixtures::ts("2026-12-20T10:00:00Z"),
    )
    .await;
    let (token, csrf) = login(&app).await;
    // An over-long title: the message stands at the title, which takes the
    // autofocus as the first wrong field.
    let long_title = "x".repeat(121);
    let response = post_edit(&app, &token, &csrf, id, &[("title", &long_title)]).await;
    assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY);
    let text = body_text(response).await;
    assert!(
        text.contains("The title is longer than 120 characters."),
        "{text}"
    );
    let title = between(&text, "name=\"title\"", ">");
    assert!(
        title.contains("aria-describedby=\"edit-title-error\""),
        "{title}"
    );
    assert!(title.contains("autofocus"), "{title}");
    // An over-long body: the message stands at the body.
    let long_body = "x".repeat(MAX_BODY_CHARS + 1);
    let response = post_edit(&app, &token, &csrf, id, &[("body", &long_body)]).await;
    assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY);
    let text = body_text(response).await;
    assert!(
        text.contains("The body is longer than 20000 characters."),
        "{text}"
    );
    let body = between(&text, "name=\"body\"", ">");
    assert!(
        body.contains("aria-describedby=\"edit-body-error\""),
        "{body}"
    );
    // A time without a date: the message stands at the time.
    let response = post_edit(&app, &token, &csrf, id, &[("due_time", "10:00:00")]).await;
    assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY);
    let text = body_text(response).await;
    assert!(text.contains("The time needs a date."), "{text}");
    let time = between(&text, "name=\"due_time\"", ">");
    assert!(
        time.contains("aria-describedby=\"edit-due-time-error\""),
        "{time}"
    );
}

/// The engine's own refusal shows as the one message above
/// the form, not a field's — a repeating item whose anchor date the edit
/// clears fails the engine's `validate_repeat` rule, and the 422 carries its
/// words above the form with the form marked dirty.
#[tokio::test]
async fn the_engine_invalid_stands_above_the_form() {
    let app = app().await;
    let mut set = ChangeSet::new(RunKind::Filing, None);
    set.ops = vec![ChangeOp::Create {
        draft: ItemDraft {
            due: Some(fixtures::date("2026-12-25")),
            repeat: Some(Repeat {
                rule: RepeatRule::Yearly,
                end: None,
                lead_days: None,
            }),
            ..draft(ItemKind::Task, "Repeats yearly")
        },
        reason: "test".into(),
    }];
    let id = app
        .store
        .apply(set, fixtures::ts("2026-12-20T10:00:00Z"))
        .await
        .expect("the set applies")
        .created(0)
        .expect("the op created an item");
    let (token, csrf) = login(&app).await;
    let response = post_edit(&app, &token, &csrf, id, &[("due", "")]).await;
    assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY);
    let text = body_text(response).await;
    assert!(
        text.contains("a repeating item needs its anchor date"),
        "{text}"
    );
    assert!(!text.contains("fields need a look"), "{text}");
    assert!(text.contains("data-guard=\"dirty\""), "{text}");
}

/// 17. A body over 256 KiB is 413 and writes nothing: no new run, the item
///    unchanged.
#[tokio::test]
async fn a_body_over_256_kib_is_413_and_writes_nothing() {
    let app = app().await;
    let mut item = draft(ItemKind::Note, "Huge body");
    item.body = "x".repeat(100);
    let id = filed(&app, item, fixtures::ts("2026-12-20T10:00:00Z")).await;
    let (token, csrf) = login(&app).await;
    let before = run_count(&app).await;
    let huge = "é".repeat(60_000);
    let response = post_edit(&app, &token, &csrf, id, &[("body", &huge)]).await;
    assert_eq!(response.status(), StatusCode::PAYLOAD_TOO_LARGE);
    assert_eq!(run_count(&app).await, before, "nothing was written");
    let stored = app.store.item(id).await.unwrap().unwrap();
    assert_eq!(stored.body, "x".repeat(100));
}

/// Move `id`'s title through the store at `at`; the item's new `updated_at`.
async fn retitled(app: &App, id: ItemId, title: &str, at: Timestamp) -> Timestamp {
    let mut set = ChangeSet::new(RunKind::User, None);
    set.ops = vec![ChangeOp::Update {
        id,
        patch: ItemPatch {
            title: Some(title.to_string()),
            ..Default::default()
        },
        reason: "test".into(),
    }];
    app.store.apply(set, at).await.unwrap();
    app.store.item(id).await.unwrap().unwrap().updated_at
}

/// 18. A stale base is 409: the "Stored now" panel lists the differing field
///     with the stored value, the form holds the submitted text, the hidden
///     `base` is the stored `updated_at`, and this post wrote no run.
#[tokio::test]
async fn a_stale_base_is_409_shows_both_versions_and_writes_nothing() {
    let app = app().await;
    let mut item = draft(ItemKind::Note, "Original title");
    item.body = "old body".into();
    let id = filed(&app, item, fixtures::ts("2026-12-20T10:00:00Z")).await;
    let (token, csrf) = login(&app).await;
    let opened = page(&app, &token, &format!("/items/{id}/edit")).await;
    let old_base = hidden(&opened, "base").expect("the base");
    let stored_at = retitled(
        &app,
        id,
        "Changed elsewhere",
        fixtures::ts("2026-12-20T11:00:00Z"),
    )
    .await;
    let before = run_count(&app).await;
    let response = post_edit(
        &app,
        &token,
        &csrf,
        id,
        &[
            ("base", &old_base),
            ("title", "My submitted title"),
            ("body", "my body"),
        ],
    )
    .await;
    assert_eq!(response.status(), StatusCode::CONFLICT);
    let text = body_text(response).await;
    assert!(
        text.contains("This item changed after you opened it"),
        "{text}"
    );
    assert!(text.contains("Stored now"), "{text}");
    assert!(text.contains("Changed elsewhere"), "{text}");
    assert!(text.contains("old body"), "{text}");
    assert!(text.contains("value=\"My submitted title\""), "{text}");
    assert_eq!(
        hidden(&text, "base").as_deref(),
        Some(stored_at.to_string().as_str())
    );
    assert_eq!(run_count(&app).await, before, "this post wrote no run");
}

/// 19. Resubmitting with the new base is the conscious overwrite: 303 and the
///     stored item has the submitted values.
#[tokio::test]
async fn resubmitting_with_the_new_base_saves() {
    let app = app().await;
    let id = filed(
        &app,
        draft(ItemKind::Note, "Original title"),
        fixtures::ts("2026-12-20T10:00:00Z"),
    )
    .await;
    let (token, csrf) = login(&app).await;
    let opened = page(&app, &token, &format!("/items/{id}/edit")).await;
    let old_base = hidden(&opened, "base").expect("the base");
    retitled(
        &app,
        id,
        "Changed elsewhere",
        fixtures::ts("2026-12-20T11:00:00Z"),
    )
    .await;
    let conflict = post_edit(
        &app,
        &token,
        &csrf,
        id,
        &[("base", &old_base), ("title", "My submitted title")],
    )
    .await;
    assert_eq!(conflict.status(), StatusCode::CONFLICT);
    let text = body_text(conflict).await;
    let new_base = hidden(&text, "base").expect("the new base");
    let response = post_edit(
        &app,
        &token,
        &csrf,
        id,
        &[("base", &new_base), ("title", "My submitted title")],
    )
    .await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    let stored = app.store.item(id).await.unwrap().unwrap();
    assert_eq!(stored.title, "My submitted title");
}

/// 20. The conflict panel escapes the stored text: a stored title with a
///     script tag reaches the page only as escaped text.
#[tokio::test]
async fn conflict_text_is_escaped() {
    let app = app().await;
    let id = filed(
        &app,
        draft(ItemKind::Note, "Original title"),
        fixtures::ts("2026-12-20T10:00:00Z"),
    )
    .await;
    let (token, csrf) = login(&app).await;
    let opened = page(&app, &token, &format!("/items/{id}/edit")).await;
    let old_base = hidden(&opened, "base").expect("the base");
    retitled(
        &app,
        id,
        "<script>alert(1)</script>",
        fixtures::ts("2026-12-20T11:00:00Z"),
    )
    .await;
    let response = post_edit(
        &app,
        &token,
        &csrf,
        id,
        &[("base", &old_base), ("title", "My title")],
    )
    .await;
    assert_eq!(response.status(), StatusCode::CONFLICT);
    let text = body_text(response).await;
    assert!(!text.contains("<script>alert(1)</script>"), "{text}");
    assert!(
        text.contains("&lt;script&gt;alert(1)&lt;/script&gt;"),
        "{text}"
    );
}

/// the conflict page shows both values per changed field —
/// "Yours" and "Stored now" — the form keeps the submitted text and the stored
/// base, and the Save button says "Save mine anyway".
#[tokio::test]
async fn the_conflict_page_shows_both_values() {
    let app = app().await;
    let mut item = draft(ItemKind::Note, "Original title");
    item.body = "old body".into();
    let id = filed(&app, item, fixtures::ts("2026-12-20T10:00:00Z")).await;
    let (token, csrf) = login(&app).await;
    let opened = page(&app, &token, &format!("/items/{id}/edit")).await;
    let old_base = hidden(&opened, "base").expect("the base");
    retitled(
        &app,
        id,
        "Changed elsewhere",
        fixtures::ts("2026-12-20T11:00:00Z"),
    )
    .await;
    let response = post_edit(
        &app,
        &token,
        &csrf,
        id,
        &[("base", &old_base), ("title", "My submitted title")],
    )
    .await;
    assert_eq!(response.status(), StatusCode::CONFLICT);
    let text = body_text(response).await;
    assert!(text.contains(">Yours</th>"), "{text}");
    assert!(text.contains(">Stored now</th>"), "{text}");
    assert!(
        text.contains("<td role=\"cell\" data-label=\"Field\" class=\"list-title\">Title</td>"),
        "{text}"
    );
    assert!(
        text.contains(
            "<td role=\"cell\" data-label=\"Yours\" class=\"list-text\">My submitted title</td>"
        ),
        "{text}"
    );
    assert!(
        text.contains(
            "<td role=\"cell\" data-label=\"Stored now\" class=\"list-text\">Changed elsewhere</td>"
        ),
        "{text}"
    );
    assert!(text.contains("Save mine anyway"), "{text}");
    assert!(text.contains("value=\"My submitted title\""), "{text}");
}

/// when nothing in the form differs from what is stored,
/// the comparison table is left out and the sentence says what changed
/// instead; the "Save mine anyway" button stands.
#[tokio::test]
async fn the_conflict_page_without_differences_says_so() {
    let app = app().await;
    let id = filed(
        &app,
        draft(ItemKind::Note, "Same text"),
        fixtures::ts("2026-12-20T10:00:00Z"),
    )
    .await;
    let (token, csrf) = login(&app).await;
    let opened = page(&app, &token, &format!("/items/{id}/edit")).await;
    let old_base = hidden(&opened, "base").expect("the base");
    // An aliases change moves `updated_at` and no compared field, so the
    // form's text stays the same as what is stored.
    let mut set = ChangeSet::new(RunKind::User, None);
    set.ops = vec![ChangeOp::Update {
        id,
        patch: ItemPatch {
            aliases: Some(vec!["nickname".to_string()]),
            ..Default::default()
        },
        reason: "test".into(),
    }];
    app.store
        .apply(set, fixtures::ts("2026-12-20T11:00:00Z"))
        .await
        .expect("the change applies");
    let response = post_edit(&app, &token, &csrf, id, &[("base", &old_base)]).await;
    assert_eq!(response.status(), StatusCode::CONFLICT);
    let text = body_text(response).await;
    assert!(
        text.contains(
            "Something else about this item changed. Your text is the same as what is stored."
        ),
        "{text}"
    );
    // The caption only: the list component renders its
    // header cells as `<th role="columnheader" …>`, so a bare `<th>` never
    // appears — the caption is what says a table stands.
    assert!(!text.contains("Changes since you opened"), "{text}");
    assert!(!text.contains("<caption"), "{text}");
    assert!(text.contains("Save mine anyway"), "{text}");
}

/// Preview on the conflict page keeps the comparison and
/// "Save mine anyway" — the test posts the hidden fields as they stand in the
/// 409 page (the stored `base` and the `conflict=1` marker) and looks at the
/// Preview's own reply: the comparison against the item as loaded now, the
/// button, the marker again, the stored `updated_at` as the form's `base` and
/// the rendered body. A parse refusal with the marker keeps them alike.
#[tokio::test]
async fn preview_keeps_the_comparison_table_and_the_button() {
    let app = app().await;
    let id = filed(
        &app,
        draft(ItemKind::Note, "Preview keeps"),
        fixtures::ts("2026-12-20T10:00:00Z"),
    )
    .await;
    let (token, csrf) = login(&app).await;
    let opened = page(&app, &token, &format!("/items/{id}/edit")).await;
    let old_base = hidden(&opened, "base").expect("the base");
    retitled(
        &app,
        id,
        "Changed elsewhere",
        fixtures::ts("2026-12-20T11:00:00Z"),
    )
    .await;
    let conflict = post_edit(
        &app,
        &token,
        &csrf,
        id,
        &[("base", &old_base), ("title", "My title")],
    )
    .await;
    assert_eq!(conflict.status(), StatusCode::CONFLICT);
    let page409 = body_text(conflict).await;
    // The hidden fields as they stand in the 409 page: the stored base and
    // the marker.
    let stored_base = hidden(&page409, "base").expect("the 409 carries the stored base");
    let stored = app.store.item(id).await.unwrap().unwrap();
    assert_eq!(stored_base, stored.updated_at.to_string());
    assert!(
        page409.contains("name=\"conflict\" value=\"1\""),
        "{page409}"
    );
    // Preview with the 409 page's own fields: the reply keeps the comparison
    // and the button.
    let preview = post_edit(
        &app,
        &token,
        &csrf,
        id,
        &[
            ("base", &stored_base),
            ("conflict", "1"),
            ("title", "My title"),
            ("do", "preview"),
        ],
    )
    .await;
    assert_eq!(preview.status(), StatusCode::OK);
    let text = body_text(preview).await;
    assert!(text.contains(">Yours</th>"), "{text}");
    assert!(text.contains(">Stored now</th>"), "{text}");
    assert!(text.contains("Changed elsewhere"), "{text}");
    assert!(text.contains("Save mine anyway"), "{text}");
    assert!(text.contains("name=\"conflict\" value=\"1\""), "{text}");
    assert_eq!(hidden(&text, "base").as_deref(), Some(stored_base.as_str()));
    assert!(text.contains("<section class=\"preview\">"), "{text}");
    // A parse refusal with the marker keeps them alike: the field's error
    // stands, the comparison and the button with it.
    let refusal = post_edit(
        &app,
        &token,
        &csrf,
        id,
        &[
            ("base", &stored_base),
            ("conflict", "1"),
            ("title", "My title"),
            ("due", "2026-13-45"),
        ],
    )
    .await;
    assert_eq!(refusal.status(), StatusCode::UNPROCESSABLE_ENTITY);
    let text = body_text(refusal).await;
    assert!(
        text.contains("This is not a date. Use the picker or YYYY-MM-DD."),
        "{text}"
    );
    assert!(text.contains(">Yours</th>"), "{text}");
    assert!(text.contains("Save mine anyway"), "{text}");
    assert!(text.contains("name=\"conflict\" value=\"1\""), "{text}");
}

/// Move `id`'s status through the store at `at`; the item's new `updated_at`.
async fn restated(app: &App, id: ItemId, status: ItemStatus, at: Timestamp) -> Timestamp {
    let mut set = ChangeSet::new(RunKind::User, None);
    set.ops = vec![ChangeOp::Update {
        id,
        patch: ItemPatch {
            status: Some(status),
            ..Default::default()
        },
        reason: "test".into(),
    }];
    app.store.apply(set, at).await.unwrap();
    app.store.item(id).await.unwrap().unwrap().updated_at
}

/// after a refusal on a conflict form the next save
/// cannot overwrite what the user never saw — the refusal keeps the **posted**
/// `base`, so the status change since the 409 conflicts again; and the Status
/// row stands on the refusal: the comparison names it.
#[tokio::test]
async fn a_refusal_on_a_conflict_form_keeps_the_posted_base() {
    let app = app().await;
    let id = filed(
        &app,
        draft(ItemKind::Note, "Original title"),
        fixtures::ts("2026-12-20T10:00:00Z"),
    )
    .await;
    let (token, csrf) = login(&app).await;
    let opened = page(&app, &token, &format!("/items/{id}/edit")).await;
    let old_base = hidden(&opened, "base").expect("the base");
    retitled(
        &app,
        id,
        "Changed elsewhere",
        fixtures::ts("2026-12-20T11:00:00Z"),
    )
    .await;
    let conflict = post_edit(
        &app,
        &token,
        &csrf,
        id,
        &[("base", &old_base), ("title", "My title")],
    )
    .await;
    assert_eq!(conflict.status(), StatusCode::CONFLICT);
    let page409 = body_text(conflict).await;
    let base409 = hidden(&page409, "base").expect("the 409 carries the stored base");
    // The status moves elsewhere after the 409.
    restated(
        &app,
        id,
        ItemStatus::Done,
        fixtures::ts("2026-12-20T12:00:00Z"),
    )
    .await;
    // A bad date with the 409 page's own fields — the status stands as the
    // owner typed it, `open`, read as the label `Open`: the refusal keeps the
    // posted base and the Status row stands.
    let refusal = post_edit(
        &app,
        &token,
        &csrf,
        id,
        &[
            ("base", &base409),
            ("conflict", "1"),
            ("title", "My title"),
            ("status", "open"),
            ("due", "2026-13-45"),
        ],
    )
    .await;
    assert_eq!(refusal.status(), StatusCode::UNPROCESSABLE_ENTITY);
    let text = body_text(refusal).await;
    assert!(
        text.contains("<td role=\"cell\" data-label=\"Yours\" class=\"list-text\">Open</td>"),
        "{text}"
    );
    assert!(
        text.contains("<td role=\"cell\" data-label=\"Stored now\" class=\"list-text\">Done</td>"),
        "{text}"
    );
    assert_eq!(hidden(&text, "base").as_deref(), Some(base409.as_str()));
    // The next good save with the refusal's base conflicts again: the status
    // change was never seen, never overwritten.
    let again = post_edit(
        &app,
        &token,
        &csrf,
        id,
        &[
            ("base", &base409),
            ("title", "My title"),
            ("status", "open"),
        ],
    )
    .await;
    assert_eq!(again.status(), StatusCode::CONFLICT);
    let text = body_text(again).await;
    assert!(
        text.contains("<td role=\"cell\" data-label=\"Yours\" class=\"list-text\">Open</td>"),
        "{text}"
    );
    assert!(
        text.contains("<td role=\"cell\" data-label=\"Stored now\" class=\"list-text\">Done</td>"),
        "{text}"
    );
}

/// b: only the status differs and the posted date is bad —
/// the refusal's comparison still names the Status row, the Due row stands,
/// the posted `base` is kept and the "same" sentence never stands wrongly.
#[tokio::test]
async fn the_refusal_keeps_the_status_row_when_only_status_differs() {
    let app = app().await;
    let id = filed(
        &app,
        draft(ItemKind::Note, "Status only"),
        fixtures::ts("2026-12-20T10:00:00Z"),
    )
    .await;
    let (token, csrf) = login(&app).await;
    let opened = page(&app, &token, &format!("/items/{id}/edit")).await;
    let old_base = hidden(&opened, "base").expect("the base");
    restated(
        &app,
        id,
        ItemStatus::Done,
        fixtures::ts("2026-12-20T11:00:00Z"),
    )
    .await;
    let refusal = post_edit(
        &app,
        &token,
        &csrf,
        id,
        &[
            ("base", &old_base),
            ("conflict", "1"),
            ("status", "open"),
            ("due", "2026-13-45"),
        ],
    )
    .await;
    assert_eq!(refusal.status(), StatusCode::UNPROCESSABLE_ENTITY);
    let text = body_text(refusal).await;
    assert!(
        text.contains("<td role=\"cell\" data-label=\"Yours\" class=\"list-text\">Open</td>"),
        "{text}"
    );
    assert!(
        text.contains("<td role=\"cell\" data-label=\"Stored now\" class=\"list-text\">Done</td>"),
        "{text}"
    );
    assert!(
        text.contains("<td role=\"cell\" data-label=\"Yours\" class=\"list-text\">2026-13-45</td>"),
        "{text}"
    );
    assert!(!text.contains("Your text is the same"), "{text}");
    assert_eq!(hidden(&text, "base").as_deref(), Some(old_base.as_str()));
}

/// the refusal's Due time row compares the parsed times — the
/// typed `14:30` against the stored `14:30:00` is the same time, no false row;
/// the bad date still stands, as text.
#[tokio::test]
async fn the_refusal_compares_the_typed_time_not_the_text() {
    let app = app().await;
    let mut item = draft(ItemKind::Task, "Time anchor");
    item.due = Some(fixtures::date("2026-12-25"));
    item.due_time = Some("14:30".parse().unwrap());
    let id = filed(&app, item, fixtures::ts("2026-12-20T10:00:00Z")).await;
    let (token, csrf) = login(&app).await;
    let refusal = post_edit(
        &app,
        &token,
        &csrf,
        id,
        &[
            ("conflict", "1"),
            ("due", "2026-13-45"),
            ("due_time", "14:30"),
        ],
    )
    .await;
    assert_eq!(refusal.status(), StatusCode::UNPROCESSABLE_ENTITY);
    let text = body_text(refusal).await;
    assert!(text.contains("Changes since you opened"), "{text}");
    // The bad date stands as text…
    assert!(
        text.contains("<td role=\"cell\" data-label=\"Yours\" class=\"list-text\">2026-13-45</td>"),
        "{text}"
    );
    // …and the stored time is not a row: the typed 14:30 is 14:30:00.
    assert!(
        !text.contains(
            "<td role=\"cell\" data-label=\"Stored now\" class=\"list-text\">14:30:00</td>"
        ),
        "{text}"
    );
}

/// the refusal's Topics row compares the parsed topics — `a,b`
/// typed against the stored `a, b` is the same pair, no false row; the bad
/// date still stands, as text.
#[tokio::test]
async fn the_refusal_compares_the_typed_topics_not_the_text() {
    let app = app().await;
    let mut item = draft(ItemKind::Note, "Topic spacing");
    item.topics = vec![fixtures::topic("home-lab"), fixtures::topic("money")];
    let id = filed(&app, item, fixtures::ts("2026-12-20T10:00:00Z")).await;
    let (token, csrf) = login(&app).await;
    let refusal = post_edit(
        &app,
        &token,
        &csrf,
        id,
        &[
            ("conflict", "1"),
            ("due", "2026-13-45"),
            ("topics", "home-lab,money"),
        ],
    )
    .await;
    assert_eq!(refusal.status(), StatusCode::UNPROCESSABLE_ENTITY);
    let text = body_text(refusal).await;
    assert!(text.contains("Changes since you opened"), "{text}");
    assert!(
        text.contains("<td role=\"cell\" data-label=\"Yours\" class=\"list-text\">2026-13-45</td>"),
        "{text}"
    );
    assert!(
        !text.contains(
            "<td role=\"cell\" data-label=\"Stored now\" class=\"list-text\">home-lab, money</td>"
        ),
        "{text}"
    );
}

/// on a refusal each typed field parses on its own — the good
/// due date stands as its value beside the stored one while the bad time still
/// compares and stands as text.
#[tokio::test]
async fn the_refusal_parses_each_typed_field_on_its_own() {
    let app = app().await;
    let mut item = draft(ItemKind::Task, "Anchor pair");
    item.due = Some(fixtures::date("2026-12-25"));
    item.due_time = Some("14:30".parse().unwrap());
    let id = filed(&app, item, fixtures::ts("2026-12-20T10:00:00Z")).await;
    let (token, csrf) = login(&app).await;
    let refusal = post_edit(
        &app,
        &token,
        &csrf,
        id,
        &[
            ("conflict", "1"),
            ("due", "2026-12-26"),
            ("due_time", "25:00"),
        ],
    )
    .await;
    assert_eq!(refusal.status(), StatusCode::UNPROCESSABLE_ENTITY);
    let text = body_text(refusal).await;
    assert!(
        text.contains("<td role=\"cell\" data-label=\"Yours\" class=\"list-text\">2026-12-26</td>"),
        "{text}"
    );
    assert!(
        text.contains(
            "<td role=\"cell\" data-label=\"Stored now\" class=\"list-text\">2026-12-25</td>"
        ),
        "{text}"
    );
    assert!(
        text.contains("<td role=\"cell\" data-label=\"Yours\" class=\"list-text\">25:00</td>"),
        "{text}"
    );
    assert!(
        text.contains(
            "<td role=\"cell\" data-label=\"Stored now\" class=\"list-text\">14:30:00</td>"
        ),
        "{text}"
    );
}

/// a typed status that does not parse stands as text, and
/// the "Stored now" cell carries the label — never the raw name.
#[tokio::test]
async fn a_status_that_does_not_parse_stands_as_text_beside_the_label() {
    let app = app().await;
    let id = filed(
        &app,
        draft(ItemKind::Note, "Bogus status"),
        fixtures::ts("2026-12-20T10:00:00Z"),
    )
    .await;
    let (token, csrf) = login(&app).await;
    let refusal = post_edit(
        &app,
        &token,
        &csrf,
        id,
        &[
            ("conflict", "1"),
            ("status", "bogus"),
            ("due", "2026-13-45"),
        ],
    )
    .await;
    assert_eq!(refusal.status(), StatusCode::UNPROCESSABLE_ENTITY);
    let text = body_text(refusal).await;
    assert!(
        text.contains("<td role=\"cell\" data-label=\"Yours\" class=\"list-text\">bogus</td>"),
        "{text}"
    );
    assert!(
        text.contains("<td role=\"cell\" data-label=\"Stored now\" class=\"list-text\">Open</td>"),
        "{text}"
    );
}

/// the refusal's Due row compares the parsed dates — an
/// equal date written differently (`20261225` against the stored
/// `2026-12-25`) is the same day, no false row; the bad time still stands, as
/// text.
#[tokio::test]
async fn the_refusal_compares_the_equal_date_written_differently() {
    let app = app().await;
    let mut item = draft(ItemKind::Task, "Date format");
    item.due = Some(fixtures::date("2026-12-25"));
    let id = filed(&app, item, fixtures::ts("2026-12-20T10:00:00Z")).await;
    let (token, csrf) = login(&app).await;
    let refusal = post_edit(
        &app,
        &token,
        &csrf,
        id,
        &[
            ("conflict", "1"),
            ("due", "20261225"),
            ("due_time", "25:00"),
        ],
    )
    .await;
    assert_eq!(refusal.status(), StatusCode::UNPROCESSABLE_ENTITY);
    let text = body_text(refusal).await;
    assert!(text.contains("Changes since you opened"), "{text}");
    // The bad time stands as text…
    assert!(
        text.contains("<td role=\"cell\" data-label=\"Yours\" class=\"list-text\">25:00</td>"),
        "{text}"
    );
    // …and the equal date is not a row, however it was written.
    assert!(
        !text.contains(
            "<td role=\"cell\" data-label=\"Stored now\" class=\"list-text\">2026-12-25</td>"
        ),
        "{text}"
    );
}

/// the engine's refusal on a conflict form goes through
/// the conflict reply — the engine's message on top, the comparison, "Save
/// mine anyway", the marker and the posted `base`.
#[tokio::test]
async fn an_engine_refusal_on_a_conflict_form_keeps_the_marker_and_the_posted_base() {
    let app = app().await;
    let mut set = ChangeSet::new(RunKind::Filing, None);
    set.ops = vec![ChangeOp::Create {
        draft: ItemDraft {
            due: Some(fixtures::date("2026-12-25")),
            repeat: Some(Repeat {
                rule: RepeatRule::Yearly,
                end: None,
                lead_days: None,
            }),
            ..draft(ItemKind::Task, "Repeats yearly")
        },
        reason: "test".into(),
    }];
    let id = app
        .store
        .apply(set, fixtures::ts("2026-12-20T10:00:00Z"))
        .await
        .expect("the set applies")
        .created(0)
        .expect("the op created an item");
    let (token, csrf) = login(&app).await;
    let opened = page(&app, &token, &format!("/items/{id}/edit")).await;
    let old_base = hidden(&opened, "base").expect("the base");
    retitled(
        &app,
        id,
        "Changed elsewhere",
        fixtures::ts("2026-12-20T11:00:00Z"),
    )
    .await;
    let conflict = post_edit(
        &app,
        &token,
        &csrf,
        id,
        &[("base", &old_base), ("title", "My title")],
    )
    .await;
    assert_eq!(conflict.status(), StatusCode::CONFLICT);
    let page409 = body_text(conflict).await;
    let base409 = hidden(&page409, "base").expect("the 409 carries the stored base");
    // The Due cleared: the engine refuses — the reply keeps the engine's
    // message on top, the comparison, the button, the marker and the posted
    // base.
    let refusal = post_edit(
        &app,
        &token,
        &csrf,
        id,
        &[
            ("base", &base409),
            ("conflict", "1"),
            ("title", "My title"),
            ("due", ""),
        ],
    )
    .await;
    assert_eq!(refusal.status(), StatusCode::UNPROCESSABLE_ENTITY);
    let text = body_text(refusal).await;
    let notice = text
        .find("a repeating item needs its anchor date")
        .expect("the engine's message");
    let table = text.find(">Yours</th>").expect("the comparison");
    assert!(notice < table, "{text}");
    assert!(text.contains("Changed elsewhere"), "{text}");
    assert!(text.contains("Save mine anyway"), "{text}");
    assert!(text.contains("name=\"conflict\" value=\"1\""), "{text}");
    assert_eq!(hidden(&text, "base").as_deref(), Some(base409.as_str()));
}

/// A posted `status=removed` is refused like any other
/// status the kind does not offer — 422, the typed values kept, the item
/// untouched and no run in the log, for `do=save` as well as `do=preview`.
#[tokio::test]
async fn a_posted_status_removed_is_422_and_removes_nothing() {
    let app = app().await;
    let id = filed(
        &app,
        draft(ItemKind::Note, "Never removed"),
        fixtures::ts("2026-12-20T10:00:00Z"),
    )
    .await;
    let (token, csrf) = login(&app).await;
    let before = run_count(&app).await;
    let response = post_edit(&app, &token, &csrf, id, &[("status", "removed")]).await;
    assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY);
    let text = body_text(response).await;
    assert!(text.contains("value=\"Never removed\""), "{text}");
    assert!(
        text.contains("This status does not fit this kind of item."),
        "{text}"
    );
    let preview = post_edit(
        &app,
        &token,
        &csrf,
        id,
        &[("status", "removed"), ("do", "preview")],
    )
    .await;
    assert_eq!(preview.status(), StatusCode::UNPROCESSABLE_ENTITY);
    let stored = app.store.item(id).await.unwrap().unwrap();
    assert_eq!(stored.status, ItemStatus::Open);
    assert_eq!(run_count(&app).await, before, "nothing was written");
}

/// The preview is a labelled section — `section.preview`
/// with its `h2` "Preview" before the rendered markup — and the Topics field
/// carries its hint.
#[tokio::test]
async fn the_preview_is_labelled_and_the_topics_field_has_a_hint() {
    let app = app().await;
    let mut item = draft(ItemKind::Note, "Labelled preview");
    item.body = "**x**".into();
    item.topics = vec![fixtures::topic("car")];
    let id = filed(&app, item, fixtures::ts("2026-12-20T10:00:00Z")).await;
    let (token, csrf) = login(&app).await;
    let form = page(&app, &token, &format!("/items/{id}/edit")).await;
    assert!(form.contains("Separate topics with commas."), "{form}");
    let response = post_edit(&app, &token, &csrf, id, &[("do", "preview")]).await;
    assert_eq!(response.status(), StatusCode::OK);
    let text = body_text(response).await;
    let section = text
        .find("<section class=\"preview\">")
        .expect("the preview section");
    let heading = text.find("<h2>Preview</h2>").expect("the preview heading");
    let rendered = text.find("<div class=\"md\">").expect("the rendered body");
    assert!(section < heading && heading < rendered, "{text}");
    assert!(text.contains("<strong>x</strong>"), "{text}");
}

/// The saved page's hidden `next` went with the
/// page: the toggle with the old saved address as `next`
/// redirects there, and the address redirects on to the item.
#[tokio::test]
async fn the_toggle_from_the_saved_address_keeps_the_query_and_redirects_on() {
    let app = app().await;
    let id = filed(
        &app,
        draft(ItemKind::Note, "Toggle me"),
        fixtures::ts("2026-12-20T10:00:00Z"),
    )
    .await;
    let (token, csrf) = login(&app).await;
    let response = post_edit(&app, &token, &csrf, id, &[("title", "Toggle me now")]).await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    let run = run_of(&response);
    let saved = format!("/items/{id}/edit/saved?run={run}");
    let flip = send(
        &app.router,
        cookie_form(
            &token,
            Method::POST,
            "/session/sensitive",
            &form_body(&[("csrf", &csrf), ("next", &saved), ("on", "1")]),
        ),
    )
    .await;
    assert_eq!(flip.status(), StatusCode::SEE_OTHER);
    assert_eq!(flip.headers()[LOCATION], saved);
    let after = send(&app.router, cookie_form(&token, Method::GET, &saved, "")).await;
    assert_eq!(after.status(), StatusCode::SEE_OTHER);
    assert_eq!(after.headers()[LOCATION], format!("/items/{id}"));
}
