//! The row-action POST tests: `POST /clients/scopes`,
//! `/clients/trust`, `/clients/untrust` and `/clients/revoke` over the canned
//! [`FakeAdmin`] — the step-up only where access widens, the confirm field,
//! the CSRF token on all five, the name's shape, the port's words as flashes
//! and the scopes diff against the client's current set.

// Test code fails loudly on broken preconditions (same reason as the api tests' allow).
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "test code fails loudly on broken preconditions; R6's ban is for library code"
)]

mod support;

use axum::http::header::{COOKIE, HeaderValue, LOCATION, SET_COOKIE};
use axum::http::{Method, StatusCode};
use axum::response::Response;
use jiff::SignedDuration;
use letopis_core::admin::{AdminReply, ClientView};
use letopis_core::api_client::Scope;
use letopis_testkit::fixtures;
use support::{App, app, cookie_form, form_body, login, send};

/// One canned client view: the scope texts parsed, the times via `fixtures::ts`.
fn view(name: &str, trusted: bool, scopes: &[&str], revoked: Option<&str>) -> ClientView {
    ClientView {
        name: name.to_string(),
        trusted,
        scopes: scopes.iter().map(|s| s.parse::<Scope>().unwrap()).collect(),
        created_at: fixtures::ts("2026-12-07T10:00:00Z"),
        revoked_at: revoked.map(fixtures::ts),
        last_call: None,
    }
}

/// The canned set: collector is the untrusted live client whose held scopes
/// include `plugin:gone` (the listed set does not show it); hermes the trusted
/// one; old the revoked one.
fn canned() -> Vec<ClientView> {
    vec![
        view(
            "collector",
            false,
            &["collect", "plugin:finance", "plugin:gone"],
            None,
        ),
        view("hermes", true, &["read", "write"], None),
        view("old", false, &["read"], Some("2026-12-06T08:30:00Z")),
    ]
}

/// A `POST` to `path` with the fields and the session's CSRF token first.
async fn post(app: &App, token: &str, csrf: &str, path: &str, fields: &[(&str, &str)]) -> Response {
    let mut all: Vec<(&str, &str)> = vec![("csrf", csrf)];
    all.extend_from_slice(fields);
    send(
        &app.router,
        cookie_form(token, Method::POST, path, &form_body(&all)),
    )
    .await
}

