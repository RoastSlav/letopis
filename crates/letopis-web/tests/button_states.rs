//! The button classes over the rendered main pages:
//! every `<button>` carries the `btn` token and exactly one
//! variant token, every `<form>` holds at most one primary, each card holds its
//! one — the inbox's first button is the primary one (the engine lists the
//! wanted answer first) and the collector's Save — and the forms the decisions
//! list as primary hold exactly their one: inbox, item edit, AI connections,
//! clients,
//! collector, settings, plugins, login, step-up, chat, history, plugin review.

// Test code fails loudly on broken preconditions (same reason as the api tests' allow).
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "test code fails loudly on broken preconditions; R6's ban is for library code"
)]

mod support;

use axum::body::Body;
use axum::http::{Method, Request};
use letopis_core::admin::{
    AdminReply, BootstrapKind, ClientView, KeyLayer, KeyView, PluginApprovalState, PluginPreview,
    PluginView, ProviderView, SectionSource, SectionView, ValueKind, ValueType,
};
use letopis_core::api_client::Scope;
use letopis_core::attention::AskSurface;
use letopis_core::change::{ChangeOp, ChangeSet, ItemDraft, ItemPatch, RunKind};
use letopis_core::ids::ItemId;
use letopis_core::item::{ItemKind, Sensitivity};
use letopis_core::ports::{Clock, KnowledgeWrite, ProposalRepo};
use letopis_core::proposal::{NewProposal, ProposalKind};
use support::{App, app, body_text, cookie_form, form_body, login, send};

/// The four variant classes of the button component.
const VARIANTS: [&str; 4] = ["btn-primary", "btn-secondary", "btn-quiet", "btn-danger"];

/// File one note item titled `title`; its id.
async fn file_item(app: &App, title: &str) -> ItemId {
    let set = ChangeSet {
        run: RunKind::Filing,
        capture: None,
        ops: vec![ChangeOp::Create {
            draft: ItemDraft::new(ItemKind::Note, title),
            reason: "test fixture".into(),
        }],
        role: None,
        model: None,
    };
    app.store
        .apply(set, app.clock.now())
        .await
        .expect("the set applies")
        .created(0)
        .expect("the op created an item")
}

