//! The secrets page tests: the table over the canned
//! [`FakeAdmin`] — names and Changed dates only, the "Stored" column's rule,
//! the exact hint, the empty state, the escaping of hostile names, the planted
//! value that never reaches a page, and the nav entry with the fixed title.

// Test code fails loudly on broken preconditions (same reason as the api tests' allow).
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "test code fails loudly on broken preconditions; R6's ban is for library code"
)]

mod support;

use axum::http::Method;
use letopis_core::admin::SecretName;
use letopis_testkit::fixtures;
use support::{App, app, body_text, cookie_form, login, send};

/// The exact hint the page carries, escaped as maud renders it.
const HINT: &str = "Values are never shown here. Set one on the server: <code>letopis secret set &lt;name&gt;</code>, then point a setting at it as <code>secret:&lt;name&gt;</code> (Settings).";

/// One canned secret: the name and the two times via `fixtures::ts`.
fn secret(name: &str, created: &str, updated: &str) -> SecretName {
    SecretName {
        name: name.to_string(),
        created_at: fixtures::ts(created),
        updated_at: fixtures::ts(updated),
    }
}

/// The three canned secrets around the fake clock's start
/// (2026-12-08T10:00:00Z): one updated seconds ago and stored a week ago, one
/// updated ten minutes ago and stored yesterday, one updated and stored two days
/// ago. Sofia in December is UTC+2, so the dates read an hour later.
fn canned() -> Vec<SecretName> {
    vec![
        secret("api_key", "2026-12-01T10:00:00Z", "2026-12-08T09:59:30Z"),
        secret("db_url", "2026-12-07T09:00:00Z", "2026-12-08T09:50:00Z"),
        secret("web_totp", "2026-12-06T10:00:00Z", "2026-12-06T10:00:00Z"),
    ]
}

/// The page for the canned secrets, as the logged-in owner sees it.
async fn page() -> String {
    let app = app().await;
    app.admin.set_secret_names(Ok(canned()));
    render(&app).await
}

/// The page for one app's canned secrets, as the logged-in owner sees it.
async fn render(app: &App) -> String {
    let (token, _csrf) = login(app).await;
    body_text(
        send(
            &app.router,
            cookie_form(&token, Method::GET, "/secrets", ""),
        )
        .await,
    )
    .await
}

/// 1. Names and Changed dates only: the age in brackets is gone —
///    "today 11:59" says it — and the "Stored" column stands only when at least
///    one row differs, empty where it reads the same minute as Changed. Both dates sit in the one time element of `fmt::date_cell`; the cells do not repeat their headers.
#[tokio::test]
async fn secrets_show_names_and_dates_only() {
    let app = app().await;
    app.admin.set_secret_names(Ok(vec![
        secret("api_key", "2026-12-01T10:00:00Z", "2026-12-08T09:59:30Z"),
        secret("web_totp", "2026-12-06T10:00:00Z", "2026-12-06T10:00:00Z"),
        secret("same_min", "2026-12-07T10:59:10Z", "2026-12-07T10:59:50Z"),
    ]));
    let (token, _csrf) = login(&app).await;
    let page = body_text(
        send(
            &app.router,
            cookie_form(&token, Method::GET, "/secrets", ""),
        )
        .await,
    )
    .await;
    for name in ["api_key", "web_totp", "same_min"] {
        assert!(page.contains(name), "{page}");
    }
    assert!(
        page.contains("<time datetime=\"2026-12-08T11:59\">today 11:59</time>"),
        "{page}"
    );
    assert!(
        page.contains("<time datetime=\"2026-12-06T12:00\">2026-12-06 12:00</time>"),
        "{page}"
    );
    assert!(!page.contains("(just now)"), "{page}");
    assert!(!page.contains("ago)"), "{page}");
    assert!(!page.contains("updated 2026"), "{page}");
    assert!(!page.contains("stored 2026"), "{page}");
    // The Stored column stands: api_key's differs in minute; web_totp's reads
    // the same minute and same_min's two dates read one minute (yesterday
    // 12:59) — their cells stay empty, so that datetime stands once only.
    assert!(page.contains(">Stored</th>"), "{page}");
    assert!(
        page.contains("<time datetime=\"2026-12-01T12:00\">2026-12-01 12:00</time>"),
        "{page}"
    );
    assert!(
        page.contains("<time datetime=\"2026-12-07T12:59\">yesterday 12:59</time>"),
        "{page}"
    );
    assert_eq!(
        page.matches("datetime=\"2026-12-07T12:59\"").count(),
        1,
        "{page}"
    );
    assert!(
        page.contains("<td role=\"cell\" data-label=\"Stored\" class=\"list-date\"></td>"),
        "{page}"
    );
    // All equal: no Stored column at all.
    app.admin.set_secret_names(Ok(vec![secret(
        "only_one",
        "2026-12-06T10:00:00Z",
        "2026-12-06T10:00:00Z",
    )]));
    let page = body_text(
        send(
            &app.router,
            cookie_form(&token, Method::GET, "/secrets", ""),
        )
        .await,
    )
    .await;
    assert!(!page.contains("Stored"), "{page}");
    // Every row differs only within the minute: the dates read
    // alike, so no Stored column stands.
    app.admin.set_secret_names(Ok(vec![
        secret("a", "2026-12-06T10:00:10Z", "2026-12-06T10:00:50Z"),
        secret("b", "2026-12-07T09:00:20Z", "2026-12-07T09:00:40Z"),
    ]));
    let page = body_text(
        send(
            &app.router,
            cookie_form(&token, Method::GET, "/secrets", ""),
        )
        .await,
    )
    .await;
    assert!(!page.contains("Stored"), "{page}");
}

