//! The log-capture tests — the secret-literal one and the odd-key one
//! (.1). They live apart from the page tests on purpose: the log
//! capture needs the handler's call sites to register under a guard's interest (a
//! callsite's cached interest is process-wide, and a test running without a guard
//! can cache it disabled for good); every test here installs its own DEBUG guard.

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

use axum::body::Body;
use axum::extract::Request;
use axum::http::header::{COOKIE, LOCATION, SET_COOKIE};
use axum::http::{Method, StatusCode};
use axum::response::Response;
use letopis_core::admin::{
    AdminReply, BootstrapKind, KeyLayer, KeyView, SectionSource, SectionView, ValueKind, ValueType,
};
use support::{app, body_text, cookie_form, form_body, login, send};

/// A buffer a tracing subscriber writes into: collects every line the capture
/// sees (the same shape as the auth sessions' log test).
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

/// A hidden secret key in a section, the only entry the page offers.
fn hidden_section() -> Vec<SectionView> {
    vec![SectionView {
        name: "tokens".to_string(),
        source: SectionSource::File,
        bootstrap: BootstrapKind::No,
        keys: vec![KeyView {
            path: "tokens.backup".to_string(),
            value: "<literal hidden>".to_string(),
            kind: ValueKind::Hidden,
            layer: KeyLayer::File,
            ty: ValueType::Text,
            items: Vec::new(),
        }],
    }]
}

/// A literal typed in a secret field is refused and never echoed: the POST's
/// body, the following GET's body and the log all lack it; the refusal names the
/// path only, and the log carries the path and the outcome kind only.
#[test]
fn a_literal_in_a_secret_field_is_refused_and_never_echoed() {
    let buffer = LogBuffer::default();
    let writer = buffer.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_writer(move || writer.clone())
        .with_max_level(tracing::Level::DEBUG)
        .finish();
    tracing::subscriber::with_default(subscriber, || {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .build()
            .expect("the runtime builds");
        runtime.block_on(async {
            let app = app().await;
            app.admin.set_sections(Ok(hidden_section()));
            app.admin.canned_set_reply(AdminReply::Refused(
                "tokens.backup is a secret field and takes a reference, not a value; set the secret on the server with letopis secret set <name>, then enter secret:<name>".into(),
            ));
            let (token, csrf) = login(&app).await;
            let post = send(
                &app.router,
                cookie_form(
                    &token,
                    Method::POST,
                    "/settings/set",
                    &form_body(&[
                        ("csrf", &csrf),
                        ("path", "tokens.backup"),
                        ("kind", "string"),
                        ("value", "SK-LIVE-SECRET-42"),
                    ]),
                ),
            )
            .await;
            assert_eq!(post.status(), StatusCode::SEE_OTHER);
            let location = post
                .headers()
                .get(LOCATION)
                .and_then(|value| value.to_str().ok())
                .unwrap_or_default()
                .to_string();
            let flash = post
                .headers()
                .get_all(SET_COOKIE)
                .iter()
                .find_map(|value| {
                    let value = value.to_str().ok()?;
                    let rest = value.strip_prefix("__Host-letopis_flash=")?;
                    Some(rest.split(';').next()?.to_string())
                })
                .unwrap_or_default();
            let post_body = body_text(post).await;
            assert!(!post_body.contains("SK-LIVE-SECRET-42"), "{post_body}");
            let get = send(
                &app.router,
                Request::builder()
                    .method(Method::GET)
                    .uri(&location)
                    .header(
                        COOKIE,
                        format!("__Host-letopis_session={token}; __Host-letopis_flash={flash}"),
                    )
                    .body(Body::empty())
                    .unwrap(),
            )
            .await;
            let get_body = body_text(get).await;
            assert!(!get_body.contains("SK-LIVE-SECRET-42"), "{get_body}");
            assert!(
                get_body.contains("tokens.backup is a secret field"),
                "{get_body}"
            );
        });
    });
    let logs = buffer.lines();
    assert!(
        !logs.iter().any(|line| line.contains("SK-LIVE-SECRET-42")),
        "the literal reached the log: {logs:?}"
    );
    assert!(
        logs.iter().any(|line| line.contains("tokens.backup")),
        "the path is logged: {logs:?}"
    );
}

