//! The old message classes are gone: the rendered pages of the
//! fixtures and the served stylesheet hold none of the tokens `flash`,
//! `flash-ok`, `flash-error`, `notice` or `bad` in a class attribute — tokens,
//! not substrings: `flash ok`, `hint bad` and a bare `flash` count too — and
//! `.flash`, `.notice` and `.bad` are no selectors in the stylesheet.

// Test code fails loudly on broken preconditions (same reason as the api tests' allow).
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "test code fails loudly on broken preconditions; R6's ban is for library code"
)]

mod support;

use axum::body::Body;
use axum::extract::Request;
use axum::http::Method;
use axum::http::StatusCode;
use axum::response::Response;
use jiff::Timestamp;
use letopis_core::admin::{
    BootstrapKind, KeyLayer, KeyView, PluginApprovalState, PluginView, SectionSource, SectionView,
    ValueKind, ValueType,
};
use letopis_core::change::{ChangeOp, ChangeSet, ItemDraft, ItemPatch, RunKind};
use letopis_core::ids::{ItemId, ProposalId, RunId};
use letopis_core::item::{ItemKind, Sensitivity};
use letopis_core::ports::{AdminError, Clock, ItemRead, KnowledgeWrite, ProposalRepo};
use letopis_core::proposal::{NewProposal, ProposalKind};
use letopis_testkit::fixtures;
use support::{App, app, body_text, cookie_form, form_body, login, send};

/// The class tokens that are gone: no class attribute holds one.
const FORBIDDEN: [&str; 5] = ["flash", "flash-ok", "flash-error", "notice", "bad"];

/// The page at `uri` for a session.
async fn page(app: &App, token: &str, uri: &str) -> String {
    body_text(send(&app.router, cookie_form(token, Method::GET, uri, "")).await).await
}

/// One rendered page: no class attribute holds a forbidden token.
fn assert_no_old_classes(text: &str, label: &str) {
    let mut rest = text;
    while let Some((_, tail)) = rest.split_once("class=\"") {
        let (value, after) = tail.split_once('"').unwrap_or((tail, ""));
        for token in value.split_whitespace() {
            assert!(
                !FORBIDDEN.contains(&token),
                "{label}: the class token {token} is gone: {text}"
            );
        }
        rest = after;
    }
}

/// The sheet without its comments: a comment may hold the words, only the
/// selectors count.
fn without_comments(sheet: &str) -> String {
    let mut out = String::with_capacity(sheet.len());
    let mut rest = sheet;
    loop {
        let Some(start) = rest.find("/*") else {
            out.push_str(rest);
            break;
        };
        out.push_str(&rest[..start]);
        match rest[start..].find("*/") {
            Some(end) => rest = &rest[start + end + 2..],
            None => break,
        }
    }
    out
}

/// The served stylesheet: no `.flash`, `.notice` or `.bad` selector. The token
/// boundary: `.badges` is a different selector, not `.bad` in disguise.
async fn assert_no_old_selectors() {
    let css = body_text(get("/static/app.css").await).await;
    let sheet = without_comments(&css);
    for name in ["flash", "notice", "bad"] {
        let needle = format!(".{name}");
        let mut rest = sheet.as_str();
        while let Some(at) = rest.find(&needle) {
            let after = &rest[at + needle.len()..];
            let boundary = match after.chars().next() {
                None => true,
                Some(c) => !(c.is_ascii_alphanumeric() || c == '-' || c == '_'),
            };
            assert!(!boundary, "the stylesheet still selects .{name}: {css}");
            rest = after;
        }
    }
}

/// A GET of `uri` without a session (the static assets).
async fn get(uri: &str) -> Response {
    send(
        &letopis_web::router(support::state()),
        Request::builder()
            .method(Method::GET)
            .uri(uri)
            .body(Body::empty())
            .unwrap(),
    )
    .await
}

/// File one item from `draft` at `at`; its id.
async fn filed(app: &App, draft: ItemDraft, at: Timestamp) -> ItemId {
    let mut set = ChangeSet::new(RunKind::Filing, None);
    set.ops = vec![ChangeOp::Create {
        draft,
        reason: "test".into(),
    }];
    app.store
        .apply(set, at)
        .await
        .expect("the set applies")
        .created(0)
        .expect("the op created an item")
}

/// A run of `kind` at `at` with one created note; its run id.
async fn run_of_one_note(app: &App, at: Timestamp) -> RunId {
    let mut set = ChangeSet::new(RunKind::Filing, None);
    set.ops = vec![fixtures::create(ItemKind::Note, "Widget", &["home-lab"])];
    app.store.apply(set, at).await.expect("the set applies").run
}

