//! The Letopis web UI: server-rendered pages for the user, served by the hub on
//! its own `[web]` listener. The login is live: every page needs a session,
//! every state-changing request carries a matching Origin and a CSRF token.

pub mod assets;
pub mod auth;
pub mod chat;
pub mod cookie;
pub mod csrf;
pub mod errors;
pub mod flash;
pub mod fmt;
pub mod icons;
pub mod labels;
pub mod layout;
pub mod list;
pub mod login;
pub mod markdown;
pub mod message;
pub mod pages;
pub mod percent;
pub mod routes;
pub mod session_mw;
pub mod state;
pub mod stepup;
pub mod undo;

use std::future::Future;

use axum::Router;
use axum::extract::DefaultBodyLimit;
use axum::extract::Request;
use axum::http::header;
use axum::middleware::{self, Next};
use axum::response::Response;
use axum::routing::{get, post};
use tokio::net::TcpListener;

pub use chat::AppChat;
pub use state::WebState;

/// The web router. `public` answers without a session (the health probe, the
/// favicon, the static assets, the login); `protected` needs one — every
/// page adds its routes there only — and its fallback sends unknown paths
/// to the login page, so a missing route never reveals what exists. The origin
/// guard and the body limit wrap the merged router; the security-header layer
/// is last, so it covers the fallback and the 405s too.
pub fn router(state: WebState) -> Router {
    let public = Router::new()
        .route("/healthz", get(routes::health))
        .route("/favicon.ico", get(assets::favicon))
        .route("/static/{name}", get(assets::asset))
        .route("/login", get(login::login_page).post(login::do_login));
    let protected = Router::new()
        .route("/logout", post(login::logout))
        .route("/stepup", get(stepup::stepup_page).post(stepup::do_stepup))
        .route("/session/sensitive", post(stepup::set_sensitive))
        .merge(pages::routes())
        .merge(chat::routes::routes())
        .fallback(routes::not_found)
        // The error pages sit inside the session middleware, so they read the
        // session it put in the request and never the database.
        .layer(middleware::from_fn_with_state(
            state.clone(),
            errors::error_pages,
        ))
        .layer(middleware::from_fn_with_state(
            state.clone(),
            session_mw::require_session,
        ));
    public
        .merge(protected)
        .layer(middleware::from_fn(csrf::origin_guard))
        .layer(DefaultBodyLimit::max(csrf::MAX_BODY))
        .layer(middleware::from_fn(security_headers))
        .with_state(state)
}

/// Serves the web UI on a bound listener until `shutdown` resolves, then finishes
/// the requests in flight.
///
/// # Errors
///
/// [`std::io::Error`] when the listener's socket fails.
pub async fn serve(
    listener: TcpListener,
    state: WebState,
    shutdown: impl Future<Output = ()> + Send + 'static,
) -> std::io::Result<()> {
    axum::serve(listener, router(state))
        .with_graceful_shutdown(shutdown)
        .await
}

/// The `Referrer-Policy` header value: `same-origin`, never `no-referrer` — by
/// the Fetch standard a POST from a page with `no-referrer` carries
/// `Origin: null`, which the origin guard refuses, so every form POST from a
/// browser (login, logout) would fail with 403. Same-origin requests keep
/// their real `Origin`; nothing is sent to other sites.
const REFERRER_POLICY: &str = "same-origin";

/// The security headers on every response: CSP, frame, referrer and content-type
/// guards. `Cache-Control: no-store` is added unless the handler already set one
/// (the static route sets `no-cache`).
async fn security_headers(request: Request, next: Next) -> Response {
    let mut response = next.run(request).await;
    let headers = response.headers_mut();
    headers.insert(
        header::CONTENT_SECURITY_POLICY,
        header::HeaderValue::from_static(
            "default-src 'self'; frame-ancestors 'none'; base-uri 'none'; form-action 'self'",
        ),
    );
    headers.insert(
        header::X_FRAME_OPTIONS,
        header::HeaderValue::from_static("DENY"),
    );
    headers.insert(
        header::REFERRER_POLICY,
        header::HeaderValue::from_static(REFERRER_POLICY),
    );
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        header::HeaderValue::from_static("nosniff"),
    );
    if !headers.contains_key(header::CACHE_CONTROL) {
        headers.insert(
            header::CACHE_CONTROL,
            header::HeaderValue::from_static("no-store"),
        );
    }
    response
}
