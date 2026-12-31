//! The never-processed page tests: `GET /captures/unprocessed`
//! and `POST /captures/unprocessed` over the memory store — the list's shape
//! and its switch, the empty state, the 50-row cap, the confirm field, the
//! queueing (exactly the listed captures, once), and the GET that queues
//! nothing.

// Test code fails loudly on broken preconditions (same reason as the api tests' allow).
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "test code fails loudly on broken preconditions; R6's ban is for library code"
)]

mod support;

use axum::http::header::{COOKIE, HeaderValue, LOCATION, SET_COOKIE};
use axum::http::{Method, StatusCode};
use axum::response::Response;
use jiff::{SignedDuration, Timestamp};
use letopis_core::capture::{
    Capture, CaptureKind, CaptureSource, CaptureStatus, NewCapture, capture_job_key,
};
use letopis_core::item::Sensitivity;
use letopis_core::job::{CapturePayload, JobKind};
use letopis_core::ports::{CaptureJob, CaptureRepo, Clock, JobQueue};
use std::collections::BTreeSet;
use support::{App, app, body_text, cookie_form, form_body, login, send};

/// One capture of `text` at `sensitivity`, said and saved at the clock's now.
async fn capture(app: &App, text: &str, sensitivity: Sensitivity) -> Capture {
    capture_from(app, text, CaptureSource::Discord, sensitivity).await
}

/// One capture of `text` from `source`, said and saved at the clock's now.
async fn capture_from(
    app: &App,
    text: &str,
    source: CaptureSource,
    sensitivity: Sensitivity,
) -> Capture {
    app.store
        .save_capture(
            new_capture(text, source, sensitivity, app.clock.now()),
            app.clock.now(),
        )
        .await
        .expect("the capture saves")
}

/// One capture of `text` at `sensitivity`, said at `said_at`, saved now.
async fn capture_at(
    app: &App,
    text: &str,
    sensitivity: Sensitivity,
    said_at: Timestamp,
) -> Capture {
    app.store
        .save_capture(
            new_capture(text, CaptureSource::Discord, sensitivity, said_at),
            app.clock.now(),
        )
        .await
        .expect("the capture saves")
}

/// One capture that already has its `process_capture` job: not never-processed.
async fn capture_queued(app: &App, text: &str) -> Capture {
    app.store
        .save_capture_queued(
            new_capture(
                text,
                CaptureSource::Discord,
                Sensitivity::Normal,
                app.clock.now(),
            ),
            app.clock.now(),
            CaptureJob {
                source: None,
                source_turns: None,
                run_at: app.clock.now(),
                max_attempts: 5,
            },
        )
        .await
        .expect("the capture saves with its job")
}

/// The `NewCapture` every test seeds: a text message, no files.
fn new_capture(
    text: &str,
    source: CaptureSource,
    sensitivity: Sensitivity,
    said_at: Timestamp,
) -> NewCapture {
    NewCapture {
        source,
        kind: CaptureKind::Text,
        raw_text: text.to_string(),
        files: Vec::new(),
        said_at,
        channel: Some("dm".to_string()),
        imported_from: None,
        sensitivity,
    }
}

/// The never-processed page body for a session.
async fn page(app: &App, token: &str) -> String {
    body_text(
        send(
            &app.router,
            cookie_form(token, Method::GET, "/captures/unprocessed", ""),
        )
        .await,
    )
    .await
}

/// Flip the session's "show sensitive" switch on through `POST /session/sensitive`.
async fn sensitive_on(app: &App, token: &str, csrf: &str) {
    let response = send(
        &app.router,
        cookie_form(
            token,
            Method::POST,
            "/session/sensitive",
            &form_body(&[
                ("csrf", csrf),
                ("on", "1"),
                ("next", "/captures/unprocessed"),
            ]),
        ),
    )
    .await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
}