/// The value of the hidden (or any) input named `name`.
fn hidden(page: &str, name: &str) -> Option<String> {
    let rest = page.split_once(&format!("name=\"{name}\" value=\""))?.1;
    Some(rest.split_once('"')?.0.to_string())
}

/// A `POST /items/{id}/edit` with the stored values and `overrides` on top.
async fn post_edit(
    app: &App,
    token: &str,
    csrf: &str,
    id: ItemId,
    overrides: &[(&str, &str)],
) -> Response {
    let stored = app.store.item(id).await.unwrap().unwrap();
    let mut fields: Vec<(String, String)> = vec![
        ("title".into(), stored.title.clone()),
        ("body".into(), stored.body.clone()),
        ("status".into(), stored.status.as_str().to_string()),
        ("base".into(), stored.updated_at.to_string()),
        ("do".into(), "save".into()),
    ];
    for (name, value) in overrides {
        match fields.iter_mut().find(|(key, _)| key == name) {
            Some((_, current)) => *current = value.to_string(),
            None => fields.push((name.to_string(), value.to_string())),
        }
    }
    fields.push(("csrf".into(), csrf.to_string()));
    send(
        &app.router,
        cookie_form(
            token,
            Method::POST,
            &format!("/items/{id}/edit"),
            &form_body_pairs(&fields),
        ),
    )
    .await
}

/// Move `id`'s title through the store at `at`; the item's new `updated_at`.
async fn retitled(app: &App, id: ItemId, title: &str, at: Timestamp) -> Timestamp {
    let mut set = ChangeSet::new(RunKind::User, None);
    set.ops = vec![ChangeOp::Update {
        id,
        patch: ItemPatch {
            title: Some(title.to_string()),
            ..Default::default()
        },
        reason: "test".into(),
    }];
    app.store.apply(set, at).await.unwrap();
    app.store.item(id).await.unwrap().unwrap().updated_at
}

/// One proposal over `item` with the engine's decision buttons (Accept first);
/// its id.
async fn add_proposal(app: &App, item: ItemId) -> ProposalId {
    let mut change = ChangeSet::new(RunKind::Tidy, None);
    change.ops.push(ChangeOp::Update {
        id: item,
        patch: ItemPatch {
            title: Some("Call the dentist again".into()),
            ..ItemPatch::default()
        },
        reason: "the dream found it".into(),
    });
    app.store
        .add_proposal(
            NewProposal {
                kind: ProposalKind::Link,
                summary: "Link the note to Ivan".into(),
                evidence: vec![item],
                change,
                sensitivity: Sensitivity::Normal,
                source_run: None,
            },
            app.clock.now(),
        )
        .await
        .expect("the proposal is added")
        .id
}

/// A form-encoded body from pairs.
fn form_body_pairs(fields: &[(String, String)]) -> String {
    form_body(
        &fields
            .iter()
            .map(|(name, value)| (name.as_str(), value.as_str()))
            .collect::<Vec<_>>(),
    )
}

/// A `POST /collector/save` with the complete form (every field of the page)
/// and `overrides` on top.
async fn post_complete(
    app: &App,
    token: &str,
    csrf: &str,
    client: &str,
    fingerprint: &str,
    overrides: &[(&str, &str)],
) -> Response {
    let mut fields: Vec<(String, String)> = vec![
        ("csrf".to_string(), csrf.to_string()),
        ("client".to_string(), client.to_string()),
        ("fingerprint".to_string(), fingerprint.to_string()),
    ];
    for name in [
        "firefox_enabled",
        "firefox_keep_query",
        "folders_enabled",
        "folders_follow_symlinks",
    ] {
        fields.push((name.to_string(), "local".to_string()));
    }
    for name in [
        "firefox_exclude_hosts",
        "folders_paths",
        "folders_exclude",
        "folders_text_extensions",
        "folders_max_files",
    ] {
        fields.push((format!("{name}_mode"), "local".to_string()));
        fields.push((name.to_string(), String::new()));
    }
    for (name, value) in overrides {
        match fields.iter_mut().find(|(key, _)| key == name) {
            Some((_, current)) => *current = value.to_string(),
            None => fields.push((name.to_string(), value.to_string())),
        }
    }
    let refs: Vec<(&str, &str)> = fields
        .iter()
        .map(|(name, value)| (name.as_str(), value.as_str()))
        .collect();
    send(
        &app.router,
        cookie_form(token, Method::POST, "/collector/save", &form_body(&refs)),
    )
    .await
}

