//! The flash helper's HTTP tests: the cookie round-trip through a
//! test-only protected router, the one-shot clearing, the escaping and the
//! malformed cookie. The pure cookie tests live in `src/flash.rs`.

// Test code fails loudly on broken preconditions (same reason as the api tests' allow).
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "test code fails loudly on broken preconditions; R6's ban is for library code"
)]

mod support;

use axum::Router;
use axum::body::Body;
use axum::extract::Extension;
use axum::extract::Request;
use axum::http::header::{COOKIE, SET_COOKIE};
use axum::http::{Method, StatusCode};
use axum::middleware;
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use jiff::Timestamp;
use letopis_web::flash::{self, FlashKind};
use letopis_web::layout::{self, Ctx};
use letopis_web::session_mw::{self, Current};
use maud::html;
use support::{App, app, body_text, login, send};

/// The probe page: renders a page through the layout, so the session's flash
/// renders above its heading like on a real page.
async fn probe(Extension(current): Extension<Current>) -> Response {
    let ctx = Ctx::from_current(&current, Timestamp::UNIX_EPOCH, "/flash-probe");
    layout::page(&ctx, "Probe", None, html! { h1 { "Probe" } }).into_response()
}

/// The setter: a redirect carrying a new flash cookie, like every later
/// settings-like page's POST does.
async fn setter() -> Response {
    flash::redirect("/flash-probe", FlashKind::Ok, "saved")
}

/// The test-only router: two routes behind the session middleware, nothing in
/// `src`.
fn probe_router(app: &App) -> Router {
    Router::new()
        .route("/flash-probe", get(probe))
        .route("/flash-set", get(setter))
        .layer(middleware::from_fn_with_state(
            app.state.clone(),
            session_mw::require_session,
        ))
}

/// A GET of `uri` with the session cookie and, when given, the flash cookie.
fn request_with(token: &str, uri: &str, flash_cookie: Option<&str>) -> Request {
    let cookie = match flash_cookie {
        Some(flash) => format!("__Host-letopis_session={token}; __Host-letopis_flash={flash}"),
        None => format!("__Host-letopis_session={token}"),
    };
    Request::builder()
        .method(Method::GET)
        .uri(uri)
        .header(COOKIE, cookie)
        .body(Body::empty())
        .unwrap()
}

