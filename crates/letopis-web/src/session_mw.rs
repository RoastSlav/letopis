//! The session middleware: what stands between a request and every
//! protected route — the session check, the [`Current`] in the request
//! extensions and the redirect to the login page. Nothing here logs a token, a
//! cookie or a header value.

use std::fmt;

use axum::extract::Request;
use axum::extract::State;
use axum::http::HeaderMap;
use axum::http::StatusCode;
use axum::http::header::{ACCEPT, CACHE_CONTROL, LOCATION, SET_COOKIE};
use axum::http::{HeaderValue, Method};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use url::form_urlencoded::byte_serialize;

use crate::auth::session::SessionView;
use crate::cookie::{clear_cookie, read_token};
use crate::errors;
use crate::flash::{self, Flash};
use crate::state::WebState;

/// A live session behind the middleware: the view, the cookie token and the
/// one-shot flash its cookie carries.
#[derive(Clone)]
pub struct Current {
    /// What the rest of the system may know about the session.
    pub view: SessionView,
    /// The cookie token, for the logout and the shape rules. Never printed.
    pub token: String,
    /// The flash the request's cookie carries, decoded; `None` when the
    /// request carries none or a malformed one.
    pub flash: Option<Flash>,
    /// How many things wait in the inbox, read by the middleware for a
    /// `GET` or a `POST` whose `Accept` carries the literal `text/html` — a page answered to a POST carries the badge too; `None`
    /// when the read did not run or failed — the menu shows no number then, and
    /// the page never fails for it.
    pub waiting: Option<u32>,
    /// How many settings changes wait for a restart, read by the
    /// middleware for a `GET` whose `Accept` carries the literal `text/html` on
    /// a settings-area path; `None` when the read did not run or failed, or the
    /// page is the question or the wait page — the bar shows nothing then.
    pub pending: Option<usize>,
}

impl fmt::Debug for Current {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // The token is a secret: only a placeholder prints.
        f.write_str("Current(..)")
    }
}

/// The middleware over every protected route: no cookie or a dead one redirects
/// to the login page (a dead one is cleared in the same response); a store
/// failure is `503`, never a redirect loop; a live one puts [`Current`] — with
/// the one-shot flash its cookie carries — in the request extensions, runs the
/// handler and clears the flash cookie on the way out, unless the response
/// itself sets a new one.
pub async fn require_session(
    State(state): State<WebState>,
    mut request: Request,
    next: Next,
) -> Response {
    let Some(token) = read_token(request.headers()) else {
        return redirect_to_login(&request, false);
    };
    match state.auth.authenticate(&token).await {
        // The store failed: answer 503, not a redirect — a redirect loop would
        // hide the failure and hammer the login page. The session cannot be
        // proved, so the page is the anonymous shell.
        Err(_) => errors::anonymous(StatusCode::SERVICE_UNAVAILABLE, None, None),
        Ok(None) => {
            // A dead session: `redirect_to_login` sends a GET or HEAD to the
            // `next` target and any other method to `/login?ended=1`
            // — the login page says what was not saved, for exactly that
            // query. The method is read once, there.
            let mut response = redirect_to_login(&request, true);
            if let Ok(value) = HeaderValue::from_str(&clear_cookie()) {
                response.headers_mut().insert(SET_COOKIE, value);
            }
            response
        }
        Ok(Some(view)) => {
            // The flash is one-shot: read it into the `Current`, and clear the
            // cookie on the way out — unless the response itself sets a new
            // one (a redirect carrying a flash would otherwise clear it at
            // once).
            let carried = flash::present(request.headers());
            let current_flash = flash::read(request.headers());
            // The inbox count reads for a `GET` or a `POST` whose `Accept`
            // carries the literal `text/html` — a page answered
            // to a POST carries the badge too; the pending count stays a
            // `GET`-only read of a settings-area path. The checks run
            // before any await: the request's body is not `Sync`, so no borrow
            // of the request may stand across one.
            let inbox_read = wants_html(&request);
            let pending_read = pending_wants_html(&request);
            let area = settings_area(request.uri().path());
            let waiting = waiting_count(&state, inbox_read).await;
            let pending = pending_count(&state, pending_read, area).await;
            request.extensions_mut().insert(Current {
                view,
                token,
                flash: current_flash,
                waiting,
                pending,
            });
            let mut response = next.run(request).await;
            if carried
                && !flash::response_sets(&response)
                && let Ok(value) = HeaderValue::from_str(&flash::clear_cookie())
            {
                response.headers_mut().append(SET_COOKIE, value);
            }
            response
        }
    }
}