/// no old message class is left. Every rendered page of the
/// fixtures — the plain pages, the intros, the refusal messages, the flash,
/// the panels — holds none of the tokens, and the served stylesheet holds none
/// of the selectors.
#[tokio::test]
async fn no_old_message_class_is_left() {
    let app = app().await;
    // The fixtures: the status view with a failed count, a plugin with a
    // problem, the collector's canned client and a bootstrap section.
    app.admin.set_status(Ok(support::view()));
    app.admin.set_plugins(Ok(vec![PluginView {
        name: "broken".to_string(),
        version: None,
        enabled: false,
        approval: PluginApprovalState::NotApproved,
        secrets: Vec::new(),
        network: Vec::new(),
        jobs: Vec::new(),
        problem: Some("skipped: cannot read plugin.toml".to_string()),
    }]));
    let (clients, mut sections) = collector_canned();
    app.admin.set_clients(Ok(clients));
    sections.push(SectionView {
        name: "web".to_string(),
        source: SectionSource::File,
        bootstrap: BootstrapKind::Partly,
        keys: Vec::new(),
    });
    app.admin.set_sections(Ok(sections.clone()));
    let (token, csrf) = login(&app).await;

    // The plain pages: the nav, the tables, the intros and the settings
    // section's intro.
    for uri in [
        "/",
        "/inbox",
        "/log",
        "/items",
        "/pages",
        "/history",
        "/settings",
        "/settings/web",
        "/ai",
        "/clients",
        "/collector",
        "/secrets",
        "/plugins",
    ] {
        let text = page(&app, &token, uri).await;
        assert_no_old_classes(&text, uri);
    }

    // The history page's bad query: 400 with the engine's sentence.
    let on = send(
        &app.router,
        cookie_form(
            &token,
            Method::POST,
            "/session/sensitive",
            &form_body(&[("csrf", &csrf), ("on", "1"), ("next", "/history")]),
        ),
    )
    .await;
    assert_eq!(on.status(), StatusCode::SEE_OTHER);
    let bad = send(
        &app.router,
        cookie_form(&token, Method::GET, "/history?q=...", ""),
    )
    .await;
    assert_eq!(bad.status(), StatusCode::BAD_REQUEST);
    assert_no_old_classes(&body_text(bad).await, "/history bad query");

    // The collector's refused save: 422 with the card's refusal.
    let collector = page(&app, &token, "/collector").await;
    let card = collector
        .split_once("id=\"client-laptop\"")
        .map_or("", |(_, rest)| rest);
    let fingerprint = hidden(&format!("{card}<x"), "fingerprint").unwrap_or_default();
    let refused = post_complete(
        &app,
        &token,
        &csrf,
        "laptop",
        &fingerprint,
        &[
            ("folders_max_files_mode", "set"),
            ("folders_max_files", "0"),
        ],
    )
    .await;
    assert_eq!(refused.status(), StatusCode::UNPROCESSABLE_ENTITY);
    assert_no_old_classes(&body_text(refused).await, "/collector refused");

    // The inbox press: the press is a 303 and the flash
    // carries the accepted proposal's status message — the landed page holds
    // none of the old tokens either.
    let item = filed(
        &app,
        ItemDraft::new(ItemKind::Note, "The note"),
        fixtures::ts("2026-12-20T10:00:00Z"),
    )
    .await;
    let proposal = add_proposal(&app, item).await;
    let pressed = send(
        &app.router,
        cookie_form(
            &token,
            Method::POST,
            "/inbox/press",
            &form_body(&[("csrf", &csrf), ("button", &format!("p:{proposal}:accept"))]),
        ),
    )
    .await;
    assert_eq!(pressed.status(), StatusCode::SEE_OTHER);
    let flash = pressed
        .headers()
        .get_all(axum::http::header::SET_COOKIE)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .find_map(|value| value.strip_prefix("__Host-letopis_flash="))
        .expect("the redirect carries the flash cookie")
        .split(';')
        .next()
        .expect("a value")
        .to_string();
    let landed = body_text(
        send(
            &app.router,
            Request::builder()
                .method(Method::GET)
                .uri("/inbox")
                .header(
                    axum::http::header::COOKIE,
                    format!("__Host-letopis_session={token}; __Host-letopis_flash={flash}"),
                )
                .body(Body::from(""))
                .expect("the request builds"),
        )
        .await,
    )
    .await;
    assert_no_old_classes(&landed, "/inbox press");

    // The refused login: 401 with the error message.
    let login_bad = send(
        &app.router,
        support::login_request("not the password", &support::code_now(&app.clock), "/"),
    )
    .await;
    assert_eq!(login_bad.status(), StatusCode::UNAUTHORIZED);
    assert_no_old_classes(&body_text(login_bad).await, "/login refused");

    // The refused step-up: 401 with the error message.
    let stepup_bad = send(
        &app.router,
        cookie_form(
            &token,
            Method::POST,
            "/stepup",
            &form_body(&[("csrf", &csrf), ("code", "000000"), ("next", "/")]),
        ),
    )
    .await;
    assert_eq!(stepup_bad.status(), StatusCode::UNAUTHORIZED);
    assert_no_old_classes(&body_text(stepup_bad).await, "/stepup refused");

    // The run page's flash line: `?done=` with a count.
    let run = run_of_one_note(&app, fixtures::ts("2026-12-20T08:00:00Z")).await;
    let done = page(&app, &token, &format!("/log/{run}?done=3")).await;
    assert!(done.contains("3 changes undone."), "{done}");
    assert_no_old_classes(&done, "/log run done");

    // The edit conflict: 409 with the error message and the stored values.
    let edit_item = filed(
        &app,
        ItemDraft::new(ItemKind::Note, "Original title"),
        fixtures::ts("2026-12-20T10:00:00Z"),
    )
    .await;
    let opened = page(&app, &token, &format!("/items/{edit_item}/edit")).await;
    let old_base = hidden(&opened, "base").expect("the base");
    retitled(
        &app,
        edit_item,
        "Changed elsewhere",
        fixtures::ts("2026-12-20T11:00:00Z"),
    )
    .await;
    let conflict = post_edit(
        &app,
        &token,
        &csrf,
        edit_item,
        &[("base", &old_base), ("title", "My submitted title")],
    )
    .await;
    assert_eq!(conflict.status(), StatusCode::CONFLICT);
    assert_no_old_classes(&body_text(conflict).await, "/items edit conflict");

    // The saved edit: straight back to the item with "Saved."
    // and the undo — the item page carries the message.
    let saved = post_edit(
        &app,
        &token,
        &csrf,
        edit_item,
        &[("title", "My submitted title")],
    )
    .await;
    assert_eq!(saved.status(), StatusCode::SEE_OTHER);
    let location = saved.headers()[axum::http::header::LOCATION]
        .to_str()
        .unwrap()
        .to_string();
    assert_eq!(location, format!("/items/{edit_item}"));
    let flash = saved
        .headers()
        .get_all(axum::http::header::SET_COOKIE)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .find_map(|value| value.strip_prefix("__Host-letopis_flash="))
        .expect("the redirect carries the flash cookie")
        .split(';')
        .next()
        .expect("a value")
        .to_string();
    let landed = body_text(
        send(
            &app.router,
            Request::builder()
                .method(Method::GET)
                .uri(&location)
                .header(
                    axum::http::header::COOKIE,
                    format!("__Host-letopis_session={token}; __Host-letopis_flash={flash}"),
                )
                .body(Body::from(""))
                .expect("the request builds"),
        )
        .await,
    )
    .await;
    assert!(landed.contains("Saved."), "{landed}");
    assert_no_old_classes(&landed, "/items edit saved");

    // The failing reads: the budget, the providers and the sections' lines.
    app.admin
        .set_monthly_budget(Err(AdminError("boom".to_string())));
    app.admin.set_fail(&["providers", "sections"]);
    let usage = page(&app, &token, "/usage").await;
    assert!(usage.contains("Could not read the budget."), "{usage}");
    assert_no_old_classes(&usage, "/usage");
    let ai = page(&app, &token, "/ai").await;
    assert!(ai.contains("Could not read this:"), "{ai}");
    assert_no_old_classes(&ai, "/ai");
    let tasks = page(&app, &token, "/tasks").await;
    assert!(tasks.contains("Could not read this:"), "{tasks}");
    assert_no_old_classes(&tasks, "/tasks");

    // The stylesheet holds none of the old selectors.
    assert_no_old_selectors().await;
}

/// The collector's canned client and section: `laptop` a live collector with
/// a stored section.
fn collector_canned() -> (Vec<letopis_core::admin::ClientView>, Vec<SectionView>) {
    let clients = vec![letopis_core::admin::ClientView {
        name: "laptop".to_string(),
        trusted: false,
        scopes: [
            letopis_core::api_client::Scope::Read,
            letopis_core::api_client::Scope::Collect,
        ]
        .iter()
        .cloned()
        .collect(),
        created_at: Timestamp::UNIX_EPOCH,
        revoked_at: None,
        last_call: None,
    }];
    let sections = vec![SectionView {
        name: "collector".to_string(),
        source: SectionSource::Db,
        bootstrap: BootstrapKind::No,
        keys: vec![KeyView {
            path: "collector.laptop.firefox.enabled".to_string(),
            value: "true".to_string(),
            kind: ValueKind::Plain,
            layer: KeyLayer::Db,
            ty: ValueType::Bool,
            items: Vec::new(),
        }],
    }];
    (clients, sections)
}
