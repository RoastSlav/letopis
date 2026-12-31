//! The token-is-shown-once-and-nowhere-else test — alone in its own test binary on purpose: the log capture
//! needs the handler's call sites to register under this test's guard alone (a
//! callsite's cached interest is process-wide, and a test running without a
//! guard can cache it disabled for good), which a one-test binary gives.
//!
//! The add POST runs under a TRACE-level buffer: the buffer, the following
//! `GET /clients` and `GET /` bodies and the add response's headers all lack
//! the token; the token rides the one-time page's field value once; the
//! `<title>` is fixed and no flash cookie rides the page.

// Test code fails loudly on broken preconditions (same reason as the api tests' allow).
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "test code fails loudly on broken preconditions; R6's ban is for library code"
)]

mod support;

use std::io::Write;
use std::sync::{Arc, Mutex};

use axum::http::header::{CACHE_CONTROL, LOCATION, SET_COOKIE};
use axum::http::{Method, StatusCode};
use support::{FAKE_CLIENT_TOKEN, app, body_text, cookie_form, form_body, login, send};

/// A buffer a tracing subscriber writes into: collects every line the capture
/// sees (the same shape as the settings log test's).
#[derive(Clone, Default)]
struct LogBuffer(Arc<Mutex<Vec<u8>>>);

impl Write for LogBuffer {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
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

/// The token appears in that one response body exactly once — inside the
/// read-only field's value — and nowhere else: never in a redirect, a flash, a
/// URL, the `<title>`, a later page, a log line or a `Debug` print.
#[test]
fn the_token_is_shown_once_and_nowhere_else() {
    let buffer = LogBuffer::default();
    let writer = buffer.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_writer(move || writer.clone())
        .with_max_level(tracing::Level::TRACE)
        .finish();
    // The login runs outside the capture: the capture is only about the add
    // POST and what follows it.
    let runtime = tokio::runtime::Builder::new_current_thread()
        .build()
        .expect("the runtime builds");
    let (app, token, csrf) = runtime.block_on(async {
        let app = app().await;
        let (token, csrf) = login(&app).await;
        (app, token, csrf)
    });
    tracing::subscriber::with_default(subscriber, || {
        runtime.block_on(async {
            let response = send(
                &app.router,
                cookie_form(
                    &token,
                    Method::POST,
                    "/clients/add",
                    &form_body(&[("csrf", &csrf), ("name", "hermes"), ("scope", "read")]),
                ),
            )
            .await;
            assert_eq!(response.status(), StatusCode::OK);
            assert_eq!(response.headers()[CACHE_CONTROL], "no-store");
            // No flash cookie and no redirect rides the one-time page.
            assert!(!response.headers().contains_key(LOCATION));
            assert!(
                response
                    .headers()
                    .get_all(SET_COOKIE)
                    .iter()
                    .all(|value| value
                        .to_str()
                        .map_or(true, |value| !value.starts_with("__Host-letopis_flash="))),
                "no flash cookie on the one-time page"
            );
            let body = body_text(response).await;
            // The one place the token rides: the field's value, exactly once.
            assert_eq!(
                body.matches(FAKE_CLIENT_TOKEN).count(),
                1,
                "the token shows once, in the field's value: {body}"
            );
            assert!(
                body.contains(&format!("value=\"{FAKE_CLIENT_TOKEN}\"")),
                "{body}"
            );
            assert!(
                body.contains("<title>API clients · Letopis</title>"),
                "{body}"
            );
            // The later pages carry no token.
            let clients = body_text(
                send(
                    &app.router,
                    cookie_form(&token, Method::GET, "/clients", ""),
                )
                .await,
            )
            .await;
            assert!(!clients.contains(FAKE_CLIENT_TOKEN), "{clients}");
            let home =
                body_text(send(&app.router, cookie_form(&token, Method::GET, "/", "")).await).await;
            assert!(!home.contains(FAKE_CLIENT_TOKEN), "{home}");
        });
    });
    let logs = buffer.lines();
    // The capture must be alive: the add handler's line is in it.
    assert!(
        logs.iter().any(|line| line.contains("web: add client")),
        "the capture is empty — the add handler's line is missing: {logs:?}"
    );
    assert!(
        !logs.iter().any(|line| line.contains(FAKE_CLIENT_TOKEN)),
        "the token leaked into the log: {logs:?}"
    );
    assert!(
        !logs.iter().any(|line| line.contains(&csrf)),
        "the CSRF token leaked into the log: {logs:?}"
    );
    assert!(
        !logs.iter().any(|line| line.contains(&token)),
        "the session cookie leaked into the log: {logs:?}"
    );
}
