//! The name-in-the-log test — alone in its own test binary on
//! purpose: the log capture needs the handler's call sites to register under
//! this test's guard alone (a callsite's cached interest is process-wide, and
//! a test running without a guard can cache it disabled for good), which a
//! one-test binary gives.
//!
//! A posted name can hold newlines (the shape check only bounds its length),
//! so the row actions log it with `?name` — the line carries the escaped text,
//! never a raw newline.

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

use axum::http::{Method, StatusCode};
use support::{app, cookie_form, form_body, login, send};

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
    /// The captured log as one text.
    fn text(&self) -> String {
        String::from_utf8_lossy(&self.0.lock().unwrap_or_else(|e| e.into_inner())).into_owned()
    }
}

/// A name with a newline does not put a raw newline in the log line: the
/// capture carries the escaped form and the handler's own line.
#[test]
fn a_name_with_a_newline_never_reaches_the_log_raw() {
    let buffer = LogBuffer::default();
    let writer = buffer.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_writer(move || writer.clone())
        .with_max_level(tracing::Level::TRACE)
        .finish();
    // The login runs outside the capture: the capture is only about the POST.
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
                    "/clients/scopes",
                    &form_body(&[("csrf", &csrf), ("name", "foo\nbar")]),
                ),
            )
            .await;
            assert_eq!(response.status(), StatusCode::SEE_OTHER);
        });
    });
    let text = buffer.text();
    assert!(text.contains("web: scopes"), "the capture is empty: {text}");
    assert!(
        text.contains("foo\\nbar"),
        "the name is logged escaped: {text}"
    );
    assert!(
        !text.contains("foo\nbar"),
        "the raw newline reached the log: {text}"
    );
}
