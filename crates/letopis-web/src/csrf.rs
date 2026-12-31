//! The origin guard and the request limits: every state-changing
//! request must come from our own origin — the `Origin` authority must equal
//! the `Host` header, byte for byte — and no body over [`MAX_BODY`] bytes is
//! ever read. SameSite=Strict is the second defence, not the first.

use axum::extract::Request;
use axum::http::HeaderMap;
use axum::http::header::{HOST, ORIGIN};
use axum::http::{Method, StatusCode};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};

use crate::errors;
use crate::session_mw::Current;

/// The global body limit: 16 KiB. A route whose form can exceed it sets its own
/// route-level `DefaultBodyLimit::max(..)` (the innermost wins).
pub const MAX_BODY: usize = 16 * 1024;

/// The middleware over everything: for every method except GET, HEAD and
/// OPTIONS, the `Origin` authority must equal the `Host` header. Missing,
/// duplicated, `null` or mismatched headers are `403` — the anonymous shell with
/// "Forbidden" ([`forbidden`]), since no session is known here — and nothing of
/// the request is logged.
pub async fn origin_guard(request: Request, next: Next) -> Response {
    if !matches!(
        *request.method(),
        Method::GET | Method::HEAD | Method::OPTIONS
    ) && !origin_matches_host(request.headers())
    {
        tracing::debug!("web: origin refused");
        return forbidden();
    }
    next.run(request).await
}

/// Whether the single `Origin` header's authority (the part after `://`, port
/// included) equals the single `Host` header, lowercased. More than one
/// `Origin` or `Host` header, a missing one, `Origin: null` and any mismatch
/// are all `false`.
fn origin_matches_host(headers: &HeaderMap) -> bool {
    let (Some(origin), Some(host)) = (single(headers, ORIGIN), single(headers, HOST)) else {
        return false;
    };
    let Some(authority) = origin.split_once("://").map(|(_, rest)| rest) else {
        return false;
    };
    authority.eq_ignore_ascii_case(host)
}

/// The one value of `name`, or `None` when it is missing or appears more than
/// once (a duplicated header is refused, not picked between). Shared with
/// [`crate::errors`] for the `Referer` and `Host`.
pub(crate) fn single(headers: &HeaderMap, name: axum::http::HeaderName) -> Option<&str> {
    let mut values = headers.get_all(name).iter();
    let first = values.next()?;
    if values.next().is_some() {
        return None;
    }
    first.to_str().ok()
}

/// The CSRF check for a state-changing form behind the middleware: the
/// submitted token must equal the session's, compared in constant time
/// ([`crate::auth::token::ct_eq`]). Missing or different: `403` with the stale
/// form's reason ([`stale_form`]) and nothing else happens.
pub fn check(current: &Current, submitted: &str) -> Result<(), Response> {
    if crate::auth::token::ct_eq(&current.view.csrf_token, submitted) {
        Ok(())
    } else {
        Err(stale_form())
    }
}

/// The 403 for a form whose token is missing or different: plain text, so the
/// error layer renders it with the session's menu —
/// the user is logged in, the form is not. Nothing of the request is logged or
/// shown, and the posted value never reaches the page.
fn stale_form() -> Response {
    (
        StatusCode::FORBIDDEN,
        "This form is out of date. Go back, reload the page and try again.",
    )
        .into_response()
}

/// The 403 for a request the origin guard refuses: the anonymous shell with the
/// guard's own reason text — the guard runs before any session is known. Nothing
/// of the request is logged or shown.
fn forbidden() -> Response {
    errors::anonymous(StatusCode::FORBIDDEN, Some("Forbidden"), None)
}