/// A post with an odd key logs its outcome lines with the path
/// replaced by `<other key>` — the lines are there, the user's key is not (the
/// shape of the engine's `word_fix_logs_carry_no_owner_words`).
#[test]
fn an_odd_key_never_reaches_the_log() {
    let buffer = LogBuffer::default();
    let writer = buffer.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_writer(move || writer.clone())
        .with_max_level(tracing::Level::DEBUG)
        .finish();
    tracing::subscriber::with_default(subscriber, || {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .build()
            .expect("the runtime builds");
        runtime.block_on(async {
            let app = app().await;
            let (token, csrf) = login(&app).await;
            let post = send(
                &app.router,
                cookie_form(
                    &token,
                    Method::POST,
                    "/settings/set",
                    &form_body(&[
                        ("csrf", &csrf),
                        ("path", "general.my key"),
                        ("kind", "string"),
                        ("value", "v"),
                    ]),
                ),
            )
            .await;
            assert_eq!(post.status(), StatusCode::SEE_OTHER);
        });
    });
    let logs = buffer.lines();
    assert!(
        logs.iter().any(|line| line.contains("<other key>")),
        "the outcome line is logged: {logs:?}"
    );
    assert!(
        !logs.iter().any(|line| line.contains("my key")),
        "the owner's key reached the log: {logs:?}"
    );
}

/// Every header value of a response as one string, for the leak check.
fn headers_text(response: &Response) -> String {
    response
        .headers()
        .iter()
        .map(|(_, value)| value.to_str().unwrap_or_default().to_string())
        .collect::<Vec<_>>()
        .join("\n")
}

/// A plain section with no keys — the add path's target.
fn plain_section(name: &str) -> SectionView {
    SectionView {
        name: name.to_string(),
        source: SectionSource::Db,
        bootstrap: BootstrapKind::No,
        keys: Vec::new(),
    }
}

/// A `POST /settings/set` on the add-key path (`kind=new`), with the session
/// cookie and the CSRF token.
fn post_add(token: &str, csrf: &str, section: &str, key: &str, value: &str) -> Request {
    cookie_form(
        token,
        Method::POST,
        "/settings/set",
        &form_body(&[
            ("csrf", csrf),
            ("kind", "new"),
            ("section", section),
            ("key", key),
            ("value", value),
        ]),
    )
}

/// Run `run` under a log capture and return every line it saw
/// (the three add-path refusal tests share this).
fn with_log_capture<F, Fut>(run: F) -> Vec<String>
where
    F: FnOnce() -> Fut,
    Fut: std::future::Future<Output = ()>,
{
    let buffer = LogBuffer::default();
    let writer = buffer.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_writer(move || writer.clone())
        .with_max_level(tracing::Level::DEBUG)
        .finish();
    tracing::subscriber::with_default(subscriber, || {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .build()
            .expect("the runtime builds");
        runtime.block_on(run());
    });
    buffer.lines()
}