/// A `POST` to the page with the fields and the session's CSRF token first.
async fn post(app: &App, token: &str, csrf: &str, fields: &[(&str, &str)]) -> Response {
    let mut all: Vec<(&str, &str)> = vec![("csrf", csrf)];
    all.extend_from_slice(fields);
    send(
        &app.router,
        cookie_form(
            token,
            Method::POST,
            "/captures/unprocessed",
            &form_body(&all),
        ),
    )
    .await
}

/// The flash cookie's decoded text from a response, via the crate's own reader.
fn response_flash(response: &Response) -> Option<String> {
    let value = response
        .headers()
        .get_all(SET_COOKIE)
        .iter()
        .find_map(|value| {
            let value = value.to_str().ok()?;
            let rest = value.strip_prefix("__Host-letopis_flash=")?;
            Some(rest.split(';').next()?.to_string())
        })?;
    let mut headers = axum::http::HeaderMap::new();
    headers.insert(
        COOKIE,
        HeaderValue::from_str(&format!("__Host-letopis_flash={value}")).ok()?,
    );
    letopis_web::flash::read(&headers).map(|flash| flash.text)
}

/// 1. `the_list_hides_sensitive_text`: with the switch off, every row carries
///    the time and the source only — no message text at all, the sensitive
///    one included. With it on, the first 200 characters stand beside them.
#[tokio::test]
async fn the_list_hides_sensitive_text() {
    let app = app().await;
    capture(&app, "buy milk and bread", Sensitivity::Normal).await;
    capture(&app, "secret medicine notes", Sensitivity::Sensitive).await;
    let (token, csrf) = login(&app).await;
    let text = page(&app, &token).await;
    // The source cell, not the word alone: the warning
    // sentence on the page holds "Discord" too.
    assert!(text.contains(">Discord</td>"), "{text}");
    assert!(!text.contains("buy milk and bread"), "{text}");
    assert!(!text.contains("secret medicine notes"), "{text}");
    assert!(!text.contains(">Message</th>"), "{text}");
    sensitive_on(&app, &token, &csrf).await;
    let text = page(&app, &token).await;
    assert!(text.contains("buy milk and bread"), "{text}");
    assert!(text.contains("secret medicine notes"), "{text}");
    assert!(
        text.contains("<th role=\"columnheader\" scope=\"col\" class=\"list-text\">Message</th>"),
        "{text}"
    );
}

/// 2. `processing_queues_exactly_the_listed_kind`: the POST queues the jobs of
///    exactly the listed captures — the pending ones without a job, of every
///    source except the import — and the flash carries
///    the number the call returned.
#[tokio::test]
async fn processing_queues_exactly_the_listed_kind() {
    let app = app().await;
    let first = capture(&app, "the first one", Sensitivity::Normal).await;
    let second = capture(&app, "the second one", Sensitivity::Normal).await;
    let queued = capture_queued(&app, "already queued").await;
    let api = capture_from(
        &app,
        "an app message",
        CaptureSource::Api,
        Sensitivity::Normal,
    )
    .await;
    let imported = capture_from(
        &app,
        "an imported message",
        CaptureSource::Import,
        Sensitivity::Normal,
    )
    .await;
    assert!(
        app.store.seen(&capture_job_key(queued.id)).await.unwrap(),
        "the capture with its job is not listed"
    );
    let (token, csrf) = login(&app).await;
    // The list carries the three pending ones — the queued one and the import
    // are not in it.
    let text = page(&app, &token).await;
    assert_eq!(text.matches("datetime=").count(), 3, "{text}");
    assert!(text.contains(">A connected app</td>"), "{text}");
    let response = post(&app, &token, &csrf, &[("confirm", "yes")]).await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    assert_eq!(response.headers()[LOCATION], "/");
    assert_eq!(
        response_flash(&response),
        Some("3 messages are being processed.".to_string())
    );
    assert!(
        app.store.seen(&capture_job_key(first.id)).await.unwrap(),
        "the first listed capture is queued"
    );
    assert!(
        app.store.seen(&capture_job_key(second.id)).await.unwrap(),
        "the second listed capture is queued"
    );
    assert!(
        app.store.seen(&capture_job_key(api.id)).await.unwrap(),
        "the app's message is listed and queued"
    );
    assert!(
        !app.store.seen(&capture_job_key(imported.id)).await.unwrap(),
        "the import is neither listed nor queued"
    );
    // Exactly four jobs stand: the queued one and the three listed.
    let lease = SignedDuration::from_mins(5);
    let mut claimed: BTreeSet<_> = BTreeSet::new();
    for _ in 0..4 {
        let job = app
            .store
            .claim(&[JobKind::process_capture()], app.clock.now(), lease)
            .await
            .unwrap()
            .expect("a job is claimable");
        let payload: CapturePayload = serde_json::from_value(job.payload).unwrap();
        claimed.insert(payload.capture);
    }
    assert!(
        app.store
            .claim(&[JobKind::process_capture()], app.clock.now(), lease)
            .await
            .unwrap()
            .is_none(),
        "nothing else was queued"
    );
    assert_eq!(
        claimed,
        BTreeSet::from([first.id, second.id, queued.id, api.id])
    );
}

