//! The error pages: the answers a browser reads — 400, 403, 404, 405,
//! 500 and 503 — rendered through the layout: an `h1` in plain words, one
//! sentence and the way back. The status code stays; the cause and any posted
//! value never do. The request's own query stays out too — the one query the
//! page can carry is the `Referer`'s own, path and query, as the 400's "Go
//! back" link, and only through [`safe_next`](crate::login::safe_next).
//!
//! One renderer, reached two ways. The middleware over the protected routes
//! turns a plain error answer into the page, so a handler with no [`Ctx`] gets
//! one without building it; [`respond`] is for the few pages that answer with a
//! reason of their own. A request whose session the middleware proved gets the
//! menu; one it could not — the login's 503, the origin guard's 403, the
//! session lookup's 503 — gets the anonymous shell and the word "Letopis".
//!
//! A 400 carries the handler's own fixed reason as a [`Refusal`] — a type that
//! can only hold a fixed string, so nothing typed can come back — and its way
//! back is the same-origin page the form was on when the `Referer` passes
//! [`safe_next`](crate::login::safe_next); a refused or missing referrer gives
//! no way back, and the link says "Back to the start". A plain 400 without
//! a refusal keeps the general sentence.
//!
//! `/healthz` and `/static/*` are outside the protected router and keep their
//! plain answers, and an unknown address without a session never reaches a
//! handler at all: the session middleware answers it first, as it always did.

use axum::extract::Request;
use axum::extract::State;
use axum::http::HeaderMap;
use axum::http::Method;
use axum::http::StatusCode;
use axum::http::header::{CONTENT_TYPE, HOST, REFERER};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use maud::html;

use crate::csrf;
use crate::layout::{self, Ctx};
use crate::session_mw::Current;
use crate::state::WebState;

/// The address the error page's forms post back to when the request is not a
/// page read: `/`. A form-only address (`/inbox/press`, `/plugins/approve`) has
/// no GET, so the menu's "Sensitive" switch and the Log out form would land on a
/// 405 there.
const BACK_TO: &str = "/";

/// How much of a 403's own reason text the page may carry. The reasons are the
/// code's own fixed sentences; the cap is only a guard.
const MAX_REASON: usize = 1024;

