//! The enable and disable POST tests: `POST /plugins/enable`
//! and `POST /plugins/disable` over the canned [`FakeAdmin`] — the fresh
//! step-up for enable only, the CSRF token, the name's shape, the port's words
//! as flashes, the buttons following the state and the Apply note.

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
use axum::http::header::{COOKIE, LOCATION, SET_COOKIE};
use axum::http::{Method, StatusCode};
use axum::response::Response;
use jiff::SignedDuration;
use letopis_core::admin::{AdminReply, PluginApprovalState, PluginView, SettingsDone};
use letopis_core::ids::ChangeId;
use std::str::FromStr;
use support::{App, app, body_text, cookie_form, form_body, login, send};

/// One `POST` to the enable/disable route with the name, the session cookie
/// and the origin the tests send through.
async fn post_enabled(app: &App, token: &str, csrf: &str, path: &str, name: &str) -> Response {
    send(
        &app.router,
        cookie_form(
            token,
            Method::POST,
            path,
            &form_body(&[("csrf", csrf), ("name", name)]),
        ),
    )
    .await
}

/// One plugin block's worth of fields.
fn view(name: &str, enabled: bool, approval: PluginApprovalState) -> PluginView {
    PluginView {
        name: name.to_string(),
        version: Some("0.1.0".to_string()),
        enabled,
        approval,
        secrets: Vec::new(),
        network: Vec::new(),
        jobs: Vec::new(),
        problem: None,
    }
}

/// The plugins page as the logged-in owner sees it.
async fn plugins_page(app: &App) -> String {
    let (token, _csrf) = login(app).await;
    body_text(
        send(
            &app.router,
            cookie_form(&token, Method::GET, "/plugins", ""),
        )
        .await,
    )
    .await
}

/// 1. A stale step-up (more than five minutes after the login) redirects the
///    enable route to the step-up page for `/plugins` and calls nothing.
#[tokio::test]
async fn enable_needs_a_fresh_step_up() {
    let app = app().await;
    let (token, csrf) = login(&app).await;
    app.clock.advance(SignedDuration::from_secs(301));
    let response = post_enabled(&app, &token, &csrf, "/plugins/enable", "alpha").await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    assert_eq!(response.headers()[LOCATION], "/stepup?next=%2Fplugins");
    assert!(app.admin.set_enabled_call_log().is_empty(), "no port call");
}

/// 2. Disable needs no step-up: even with a stale session (301 s past the
///    login) it calls the port with `false` and flashes on `/plugins`.
#[tokio::test]
async fn disable_does_not() {
    let app = app().await;
    let (token, csrf) = login(&app).await;
    app.clock.advance(SignedDuration::from_secs(301));
    let response = post_enabled(&app, &token, &csrf, "/plugins/disable", "alpha").await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    assert_eq!(response.headers()[LOCATION], "/plugins");
    assert_eq!(
        app.admin.set_enabled_call_log(),
        vec![("alpha".to_string(), false)],
        "disable calls the port with false, no step-up"
    );
}

/// 3. Enable calls the port with `true` and disable with `false`, each once.
#[tokio::test]
async fn enable_calls_the_port_with_true_and_disable_with_false() {
    let app = app().await;
    let (token, csrf) = login(&app).await;
    let enable = post_enabled(&app, &token, &csrf, "/plugins/enable", "alpha").await;
    assert_eq!(enable.status(), StatusCode::SEE_OTHER);
    assert_eq!(enable.headers()[LOCATION], "/plugins");
    let disable = post_enabled(&app, &token, &csrf, "/plugins/disable", "alpha").await;
    assert_eq!(disable.status(), StatusCode::SEE_OTHER);
    assert_eq!(
        app.admin.set_enabled_call_log(),
        vec![("alpha".to_string(), true), ("alpha".to_string(), false)],
        "enable then disable"
    );
}

/// The flash cookie's decoded text from a response, via the crate's own reader.
fn response_flash(response: &Response) -> Option<String> {
    use axum::http::HeaderValue;
    use axum::http::header::{COOKIE, SET_COOKIE};
    let value = response
        .headers()
        .get_all(SET_COOKIE)
        .iter()
        .find_map(|value| {
            let value = value.to_str().ok()?;
            let rest = value.strip_prefix("__Host-letopis_flash=")?;
            Some(rest.split(';').next()?.to_string())
        })?;
    let mut headers = axum::http::HeaderMap::new();
    headers.insert(
        COOKIE,
        HeaderValue::from_str(&format!("__Host-letopis_flash={value}")).ok()?,
    );
    letopis_web::flash::read(&headers).map(|flash| flash.text)
}

