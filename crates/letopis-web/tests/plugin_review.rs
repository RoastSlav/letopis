//! The review page tests: `GET
//! /plugins/{name}/review` over the canned [`FakeAdmin`] preview — every
//! declared field in the user's order, "The program" open when the program
//! changed or the page cannot know and closed otherwise, the whole command one
//! argument per item with the job intervals, empty lists as "none", the
//! unchanged approve form, the escaping of every manifest string, the port's
//! refusal text as a 404, a malformed name as a 404 and the fixed title.

// Test code fails loudly on broken preconditions (same reason as the api tests' allow).
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "test code fails loudly on broken preconditions; R6's ban is for library code"
)]

mod support;

use axum::http::Method;
use letopis_core::admin::{
    AdminReply, PluginApprovalState, PluginJobView, PluginPreview, PluginView,
};
use support::{App, app, body_text, cookie_form, login, send};

/// One plugin view, for the approval the review page reads by name.
fn review_plugin(name: &str) -> PluginView {
    PluginView {
        name: name.to_string(),
        version: Some("0.1.0".to_string()),
        enabled: true,
        approval: PluginApprovalState::Approved,
        secrets: Vec::new(),
        network: Vec::new(),
        jobs: Vec::new(),
        problem: None,
    }
}

/// A full preview: every field filled, the digest 64 hex characters. The
/// command carries two arguments, one with a space.
fn preview() -> PluginPreview {
    PluginPreview {
        name: "alpha".to_string(),
        version: "0.1.0".to_string(),
        description: "Syncs the vault".to_string(),
        program: "/plugins/alpha/bin".to_string(),
        command: vec![
            "/plugins/alpha/bin".to_string(),
            "--flag with space".to_string(),
        ],
        sensitive: true,
        secrets: vec!["echo_token".to_string()],
        network: vec!["api.example.com".to_string()],
        jobs: vec![PluginJobView {
            name: "sync".to_string(),
            every_minutes: 15,
            last: None,
        }],
        tools: vec!["lookup".to_string()],
        commands: vec!["vault-sync".to_string()],
        digest: "ab".repeat(32),
    }
}

/// The review page for one preview, as the logged-in owner sees it.
async fn review_page(app: &App) -> String {
    let (token, _csrf) = login(app).await;
    body_text(
        send(
            &app.router,
            cookie_form(&token, Method::GET, "/plugins/alpha/review", ""),
        )
        .await,
    )
    .await
}

/// 1. the review shows every declared thing — name, version,
///    description, the sensitive flag, the secrets, the network, the jobs with
///    their intervals, the tools, the commands, and, in "The program", the
///    path, the command and the digest. Nothing is cut.
#[tokio::test]
async fn the_review_shows_every_declared_thing() {
    let app = app().await;
    app.admin.set_preview(Ok(AdminReply::Done(preview())));
    let page = review_page(&app).await;
    for needle in [
        "alpha",
        "0.1.0",
        "Syncs the vault",
        "<dt>Sensitive items</dt>",
        "<dd>Yes</dd>",
        "echo_token",
        "api.example.com",
        "sync every 15 minutes",
        "lookup",
        "vault-sync",
        "/plugins/alpha/bin",
        "--flag with space",
        &"ab".repeat(32),
    ] {
        assert!(page.contains(needle), "{needle}: {page}");
    }
    // The order the user reads them in: what it does, then what it may see,
    // then whom it talks to, the secrets, what it runs, tools, commands.
    let marks = [
        "Syncs the vault",
        "<dt>Sensitive items</dt>",
        "<dt>Talks to</dt>",
        "<dt>Secrets</dt>",
        "<dt>Runs by itself</dt>",
        "<dt>Tools</dt>",
        "<dt>Commands</dt>",
    ];
    let mut at = 0;
    for mark in marks {
        let found = page[at..]
            .find(mark)
            .unwrap_or_else(|| panic!("{mark} after {at}: {page}"));
        at += found + mark.len();
    }
    assert_eq!(app.admin.preview_call_log(), vec!["alpha".to_string()]);
}

/// 1b. the review page carries no code field, and the code may
///     stand fresh — the intro says approving *may* ask for a fresh
///     authenticator code, never that one is needed.
#[tokio::test]
async fn the_intro_says_approving_may_ask_for_a_fresh_code() {
    let app = app().await;
    app.admin.set_preview(Ok(AdminReply::Done(preview())));
    let page = review_page(&app).await;
    assert!(
        page.contains("Approving may ask for a fresh authenticator code."),
        "{page}"
    );
    assert!(
        !page.contains("A fresh authenticator code is needed."),
        "{page}"
    );
}