/// How many things wait in the inbox for this request: read only when
/// [`wants_html`] says so. A failed read is `None`, logged once at debug without
/// ids; the page never fails for it.
async fn waiting_count(state: &WebState, wants_html: bool) -> Option<u32> {
    if !wants_html {
        return None;
    }
    match letopis_engine::proposals::inbox_count(&state.deps).await {
        Ok(count) => Some(count),
        Err(error) => {
            tracing::debug!(error = %error, "the inbox count read failed; the menu shows no number");
            None
        }
    }
}

/// Whether this request reads the inbox count: a `GET`
/// or a `POST` whose `Accept` header carries the literal `text/html` — a page
/// answered to a POST carries the badge too — while `*/*` alone does not count
/// and HEAD does not read. The check runs before any await: the request's body
/// is not `Sync`, so no borrow of the request may stand across one.
fn wants_html(request: &Request) -> bool {
    matches!(*request.method(), Method::GET | Method::POST) && accepts_html(request.headers())
}

/// Whether this request reads the pending count: a
/// `GET` only, whose `Accept` header carries the literal `text/html` — a POST
/// never reads. The check runs before any await, as [`wants_html`]'s does.
fn pending_wants_html(request: &Request) -> bool {
    matches!(*request.method(), Method::GET) && accepts_html(request.headers())
}

/// How many settings changes wait for a restart: read only for an
/// HTML `GET` of a settings-area path ([`settings_area`]). A failed read is
/// `None`, logged once at debug without values; the page shows no bar then and
/// never fails for it.
async fn pending_count(state: &WebState, wants_html: bool, area: bool) -> Option<usize> {
    if !wants_html || !area {
        return None;
    }
    match state.admin.pending_settings_changes().await {
        Ok(count) => Some(count),
        Err(error) => {
            tracing::debug!(error = %error, "the pending count read failed; the bar stays away");
            None
        }
    }
}

/// Whether the request stands on a page of the settings area: a
/// `/settings` page — the index, a section, the history — a `/plugins` page,
/// the list and its `/plugins/<name>/review` sub-page alike, a client's page `/clients/c/{name}` and the add page
/// `/clients/new`, or one of the area's own pages. The question pages
/// (every page of [`confirm`](crate::pages::confirm): `/settings/apply`,
/// `/trust/trust`, `/clients/trust`, `/clients/revoke`), the wait page
/// (`/settings/restarting`) and `/trust` — the old address, a redirect to
/// `/ai` — carry no bar, so they are not read.
fn settings_area(path: &str) -> bool {
    if matches!(path, "/settings/apply" | "/settings/restarting") {
        return false;
    }
    path == "/settings"
        || path.starts_with("/settings/")
        || path.starts_with("/plugins/")
        || path.starts_with("/clients/c/")
        || matches!(
            path,
            "/clients"
                | "/clients/new"
                | "/collector"
                | "/secrets"
                | "/plugins"
                | "/ai"
                | "/tasks"
                | "/usage"
        )
}

/// Whether the request's `Accept` header carries the literal `text/html`: a
/// `*/*` alone does not count, and an unreadable value counts as nothing.
fn accepts_html(headers: &HeaderMap) -> bool {
    headers.get_all(ACCEPT).iter().any(|value| {
        value
            .to_str()
            .is_ok_and(|value| value.contains("text/html"))
    })
}

/// Where an unauthenticated request goes: `303` to `/login`, keeping the target
/// in `next` for GET and HEAD (percent-encoded path and query); `/login?ended=1`
/// for `ended` — the session died — on a request that is not GET or HEAD: the login page says what was not saved, for exactly that query;
/// and plain `/login` for the rest. The method is read here, once. Both carry
/// `Cache-Control: no-store`.
pub fn redirect_to_login(request: &Request, ended: bool) -> Response {
    let location = if matches!(*request.method(), Method::GET | Method::HEAD) {
        let uri = request.uri();
        let target = match uri.query() {
            Some(query) => format!("{}?{}", uri.path(), query),
            None => uri.path().to_string(),
        };
        let next: String = byte_serialize(target.as_bytes()).collect();
        format!("/login?next={next}")
    } else if ended {
        "/login?ended=1".to_string()
    } else {
        "/login".to_string()
    };
    let mut response = StatusCode::SEE_OTHER.into_response();
    let headers = response.headers_mut();
    headers.insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    if let Ok(value) = HeaderValue::from_str(&location) {
        headers.insert(LOCATION, value);
    }
    response
}