/// 1. A flash shows once: the GET with the cookie renders the ok message
///    (`msg-ok msg-in`, `role="status"`) and carries the clearing cookie; the
///    next GET without the cookie shows no message.
#[tokio::test]
async fn a_flash_shows_once_and_is_cleared() {
    let app = app().await;
    let (token, _csrf) = login(&app).await;
    let router = probe_router(&app);
    let response = send(
        &router,
        request_with(&token, "/flash-probe", Some("o.saved")),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    let cookie = response.headers()[SET_COOKIE].to_str().unwrap().to_string();
    let text = body_text(response).await;
    assert!(
        text.contains("<div class=\"msg msg-ok msg-in\" role=\"status\">"),
        "{text}"
    );
    assert!(
        text.contains("<div class=\"msg-text\">saved</div>"),
        "{text}"
    );
    assert_eq!(
        cookie,
        "__Host-letopis_flash=; Max-Age=0; Path=/; Secure; HttpOnly; SameSite=Strict"
    );
    let response = send(&router, request_with(&token, "/flash-probe", None)).await;
    let text = body_text(response).await;
    assert!(!text.contains("<div class=\"msg"), "{text}");
}

/// 2. A response that sets a new flash keeps it: a request carrying an old
///    flash that redirects with a new one gets only the new cookie, never the
///    clearing one beside it.
#[tokio::test]
async fn a_new_flash_is_not_cleared_by_the_same_response() {
    let app = app().await;
    let (token, _csrf) = login(&app).await;
    let router = probe_router(&app);
    let response = send(&router, request_with(&token, "/flash-set", Some("o.old"))).await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    let cookies: Vec<String> = response
        .headers()
        .get_all(SET_COOKIE)
        .iter()
        .filter_map(|value| value.to_str().ok().map(str::to_string))
        .collect();
    let flash: Vec<&String> = cookies
        .iter()
        .filter(|cookie| cookie.starts_with("__Host-letopis_flash="))
        .collect();
    assert_eq!(flash.len(), 1, "{cookies:?}");
    assert!(
        flash[0].starts_with("__Host-letopis_flash=o.saved;"),
        "{flash:?}"
    );
    assert!(flash[0].contains("Max-Age=60"), "{flash:?}");
    assert!(
        !cookies.iter().any(|cookie| cookie.contains("Max-Age=0")),
        "{cookies:?}"
    );
}

/// 3. The flash text is escaped: a `<script>` in the cookie renders escaped,
///    never raw.
#[tokio::test]
async fn the_flash_text_is_escaped() {
    let app = app().await;
    let (token, _csrf) = login(&app).await;
    let router = probe_router(&app);
    let response = send(
        &router,
        request_with(&token, "/flash-probe", Some("o.%3Cscript%3Ex")),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    let text = body_text(response).await;
    assert!(!text.contains("<script>x"), "{text}");
    assert!(text.contains("&lt;script&gt;x"), "{text}");
}

/// 4. A malformed cookie is ignored: no message renders, whatever the value.
#[tokio::test]
async fn a_malformed_cookie_is_ignored() {
    let app = app().await;
    let (token, _csrf) = login(&app).await;
    let router = probe_router(&app);
    let response = send(
        &router,
        request_with(&token, "/flash-probe", Some("garbage")),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    let text = body_text(response).await;
    assert!(!text.contains("<div class=\"msg"), "{text}");
}

/// 5. The note kind has no "Done:": the `n` cookie
///    renders the note message — no role, no hidden word — and an unknown
///    letter still renders no flash at all.
#[tokio::test]
async fn a_note_flash_has_no_done() {
    let app = app().await;
    let (token, _csrf) = login(&app).await;
    let router = probe_router(&app);
    let response = send(
        &router,
        request_with(&token, "/flash-probe", Some("n.No%20change.")),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    let text = body_text(response).await;
    assert!(
        text.contains("<div class=\"msg msg-note msg-in\">"),
        "{text}"
    );
    assert!(text.contains("No change."), "{text}");
    assert!(!text.contains("Done:"), "{text}");
    let response = send(
        &router,
        request_with(&token, "/flash-probe", Some("q.Nope.")),
    )
    .await;
    let text = body_text(response).await;
    assert!(
        !text.contains("<div class=\"msg"),
        "an unknown letter flashes nothing: {text}"
    );
}

/// 6. The undo form takes the session's token: the cookie's
///    `!setting:<uuid>` part renders the message's Undo form — the fixed route,
///    the session's CSRF token, the id from the typed part, the small button —
///    and a cookie without the part renders the message with no form.
#[tokio::test]
async fn the_undo_form_takes_the_sessions_token() {
    let app = app().await;
    let (token, csrf) = login(&app).await;
    let router = probe_router(&app);
    let id = "019b2c6e-7b0a-7c5d-8e4f-a1b2c3d4e5f6";
    let response = send(
        &router,
        request_with(
            &token,
            "/flash-probe",
            Some(&format!("o.saved!setting:{id}")),
        ),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    let text = body_text(response).await;
    assert!(text.contains("saved"), "{text}");
    assert!(text.contains("msg-action"), "{text}");
    assert!(text.contains("action=\"/settings/undo\""), "{text}");
    assert!(
        text.contains(&format!("name=\"csrf\" value=\"{csrf}\"")),
        "the session's token: {text}"
    );
    assert!(
        text.contains(&format!("name=\"change\" value=\"{id}\"")),
        "{text}"
    );
    assert!(text.contains("class=\"btn btn-small\""), "{text}");
    assert!(text.contains(">Undo</button>"), "{text}");
    // A cookie without the part: the message, no form.
    let response = send(
        &router,
        request_with(&token, "/flash-probe", Some("o.saved")),
    )
    .await;
    let text = body_text(response).await;
    assert!(text.contains("saved"), "{text}");
    assert!(!text.contains("msg-action"), "{text}");
}
