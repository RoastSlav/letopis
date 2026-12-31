//! The AI connections page tests: they stood on `/trust` and moved to
//! `/ai` with the page — the provider cards over the canned [`FakeAdmin`]: what
//! each provider may see, the old address's redirect, the one menu entry, the
//! actions, the intro and the apply link, the escaping, the cut detail, the
//! where-line's omissions, the nav entry and the empty state.

// Test code fails loudly on broken preconditions (same reason as the api tests' allow).
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "test code fails loudly on broken preconditions; R6's ban is for library code"
)]

mod support;

use axum::http::Method;
use axum::http::header::LOCATION;
use letopis_core::admin::{
    BootstrapKind, KeyLayer, KeyView, ProviderView, SectionSource, SectionView, ValueKind,
    ValueType,
};
use support::{app, body_text, cookie_form, login, send};

/// One canned provider view.
fn view(
    name: &str,
    up: bool,
    trusted: bool,
    detail: Option<&str>,
    local: bool,
    host: Option<&str>,
    model: Option<&str>,
) -> ProviderView {
    ProviderView {
        name: name.to_string(),
        up,
        trusted,
        detail: detail.map(str::to_string),
        local,
        host: host.map(str::to_string),
        model: model.map(str::to_string),
    }
}

/// The canned providers: a trusted local one, an untrusted cloud one that is
/// down with its detail, and one named like markup with nothing else.
fn canned() -> Vec<ProviderView> {
    vec![
        view(
            "home",
            true,
            true,
            None,
            true,
            Some("127.0.0.1:11434"),
            Some("llama3"),
        ),
        view(
            "cloud",
            false,
            false,
            Some("unreachable"),
            false,
            Some("api.example.com"),
            Some("gpt-x"),
        ),
        view("<script>x</script>", true, false, None, false, None, None),
    ]
}

/// A settings section named `providers`: the "Settings" link's condition.
fn providers_section() -> SectionView {
    SectionView {
        name: "providers".into(),
        source: SectionSource::File,
        bootstrap: BootstrapKind::No,
        keys: vec![KeyView {
            path: "providers.codex.model".into(),
            value: "gpt-x".into(),
            kind: ValueKind::Plain,
            layer: KeyLayer::File,
            ty: ValueType::Text,
            items: Vec::new(),
        }],
    }
}

/// The page for the canned providers, as the logged-in owner sees it.
async fn page() -> String {
    let app = app().await;
    app.admin.set_providers(Ok(canned()));
    let (token, _csrf) = login(&app).await;
    body_text(send(&app.router, cookie_form(&token, Method::GET, "/ai", "")).await).await
}

/// 1. Every provider's card says its state, its where-line and the sentence
///    that matters — the trust in words, never a tick or a dash.
#[tokio::test]
async fn each_provider_says_what_it_may_see() {
    let page = page().await;
    assert!(page.contains("home"), "{page}");
    assert!(page.contains("cloud"), "{page}");
    assert!(page.contains(">Answering<"), "{page}");
    assert!(page.contains("Not answering: unreachable"), "{page}");
    assert!(
        page.contains("llama3 · on your own network (127.0.0.1:11434)"),
        "{page}"
    );
    assert!(page.contains("gpt-x · in the cloud"), "{page}");
    assert!(page.contains("May see sensitive items."), "{page}");
    assert!(page.contains("Never gets sensitive items."), "{page}");
    // The old table's words are gone: no ticks, no dashes, no "trusted" cell.
    assert!(!page.contains("✓ up"), "{page}");
    assert!(!page.contains("✗ down"), "{page}");
    assert!(!page.contains("—"), "{page}");
}

/// 2. The old trust address leads here: `GET /trust` is the `303` to `/ai`.
#[tokio::test]
async fn the_old_trust_address_leads_here() {
    let app = app().await;
    let (token, _csrf) = login(&app).await;
    let response = send(&app.router, cookie_form(&token, Method::GET, "/trust", "")).await;
    assert_eq!(response.status(), axum::http::StatusCode::SEE_OTHER);
    assert_eq!(response.headers()[LOCATION], "/ai");
}