/// 1a. "The program" stands open when the program changed and closed otherwise: a second plugin stands before the reviewed one
///     in the list and the reviewed one changed — open; not approved — closed;
///     a failing read — open, the page does not know, so it shows more, not
///     less.
#[tokio::test]
async fn the_program_details_stand_open_when_the_program_changed() {
    let app = app().await;
    app.admin.set_preview(Ok(AdminReply::Done(preview())));
    app.admin.set_plugins(Ok(vec![
        review_plugin("zeta"),
        PluginView {
            approval: PluginApprovalState::Changed,
            ..review_plugin("alpha")
        },
    ]));
    app.clock.advance(jiff::SignedDuration::from_secs(301));
    let page = review_page(&app).await;
    assert!(page.contains("<summary>The program</summary>"), "{page}");
    assert!(
        page.contains("<details class=\"review-program\" open>"),
        "the changed one stands open: {page}"
    );
    app.admin.set_plugins(Ok(vec![PluginView {
        approval: PluginApprovalState::NotApproved,
        ..review_plugin("alpha")
    }]));
    app.clock.advance(jiff::SignedDuration::from_secs(301));
    let page = review_page(&app).await;
    assert!(
        page.contains("<details class=\"review-program\">"),
        "the not-approved one stands closed: {page}"
    );
    assert!(!page.contains("review-program\" open>"), "{page}");
    app.admin.set_fail(&["plugins"]);
    app.clock.advance(jiff::SignedDuration::from_secs(301));
    let page = review_page(&app).await;
    assert!(
        page.contains("<details class=\"review-program\" open>"),
        "a failing read stands open: {page}"
    );
}

/// 1b. The command lists every argument on its own item, never joined: the
///    argument with a space stays one item, so a space inside it cannot
///    mislead.
#[tokio::test]
async fn the_command_lists_each_argument_on_its_own_item() {
    let app = app().await;
    app.admin.set_preview(Ok(AdminReply::Done(preview())));
    let page = review_page(&app).await;
    assert!(
        page.contains("<div class=\"pre-wrap\">/plugins/alpha/bin</div>"),
        "{page}"
    );
    assert!(
        page.contains("<div class=\"pre-wrap\">--flag with space</div>"),
        "{page}"
    );
    assert!(
        !page.contains("<div class=\"pre-wrap\">/plugins/alpha/bin --flag with space</div>"),
        "the arguments are never joined: {page}"
    );
    assert!(
        !page.contains("<ul"),
        "no bullets among the plain lines: {page}"
    );
}

/// 1c. The command's spaces survive and an empty argument shows `(empty)`:
///    the plain lines carry the
///    preformatted class, so the browser keeps the runs of spaces, and the
///    stylesheet says so.
#[tokio::test]
async fn the_command_keeps_spaces_and_shows_an_empty_argument() {
    let app = app().await;
    let mut preview = preview();
    preview.command = vec![
        "/plugins/alpha/bin".to_string(),
        "--flag   with  spaces".to_string(),
        String::new(),
    ];
    app.admin.set_preview(Ok(AdminReply::Done(preview)));
    let (token, _csrf) = login(&app).await;
    let page = body_text(
        send(
            &app.router,
            cookie_form(&token, Method::GET, "/plugins/alpha/review", ""),
        )
        .await,
    )
    .await;
    assert!(
        page.contains("<div class=\"pre-wrap\">--flag   with  spaces</div>"),
        "{page}"
    );
    assert!(
        page.contains("<div class=\"pre-wrap\">(empty)</div>"),
        "{page}"
    );
    assert!(
        !page.contains("<ul"),
        "no bullets among the plain lines: {page}"
    );
    let css = body_text(
        send(
            &app.router,
            cookie_form(&token, Method::GET, "/static/app.css", ""),
        )
        .await,
    )
    .await;
    assert!(css.contains(".pre-wrap"), "{css}");
    assert!(css.contains("white-space: pre-wrap"), "{css}");
}

/// 2. Every empty list reads "none": command, secrets, network, jobs, tools
///    and commands each show their word.
#[tokio::test]
async fn empty_lists_read_none() {
    let app = app().await;
    let mut preview = preview();
    preview.command = Vec::new();
    preview.secrets = Vec::new();
    preview.network = Vec::new();
    preview.jobs = Vec::new();
    preview.tools = Vec::new();
    preview.commands = Vec::new();
    app.admin.set_preview(Ok(AdminReply::Done(preview)));
    let page = review_page(&app).await;
    assert_eq!(page.matches("<dd>none</dd>").count(), 6, "{page}");
}