/// 2. The page body carries the exact hint and no input and no form: the only
///    forms are the nav's session controls, outside `<main>`.
#[tokio::test]
async fn the_page_has_no_input_no_form_and_the_server_hint() {
    let page = page().await;
    assert!(page.contains(HINT), "{page}");
    let main = page
        .split_once("<main ")
        .and_then(|(_, rest)| rest.split_once("</main>"))
        .map_or(page.as_str(), |(main, _)| main);
    assert!(!main.contains("<input"), "{main}");
    assert!(!main.contains("<form"), "{main}");
}

/// 3. An empty list says so: "No secrets stored." and no table.
#[tokio::test]
async fn no_secrets_says_so() {
    let app = app().await;
    app.admin.set_secret_names(Ok(Vec::new()));
    let page = render(&app).await;
    assert!(page.contains("No secrets stored."), "{page}");
    assert!(!page.contains("<table"), "{page}");
}

/// 4. A hostile name is escaped: the raw markup never appears, only its escaped
///    text.
#[tokio::test]
async fn names_are_escaped() {
    let app = app().await;
    app.admin.set_secret_names(Ok(vec![secret(
        "<script>alert(1)</script>",
        "2026-12-06T10:00:00Z",
        "2026-12-08T09:59:30Z",
    )]));
    let page = render(&app).await;
    assert!(!page.contains("<script>alert(1)</script>"), "{page}");
    assert!(
        page.contains("&lt;script&gt;alert(1)&lt;/script&gt;"),
        "{page}"
    );
}

/// 5. The response holds nothing but what the port gave: the value string planted
///    in the fake never reaches the page — the port has no field for a value.
#[tokio::test]
async fn the_response_holds_nothing_but_what_the_port_gave() {
    let app = app().await;
    app.admin.plant_secret_value("never-show-me-value-42");
    app.admin.set_secret_names(Ok(canned()));
    let page = render(&app).await;
    assert!(!page.contains("never-show-me-value-42"), "{page}");
    assert!(!page.contains("nonce"), "{page}");
    assert!(!page.contains("ciphertext"), "{page}");
}

/// 6. The nav carries the Secrets entry, active on the page, and the title is
///    the fixed "Secrets".
#[tokio::test]
async fn the_nav_entry_and_fixed_title() {
    let page = page().await;
    assert!(page.contains("<title>Secrets · Letopis</title>"), "{page}");
    assert!(
        page.contains("<a href=\"/secrets\" aria-current=\"page\">"),
        "{page}"
    );
}

/// 7. The switch stands in the header and Log out at the side menu's end: the header holds the switch form and no Log out, the menu holds
///    the Log out form, and that form holds no page link of its own.
#[tokio::test]
async fn the_session_forms_stand_in_their_frame_places() {
    let page = page().await;
    let header = page
        .split_once("<header")
        .map(|(_, rest)| {
            rest.split_once("</header>")
                .map_or(rest, |(inside, _)| inside)
        })
        .unwrap_or_default();
    assert!(header.contains("action=\"/session/sensitive\""), "{header}");
    assert!(!header.contains("action=\"/logout\""), "{header}");
    let menu = page
        .split_once("class=\"side\"")
        .map(|(_, rest)| {
            rest.split_once("</main>")
                .map_or(rest, |(inside, _)| inside)
        })
        .unwrap_or_default();
    assert!(menu.contains("action=\"/logout\""), "{menu}");
    let logout = menu
        .split_once("action=\"/logout\"")
        .map(|(_, rest)| {
            rest.split_once("</form>")
                .map_or(rest, |(inside, _)| inside)
        })
        .unwrap_or_default();
    assert!(!logout.contains("<a "), "{logout}");
}

/// 8. The name cell is the list's Title cell: the long unbroken name
///    wraps inside the column instead of pushing the others away.
#[tokio::test]
async fn the_name_cell_carries_the_title_role() {
    let page = page().await;
    assert!(
        page.contains("<td role=\"cell\" data-label=\"Name\" class=\"list-title\">api_key</td>"),
        "{page}"
    );
}