/// a refusal on the add path leaks nothing — the typed
/// value that looks like a secret stands in no log line, no body, no header
/// and no cookie, once with a refusal from the port and once with a bad key.
#[test]
fn the_add_path_refusals_leak_nothing() {
    const SECRET: &str = "sk-live-typed-42";
    let logs = with_log_capture(|| async {
        let app = app().await;
        app.admin.set_sections(Ok(vec![plain_section("general")]));
        app.admin.canned_set_reply(AdminReply::Refused(
            "general.extra is refused; the field takes a reference, not a literal".into(),
        ));
        let (token, csrf) = login(&app).await;
        // A refusal from the port: 400, the port's words at the field.
        let response = send(
            &app.router,
            post_add(&token, &csrf, "general", "extra", SECRET),
        )
        .await;
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        let headers = headers_text(&response);
        let body = body_text(response).await;
        assert!(!body.contains(SECRET), "{body}");
        assert!(!headers.contains(SECRET), "{headers}");
        assert!(body.contains("general.extra is refused"), "{body}");
        // A bad key: 400, the fixed sentence at the field, no port call.
        let response = send(
            &app.router,
            post_add(&token, &csrf, "general", "x y", SECRET),
        )
        .await;
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        let headers = headers_text(&response);
        let body = body_text(response).await;
        assert!(!body.contains(SECRET), "{body}");
        assert!(!headers.contains(SECRET), "{headers}");
        assert_eq!(
            app.admin.set_call_log().len(),
            1,
            "only the port refusal called"
        );
    });
    assert!(
        !logs.iter().any(|line| line.contains(SECRET)),
        "the literal reached the log: {logs:?}"
    );
    // The capture is not broken: both refusals' outcome lines are there, as the older tests pin.
    assert!(
        logs.iter()
            .filter(|line| line.contains("web: settings add") && line.contains("refused"))
            .count()
            >= 2,
        "the add path's refusal lines were captured: {logs:?}"
    );
}

/// the add path's store failure says its own sentence —
/// "Could not reach the settings store." at the field, 400 — and the typed
/// value stands in no body, header, cookie or log line.
#[test]
fn the_add_path_store_failure_says_its_own_sentence() {
    const SECRET: &str = "sk-live-typed-42";
    let logs = with_log_capture(|| async {
        let app = app().await;
        app.admin.set_sections(Ok(vec![plain_section("general")]));
        app.admin.set_fail(&["set_setting"]);
        let (token, csrf) = login(&app).await;
        let response = send(
            &app.router,
            post_add(&token, &csrf, "general", "extra", SECRET),
        )
        .await;
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        let headers = headers_text(&response);
        let body = body_text(response).await;
        assert!(
            body.contains("Could not reach the settings store."),
            "{body}"
        );
        assert!(!body.contains(SECRET), "{body}");
        assert!(!headers.contains(SECRET), "{headers}");
    });
    assert!(
        !logs.iter().any(|line| line.contains(SECRET)),
        "the literal reached the log: {logs:?}"
    );
    // The capture is not broken: the failure line is there.
    assert!(
        logs.iter()
            .any(|line| line.contains("web: settings add failed")),
        "the add path's failure line was captured: {logs:?}"
    );
}

/// the refused plugin path on the add form says its own
/// sentence — "Enable and disable plugins on the Plugins page." at the field,
/// 400, no port call — and the typed value stands nowhere.
#[test]
fn the_add_path_plugin_refusal_says_its_own_sentence() {
    const SECRET: &str = "sk-live-typed-42";
    let logs = with_log_capture(|| async {
        let app = app().await;
        app.admin.set_sections(Ok(vec![plain_section("plugins")]));
        let (token, csrf) = login(&app).await;
        let response = send(
            &app.router,
            post_add(&token, &csrf, "plugins", "x.enabled", SECRET),
        )
        .await;
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        let headers = headers_text(&response);
        let body = body_text(response).await;
        assert!(
            body.contains("Enable and disable plugins on the Plugins page."),
            "{body}"
        );
        assert!(!body.contains(SECRET), "{body}");
        assert!(!headers.contains(SECRET), "{headers}");
        assert_eq!(app.admin.set_call_log().len(), 0, "no port call");
    });
    assert!(
        !logs.iter().any(|line| line.contains(SECRET)),
        "the literal reached the log: {logs:?}"
    );
    // The capture is not broken: the refusal's outcome line is there.
    assert!(
        logs.iter()
            .any(|line| line.contains("web: settings add") && line.contains("refused")),
        "the add path's refusal line was captured: {logs:?}"
    );
}