/// 3b. The flashes say what happens next in the web's words, never the CLI's
///    text: enable says it starts after a restart, disable says it stops after
///    a restart.
#[tokio::test]
async fn the_flashes_say_what_happens_next() {
    let app = app().await;
    let (token, csrf) = login(&app).await;
    // The port's canned Done carries the web's words; the web never shows it —
    // the flash is the page's own.
    app.admin
        .canned_set_enabled_reply(AdminReply::Done(SettingsDone {
            text: "set plugins.alpha.enabled (change 1a2b3c4d). It takes effect after a restart."
                .to_string(),
            change: None,
        }));
    let enable = post_enabled(&app, &token, &csrf, "/plugins/enable", "alpha").await;
    assert_eq!(
        response_flash(&enable),
        Some("enabled alpha; it starts after a restart".to_string())
    );
    let disable = post_enabled(&app, &token, &csrf, "/plugins/disable", "alpha").await;
    assert_eq!(
        response_flash(&disable),
        Some("disabled alpha; it stops after a restart".to_string())
    );
    for response in [enable, disable] {
        let flash = response_flash(&response).unwrap_or_default();
        assert!(!flash.contains("letopis"), "{flash}");
        assert!(!flash.contains("change"), "{flash}");
    }
}

/// The response's flash cookie, raw.
fn flash_cookie(response: &Response) -> Option<String> {
    response
        .headers()
        .get_all(SET_COOKIE)
        .iter()
        .find_map(|value| {
            let value = value.to_str().ok()?;
            let rest = value.strip_prefix("__Host-letopis_flash=")?;
            Some(rest.split(';').next()?.to_string())
        })
}

/// 3c. the disable carries its change log row's id as the flash
///     cookie's undo part, and the plugins page's message offers Undo for it;
///     the enable keeps its gate and carries no part.
#[tokio::test]
async fn the_disable_offers_undo_with_its_row() {
    let app = app().await;
    let (token, csrf) = login(&app).await;
    let id = "019b2c6e-7b0a-7c5d-8e4f-a1b2c3d4e5f6";
    app.admin
        .canned_set_enabled_reply(AdminReply::Done(SettingsDone {
            text: "set plugins.alpha.enabled (change 1a2b3c4d). It takes effect after a restart."
                .to_string(),
            change: Some(ChangeId::from_str(id).unwrap().0),
        }));
    let disable = post_enabled(&app, &token, &csrf, "/plugins/disable", "alpha").await;
    let cookie = flash_cookie(&disable).expect("the flash cookie");
    assert!(cookie.contains(&format!("!setting:{id}")), "{cookie}");
    let enable = post_enabled(&app, &token, &csrf, "/plugins/enable", "alpha").await;
    let enable_cookie = flash_cookie(&enable).expect("the flash cookie");
    assert!(!enable_cookie.contains('!'), "{enable_cookie}");
    // The plugins page the disable lands on carries the Undo form.
    let location = disable.headers()[LOCATION].to_str().unwrap().to_string();
    let request = Request::builder()
        .method(Method::GET)
        .uri(&location)
        .header(
            COOKIE,
            format!("__Host-letopis_session={token}; __Host-letopis_flash={cookie}"),
        )
        .body(Body::empty())
        .unwrap();
    let text = body_text(send(&app.router, request).await).await;
    assert!(text.contains("msg-action"), "{text}");
    assert!(text.contains("action=\"/settings/undo\""), "{text}");
    assert!(
        text.contains(&format!("name=\"change\" value=\"{id}\"")),
        "{text}"
    );
}

/// 4. The buttons follow the state: a not-approved plugin gets no
///    Turn on and no Turn off, an enabled one gets Turn off only, a disabled
///    approved one the Turn on button.
#[tokio::test]
async fn buttons_follow_the_state() {
    let app = app().await;
    app.admin.set_plugins(Ok(vec![
        view("unapproved", false, PluginApprovalState::NotApproved),
        view("ready", false, PluginApprovalState::Approved),
        view("running", true, PluginApprovalState::Approved),
    ]));
    let page = plugins_page(&app).await;
    let unapproved = block_of(&page, "unapproved");
    assert!(!unapproved.contains(">Turn on"), "{unapproved}");
    assert!(!unapproved.contains(">Turn off"), "{unapproved}");
    let ready = block_of(&page, "ready");
    assert!(ready.contains(">Turn on"), "{ready}");
    assert!(!ready.contains(">Turn off"), "{ready}");
    let running = block_of(&page, "running");
    assert!(running.contains(">Turn off"), "{running}");
    assert!(!running.contains(">Turn on"), "{running}");
}