/// 3. `a_get_queues_nothing`: the page answered with its button,
///    reads the list twice; no job goes in and no capture moves —
///    the user sees first what would be queued.
#[tokio::test]
async fn a_get_queues_nothing() {
    let app = app().await;
    let saved = capture(&app, "left behind", Sensitivity::Normal).await;
    let (token, _csrf) = login(&app).await;
    let text = page(&app, &token).await;
    assert!(text.contains("Process them now"), "{text}");
    let _ = page(&app, &token).await;
    assert!(
        !app.store.seen(&capture_job_key(saved.id)).await.unwrap(),
        "the read queued no job"
    );
    assert_eq!(
        app.store.capture(saved.id).await.unwrap().unwrap().status,
        CaptureStatus::Pending,
        "the read moved no status"
    );
}

/// 4. Pressing twice queues nothing twice: the
///    capture's own key — the second press queues 0 and Home says "Nothing was
///    left to process."; exactly one job stands.
#[tokio::test]
async fn pressing_twice_queues_nothing_twice() {
    let app = app().await;
    let saved = capture(&app, "the message", Sensitivity::Normal).await;
    let (token, csrf) = login(&app).await;
    let first = post(&app, &token, &csrf, &[("confirm", "yes")]).await;
    assert_eq!(first.status(), StatusCode::SEE_OTHER);
    assert_eq!(first.headers()[LOCATION], "/");
    assert_eq!(
        response_flash(&first),
        Some("1 message is being processed.".to_string())
    );
    let second = post(&app, &token, &csrf, &[("confirm", "yes")]).await;
    assert_eq!(second.status(), StatusCode::SEE_OTHER);
    assert_eq!(
        response_flash(&second),
        Some("Nothing was left to process.".to_string())
    );
    let lease = SignedDuration::from_mins(5);
    let job = app
        .store
        .claim(&[JobKind::process_capture()], app.clock.now(), lease)
        .await
        .unwrap()
        .expect("the one job is claimable");
    let payload: CapturePayload = serde_json::from_value(job.payload).unwrap();
    assert_eq!(payload.capture, saved.id);
    assert_eq!(payload.source, None, "no source message rides along");
    assert!(
        app.store
            .claim(&[JobKind::process_capture()], app.clock.now(), lease)
            .await
            .unwrap()
            .is_none(),
        "the second press queued nothing"
    );
}