/// A handler's own fixed reason for a 400: the type can only hold a
/// fixed string, so nothing typed can come back. The response carries the
/// sentence as its plain text and the refusal itself as an extension, so the
/// error layer shows it instead of the general sentence.
#[derive(Clone)]
pub struct Refusal(&'static str);

impl Refusal {
    /// A refusal carrying the handler's fixed sentence.
    #[must_use]
    pub fn new(sentence: &'static str) -> Self {
        Self(sentence)
    }
}

impl IntoResponse for Refusal {
    fn into_response(self) -> Response {
        let mut response = (StatusCode::BAD_REQUEST, self.0).into_response();
        response.extensions_mut().insert(self);
        response
    }
}

/// The middleware over the protected routes: an error answer that is plain text
/// becomes the error page for its status, through the layout and with the
/// session's menu when the session middleware proved one. Anything
/// else — a page, a redirect, a status the decisions leave plain — passes
/// through untouched.
pub async fn error_pages(State(state): State<WebState>, request: Request, next: Next) -> Response {
    // What the session layer put in the request: the page reads it, never the
    // database. The path is the page's own address only for a
    // read — a form's address has no GET, so the page's forms post to `/`.
    let path = if matches!(*request.method(), Method::GET | Method::HEAD) {
        request.uri().path().to_string()
    } else {
        BACK_TO.to_string()
    };
    let current = request.extensions().get::<Current>().cloned();
    // the way back for a 400 — the same-origin page the form was on,
    // from the `Referer` through `safe_next`; nothing usable, nothing offered.
    let way_back = way_back(request.headers());
    let response = next.run(request).await;
    let status = response.status();
    if !converted(status) || !plain(&response) {
        return response;
    }
    let reason = match status {
        StatusCode::FORBIDDEN => reason_text(response).await,
        StatusCode::BAD_REQUEST => refusal_reason(&response),
        _ => None,
    };
    let way = if status == StatusCode::BAD_REQUEST {
        way_back.as_deref()
    } else {
        None
    };
    match current {
        Some(current) => respond(&state, &current, &path, status, reason.as_deref(), way),
        None => anonymous(status, reason.as_deref(), way),
    }
}

/// The 400's own fixed reason: the handler's [`Refusal`], never a request
/// value. No refusal, the general sentence stands.
fn refusal_reason(response: &Response) -> Option<String> {
    response
        .extensions()
        .get::<Refusal>()
        .map(|refusal| refusal.0.to_string())
}

/// The way back for a 400: the `Referer` only when its authority
/// equals the `Host` (as [`csrf`] does for `Origin`), then its path and query
/// through [`safe_next`](crate::login::safe_next). A referrer
/// [`safe_next`](crate::login::safe_next) refuses gives no way back at all: it
/// answers `/` for everything it cannot
/// trust, so a referrer that was not already `/` and came back `/` was
/// refused — the page says "Back to the start". A
/// form's own address is no page to go back to: the known pairs map to the
/// page the form was on.
fn way_back(headers: &HeaderMap) -> Option<String> {
    let (Some(referer), Some(host)) = (csrf::single(headers, REFERER), csrf::single(headers, HOST))
    else {
        return None;
    };
    let rest = referer.split_once("://").map(|(_, rest)| rest)?;
    let (authority, tail) = match rest.find('/') {
        Some(at) => (&rest[..at], &rest[at..]),
        None => (rest, ""),
    };
    if !authority.eq_ignore_ascii_case(host) {
        return None;
    }
    let (path_query, _) = tail.split_once('#').unwrap_or((tail, ""));
    let path = match path_query.split_once('?') {
        Some((path, _)) => path,
        None => path_query,
    };
    let next = crate::login::safe_next(path_query);
    if next == "/" && path != "/" {
        return None;
    }
    let parts: Vec<&str> = path.split('/').collect();
    match parts.as_slice() {
        ["", "inbox", "press"] => Some("/inbox".to_string()),
        ["", "collector", "save"] => Some("/collector".to_string()),
        // POST /items/{id}/sensitivity has no page of its own: the item's
        // edit form is. The path's parts, not a fixed
        // text — the id is whatever the address holds.
        ["", "items", id, "sensitivity"] if !id.is_empty() => Some(format!("/items/{id}/edit")),
        _ => Some(next),
    }
}

/// The error page for `status` at `path`, through the layout for the session
/// `current`: the menu, the heading, one sentence and the way back. `reason`
/// replaces the fixed sentence — the 403's own reason text, a page's refusal;
/// `way` replaces the start link's address and word — the 400's own way back
/// to the page the form was on. Nothing here reads the store: the
/// session and the path come from the request, the time from the clock port.
/// The menu carries the session's own inbox count, the number
/// every other page shows; a read that failed left it `None`, and the page
/// stands without it.
pub fn respond(
    state: &WebState,
    current: &Current,
    path: &str,
    status: StatusCode,
    reason: Option<&str>,
    way: Option<&str>,
) -> Response {
    let ctx = Ctx::from_current(current, state.deps.clock.now(), path);
    render(&ctx, status, reason, way)
}

/// The same page for a request whose session cannot be proved: the anonymous
/// shell — the word "Letopis", no links.
pub fn anonymous(status: StatusCode, reason: Option<&str>, way: Option<&str>) -> Response {
    render(&Ctx::anonymous(), status, reason, way)
}

/// The page itself: the heading, the sentence and the one link back. Every
/// value is escaped by maud; a posted value never reaches it, and the only
/// query it can carry is the `Referer`'s own, through
/// [`safe_next`](crate::login::safe_next).
fn render(ctx: &Ctx, status: StatusCode, reason: Option<&str>, way: Option<&str>) -> Response {
    let (title, sentence) = words(status);
    let (label, href) = match way {
        Some(way) => ("Go back", way),
        None => ("Back to the start", "/"),
    };
    let body = html! {
        h1 { (title) }
        p { (reason.unwrap_or(sentence)) }
        p {
            a href=(href) { (label) }
        }
    };
    (status, layout::page(ctx, title, None, body)).into_response()
}

/// Whether `status` is one of the six a browser reads as an error page. Everything else — 429, 401, a redirect — keeps its own answer.
fn converted(status: StatusCode) -> bool {
    matches!(
        status,
        StatusCode::BAD_REQUEST
            | StatusCode::FORBIDDEN
            | StatusCode::NOT_FOUND
            | StatusCode::METHOD_NOT_ALLOWED
            | StatusCode::INTERNAL_SERVER_ERROR
            | StatusCode::SERVICE_UNAVAILABLE
    )
}

/// The heading and the one sentence for a status, in plain words.
fn words(status: StatusCode) -> (&'static str, &'static str) {
    match status {
        StatusCode::BAD_REQUEST => (
            "That did not work",
            "The form was incomplete or out of date. Go back and try again.",
        ),
        StatusCode::FORBIDDEN => ("Not allowed", "That is not allowed here."),
        StatusCode::NOT_FOUND => ("Page not found", "Nothing lives at this address."),
        StatusCode::METHOD_NOT_ALLOWED => (
            "Not allowed",
            "This page does not take that kind of request.",
        ),
        StatusCode::INTERNAL_SERVER_ERROR => {
            ("Something went wrong", "The cause is in the hub's log.")
        }
        StatusCode::SERVICE_UNAVAILABLE => ("Not available right now", "Try again in a moment."),
        _ => ("That did not work", "Something went wrong."),
    }
}

/// Whether the response is a plain-text answer the page can replace: HTML, CSS,
/// JavaScript and JSON keep their own bodies.
fn plain(response: &Response) -> bool {
    match response
        .headers()
        .get(CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
    {
        Some(value) => value.starts_with("text/plain"),
        None => true,
    }
}

/// The 403's own reason text, as the page's sentence: the code's fixed words,
/// never a request value. Empty or unreadable, the fixed sentence stands.
async fn reason_text(response: Response) -> Option<String> {
    let bytes = axum::body::to_bytes(response.into_body(), MAX_REASON)
        .await
        .ok()?;
    let text = String::from_utf8(bytes.to_vec()).ok()?.trim().to_string();
    if text.is_empty() { None } else { Some(text) }
}