/// The flash cookie's value from a response's `Set-Cookie`, if it set one.
fn flash_cookie_value(response: &Response) -> Option<String> {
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

/// The flash cookie's decoded text from a response, via the crate's own reader.
fn response_flash(response: &Response) -> Option<String> {
    let value = flash_cookie_value(response)?;
    let mut headers = axum::http::HeaderMap::new();
    headers.insert(
        COOKIE,
        HeaderValue::from_str(&format!("__Host-letopis_flash={value}")).ok()?,
    );
    let flash = letopis_web::flash::read(&headers)?;
    Some(flash.text)
}

/// The logged-in app with the canned clients and the `finance`/`notes` plugins.
async fn with_canned() -> (App, String, String) {
    let app = app().await;
    app.admin.set_clients(Ok(canned()));
    app.admin
        .set_plugin_names(Ok(vec!["finance".to_string(), "notes".to_string()]));
    let (token, csrf) = login(&app).await;
    (app, token, csrf)
}

/// 1. Adding a scope needs a fresh step-up: a stale one is the `303` to the
///    step-up page for the client's page and nothing is called.
#[tokio::test]
async fn adding_a_scope_needs_step_up() {
    let (app, token, csrf) = with_canned().await;
    app.clock.advance(SignedDuration::from_secs(301));
    let response = post(
        &app,
        &token,
        &csrf,
        "/clients/scopes",
        &[("name", "collector"), ("scope", "read")],
    )
    .await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    assert_eq!(
        response.headers()[LOCATION],
        "/stepup?next=%2Fclients%2Fc%2Fcollector"
    );
    assert!(app.admin.scopes_call_log().is_empty(), "no scopes call");
}

/// 2. Removing a scope needs no step-up: with a stale session the port still
///    receives `add = []` and the removed scopes.
#[tokio::test]
async fn removing_a_scope_needs_none() {
    let (app, token, csrf) = with_canned().await;
    app.clock.advance(SignedDuration::from_secs(301));
    let response = post(
        &app,
        &token,
        &csrf,
        "/clients/scopes",
        &[("name", "collector"), ("scope", "collect")],
    )
    .await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    // the answer lands on the client's page.
    assert_eq!(response.headers()[LOCATION], "/clients/c/collector");
    assert_eq!(
        app.admin.scopes_call_log(),
        vec![(
            "collector".to_string(),
            Vec::new(),
            vec![
                Scope::Plugin("finance".into()),
                Scope::Plugin("gone".into()),
            ],
        )],
        "the fake receives the removal"
    );
}

/// 3. An unchanged set says "No change." as the note kind — the cookie's
///    value starts with `n.` — and calls nothing.
#[tokio::test]
async fn an_unchanged_set_says_no_change_and_calls_nothing() {
    let (app, token, csrf) = with_canned().await;
    let response = post(
        &app,
        &token,
        &csrf,
        "/clients/scopes",
        &[
            ("name", "collector"),
            ("scope", "collect"),
            ("scope", "plugin:finance"),
            ("scope", "plugin:gone"),
        ],
    )
    .await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    assert_eq!(response_flash(&response), Some("No change.".to_string()));
    assert!(
        flash_cookie_value(&response).is_some_and(|value| value.starts_with("n.")),
        "the flash carries the note kind: {:?}",
        flash_cookie_value(&response)
    );
    assert!(app.admin.scopes_call_log().is_empty(), "no scopes call");
}

/// 4. An empty posted set is refused without a call: the flash carries the
///    settled sentence, on the client's page (the
///    refusal stands after the live lookup).
#[tokio::test]
async fn an_empty_set_is_refused_without_a_call() {
    let (app, token, csrf) = with_canned().await;
    let response = post(
        &app,
        &token,
        &csrf,
        "/clients/scopes",
        &[("name", "collector")],
    )
    .await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    assert_eq!(response.headers()[LOCATION], "/clients/c/collector");
    assert_eq!(
        response_flash(&response),
        Some("a client needs at least one scope (to stop one, revoke it)".to_string())
    );
    assert!(app.admin.scopes_call_log().is_empty(), "no scopes call");
}

/// 5. A held scope the listed set does not show survives a save: the posted set
///    carries it (the form shows it checked), so the diff removes nothing of it
///    and the port receives exactly the added scope.
#[tokio::test]
async fn a_held_scope_not_in_the_listed_set_survives_a_save() {
    let (app, token, csrf) = with_canned().await;
    let response = post(
        &app,
        &token,
        &csrf,
        "/clients/scopes",
        &[
            ("name", "collector"),
            ("scope", "collect"),
            ("scope", "plugin:finance"),
            ("scope", "plugin:gone"),
            ("scope", "read"),
        ],
    )
    .await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    assert_eq!(response_flash(&response), Some("Scopes saved.".to_string()));
    assert_eq!(
        app.admin.scopes_call_log(),
        vec![("collector".to_string(), vec![Scope::Read], Vec::new())],
        "plugin:gone survives: nothing is removed"
    );
}

/// 6. Trust needs the step-up and the confirm field: a stale session redirects
///    and calls nothing; a fresh one without it flashes "Nothing was changed:
///    the question was not answered." to the trust question page and calls
///    nothing; both together call the port with `true`.
#[tokio::test]
async fn trust_needs_step_up_and_the_checkbox() {
    let (app, token, csrf) = with_canned().await;
    app.admin
        .canned_trust_client_reply(AdminReply::Done("collector is now trusted".into()));
    app.clock.advance(SignedDuration::from_secs(301));
    let stale = post(
        &app,
        &token,
        &csrf,
        "/clients/trust",
        &[("name", "collector"), ("confirm", "yes")],
    )
    .await;
    assert_eq!(stale.status(), StatusCode::SEE_OTHER);
    // the step-up comes back to the action's own confirm page,
    // with the client's name in it.
    assert_eq!(
        stale.headers()[LOCATION],
        "/stepup?next=%2Fclients%2Ftrust%3Fname%3Dcollector"
    );
    assert!(
        app.admin.trust_client_call_log().is_empty(),
        "no trust call"
    );
    app.clock.advance(-SignedDuration::from_secs(301));
    let no_confirm = post(
        &app,
        &token,
        &csrf,
        "/clients/trust",
        &[("name", "collector")],
    )
    .await;
    assert_eq!(no_confirm.status(), StatusCode::SEE_OTHER);
    // the question was not answered — the flash and the trust question
    // page's own address, not the list.
    assert_eq!(
        no_confirm.headers()[LOCATION],
        "/clients/trust?name=collector"
    );
    assert_eq!(
        response_flash(&no_confirm),
        Some("Nothing was changed: the question was not answered.".to_string())
    );
    assert!(
        app.admin.trust_client_call_log().is_empty(),
        "no trust call"
    );
    let fresh = post(
        &app,
        &token,
        &csrf,
        "/clients/trust",
        &[("name", "collector"), ("confirm", "yes")],
    )
    .await;
    assert_eq!(fresh.status(), StatusCode::SEE_OTHER);
    // the successful trust lands on the client's page.
    assert_eq!(fresh.headers()[LOCATION], "/clients/c/collector");
    assert_eq!(
        response_flash(&fresh),
        Some("collector is now trusted".to_string())
    );
    assert_eq!(
        app.admin.trust_client_call_log(),
        vec![("collector".to_string(), true)],
        "the port is called once, trusted"
    );
}

/// 7. Untrust needs neither the step-up nor the checkbox: with a stale session
///    and no box the port receives `false`.
#[tokio::test]
async fn untrust_needs_neither() {
    let (app, token, csrf) = with_canned().await;
    app.admin
        .canned_trust_client_reply(AdminReply::Done("collector is now untrusted".into()));
    app.clock.advance(SignedDuration::from_secs(301));
    let response = post(
        &app,
        &token,
        &csrf,
        "/clients/untrust",
        &[("name", "collector")],
    )
    .await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    // the answer lands on the client's page.
    assert_eq!(response.headers()[LOCATION], "/clients/c/collector");
    assert_eq!(
        response_flash(&response),
        Some("collector is now untrusted".to_string())
    );
    assert_eq!(
        app.admin.trust_client_call_log(),
        vec![("collector".to_string(), false)],
        "the port is called once, untrusted"
    );
}

/// 8. Revoke needs no step-up and flashes the port's text, even with a stale
///    session — with the question page's confirm field.
#[tokio::test]
async fn revoke_needs_neither_and_flashes_the_port_text() {
    let (app, token, csrf) = with_canned().await;
    app.admin
        .canned_revoke_client_reply(AdminReply::Done("revoked old".into()));
    app.clock.advance(SignedDuration::from_secs(301));
    let response = post(
        &app,
        &token,
        &csrf,
        "/clients/revoke",
        &[("name", "old"), ("confirm", "yes")],
    )
    .await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    assert_eq!(response.headers()[LOCATION], "/clients");
    assert_eq!(response_flash(&response), Some("revoked old".to_string()));
    assert_eq!(
        app.admin.revoke_client_call_log(),
        vec!["old".to_string()],
        "the port is called once"
    );
}

/// 8b. the revoke posts without the confirmation — token
///     and fresh code, no `confirm` field — revokes nothing: the flash "Nothing
///     was changed: the question was not answered." and the revoke question
///     page's own address, and the port is never called.
#[tokio::test]
async fn revoke_without_the_confirmation_revokes_nothing() {
    let (app, token, csrf) = with_canned().await;
    app.admin
        .canned_revoke_client_reply(AdminReply::Done("revoked old".into()));
    let response = post(&app, &token, &csrf, "/clients/revoke", &[("name", "old")]).await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    assert_eq!(response.headers()[LOCATION], "/clients/revoke?name=old");
    assert_eq!(
        response_flash(&response),
        Some("Nothing was changed: the question was not answered.".to_string())
    );
    assert!(
        app.admin.revoke_client_call_log().is_empty(),
        "nothing revoked"
    );
}

/// 9. All five POSTs need the CSRF token: missing is 403 and nothing is called.
#[tokio::test]
async fn every_post_needs_csrf() {
    let (app, token, _csrf) = with_canned().await;
    for path in [
        "/clients/add",
        "/clients/scopes",
        "/clients/trust",
        "/clients/untrust",
        "/clients/revoke",
    ] {
        let response = send(
            &app.router,
            cookie_form(
                &token,
                Method::POST,
                path,
                &form_body(&[("name", "collector"), ("scope", "read")]),
            ),
        )
        .await;
        assert_eq!(response.status(), StatusCode::FORBIDDEN, "{path}");
    }
    assert!(app.admin.add_client_call_log().is_empty(), "no add call");
    assert!(app.admin.scopes_call_log().is_empty(), "no scopes call");
    assert!(
        app.admin.trust_client_call_log().is_empty(),
        "no trust call"
    );
    assert!(
        app.admin.revoke_client_call_log().is_empty(),
        "no revoke call"
    );
}

/// 10. An empty or over-long name is 400 on the four row-action POSTs (the add
///     POST flashes the validation text instead), and nothing is called.
#[tokio::test]
async fn an_empty_or_overlong_name_is_400() {
    let (app, token, csrf) = with_canned().await;
    let long = "a".repeat(41);
    for path in [
        "/clients/scopes",
        "/clients/trust",
        "/clients/untrust",
        "/clients/revoke",
    ] {
        for name in ["", long.as_str()] {
            // The confirm box lets the trust route reach its name check; the
            // other routes ignore it.
            let response = post(
                &app,
                &token,
                &csrf,
                path,
                &[("name", name), ("confirm", "yes")],
            )
            .await;
            assert_eq!(response.status(), StatusCode::BAD_REQUEST, "{path} {name}");
        }
    }
    assert!(app.admin.scopes_call_log().is_empty(), "no scopes call");
    assert!(
        app.admin.trust_client_call_log().is_empty(),
        "no trust call"
    );
    assert!(
        app.admin.revoke_client_call_log().is_empty(),
        "no revoke call"
    );
}

/// 11. A revoked client is refused on every scopes path: posted with its old
///     set the answer is the error flash, not "No change.", and nothing is
///     called.
#[tokio::test]
async fn a_revoked_client_with_its_old_set_is_refused() {
    let (app, token, csrf) = with_canned().await;
    let response = post(
        &app,
        &token,
        &csrf,
        "/clients/scopes",
        &[("name", "old"), ("scope", "read")],
    )
    .await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    assert_eq!(response.headers()[LOCATION], "/clients");
    assert_eq!(
        response_flash(&response),
        Some("client: no live client named old".to_string())
    );
    assert!(app.admin.scopes_call_log().is_empty(), "no scopes call");
}

/// 12. An unknown name with a stale step-up is refused before the step-up: the
///     error flash, not the step-up redirect, and nothing is called.
#[tokio::test]
async fn an_unknown_name_with_a_stale_step_up_is_refused() {
    let (app, token, csrf) = with_canned().await;
    app.clock.advance(SignedDuration::from_secs(301));
    let response = post(
        &app,
        &token,
        &csrf,
        "/clients/scopes",
        &[("name", "ghost"), ("scope", "read")],
    )
    .await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    assert_eq!(response.headers()[LOCATION], "/clients");
    assert_eq!(
        response_flash(&response),
        Some("client: no live client named ghost".to_string())
    );
    assert!(app.admin.scopes_call_log().is_empty(), "no scopes call");
}

/// 15. a failed `clients()` read in the scopes POST
///     goes to the client's page like its other answers — the generic
///     sentence on it — and no scopes call is made.
#[tokio::test]
async fn a_failed_clients_read_in_scopes_goes_to_the_clients_page() {
    let (app, token, csrf) = with_canned().await;
    app.admin.set_fail(&["clients"]);
    let response = post(
        &app,
        &token,
        &csrf,
        "/clients/scopes",
        &[("name", "collector"), ("scope", "read")],
    )
    .await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    assert_eq!(response.headers()[LOCATION], "/clients/c/collector");
    assert_eq!(
        response_flash(&response),
        Some("Could not reach the store.".to_string())
    );
    assert!(app.admin.scopes_call_log().is_empty(), "no scopes call");
}

/// 13. a trust refused for a client revoked in another
///     tab lands on the list with the port's words — its page is the 404 —
///     and the lookup decides, never the text. Untrust too.
#[tokio::test]
async fn a_refused_trust_of_a_revoked_client_lands_on_the_list() {
    let (app, token, csrf) = with_canned().await;
    app.admin
        .canned_trust_client_reply(AdminReply::Refused("the client is revoked".into()));
    let trust = post(
        &app,
        &token,
        &csrf,
        "/clients/trust",
        &[("name", "old"), ("confirm", "yes")],
    )
    .await;
    assert_eq!(trust.status(), StatusCode::SEE_OTHER);
    assert_eq!(trust.headers()[LOCATION], "/clients");
    assert_eq!(
        response_flash(&trust),
        Some("the client is revoked".to_string())
    );
    let untrust = post(&app, &token, &csrf, "/clients/untrust", &[("name", "old")]).await;
    assert_eq!(untrust.status(), StatusCode::SEE_OTHER);
    assert_eq!(untrust.headers()[LOCATION], "/clients");
    assert_eq!(
        response_flash(&untrust),
        Some("the client is revoked".to_string())
    );
    assert_eq!(
        app.admin.trust_client_call_log(),
        vec![("old".to_string(), true), ("old".to_string(), false)],
        "the port was called once per POST"
    );
}

/// 13b. a refusal for a LIVE client lands on its page —
///     the lookup's other half. A handler that always went to the list would
///     pass test 13 and nothing else.
#[tokio::test]
async fn a_refused_trust_of_a_live_client_lands_on_its_page() {
    let (app, token, csrf) = with_canned().await;
    app.admin
        .canned_trust_client_reply(AdminReply::Refused("the owner must confirm".into()));
    let response = post(
        &app,
        &token,
        &csrf,
        "/clients/trust",
        &[("name", "collector"), ("confirm", "yes")],
    )
    .await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    assert_eq!(response.headers()[LOCATION], "/clients/c/collector");
    assert_eq!(
        response_flash(&response),
        Some("the owner must confirm".to_string())
    );
    assert_eq!(
        app.admin.trust_client_call_log(),
        vec![("collector".to_string(), true)],
        "the port was called once"
    );
}

/// 14. the empty scope set on a revoked name is the
///     "no live client" refusal on the list — the lookup comes first.
#[tokio::test]
async fn an_empty_set_on_a_revoked_name_is_the_no_live_client_refusal() {
    let (app, token, csrf) = with_canned().await;
    let response = post(&app, &token, &csrf, "/clients/scopes", &[("name", "old")]).await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    assert_eq!(response.headers()[LOCATION], "/clients");
    assert_eq!(
        response_flash(&response),
        Some("client: no live client named old".to_string())
    );
    assert!(app.admin.scopes_call_log().is_empty(), "no scopes call");
}

/// 13. A scope value that does not parse is 400 on the scopes POST and calls
///     nothing.
#[tokio::test]
async fn an_unparseable_scope_is_400() {
    let (app, token, csrf) = with_canned().await;
    let response = post(
        &app,
        &token,
        &csrf,
        "/clients/scopes",
        &[("name", "collector"), ("scope", "bogus")],
    )
    .await;
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    assert!(app.admin.scopes_call_log().is_empty(), "no scopes call");
}