/// 3. the approve form is unchanged — the previewed digest and
///    name hidden, the CSRF token, the confirm checkbox and the single primary
///    button, posting to `/plugins/approve`.
#[tokio::test]
async fn the_approve_form_is_unchanged() {
    let app = app().await;
    app.admin.set_preview(Ok(AdminReply::Done(preview())));
    let page = review_page(&app).await;
    assert!(page.contains("action=\"/plugins/approve\""), "{page}");
    assert!(page.contains("name=\"name\" value=\"alpha\""), "{page}");
    assert!(
        page.contains(&format!("name=\"digest\" value=\"{}\"", "ab".repeat(32))),
        "{page}"
    );
    assert!(page.contains("name=\"confirm\" value=\"yes\""), "{page}");
    assert!(
        page.contains("I have read what this plugin declares and approve this exact program"),
        "{page}"
    );
    assert!(
        page.contains(">Approve this exact program</button>"),
        "{page}"
    );
}

/// 4. Every manifest string is escaped: the raw `<script>` and the attribute
///    break-out never appear — only their escaped text.
#[tokio::test]
async fn every_manifest_string_is_escaped() {
    let app = app().await;
    let hostile = PluginPreview {
        name: "<script>alert(1)</script>".to_string(),
        version: "\"><img onerror=x>".to_string(),
        description: "<script>alert(2)</script>".to_string(),
        program: "/plugins/<script>alert(3)</script>".to_string(),
        command: vec!["<script>alert(7)</script>".to_string()],
        sensitive: false,
        secrets: vec!["\"><img onerror=x>".to_string()],
        network: vec!["evil.test\"><img onerror=x>".to_string()],
        jobs: vec![PluginJobView {
            name: "<script>alert(4)</script>".to_string(),
            every_minutes: 15,
            last: None,
        }],
        tools: vec!["\"><img onerror=x>".to_string()],
        commands: vec!["<script>alert(5)</script>".to_string()],
        digest: "<script>alert(6)</script>".to_string(),
    };
    app.admin.set_preview(Ok(AdminReply::Done(hostile)));
    let (token, _csrf) = login(&app).await;
    let page = body_text(
        send(
            &app.router,
            cookie_form(&token, Method::GET, "/plugins/alpha/review", ""),
        )
        .await,
    )
    .await;
    assert!(!page.contains("<script>"), "{page}");
    assert!(!page.contains("<img"), "{page}");
    assert!(
        page.contains("&lt;script&gt;alert(1)&lt;/script&gt;"),
        "{page}"
    );
    assert!(page.contains("&quot;&gt;&lt;img onerror=x&gt;"), "{page}");
}

/// 5. An unknown plugin is a 404 with the port's text escaped — never a bare
///    "Bad request", never the raw markup.
#[tokio::test]
async fn an_unknown_plugin_is_404_with_the_ports_text_escaped() {
    let app = app().await;
    app.admin.set_preview(Ok(AdminReply::Refused(
        "plugin: `alpha`: cannot read plugin.toml: <script>x</script>".to_string(),
    )));
    let (token, _csrf) = login(&app).await;
    let response = send(
        &app.router,
        cookie_form(&token, Method::GET, "/plugins/alpha/review", ""),
    )
    .await;
    assert_eq!(response.status(), axum::http::StatusCode::NOT_FOUND);
    let page = body_text(response).await;
    assert!(!page.contains("<script>"), "{page}");
    assert!(
        page.contains("cannot read plugin.toml: &lt;script&gt;x&lt;/script&gt;"),
        "{page}"
    );
}

/// 6. A malformed name is a 404 and the port is never called.
#[tokio::test]
async fn a_malformed_name_is_404() {
    let app = app().await;
    let (token, _csrf) = login(&app).await;
    for name in ["Bad Name", "ALPHA", "x".repeat(41).as_str(), "-bad/.."] {
        let encoded: String = name
            .bytes()
            .map(|b| {
                if b.is_ascii_alphanumeric() || b == b'-' {
                    (b as char).to_string()
                } else {
                    format!("%{b:02X}")
                }
            })
            .collect();
        let response = send(
            &app.router,
            cookie_form(
                &token,
                Method::GET,
                &format!("/plugins/{encoded}/review"),
                "",
            ),
        )
        .await;
        assert_eq!(
            response.status(),
            axum::http::StatusCode::NOT_FOUND,
            "{name}"
        );
    }
    assert!(app.admin.preview_call_log().is_empty(), "no preview call");
}

/// 7. The title is the fixed "Review plugin", never the manifest's name.
#[tokio::test]
async fn the_title_is_fixed() {
    let app = app().await;
    app.admin.set_preview(Ok(AdminReply::Done(preview())));
    let page = review_page(&app).await;
    assert!(
        page.contains("<title>Review plugin · Letopis</title>"),
        "{page}"
    );
}