/// 5. `a_post_without_confirm_changes_nothing`: without the hidden field the
///    POST answers "Nothing was changed: the question was not answered." and
///    leads back to this page, as the other four do since; nothing queues.
#[tokio::test]
async fn a_post_without_confirm_changes_nothing() {
    let app = app().await;
    let saved = capture(&app, "left behind", Sensitivity::Normal).await;
    let (token, csrf) = login(&app).await;
    let response = post(&app, &token, &csrf, &[]).await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    assert_eq!(response.headers()[LOCATION], "/captures/unprocessed");
    assert_eq!(
        response_flash(&response),
        Some("Nothing was changed: the question was not answered.".to_string())
    );
    assert!(
        !app.store.seen(&capture_job_key(saved.id)).await.unwrap(),
        "nothing queued"
    );
}

/// 6. The empty state: "Every message was
///    processed." with the link to Home, and no button — nothing to process.
#[tokio::test]
async fn the_empty_page_says_every_message_was_processed() {
    let app = app().await;
    let (token, _csrf) = login(&app).await;
    let text = page(&app, &token).await;
    assert!(text.contains("Every message was processed."), "{text}");
    assert!(text.contains("<a href=\"/\">Go home</a>"), "{text}");
    assert!(!text.contains("Process them now"), "{text}");
}

/// 7. At most 50 rows with "and N more": newest
///    first — the 50 newest stand, the oldest one reads "and 1 more".
#[tokio::test]
async fn the_list_shows_at_most_fifty_rows() {
    let app = app().await;
    for index in 0..51u32 {
        let said_at = app
            .clock
            .now()
            .saturating_sub(SignedDuration::from_mins(index.into()))
            .unwrap_or(app.clock.now());
        capture_at(
            &app,
            &format!("message {index}"),
            Sensitivity::Normal,
            said_at,
        )
        .await;
    }
    let (token, csrf) = login(&app).await;
    let text = page(&app, &token).await;
    assert_eq!(text.matches("datetime=").count(), 50, "{text}");
    assert!(text.contains("and 1 more"), "{text}");
    // The newest stands; the 51st (oldest, 50 minutes back) does not.
    assert!(text.contains("today 12:00"), "{text}");
    assert!(!text.contains("today 11:10"), "{text}");
    // The numbers agree: the page says how many will be
    // queued and what may be sent; the POST reports the same number.
    assert!(text.contains("51 messages will be queued"), "{text}");
    assert!(text.contains("Discord or Telegram"), "{text}");
    let response = post(&app, &token, &csrf, &[("confirm", "yes")]).await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    assert_eq!(
        response_flash(&response),
        Some("51 messages are being processed.".to_string())
    );
}

/// 8. The POST needs the session's CSRF token: no token
/// and a wrong token are 403, and nothing queues.
#[tokio::test]
async fn the_process_post_needs_csrf() {
    let app = app().await;
    let saved = capture(&app, "left behind", Sensitivity::Normal).await;
    let (token, _csrf) = login(&app).await;
    let missing = send(
        &app.router,
        cookie_form(
            &token,
            Method::POST,
            "/captures/unprocessed",
            &form_body(&[("confirm", "yes")]),
        ),
    )
    .await;
    assert_eq!(missing.status(), StatusCode::FORBIDDEN);
    let wrong = post(&app, &token, "not-the-token", &[("confirm", "yes")]).await;
    assert_eq!(wrong.status(), StatusCode::FORBIDDEN);
    assert!(
        !app.store.seen(&capture_job_key(saved.id)).await.unwrap(),
        "nothing queued"
    );
}

/// 9. The cut: the first 200 characters by character —
/// 199 "a" then "é" stand, the "ZZZ" after them does not.
#[tokio::test]
async fn the_text_is_cut_by_characters_not_bytes() {
    let app = app().await;
    let text = format!("{}éZZZ", "a".repeat(199));
    capture(&app, &text, Sensitivity::Normal).await;
    let (token, csrf) = login(&app).await;
    sensitive_on(&app, &token, &csrf).await;
    let body = page(&app, &token).await;
    assert!(body.contains("é"), "{body}");
    assert!(!body.contains("ZZZ"), "{body}");
}
