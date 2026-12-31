//! The item page's tests: the text-first order — the body before the
//! Details list — the closed "More about this record" part that holds the
//! record's inner fields, the link field's rule (only an `http`/`https`
//! address becomes a link), and the one-press status: the buttons, the write,
//! the undo, the refusals.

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
use axum::http::HeaderValue;
use axum::http::Method;
use axum::http::StatusCode;
use axum::http::header::{COOKIE, LOCATION, SET_COOKIE};
use axum::response::Response;
use jiff::Timestamp;
use letopis_core::change::{
    ChangeOp, ChangeSet, ItemDraft, ItemPatch, ItemRef, Relation, RunKind, UndoTarget,
};
use letopis_core::ids::ItemId;
use letopis_core::item::{ItemKind, ItemStatus, Provenance, Sensitivity};
use letopis_core::ports::{ChangeLogRead, ItemRead, KnowledgeWrite};
use letopis_core::repeat::{Repeat, RepeatRule};
use letopis_engine::undo::{UndoOutcome, Undoer};
use letopis_testkit::{Hook, HookedStore, fixtures};
use letopis_web::labels;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::AtomicUsize;
use std::sync::atomic::Ordering;
use support::{App, app, app_with_store, body_text, cookie_form, form_body, login, send};

/// The page at `uri` for a session.
async fn page(app: &App, token: &str, uri: &str) -> String {
    body_text(send(&app.router, cookie_form(token, Method::GET, uri, "")).await).await
}

/// One minute of 2026-12-08 from 08:00 UTC.
fn minute(i: u32) -> Timestamp {
    fixtures::ts(&format!("2026-12-08T08:{i:02}:00Z"))
}