/// One proposal over `item` with the engine's decision buttons (Accept first);
/// its id. The change updates the item's title, so accepting it applies a run
/// and the reply carries its Undo.
async fn add_proposal(app: &App, item: ItemId) -> letopis_core::ids::ProposalId {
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

/// One open review ask over `item` (the card's three, Done first).
async fn record_ask(app: &App, item: ItemId) {
    letopis_engine::attention::record_ask(
        &app.state.deps,
        AskSurface::Review,
        Some(item),
        None,
        None,
    )
    .await
    .expect("the ask is recorded");
}

fn provider(name: &str, trusted: bool) -> ProviderView {
    ProviderView {
        name: name.to_string(),
        up: true,
        trusted,
        detail: None,
        local: false,
        host: None,
        model: None,
    }
}

fn client(name: &str, trusted: bool, scopes: &[Scope]) -> ClientView {
    ClientView {
        name: name.to_string(),
        trusted,
        scopes: scopes.iter().cloned().collect(),
        created_at: jiff::Timestamp::UNIX_EPOCH,
        revoked_at: None,
        last_call: None,
    }
}

fn plugin(name: &str, enabled: bool) -> PluginView {
    PluginView {
        name: name.to_string(),
        version: Some("0.1.0".to_string()),
        enabled,
        approval: PluginApprovalState::Approved,
        secrets: Vec::new(),
        network: Vec::new(),
        jobs: Vec::new(),
        problem: None,
    }
}

fn db_key(path: &str) -> KeyView {
    KeyView {
        path: path.to_string(),
        value: "UTC".to_string(),
        kind: ValueKind::Plain,
        layer: KeyLayer::Db,
        ty: ValueType::Text,
        items: Vec::new(),
    }
}

fn section(name: &str, keys: Vec<KeyView>) -> SectionView {
    SectionView {
        name: name.to_string(),
        source: SectionSource::Db,
        bootstrap: BootstrapKind::No,
        keys,
    }
}

/// The canned preview the plugin review page shows (shape).
fn review_preview() -> PluginPreview {
    PluginPreview {
        name: "alpha".to_string(),
        version: "0.1.0".to_string(),
        description: "Syncs the vault".to_string(),
        program: "/plugins/alpha/bin".to_string(),
        command: vec!["/plugins/alpha/bin".to_string()],
        sensitive: false,
        secrets: Vec::new(),
        network: Vec::new(),
        jobs: Vec::new(),
        tools: Vec::new(),
        commands: Vec::new(),
        digest: "ab".repeat(32),
    }
}

/// The app with every main page's data, logged in: the token and the CSRF.
async fn seeded() -> (App, String, String) {
    let app = app().await;
    app.admin
        .set_providers(Ok(vec![provider("home", true), provider("cloud", false)]));
    app.admin.set_clients(Ok(vec![
        client("hermes", true, &[Scope::Read, Scope::Write]),
        client("laptop", false, &[Scope::Read, Scope::Collect]),
    ]));
    app.admin
        .set_plugins(Ok(vec![plugin("alpha", true), plugin("beta", false)]));
    app.admin.set_sections(Ok(vec![
        section("general", vec![db_key("general.time_zone")]),
        section(
            "collector",
            vec![
                db_key("collector.laptop.firefox.enabled"),
                db_key("collector.gone.folders.paths"),
            ],
        ),
    ]));
    let (token, csrf) = login(&app).await;
    (app, token, csrf)
}

/// One page as the logged-in owner sees it.
async fn page_of(app: &App, token: &str, uri: &str) -> String {
    body_text(send(&app.router, cookie_form(token, Method::GET, uri, "")).await).await
}

/// The `<button …>` tags: from each `<button` up to its `>`.
fn button_tags(page: &str) -> Vec<String> {
    page.split("<button")
        .skip(1)
        .map(|rest| rest.split('>').next().unwrap_or_default().to_string())
        .collect()
}

/// The `<form>…</form>` blocks: everything between a `<form` and the next
/// `</form>`. Forms never nest on these pages.
fn form_blocks(page: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut rest = page;
    while let Some((_open, after)) = rest.split_once("<form") {
        match after.split_once("</form>") {
            Some((inner, tail)) => {
                out.push(inner.to_string());
                rest = tail;
            }
            None => break,
        }
    }
    out
}

/// The block after each `marker`, up to the next `marker` or the end: the
/// page split at the marker, minus the part before the first one.
fn marker_blocks(page: &str, marker: &str) -> Vec<String> {
    page.split(marker).skip(1).map(str::to_string).collect()
}

/// The one form block holding `needle`.
fn form_with(page: &str, needle: &str) -> String {
    form_blocks(page)
        .into_iter()
        .find(|form| form.contains(needle))
        .unwrap_or_else(|| panic!("a form holding {needle}"))
}

/// The class tokens of one `<button …>` tag: the check
/// compares whole tokens, so `btn` itself and exactly one variant.
fn class_tokens(tag: &str) -> Vec<&str> {
    tag.split("class=\"")
        .nth(1)
        .and_then(|rest| rest.split('"').next())
        .map(|classes| classes.split_whitespace().collect())
        .unwrap_or_default()
}

/// Every button of the page carries the `btn` token and exactly one variant
/// token, and every form holds at most one primary.
fn check_buttons_and_forms(page: &str, where_: &str) {
    let tags = button_tags(page);
    assert!(!tags.is_empty(), "{where_}: the page has buttons");
    for tag in &tags {
        let tokens = class_tokens(tag);
        assert!(
            tokens.contains(&"btn"),
            "{where_}: the button {tag} carries `btn`"
        );
        let variants = VARIANTS
            .iter()
            .filter(|v| tokens.iter().any(|t| t == *v))
            .count();
        assert_eq!(
            variants, 1,
            "{where_}: the button {tag} carries exactly one variant"
        );
    }
    for form in form_blocks(page) {
        assert!(
            form.matches("btn-primary").count() <= 1,
            "{where_}: a form holds more than one primary: {form}"
        );
    }
}

#[tokio::test]
async fn a_form_or_card_has_at_most_one_primary() {
    let (app, token, csrf) = seeded().await;
    let item = file_item(&app, "Call the dentist").await;
    let proposal = add_proposal(&app, item).await;
    record_ask(&app, item).await;

    // The inbox: every card holds its one — the engine's first button.
    let page = page_of(&app, &token, "/inbox").await;
    check_buttons_and_forms(&page, "/inbox");
    let cards = marker_blocks(&page, "<div class=\"inbox-card\"");
    assert_eq!(cards.len(), 2, "the proposal and the question cards");
    for card in &cards {
        assert_eq!(
            card.matches("btn-primary").count(),
            1,
            "a card holds its one primary: {card}"
        );
        // The first button of the card is the primary one, not only one of them.
        let tags = button_tags(card);
        let first = class_tokens(tags.first().expect("the card's first button"));
        assert!(
            first.contains(&"btn-primary"),
            "the card's first button is the primary one: {first:?}"
        );
    }

    // The menu's two buttons are the small component, on one line with the
    // links.
    for action in ["/session/sensitive", "/logout"] {
        let nav_form = form_with(&page, &format!("action=\"{action}\""));
        let tags = button_tags(&nav_form);
        let tag = tags.first().expect("the menu's button");
        assert!(
            tag.contains("btn-small"),
            "the menu's button is the small component: {tag}"
        );
    }

    // The press result: the press is a 303 and the message
    // stands on the landed page, first in main — the reply's Undo rides the
    // cookie as the small Undo form, never a primary.
    let response = send(
        &app.router,
        cookie_form(
            &token,
            Method::POST,
            "/inbox/press",
            &form_body(&[("csrf", &csrf), ("button", &format!("p:{proposal}:accept"))]),
        ),
    )
    .await;
    assert_eq!(response.status(), axum::http::StatusCode::SEE_OTHER);
    let cookie = response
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
                    format!("__Host-letopis_session={token}; __Host-letopis_flash={cookie}"),
                )
                .body(Body::from(""))
                .expect("the request builds"),
        )
        .await,
    )
    .await;
    let panel = landed
        .split_once("<div class=\"msg msg-ok msg-in\" role=\"status\">")
        .map_or("", |(_, rest)| {
            rest.split_once("<h1>Inbox</h1>")
                .map_or(rest, |(panel, _)| panel)
        });
    assert!(
        panel.contains("action=\"/log/"),
        "the undo form posts to the run: {panel}"
    );
    assert!(
        !panel.contains("btn-primary"),
        "the message's buttons are not primary: {panel}"
    );

    // The item edit: the edit form's Save is the page's one primary.
    let page = page_of(&app, &token, &format!("/items/{item}/edit")).await;
    check_buttons_and_forms(&page, "/items edit");
    let edit = form_with(&page, &format!("action=\"/items/{item}/edit\""));
    assert_eq!(
        edit.matches("btn-primary").count(),
        1,
        "the edit form's Save"
    );

    // AI connections: no primary — Trust… and Stop trusting are both
    // secondary.
    let page = page_of(&app, &token, "/ai").await;
    check_buttons_and_forms(&page, "/ai");
    assert!(
        !page.contains("btn-primary"),
        "the AI connections page has no primary"
    );

    // Clients: the list holds no forms at all; the add form on its
    // own page is the one primary, and the client page's Save stands in its
    // scopes form.
    let page = page_of(&app, &token, "/clients").await;
    check_buttons_and_forms(&page, "/clients");
    assert!(
        !page.contains("action=\"/clients/add\""),
        "the add form left the list: {page}"
    );
    let new_page = page_of(&app, &token, "/clients/new").await;
    check_buttons_and_forms(&new_page, "/clients/new");
    let add = form_with(&new_page, "action=\"/clients/add\"");
    assert_eq!(
        add.matches("btn-primary").count(),
        1,
        "the add form's Add client"
    );
    let client = page_of(&app, &token, "/clients/c/laptop").await;
    check_buttons_and_forms(&client, "/clients/c/laptop");
    let scopes = form_with(&client, "action=\"/clients/scopes\"");
    assert!(
        scopes.matches("btn-primary").count() <= 1,
        "the scopes form's Save: {scopes}"
    );

    // Collector: every card's Save is its one primary; Remove is danger.
    let page = page_of(&app, &token, "/collector").await;
    check_buttons_and_forms(&page, "/collector");
    let cards = marker_blocks(&page, "<li class=\"card collector-card\"");
    assert!(!cards.is_empty(), "the collector cards");
    for card in &cards {
        assert_eq!(
            card.matches("btn-primary").count(),
            1,
            "a card's Save is its primary: {card}"
        );
    }

    // Settings: the quiet "Restart Letopis…" link stands in the heading row
    // (the blue apply panel is gone) and that page's form holds the
    // one primary; the section's forms hold none.
    let page = page_of(&app, &token, "/settings").await;
    check_buttons_and_forms(&page, "/settings");
    assert!(
        page.contains("<a class=\"head-link\" href=\"/settings/apply\">"),
        "the settings index links to the confirm page: {page}"
    );
    let page = page_of(&app, &token, "/settings/apply").await;
    check_buttons_and_forms(&page, "/settings apply");
    let apply = form_with(&page, "action=\"/settings/apply\"");
    assert_eq!(
        apply.matches("btn-primary").count(),
        1,
        "the apply form's Apply"
    );
    let page = page_of(&app, &token, "/settings/general").await;
    check_buttons_and_forms(&page, "/settings/general");
    assert!(
        !page.contains("btn-primary"),
        "the settings section has no primary"
    );

    // Plugins: Turn on is the card's one primary when it is the next
    // step (the disabled approved one); Turn off is secondary — the page holds
    // the one Turn on and no other primary.
    let page = page_of(&app, &token, "/plugins").await;
    check_buttons_and_forms(&page, "/plugins");
    assert_eq!(
        page.matches("btn-primary").count(),
        1,
        "the plugins page's one Turn on: {page}"
    );

    // The decided primaries of the remaining pages:
    // each form the decisions list as primary holds exactly its one.
    // Log in: the login form, anonymous.
    let login_page = body_text(
        send(
            &app.router,
            Request::builder()
                .uri("/login")
                .body(Body::empty())
                .unwrap(),
        )
        .await,
    )
    .await;
    check_buttons_and_forms(&login_page, "/login");
    let login_form = form_with(&login_page, "action=\"/login\"");
    assert_eq!(
        login_form.matches("btn-primary").count(),
        1,
        "the login form's Log in"
    );

    // Step up: the step-up form.
    let page = page_of(&app, &token, "/stepup").await;
    check_buttons_and_forms(&page, "/stepup");
    let stepup_form = form_with(&page, "action=\"/stepup\"");
    assert_eq!(
        stepup_form.matches("btn-primary").count(),
        1,
        "the step-up form's Step up"
    );

    // Chat: Send is the chat form's one primary; the rest are secondary.
    let page = page_of(&app, &token, "/chat").await;
    check_buttons_and_forms(&page, "/chat");
    let chat_form = form_with(&page, "id=\"chat-form\"");
    assert_eq!(
        chat_form.matches("btn-primary").count(),
        1,
        "the chat form's Send"
    );

    // History: the search form (with the switch off the page holds no
    // form at all, so the toggle goes on first).
    send(
        &app.router,
        cookie_form(
            &token,
            Method::POST,
            "/session/sensitive",
            &form_body(&[("csrf", &csrf), ("on", "1"), ("next", "/history")]),
        ),
    )
    .await;
    let page = page_of(&app, &token, "/history").await;
    check_buttons_and_forms(&page, "/history");
    let search = form_with(&page, "action=\"/history\"");
    assert_eq!(
        search.matches("btn-primary").count(),
        1,
        "the search form's Search"
    );

    // Plugin review: the approve form.
    app.admin
        .set_preview(Ok(AdminReply::Done(review_preview())));
    let page = page_of(&app, &token, "/plugins/alpha/review").await;
    check_buttons_and_forms(&page, "/plugins/alpha/review");
    let approve = form_with(&page, "action=\"/plugins/approve\"");
    assert_eq!(
        approve.matches("btn-primary").count(),
        1,
        "the approve form's Approve this exact program"
    );
}