/// 3. The menu has one entry for both: the settings area's nav carries
///    "AI connections" once and no "Trust" entry anywhere on the page.
#[tokio::test]
async fn the_menu_has_one_entry_for_both() {
    let page = page().await;
    let area = page
        .split_once("aria-label=\"Settings\"")
        .map_or("", |(_, rest)| rest)
        .split_once("</nav>")
        .map_or("", |(area, _)| area);
    assert_eq!(area.matches(">AI connections</a>").count(), 1, "{area}");
    assert!(!page.contains(">Trust</a>"), "{page}");
    assert!(!page.contains("href=\"/trust\""), "{page}");
}

/// 4. An untrusted provider's card carries the link to its confirm page with
///    the hidden name; a trusted one the stop form alone, with its hidden name. The stop button is secondary, not danger: it
///    takes away a right and can be given back. The tick box stands on the
///    confirm page, not on the list.
#[tokio::test]
async fn the_untrusted_provider_links_to_its_confirm_page_and_the_trusted_one_keeps_the_stop_form()
{
    let page = page().await;
    assert!(
        page.contains(
            "<a class=\"btn btn-secondary\" href=\"/trust/trust?provider=cloud\">Trust<span class=\"visually-hidden\"> cloud</span>…</a>"
        ),
        "{page}"
    );
    assert!(
        page.contains(
            "<button type=\"submit\" class=\"btn btn-secondary\">Stop trusting<span class=\"visually-hidden\"> home</span></button>"
        ),
        "{page}"
    );
    assert!(page.contains("action=\"/trust/untrust\""), "{page}");
    assert!(!page.contains("name=\"confirm\""), "{page}");
    assert_eq!(page.matches(">Stop trusting").count(), 1, "{page}");
}

/// 4b. The card's markup opens exactly: the list, the card,
///     the head with the name as an `h2` and the state inside it, then the
///     actions — moving the state out of the head or turning the `h2` into a
///     `span` breaks this assert.
#[tokio::test]
async fn the_card_opens_with_its_head_then_the_actions() {
    let page = page().await;
    assert!(
        page.contains("<ul class=\"cards\"><li class=\"card\"><div class=\"card-head\"><h2>home</h2><span class=\"card-state\">Answering</span></div><div class=\"card-actions\">"),
        "{page}"
    );
}

/// 5. The intro is the two sentences, the second with "restart" as the link to
///    the question page; the old code line is gone.
#[tokio::test]
async fn the_intro_and_the_apply_link_are_there() {
    let page = page().await;
    assert!(
        page.contains("Which AI services Letopis uses, and which of them may see sensitive items."),
        "{page}"
    );
    assert!(
        page.contains("A change here takes effect after a "),
        "{page}"
    );
    assert!(
        page.contains("<a href=\"/settings/apply\">restart</a>"),
        "{page}"
    );
    assert!(
        !page.contains("A fresh authenticator code is needed."),
        "{page}"
    );
}

/// 6. Names, details, models and hosts are escaped: a provider
///    that is down, local, with markup in name, detail, host and model shows
///    each escaped form and no raw tag — the detail in the state, the model and
///    the host in the where-line.
#[tokio::test]
async fn names_details_models_and_hosts_are_escaped() {
    let app = app().await;
    app.admin.set_providers(Ok(vec![view(
        "<script>n</script>",
        false,
        false,
        Some("<b>d</b>"),
        true,
        Some("<i>h</i>"),
        Some("<u>m</u>"),
    )]));
    let (token, _csrf) = login(&app).await;
    let page =
        body_text(send(&app.router, cookie_form(&token, Method::GET, "/ai", "")).await).await;
    assert!(
        page.contains("Not answering: &lt;b&gt;d&lt;/b&gt;"),
        "{page}"
    );
    assert!(
        page.contains("&lt;u&gt;m&lt;/u&gt; · on your own network (&lt;i&gt;h&lt;/i&gt;)"),
        "{page}"
    );
    assert!(page.contains("&lt;script&gt;n&lt;/script&gt;"), "{page}");
    for raw in ["<script>n</script>", "<b>", "<i>", "<u>"] {
        assert!(!page.contains(raw), "{page}");
    }
}