/// File `draft` at `at` through a filing run; its id.
async fn filed_draft(app: &App, draft: ItemDraft, at: Timestamp) -> ItemId {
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

/// The text between `from` and `to`, or the whole page when `to` is absent.
fn between(text: &str, from: &str, to: &str) -> String {
    let start = text
        .find(from)
        .unwrap_or_else(|| panic!("{from} is on the page"));
    let rest = &text[start + from.len()..];
    match text.find(to) {
        Some(end) if end > start => rest[..end - start - from.len()].to_string(),
        _ => rest.to_string(),
    }
}

/// 1. The body comes before the details: the title, the one line, the
///    body in its `div.md`, then the "Details" section, then the record's
///    closed part — the user's text stands above the fields.
#[tokio::test]
async fn the_body_comes_before_the_details() {
    let app = app().await;
    let mut draft = ItemDraft::new(ItemKind::Task, "Fix the pump");
    draft.body = "The seal is gone.".into();
    draft.price = Some("12 €".into());
    let id = filed_draft(&app, draft, minute(0)).await;
    let (token, _csrf) = login(&app).await;
    let text = page(&app, &token, &format!("/items/{id}")).await;
    let pos = |needle: &str| {
        text.find(needle)
            .unwrap_or_else(|| panic!("{needle} is on the page"))
    };
    assert!(
        pos("<h1>Fix the pump</h1>") < pos("The seal is gone."),
        "{text}"
    );
    assert!(pos("The seal is gone.") < pos("<h2>Details</h2>"), "{text}");
    assert!(pos("<h2>Details</h2>") < pos("<h2>History</h2>"), "{text}");
    assert!(
        pos("<h2>History</h2>") < pos("<h2>More about this record</h2>"),
        "{text}"
    );
    // The body is rendered Markdown in its own div.
    assert!(text.contains("<div class=\"md\">"), "{text}");
}

/// 2. The record's inner fields are in the closed part: origin,
///    provenance, dormant, sensitivity, created, updated and the id stand
///    inside the "More about this record" `<details>`, and nowhere in the open
///    page; the open Details list holds only the user's fields.
#[tokio::test]
async fn internal_fields_are_in_the_closed_part() {
    let app = app().await;
    let mut draft = ItemDraft::new(ItemKind::Note, "Inner fields");
    draft.provenance = Provenance::Stated;
    draft.dormant = true;
    let id = filed_draft(&app, draft, minute(0)).await;
    let (token, _csrf) = login(&app).await;
    let text = page(&app, &token, &format!("/items/{id}")).await;
    let start = text
        .find("<details class=\"system\">")
        .unwrap_or_else(|| panic!("the closed part is on the page"));
    let closed = &text[start..];
    for field in [
        "<dt>Origin</dt>",
        "<dt>Provenance</dt>",
        "<dt>Dormant</dt>",
        "<dt>Sensitivity</dt>",
        "<dt>Created</dt>",
        "<dt>Updated</dt>",
        "<dt>Id</dt>",
    ] {
        assert!(
            closed.contains(field),
            "{field} is in the closed part: {text}"
        );
    }
    assert!(
        closed.contains(&id.to_string()),
        "the id is in the closed part"
    );
    // The open page — everything before the closed part — names none of them,
    // and no field list carries Kind or Status any more.
    let open = &text[..start];
    for field in [
        "<dt>Origin</dt>",
        "<dt>Provenance</dt>",
        "<dt>Dormant</dt>",
        "<dt>Sensitivity</dt>",
        "<dt>Created</dt>",
        "<dt>Updated</dt>",
        "<dt>Kind</dt>",
        "<dt>Status</dt>",
    ] {
        assert!(
            !open.contains(field),
            "{field} is not on the open page: {text}"
        );
    }
    // The closed part's summary carries a real heading, the way Home's
    // "System" does.
    let summary = between(&text, "<summary>", "</summary>");
    assert!(summary.contains("More about this record"), "{summary}");
}

/// 3. Only a web address becomes a link: an `http`/`https` address is
///    a real link with `rel="noopener noreferrer"`, shown without the scheme;
///    `javascript:`, `data:` and any other scheme stay plain text — they never
///    reach an `href`.
#[tokio::test]
async fn only_a_web_address_becomes_a_link() {
    let app = app().await;
    let mut plain = ItemDraft::new(ItemKind::Note, "Links");
    plain.url = Some("https://example.com/pipes".into());
    let plain_id = filed_draft(&app, plain, minute(0)).await;
    let mut http = ItemDraft::new(ItemKind::Note, "Http link");
    http.url = Some("http://example.com".into());
    let http_id = filed_draft(&app, http, minute(1)).await;
    let mut script = ItemDraft::new(ItemKind::Note, "Script link");
    script.url = Some("javascript:alert(1)".into());
    let script_id = filed_draft(&app, script, minute(2)).await;
    let mut data = ItemDraft::new(ItemKind::Note, "Data link");
    data.url = Some("data:text/html,hello".into());
    let data_id = filed_draft(&app, data, minute(3)).await;
    let mut ftp = ItemDraft::new(ItemKind::Note, "Ftp link");
    ftp.url = Some("ftp://example.com/file".into());
    let ftp_id = filed_draft(&app, ftp, minute(4)).await;
    let mut scheme_only = ItemDraft::new(ItemKind::Note, "Scheme only");
    scheme_only.url = Some("https://".into());
    let scheme_id = filed_draft(&app, scheme_only, minute(5)).await;
    let mut upper = ItemDraft::new(ItemKind::Note, "Upper link");
    upper.url = Some("HTTPS://example.com/x".into());
    let upper_id = filed_draft(&app, upper, minute(6)).await;
    let mut protocol_relative = ItemDraft::new(ItemKind::Note, "Protocol relative");
    protocol_relative.url = Some("//example.com/x".into());
    let relative_id = filed_draft(&app, protocol_relative, minute(7)).await;
    let (token, _csrf) = login(&app).await;
    let text = page(&app, &token, &format!("/items/{plain_id}")).await;
    assert!(
        text.contains(
            "<a href=\"https://example.com/pipes\" rel=\"noopener noreferrer\">example.com/pipes</a>"
        ),
        "{text}"
    );
    let text = page(&app, &token, &format!("/items/{http_id}")).await;
    assert!(
        text.contains("<a href=\"http://example.com\" rel=\"noopener noreferrer\">example.com</a>"),
        "{text}"
    );
    for (id, raw) in [
        (script_id, "javascript:alert(1)"),
        (data_id, "data:text/html,hello"),
        (ftp_id, "ftp://example.com/file"),
        (scheme_id, "https://"),
        (relative_id, "//example.com/x"),
    ] {
        let text = page(&app, &token, &format!("/items/{id}")).await;
        assert!(text.contains(raw), "{raw} stays as text: {text}");
        assert!(
            !text.contains(&format!("href=\"{raw}")),
            "{raw} never reaches an href: {text}"
        );
    }
    let text = page(&app, &token, &format!("/items/{upper_id}")).await;
    assert!(
        text.contains(
            "<a href=\"HTTPS://example.com/x\" rel=\"noopener noreferrer\">example.com/x</a>"
        ),
        "{text}"
    );
}

/// The value of a hidden input `name` in the page.
fn hidden(page: &str, name: &str) -> Option<String> {
    let rest = page.split_once(&format!("name=\"{name}\" value=\""))?.1;
    Some(rest.split_once('"')?.0.to_string())
}

/// The number of runs in the store.
async fn run_count(app: &App) -> usize {
    app.store
        .recent_runs(None, 1000)
        .await
        .expect("the runs read")
        .len()
}

/// The item's status, read from the store behind the app.
async fn status_of(app: &App, id: ItemId) -> ItemStatus {
    app.store
        .item(id)
        .await
        .expect("the item reads")
        .expect("the item is there")
        .status
}

/// A form POST to the item's status route.
async fn post_status(
    app: &App,
    token: &str,
    csrf: &str,
    id: ItemId,
    status: &str,
    base: &str,
) -> Response {
    send(
        &app.router,
        cookie_form(
            token,
            Method::POST,
            &format!("/items/{id}/status"),
            &form_body(&[("csrf", csrf), ("status", status), ("base", base)]),
        ),
    )
    .await
}

/// The flash cookie's value in a redirect response, if it set one.
fn flash_cookie(response: &Response) -> Option<String> {
    let value = response.headers().get(SET_COOKIE)?.to_str().ok()?;
    let rest = value.strip_prefix("__Host-letopis_flash=")?;
    Some(rest.split(';').next()?.trim().to_string())
}

/// A request carrying the session and the flash cookies.
fn with_flash(token: &str, flash: &str, method: Method, uri: &str) -> Request {
    Request::builder()
        .method(method)
        .uri(uri)
        .header(
            COOKIE,
            HeaderValue::from_str(&format!(
                "__Host-letopis_session={token}; __Host-letopis_flash={flash}"
            ))
            .unwrap(),
        )
        .body(Body::empty())
        .unwrap()
}

/// 4. Every kind offers its other statuses: one button per status the
///    kind allows other than the present one and `removed`, each posting the
///    status to the item's status route; the first is primary for an open task,
///    intention or event, every button is secondary otherwise; the Edit link
///    closes the row.
#[tokio::test]
async fn every_kind_offers_its_other_statuses() {
    let app = app().await;
    let (token, _csrf) = login(&app).await;
    for (index, kind) in ItemKind::ALL.iter().enumerate() {
        let id = filed_draft(
            &app,
            ItemDraft::new(*kind, format!("The {kind}")),
            minute(index as u32),
        )
        .await;
        let text = page(&app, &token, &format!("/items/{id}")).await;
        let current = kind.default_status();
        let targets: Vec<ItemStatus> = kind
            .statuses()
            .iter()
            .copied()
            .filter(|status| *status != current && *status != ItemStatus::Removed)
            .collect();
        assert!(!targets.is_empty(), "{kind} has a target: {text}");
        assert!(
            text.contains(&format!("action=\"/items/{id}/status\"")),
            "{text}"
        );
        for status in &targets {
            assert!(
                text.contains(&format!("value=\"{}\"", status.as_str())),
                "{status:?} is offered: {text}"
            );
            assert!(
                text.contains(labels::status_action(*status)),
                "{status:?} carries its action word: {text}"
            );
        }
        assert!(
            !text.contains(&format!("value=\"{}\"", current.as_str())),
            "the present status has no button: {text}"
        );
        assert!(
            !text.contains("value=\"removed\""),
            "removed has none: {text}"
        );
        let open_kind = matches!(kind, ItemKind::Task | ItemKind::Intention | ItemKind::Event);
        if open_kind {
            assert!(
                text.contains(&format!(
                    "btn-primary\">{}<",
                    labels::status_action(targets[0])
                )),
                "the first is primary: {text}"
            );
        } else {
            assert!(!text.contains("btn-primary"), "all are secondary: {text}");
        }
        assert!(
            text.contains(&format!(
                "class=\"btn btn-secondary\" href=\"/items/{id}/edit\">Edit</a>"
            )),
            "{text}"
        );
    }
}

/// 5. Mark done works and can be undone: the press writes one user run
///    and redirects to the item with the fixed sentence and the change's undo;
///    the undo takes the press back.
#[tokio::test]
async fn mark_done_works_and_can_be_undone() {
    let app = app().await;
    let id = filed_draft(
        &app,
        ItemDraft::new(ItemKind::Task, "Fix the pump"),
        minute(0),
    )
    .await;
    let (token, csrf) = login(&app).await;
    let page_text = page(&app, &token, &format!("/items/{id}")).await;
    let base = hidden(&page_text, "base").expect("the form carries the base");
    let response = post_status(&app, &token, &csrf, id, "done", &base).await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    assert_eq!(
        response.headers()[LOCATION],
        format!("/items/{id}"),
        "back to the item"
    );
    let flash = flash_cookie(&response).expect("the redirect carries the flash");
    assert_eq!(status_of(&app, id).await, ItemStatus::Done);
    let undo = flash
        .split_once("!change:")
        .expect("the undo part")
        .1
        .to_string();
    let (change, run) = undo.split_once(':').expect("the two ids");
    let shown = body_text(
        send(
            &app.router,
            with_flash(&token, &flash, Method::GET, &format!("/items/{id}")),
        )
        .await,
    )
    .await;
    assert!(shown.contains("Marked done."), "{shown}");
    assert!(
        shown.contains(&format!("action=\"/log/change/{change}/undo\"")),
        "{shown}"
    );
    assert!(
        shown.contains(&format!("name=\"run\" value=\"{run}\"")),
        "{shown}"
    );
    // The undo takes the press back: the item is open again.
    let undone = send(
        &app.router,
        cookie_form(
            &token,
            Method::POST,
            &format!("/log/change/{change}/undo"),
            &form_body(&[("csrf", &csrf), ("run", run)]),
        ),
    )
    .await;
    assert_eq!(undone.status(), StatusCode::SEE_OTHER);
    assert_eq!(status_of(&app, id).await, ItemStatus::Open);
}

/// 6. A changed item is not overwritten: a stale base is the item page
///    at 409 with the error message, and nothing is written.
#[tokio::test]
async fn a_changed_item_is_not_overwritten() {
    let app = app().await;
    let id = filed_draft(
        &app,
        ItemDraft::new(ItemKind::Task, "Fix the pump"),
        minute(0),
    )
    .await;
    let (token, csrf) = login(&app).await;
    let page_text = page(&app, &token, &format!("/items/{id}")).await;
    let base = hidden(&page_text, "base").expect("the form carries the base");
    // The item moves on: a title change through a user run.
    let mut set = ChangeSet::new(RunKind::User, None);
    set.ops = vec![ChangeOp::Update {
        id,
        patch: ItemPatch {
            title: Some("Fix the valve".into()),
            ..Default::default()
        },
        reason: "renamed".into(),
    }];
    app.store
        .apply(set, minute(1))
        .await
        .expect("the update applies");
    let response = post_status(&app, &token, &csrf, id, "done", &base).await;
    assert_eq!(response.status(), StatusCode::CONFLICT);
    let text = body_text(response).await;
    assert!(text.contains("This changed in the meantime."), "{text}");
    assert!(text.contains("<h1>Fix the valve</h1>"), "{text}");
    assert_eq!(status_of(&app, id).await, ItemStatus::Open);
}

/// 7. A status the kind does not have is refused: 422 and nothing
///    written — `achieved` on a task, `removed` on anything — and a removed
///    item answers 404 on the route.
#[tokio::test]
async fn a_status_the_kind_does_not_have_is_refused() {
    let app = app().await;
    let id = filed_draft(
        &app,
        ItemDraft::new(ItemKind::Task, "Fix the pump"),
        minute(0),
    )
    .await;
    let (token, csrf) = login(&app).await;
    let page_text = page(&app, &token, &format!("/items/{id}")).await;
    let base = hidden(&page_text, "base").expect("the form carries the base");
    for status in ["achieved", "removed"] {
        let response = post_status(&app, &token, &csrf, id, status, &base).await;
        assert_eq!(
            response.status(),
            StatusCode::UNPROCESSABLE_ENTITY,
            "{status}"
        );
        assert_eq!(
            status_of(&app, id).await,
            ItemStatus::Open,
            "{status} wrote nothing"
        );
    }
    // A removed item answers 404 on the route, before anything is written.
    let mut set = ChangeSet::new(RunKind::User, None);
    set.ops = vec![ChangeOp::Remove {
        id,
        reason: "done with it".into(),
    }];
    app.store
        .apply(set, minute(1))
        .await
        .expect("the remove applies");
    let response = post_status(&app, &token, &csrf, id, "done", &base).await;
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    assert_eq!(status_of(&app, id).await, ItemStatus::Removed);
}

/// 8. A hidden item cannot be finished blind: with the switch off the
///    press is the 403 refusal, and the item stays as it is.
#[tokio::test]
async fn a_hidden_item_cannot_be_finished_blind() {
    let app = app().await;
    let mut draft = ItemDraft::new(ItemKind::Task, "secret task");
    draft.sensitivity = Sensitivity::Sensitive;
    let id = filed_draft(&app, draft, minute(0)).await;
    let (token, csrf) = login(&app).await;
    let base = app
        .store
        .item(id)
        .await
        .expect("the item reads")
        .expect("the item is there")
        .updated_at
        .to_string();
    let response = post_status(&app, &token, &csrf, id, "done", &base).await;
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    assert_eq!(status_of(&app, id).await, ItemStatus::Open);
}

/// 9. A repeating item has no one-press finish: the page shows no
///    status buttons and the route refuses the press — finishing it would end
///    the repetition for good; its status changes only in the edit form, which
///    the Edit link still leads to.
#[tokio::test]
async fn a_repeating_item_has_no_one_press_finish() {
    let app = app().await;
    let mut draft = ItemDraft::new(ItemKind::Task, "Water the plants");
    draft.repeat = Some(Repeat {
        rule: RepeatRule::Yearly,
        end: None,
        lead_days: None,
    });
    draft.due = Some(fixtures::date("2026-12-25"));
    let id = filed_draft(&app, draft, minute(0)).await;
    let (token, csrf) = login(&app).await;
    let text = page(&app, &token, &format!("/items/{id}")).await;
    assert!(
        !text.contains(&format!("action=\"/items/{id}/status\"")),
        "{text}"
    );
    assert!(
        text.contains(&format!("href=\"/items/{id}/edit\">Edit</a>")),
        "{text}"
    );
    let base = app
        .store
        .item(id)
        .await
        .expect("the item reads")
        .expect("the item is there")
        .updated_at
        .to_string();
    let response = post_status(&app, &token, &csrf, id, "done", &base).await;
    assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(status_of(&app, id).await, ItemStatus::Open);
}

/// 10. A long history is cut and complete inside: at most ten rows
///     stand open, newest first; the rest sit in the `<details>` "Show all",
///     and the page holds every row — each "date · what · why", the run as
///     "See the change".
#[tokio::test]
async fn a_long_history_is_cut_and_complete_inside() {
    let app = app().await;
    let id = filed_draft(
        &app,
        ItemDraft::new(ItemKind::Note, "Long history"),
        minute(0),
    )
    .await;
    for i in 1..=12 {
        let mut set = ChangeSet::new(RunKind::User, None);
        set.ops = vec![ChangeOp::Update {
            id,
            patch: ItemPatch {
                title: Some(format!("Long history {i:02}")),
                ..Default::default()
            },
            reason: format!("change {i:02}"),
        }];
        app.store
            .apply(set, minute(i))
            .await
            .expect("the update applies");
    }
    let (token, _csrf) = login(&app).await;
    let text = page(&app, &token, &format!("/items/{id}")).await;
    // The create row plus the twelve updates: ten open, three inside.
    assert_eq!(text.matches("See the change").count(), 13, "{text}");
    assert!(text.contains("<summary>Show all</summary>"), "{text}");
    let (before, after) = text.split_once("<details>").expect("the Show all block");
    for i in (3..=12).rev() {
        assert!(
            before.contains(&format!("change {i:02}")),
            "change {i:02} stands open: {text}"
        );
    }
    assert!(!before.contains("change 02"), "{text}");
    assert!(!before.contains("change 01"), "{text}");
    assert!(after.contains("change 02"), "{text}");
    assert!(after.contains("change 01"), "{text}");
    assert!(
        after.contains("Created · test"),
        "the create row is inside too: {text}"
    );
    // Newest first: the open block starts with the newest change.
    let newest = before
        .find("change 12")
        .unwrap_or_else(|| panic!("change 12 is on the page"));
    let oldest_open = before
        .find("change 03")
        .unwrap_or_else(|| panic!("change 03 is on the page"));
    assert!(newest < oldest_open, "newest first: {text}");
}

/// 11. The write route's guards: a wrong token is the
///     403, a bad and a missing `base` are the plain 400 — and the status
///     stays open in every case, nothing written.
#[tokio::test]
async fn the_status_route_refuses_a_wrong_token_and_a_bad_base() {
    let app = app().await;
    let id = filed_draft(
        &app,
        ItemDraft::new(ItemKind::Task, "Fix the pump"),
        minute(0),
    )
    .await;
    let (token, csrf) = login(&app).await;
    let page_text = page(&app, &token, &format!("/items/{id}")).await;
    let base = hidden(&page_text, "base").expect("the form carries the base");
    // A wrong token: 403, nothing written.
    let response = post_status(&app, &token, "wrong-token", id, "done", &base).await;
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    assert_eq!(status_of(&app, id).await, ItemStatus::Open);
    // A bad base: 400, nothing written.
    let response = post_status(&app, &token, &csrf, id, "done", "not-a-timestamp").await;
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    assert_eq!(status_of(&app, id).await, ItemStatus::Open);
    // A missing base: 400, nothing written.
    let response = send(
        &app.router,
        cookie_form(
            &token,
            Method::POST,
            &format!("/items/{id}/status"),
            &form_body(&[("csrf", &csrf), ("status", "done")]),
        ),
    )
    .await;
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    assert_eq!(status_of(&app, id).await, ItemStatus::Open);
}

/// 12. Pressing the present status with a fresh base changes nothing: the 303 goes back to the item, no run is
///     written and the status stays as it is.
#[tokio::test]
async fn pressing_the_present_status_writes_nothing() {
    let app = app().await;
    let id = filed_draft(
        &app,
        ItemDraft::new(ItemKind::Task, "Fix the pump"),
        minute(0),
    )
    .await;
    let (token, csrf) = login(&app).await;
    let page_text = page(&app, &token, &format!("/items/{id}")).await;
    let base = hidden(&page_text, "base").expect("the form carries the base");
    let runs_before = run_count(&app).await;
    let response = post_status(&app, &token, &csrf, id, "open", &base).await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    assert_eq!(
        response.headers()[LOCATION],
        format!("/items/{id}"),
        "back to the item"
    );
    assert_eq!(run_count(&app).await, runs_before, "no run written");
    assert_eq!(status_of(&app, id).await, ItemStatus::Open);
}

/// 13. One press that changed two things: finishing a
///     task another item waits for records the met wait in the same run, so
///     the run holds two changes — the flash carries the run's undo, not one
///     change's, and the Undo form posts to the run's undo route.
#[tokio::test]
async fn a_press_that_changed_two_things_carries_the_run_undo() {
    let app = app().await;
    let target = filed_draft(
        &app,
        ItemDraft::new(ItemKind::Task, "Fix the pump"),
        minute(0),
    )
    .await;
    let mut waiter_draft = ItemDraft::new(ItemKind::Task, "Watch the pump");
    waiter_draft.waiting_on = Some("the pump is fixed".into());
    let waiter = filed_draft(&app, waiter_draft, minute(1)).await;
    let mut set = ChangeSet::new(RunKind::User, None);
    set.ops = vec![ChangeOp::Link {
        from: ItemRef::Existing(waiter),
        to: ItemRef::Existing(target),
        relation: Relation::WaitsFor,
        reason: "waits for the fix".into(),
    }];
    app.store
        .apply(set, minute(2))
        .await
        .expect("the link applies");
    let (token, csrf) = login(&app).await;
    let page_text = page(&app, &token, &format!("/items/{target}")).await;
    let base = hidden(&page_text, "base").expect("the form carries the base");
    let response = post_status(&app, &token, &csrf, target, "done", &base).await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    let flash = flash_cookie(&response).expect("the redirect carries the flash");
    assert!(flash.contains("!run:"), "{flash}");
    assert!(!flash.contains("!change:"), "{flash}");
    assert_eq!(status_of(&app, target).await, ItemStatus::Done);
    let waiter_item = app
        .store
        .item(waiter)
        .await
        .expect("the item reads")
        .expect("the item is there");
    assert_eq!(
        waiter_item.waiting_on, None,
        "the met wait clears the condition"
    );
    let run = flash
        .split_once("!run:")
        .expect("the run part")
        .1
        .to_string();
    let shown = body_text(
        send(
            &app.router,
            with_flash(&token, &flash, Method::GET, &format!("/items/{target}")),
        )
        .await,
    )
    .await;
    assert!(
        shown.contains(&format!("action=\"/log/{run}/undo\"")),
        "{shown}"
    );
}

/// 14. The meta line says what the date is: "due today",
///     "due today 16:30", "due 2026-12-25", "overdue since 2026-12-05" in the
///     bad colour; an event's words stand without "due"; the project is named
///     "project <link>" and the person "with <link>". All in the user's zone.
#[tokio::test]
async fn the_meta_line_says_what_the_date_is() {
    let app = app().await;
    let mut today_draft = ItemDraft::new(ItemKind::Task, "Today");
    today_draft.due = Some(fixtures::date("2026-12-08"));
    let today_id = filed_draft(&app, today_draft, minute(0)).await;
    let mut timed_draft = ItemDraft::new(ItemKind::Task, "Timed today");
    timed_draft.due = Some(fixtures::date("2026-12-08"));
    timed_draft.due_time = Some("16:30".parse().expect("a time of day"));
    let timed_id = filed_draft(&app, timed_draft, minute(1)).await;
    let mut future_draft = ItemDraft::new(ItemKind::Task, "Later");
    future_draft.due = Some(fixtures::date("2026-12-25"));
    let future_id = filed_draft(&app, future_draft, minute(2)).await;
    let mut overdue_draft = ItemDraft::new(ItemKind::Task, "Overdue");
    overdue_draft.due = Some(fixtures::date("2026-12-05"));
    let overdue_id = filed_draft(&app, overdue_draft, minute(3)).await;
    let mut event_draft = ItemDraft::new(ItemKind::Event, "Event today");
    event_draft.due = Some(fixtures::date("2026-12-08"));
    event_draft.due_time = Some("16:30".parse().expect("a time of day"));
    let event_id = filed_draft(&app, event_draft, minute(4)).await;
    let mut event_date_draft = ItemDraft::new(ItemKind::Event, "Event later");
    event_date_draft.due = Some(fixtures::date("2026-12-25"));
    let event_date_id = filed_draft(&app, event_date_draft, minute(5)).await;
    let project = filed_draft(
        &app,
        ItemDraft::new(ItemKind::Project, "The car"),
        minute(6),
    )
    .await;
    let person = filed_draft(&app, ItemDraft::new(ItemKind::Person, "Ivan"), minute(7)).await;
    let mut named_draft = ItemDraft::new(ItemKind::Task, "Named");
    named_draft.project = Some(ItemRef::Existing(project));
    named_draft.person = Some(ItemRef::Existing(person));
    let named_id = filed_draft(&app, named_draft, minute(8)).await;
    let (token, _csrf) = login(&app).await;
    let text = page(&app, &token, &format!("/items/{today_id}")).await;
    assert!(
        text.contains("Task · <span class=\"tag\">Open</span> · due today"),
        "{text}"
    );
    let text = page(&app, &token, &format!("/items/{timed_id}")).await;
    assert!(text.contains("due today 16:30"), "{text}");
    let text = page(&app, &token, &format!("/items/{future_id}")).await;
    assert!(text.contains("due 2026-12-25"), "{text}");
    let text = page(&app, &token, &format!("/items/{overdue_id}")).await;
    assert!(
        text.contains("<span class=\"is-bad\">overdue since 2026-12-05</span>"),
        "{text}"
    );
    let text = page(&app, &token, &format!("/items/{event_id}")).await;
    assert!(
        text.contains("Event · <span class=\"tag\">Scheduled</span> · today 16:30"),
        "{text}"
    );
    assert!(!text.contains("due today"), "{text}");
    let text = page(&app, &token, &format!("/items/{event_date_id}")).await;
    assert!(text.contains("Scheduled</span> · 2026-12-25"), "{text}");
    assert!(!text.contains("due 2026-12-25"), "{text}");
    let text = page(&app, &token, &format!("/items/{named_id}")).await;
    assert!(
        text.contains(&format!("project <a href=\"/items/{project}\">The car</a>")),
        "{text}"
    );
    assert!(
        text.contains(&format!("with <a href=\"/items/{person}\">Ivan</a>")),
        "{text}"
    );
    // The exclusions: a past event, a past done task and
    // a past repeating task carry neither is-bad nor "overdue".
    let mut event_past = ItemDraft::new(ItemKind::Event, "Past event");
    event_past.due = Some(fixtures::date("2026-12-05"));
    let event_past_id = filed_draft(&app, event_past, minute(9)).await;
    let mut done_past = ItemDraft::new(ItemKind::Task, "Done past");
    done_past.due = Some(fixtures::date("2026-12-05"));
    let done_past_id = filed_draft(&app, done_past, minute(10)).await;
    let mut done_set = ChangeSet::new(RunKind::User, None);
    done_set.ops = vec![ChangeOp::Update {
        id: done_past_id,
        patch: ItemPatch {
            status: Some(ItemStatus::Done),
            ..Default::default()
        },
        reason: "finished".into(),
    }];
    app.store
        .apply(done_set, minute(11))
        .await
        .expect("the done applies");
    let mut repeat_past = ItemDraft::new(ItemKind::Task, "Repeating past");
    repeat_past.due = Some(fixtures::date("2026-12-05"));
    repeat_past.repeat = Some(Repeat {
        rule: RepeatRule::Yearly,
        end: None,
        lead_days: None,
    });
    let repeat_past_id = filed_draft(&app, repeat_past, minute(12)).await;
    for id in [event_past_id, done_past_id, repeat_past_id] {
        let text = page(&app, &token, &format!("/items/{id}")).await;
        assert!(!text.contains("is-bad"), "{text}");
        assert!(!text.contains("overdue"), "{text}");
    }
    // The user's day boundary (the items list's model):
    // 23:30 UTC on 2026-12-08 is 01:30 on 2026-12-09 in Sofia — the user's day
    // is already the next one, the UTC date is not. The clock jump ages the
    // session, so the test logs in again, the way the model test does.
    app.clock.set(fixtures::ts("2026-12-08T23:30:00Z"));
    let (token, _csrf) = login(&app).await;
    let mut boundary_overdue = ItemDraft::new(ItemKind::Task, "Due the owner's yesterday");
    boundary_overdue.due = Some(fixtures::date("2026-12-08"));
    let boundary_overdue_id = filed_draft(&app, boundary_overdue, minute(13)).await;
    let mut boundary_today = ItemDraft::new(ItemKind::Task, "Due the owner's today");
    boundary_today.due = Some(fixtures::date("2026-12-09"));
    let boundary_today_id = filed_draft(&app, boundary_today, minute(14)).await;
    let text = page(&app, &token, &format!("/items/{boundary_overdue_id}")).await;
    assert!(
        text.contains("<span class=\"is-bad\">overdue since 2026-12-08</span>"),
        "{text}"
    );
    let text = page(&app, &token, &format!("/items/{boundary_today_id}")).await;
    assert!(text.contains("due today"), "{text}");
    assert!(!text.contains("is-bad"), "{text}");
}

/// 15. The primary button stands only while the item is open: an open task's first button is primary; a done task's actions
///     are all secondary.
#[tokio::test]
async fn the_primary_button_stands_only_while_open() {
    let app = app().await;
    let id = filed_draft(
        &app,
        ItemDraft::new(ItemKind::Task, "Fix the pump"),
        minute(0),
    )
    .await;
    let (token, csrf) = login(&app).await;
    let open_text = page(&app, &token, &format!("/items/{id}")).await;
    assert!(open_text.contains("btn-primary"), "{open_text}");
    let base = hidden(&open_text, "base").expect("the form carries the base");
    let response = post_status(&app, &token, &csrf, id, "done", &base).await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    let done_text = page(&app, &token, &format!("/items/{id}")).await;
    assert!(!done_text.contains("btn-primary"), "{done_text}");
    assert!(done_text.contains("Reopen"), "{done_text}");
}

/// 16. Topics are separated by commas: the Details row
///     reads one topic, comma, the next.
#[tokio::test]
async fn topics_are_separated_by_commas() {
    let app = app().await;
    let mut draft = ItemDraft::new(ItemKind::Note, "Two topics");
    draft.topics = vec![fixtures::topic("music"), fixtures::topic("home-lab")];
    let id = filed_draft(&app, draft, minute(0)).await;
    let (token, _csrf) = login(&app).await;
    let text = page(&app, &token, &format!("/items/{id}")).await;
    assert!(
        text.contains("<a href=\"/items?topic=music\">music</a>, <a href=\"/items?topic=home-lab\">home-lab</a>"),
        "{text}"
    );
}

/// 17. A conflict on an item that became sensitive meanwhile answers 409 with
///     the hidden page: the press's base is stale, the
///     item is sensitive when the conflict renders — the answer is the 409 and
///     the notice, nothing of the item, nothing written.
#[tokio::test]
async fn a_conflict_on_an_item_that_became_sensitive_answers_409_with_the_hidden_page() {
    let app = app().await;
    let id = filed_draft(
        &app,
        ItemDraft::new(ItemKind::Task, "Fix the pump"),
        minute(0),
    )
    .await;
    let (token, csrf) = login(&app).await;
    let page_text = page(&app, &token, &format!("/items/{id}")).await;
    let base = hidden(&page_text, "base").expect("the form carries the base");
    // Gate the engine's `item` read — the second one — so the test can make the
    // item sensitive while the press is in flight.
    let reads = Arc::new(AtomicUsize::new(0));
    let (tx, rx) = tokio::sync::oneshot::channel::<()>();
    let gate = Arc::new(Mutex::new(Some(rx)));
    let reads_hook = Arc::clone(&reads);
    let gate_hook = Arc::clone(&gate);
    let hooked = Arc::new(HookedStore::new(app.store.clone(), move |name| {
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
                &format!("/items/{id}/status"),
                &form_body(&[("csrf", &csrf), ("status", "done"), ("base", &base)]),
            ),
        )
        .await
    });
    // Wait until the press is at the engine's read, then mark the item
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
    app.store
        .apply(set, minute(1))
        .await
        .expect("the mark applies");
    tx.send(()).expect("the gate opens");
    let response = handle.await.expect("the request answers");
    assert_eq!(response.status(), StatusCode::CONFLICT);
    let text = body_text(response).await;
    assert!(text.contains("<h1>A sensitive item</h1>"), "{text}");
    assert!(!text.contains("Fix the pump"), "{text}");
    assert_eq!(status_of(&app, id).await, ItemStatus::Open);
}

