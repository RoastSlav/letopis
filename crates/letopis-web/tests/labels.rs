//! The labels tests: the rendered pages hold no raw kind name —
//! the job kinds, the role names and the run kinds read as plain words. The
//! hrefs and the option values keep the raw names by design, so the test reads
//! only the visible text.

// Test code fails loudly on broken preconditions (same reason as the api tests' allow).
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "test code fails loudly on broken preconditions; R6's ban is for library code"
)]

mod support;

use axum::http::Method;
use jiff::Timestamp;
use letopis_core::admin::{PluginApprovalState, PluginJobView, PluginView, ValueType};
use letopis_core::change::{ChangeOp, ChangeSet, RunKind};
use letopis_core::item::{ItemKind, Sensitivity};
use letopis_core::job::{JobKind, NewJob};
use letopis_core::model::{Cost, ModelCall, Role, Usage};
use letopis_core::ports::{Clock, JobQueue, KnowledgeWrite, ModelCallLog};
use letopis_core::pricing::CostSource;
use letopis_testkit::fixtures;
use support::{App, app, body_text, cookie_form, key, login, section, send};

/// The page at `uri` for a session.
async fn page(app: &App, token: &str, uri: &str) -> String {
    body_text(send(&app.router, cookie_form(token, Method::GET, uri, "")).await).await
}

/// The page's text without its addresses and wire values: the hrefs and the
/// select options' values keep the raw names by design (kind
/// select), so the test reads only what the user reads. Only the options'
/// values are stripped — not every `value=`: an input's value
/// is the user's own text, not a wire name the test means to ignore.
fn visible(text: &str) -> String {
    let without_hrefs = strip_attribute(text, "href=\"");
    strip_option_values(&without_hrefs)
}

/// One select option's value cut out: from each
/// `<option value="` up to its next quote, the tag's own name kept. Other
/// `value=` attributes stand.
fn strip_option_values(text: &str) -> String {
    const MARKER: &str = "<option value=\"";
    let mut out = String::new();
    let mut rest = text;
    while let Some(start) = rest.find(MARKER) {
        out.push_str(&rest[..start + "<option".len()]);
        // The value runs from the opening quote to the next one.
        match rest[start + MARKER.len()..].find('"') {
            Some(end) => rest = &rest[start + MARKER.len() + end + 1..],
            None => break,
        }
    }
    // The tail after the last value is the user's text too.
    out.push_str(rest);
    out
}

/// One attribute's values cut out: from each `marker` up to its next quote.
fn strip_attribute(text: &str, marker: &str) -> String {
    let mut out = String::new();
    let mut rest = text;
    while let Some(start) = rest.find(marker) {
        out.push_str(&rest[..start]);
        // The value runs from the opening quote to the next one.
        match rest[start + marker.len()..].find('"') {
            Some(end) => rest = &rest[start + marker.len() + end + 1..],
            None => break,
        }
    }
    // The tail after the last value is the user's text too.
    out.push_str(rest);
    out
}

/// One job of `kind` due at `run_at`, three attempts allowed.
fn new_job(kind: JobKind, run_at: Timestamp) -> NewJob {
    NewJob {
        kind,
        payload: serde_json::json!({}),
        run_at,
        unique_key: None,
        max_attempts: 3,
    }
}

/// One plugin with one manifest job every 15 minutes.
fn plugin() -> PluginView {
    PluginView {
        name: "finance".into(),
        version: Some("1.0".into()),
        enabled: true,
        approval: PluginApprovalState::Approved,
        secrets: Vec::new(),
        network: Vec::new(),
        jobs: vec![PluginJobView {
            name: "sync".into(),
            every_minutes: 15,
            last: None,
        }],
        problem: None,
    }
}

/// One recorded model call of `role` at `at`.
fn call(at: Timestamp, role: Role) -> ModelCall {
    ModelCall {
        id: letopis_core::ids::RunId::new().0,
        role,
        provider: "litellm".to_string(),
        model: "test-model".to_string(),
        ok: true,
        error: None,
        usage: Some(Usage {
            input_tokens: Some(3),
            output_tokens: Some(2),
            cost: Cost::MicroUsd(100),
        }),
        cost_source: Some(CostSource::Litellm),
        duration_ms: 10,
        sensitivity: Sensitivity::Normal,
        at,
    }
}

/// The fixtures of the six pages: the status view with its jobs and runs, the
/// roles and reasoning sections, the plugin, one model call and two runs in the
/// store. Every fixture carries a raw name the pages must not show.
async fn fixtures(app: &App) {
    app.admin.set_status(Ok(support::view()));
    app.admin.set_sections(Ok(vec![
        section(
            "roles",
            vec![
                key("roles.quick_pass", ValueType::List, "", &["codex"]),
                key("roles.mentions", ValueType::List, "", &["codex"]),
            ],
        ),
        section(
            "reasoning",
            vec![key(
                "reasoning.quick_pass.max_output_tokens",
                ValueType::Number,
                "2048",
                &[],
            )],
        ),
    ]));
    app.admin.set_plugins(Ok(vec![plugin()]));
    app.store
        .record(&call(fixtures::ts("2026-12-08T08:00:00Z"), Role::QuickPass))
        .await
        .expect("the call records");
    for kind in [RunKind::Filing, RunKind::WordFix] {
        let mut set = ChangeSet::new(kind, None);
        set.ops = vec![ChangeOp::Create {
            draft: letopis_core::change::ItemDraft::new(ItemKind::Note, "a note"),
            reason: "fixture".into(),
        }];
        app.store
            .apply(set, fixtures::ts("2026-12-08T09:00:00Z"))
            .await
            .expect("the set applies");
    }
    let now = app.clock.now();
    app.store
        .enqueue(new_job(JobKind::process_capture(), now))
        .await
        .expect("the job enqueues");
}

/// the rendered home, log, tasks, usage, plugins and inbox pages
/// of the fixtures hold no `process_capture`, `quick_pass` or `word_fix` — the
/// job kinds, the role names and the run kinds read as plain words.
#[tokio::test]
async fn no_raw_kind_on_the_main_pages() {
    let app = app().await;
    fixtures(&app).await;
    let (token, _csrf) = login(&app).await;
    for uri in ["/", "/log", "/tasks", "/usage", "/plugins", "/inbox"] {
        let text = visible(&page(&app, &token, uri).await);
        for raw in ["process_capture", "quick_pass", "word_fix"] {
            assert!(!text.contains(raw), "{uri} holds {raw}: {text}");
        }
    }
}