/// 7. The detail is cut at 200 characters with the ellipsis; the rest never
///    reaches the page.
#[tokio::test]
async fn the_detail_is_cut_at_two_hundred() {
    let long = "x".repeat(250);
    let app = app().await;
    app.admin.set_providers(Ok(vec![view(
        "litellm",
        false,
        false,
        Some(&long),
        false,
        None,
        None,
    )]));
    let (token, _csrf) = login(&app).await;
    let page =
        body_text(send(&app.router, cookie_form(&token, Method::GET, "/ai", "")).await).await;
    assert!(
        page.contains(&format!("Not answering: {}…", "x".repeat(200))),
        "{page}"
    );
    assert!(!page.contains(&long), "{page}");
}

/// 8. The where-line leaves out what is missing: no model reads "in the cloud"
///    or "on your own network" alone, never with a dash.
#[tokio::test]
async fn the_where_line_leaves_out_what_is_missing() {
    let app = app().await;
    app.admin.set_providers(Ok(vec![
        view("cloudless", false, false, None, false, None, None),
        view("lanon", true, false, None, true, None, None),
    ]));
    let (token, _csrf) = login(&app).await;
    let page =
        body_text(send(&app.router, cookie_form(&token, Method::GET, "/ai", "")).await).await;
    assert!(
        page.contains("<p class=\"card-line\">In the cloud</p>"),
        "{page}"
    );
    assert!(
        page.contains("<p class=\"card-line\">On your own network</p>"),
        "{page}"
    );
    assert!(!page.contains("—"), "{page}");
}

/// 9. The quiet "Settings" link stands on every card when the settings list
///    holds the `providers` section, and nowhere when it does not.
#[tokio::test]
async fn the_settings_link_stands_when_the_section_exists() {
    let app = app().await;
    app.admin
        .set_providers(Ok(vec![view("home", true, true, None, false, None, None)]));
    let (token, _csrf) = login(&app).await;
    app.admin.set_sections(Ok(vec![providers_section()]));
    let page =
        body_text(send(&app.router, cookie_form(&token, Method::GET, "/ai", "")).await).await;
    assert!(
        page.contains(
            "<a class=\"btn btn-quiet\" href=\"/settings/providers\">Settings<span class=\"visually-hidden\"> home</span></a>"
        ),
        "{page}"
    );
    app.admin.set_sections(Ok(Vec::new()));
    let page =
        body_text(send(&app.router, cookie_form(&token, Method::GET, "/ai", "")).await).await;
    assert!(!page.contains("/settings/providers"), "{page}");
}

/// 10. The nav carries the AI connections entry, active on the page, and the
///     title is fixed to "AI connections".
#[tokio::test]
async fn the_nav_entry_and_fixed_title() {
    let page = page().await;
    assert!(
        page.contains("<title>AI connections · Letopis</title>"),
        "{page}"
    );
    assert!(
        page.contains("<a href=\"/ai\" aria-current=\"page\">AI connections</a>"),
        "{page}"
    );
}

/// 11. With no providers the page says so, and no card list stands.
#[tokio::test]
async fn no_providers_says_so() {
    let app = app().await;
    let (token, _csrf) = login(&app).await;
    let page =
        body_text(send(&app.router, cookie_form(&token, Method::GET, "/ai", "")).await).await;
    assert!(page.contains("No AI service is set up yet."), "{page}");
    assert!(!page.contains("<ul"), "{page}");
}

/// 12. The empty state's Settings link stands only with the section: no providers and no section, no link; the section there, the
///     link to `/settings/providers`.
#[tokio::test]
async fn the_empty_state_carries_the_settings_link_only_with_the_section() {
    let app = app().await;
    let (token, _csrf) = login(&app).await;
    let page =
        body_text(send(&app.router, cookie_form(&token, Method::GET, "/ai", "")).await).await;
    assert!(page.contains("No AI service is set up yet."), "{page}");
    assert!(!page.contains("/settings/providers"), "{page}");
    app.admin.set_sections(Ok(vec![providers_section()]));
    let page =
        body_text(send(&app.router, cookie_form(&token, Method::GET, "/ai", "")).await).await;
    assert!(
        page.contains("<a href=\"/settings/providers\">Settings</a>"),
        "{page}"
    );
}