/// 18. Undo rows say what they are: an undo row stores
///     the original op, so undoing a create reads "Created" — here a create,
///     an update, the update's undo and that undo's undo: the two newest rows
///     read "Undid a change", the older ones keep their word.
#[tokio::test]
async fn undo_rows_say_what_they_are() {
    let app = app().await;
    let id = filed_draft(&app, ItemDraft::new(ItemKind::Note, "Widget"), minute(0)).await;
    // An update, then its undo, then the undo of that undo.
    let mut set = ChangeSet::new(RunKind::User, None);
    set.ops = vec![ChangeOp::Update {
        id,
        patch: ItemPatch {
            title: Some("Gadget".into()),
            ..Default::default()
        },
        reason: "renamed".into(),
    }];
    let update_run = app
        .store
        .apply(set, minute(1))
        .await
        .expect("the update applies")
        .run;
    let update_change = app
        .store
        .run_changes(update_run)
        .await
        .expect("the rows read")
        .first()
        .expect("the update wrote a row")
        .id;
    match Undoer::new(app.state.deps.clone())
        .apply(UndoTarget::Change(update_change))
        .await
        .expect("the undo applies")
    {
        UndoOutcome::Undone(_records, _count) => {}
        other => panic!("{other:?} undid the update"),
    }
    // The undo run's own row: the one that undoes the update.
    let undo_change = {
        let mut found = None;
        for summary in app
            .store
            .recent_runs(None, 10)
            .await
            .expect("the runs read")
        {
            for record in app
                .store
                .run_changes(summary.run)
                .await
                .expect("the rows read")
            {
                if record.undoes_change == Some(update_change) {
                    found = Some(record.id);
                }
            }
        }
        found.expect("the undo row undoes the update")
    };
    match Undoer::new(app.state.deps.clone())
        .apply(UndoTarget::Change(undo_change))
        .await
        .expect("the undo of the undo applies")
    {
        UndoOutcome::Undone(_records, _count) => {}
        other => panic!("{other:?} undid the undo"),
    }
    let (token, _csrf) = login(&app).await;
    let text = page(&app, &token, &format!("/items/{id}")).await;
    // The two newest rows read "Undid a change", newest first.
    assert_eq!(text.matches("Undid a change").count(), 2, "{text}");
    let pos = |needle: &str| {
        text.find(needle)
            .unwrap_or_else(|| panic!("{needle} is on the page"))
    };
    let first = pos("Undid a change");
    let second = text[first + 1..]
        .find("Undid a change")
        .map(|at| at + first + 1)
        .unwrap_or_else(|| panic!("the second undo row is on the page"));
    assert!(second < pos("Changed · renamed"), "{text}");
    assert!(pos("Changed · renamed") < pos("Created · test"), "{text}");
    // The older row keeps its word: the update reads "Changed" — the redo
    // cleared its undone mark — and the page's "undone" is the undo row that
    // was itself undone.
    assert!(text.contains("Changed · renamed · <a"), "{text}");
    assert!(text.contains("undone"), "{text}");
}