/// 4b. An enabled plugin that has become unusable still has its Turn off
///     button — when its name is one the
///     POST would accept; a disabled unusable one has none.
#[tokio::test]
async fn an_enabled_unusable_plugin_still_has_disable() {
    let app = app().await;
    app.admin.set_plugins(Ok(vec![
        PluginView {
            name: "broken".to_string(),
            version: None,
            enabled: true,
            approval: PluginApprovalState::NotApproved,
            secrets: Vec::new(),
            network: Vec::new(),
            jobs: Vec::new(),
            problem: Some("skipped: cannot read plugin.toml: entity not found".to_string()),
        },
        PluginView {
            name: "Bad Name".to_string(),
            version: None,
            enabled: true,
            approval: PluginApprovalState::NotApproved,
            secrets: Vec::new(),
            network: Vec::new(),
            jobs: Vec::new(),
            problem: Some("skipped: not a plugin directory name".to_string()),
        },
        PluginView {
            name: "offbroken".to_string(),
            version: None,
            enabled: false,
            approval: PluginApprovalState::NotApproved,
            secrets: Vec::new(),
            network: Vec::new(),
            jobs: Vec::new(),
            problem: Some("skipped: cannot read plugin.toml: entity not found".to_string()),
        },
    ]));
    let page = plugins_page(&app).await;
    let broken = block_of(&page, ">broken<");
    assert!(broken.contains(">Turn off"), "{broken}");
    let bad = block_of(&page, ">Bad Name<");
    assert!(!bad.contains(">Turn off"), "{bad}");
    let off = block_of(&page, ">offbroken<");
    assert!(!off.contains(">Turn off"), "{off}");
}

/// The one card whose text contains `needle`.
fn block_of(page: &str, needle: &str) -> String {
    page.split("<li class=\"card\"")
        .find(|part| part.contains(needle))
        .unwrap_or_default()
        .to_string()
}

/// 5. The restart note is on the plugins page: "A change here takes
///    effect after a restart.", "restart" the link to the question page — the
///    same words as `/ai`.
#[tokio::test]
async fn the_apply_note_is_on_the_plugins_page() {
    let app = app().await;
    app.admin.set_plugins(Ok(vec![view(
        "alpha",
        false,
        PluginApprovalState::Approved,
    )]));
    let page = plugins_page(&app).await;
    assert!(
        page.contains("A change here takes effect after a "),
        "{page}"
    );
    assert!(
        page.contains("<a href=\"/settings/apply\">restart</a>"),
        "{page}"
    );
}

/// 6. A refusal is an error flash with the port's words, never altered.
#[tokio::test]
async fn a_refusal_is_an_error_flash() {
    let app = app().await;
    let (token, csrf) = login(&app).await;
    app.admin.canned_set_enabled_reply(AdminReply::Refused(
        "plugin: `x`: not a usable plugin".to_string(),
    ));
    let response = post_enabled(&app, &token, &csrf, "/plugins/disable", "x").await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    assert_eq!(response.headers()[LOCATION], "/plugins");
    let page = follow_flash(&app, &token, response).await;
    assert!(page.contains("plugin: `x`: not a usable plugin"), "{page}");
    assert!(
        page.contains("<div class=\"msg msg-error msg-in\" role=\"alert\">"),
        "{page}"
    );
}

/// Follow a flash redirect: GET its `Location` carrying the session and the
/// flash cookie the response set; the body of that page.
async fn follow_flash(app: &App, token: &str, response: Response) -> String {
    use axum::body::Body;
    use axum::extract::Request;
    use axum::http::header::{COOKIE, SET_COOKIE};
    let cookie = response
        .headers()
        .get_all(SET_COOKIE)
        .iter()
        .find_map(|value| {
            let value = value.to_str().ok()?;
            let rest = value.strip_prefix("__Host-letopis_flash=")?;
            Some(rest.split(';').next()?.to_string())
        })
        .unwrap_or_default();
    let request = Request::builder()
        .method(Method::GET)
        .uri("/plugins")
        .header(
            COOKIE,
            format!("__Host-letopis_session={token}; __Host-letopis_flash={cookie}"),
        )
        .body(Body::empty())
        .unwrap();
    body_text(send(&app.router, request).await).await
}

/// 7. Both routes need the CSRF token: missing is 403 and nothing is called.
#[tokio::test]
async fn both_need_csrf() {
    let app = app().await;
    let (token, _csrf) = login(&app).await;
    for path in ["/plugins/enable", "/plugins/disable"] {
        let response = send(
            &app.router,
            cookie_form(&token, Method::POST, path, &form_body(&[("name", "alpha")])),
        )
        .await;
        assert_eq!(response.status(), StatusCode::FORBIDDEN, "{path}");
    }
    assert!(app.admin.set_enabled_call_log().is_empty(), "no port call");
}

/// 8. A name that is not the `[a-z0-9-]{1,40}` shape is 400 on both routes,
///    and the port is never called.
#[tokio::test]
async fn a_bad_name_is_400() {
    let app = app().await;
    let (token, csrf) = login(&app).await;
    for path in ["/plugins/enable", "/plugins/disable"] {
        for name in ["Bad Name", "", "ALPHA", &"x".repeat(41)] {
            let response = post_enabled(&app, &token, &csrf, path, name).await;
            assert_eq!(response.status(), StatusCode::BAD_REQUEST, "{path} {name}");
        }
    }
    assert!(app.admin.set_enabled_call_log().is_empty(), "no port call");
}
