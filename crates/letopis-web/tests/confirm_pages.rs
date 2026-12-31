//! The confirm pages of: the question before what cannot be
//! undone or gives access — revoke a client, trust a client, trust a provider,
//! apply and restart. Each page names the thing from the looked-up record, keeps
//! the warning word for word, posts the action's own route with the hidden
//! `confirm=yes`, and goes through the step-up back to itself when the code has
//! run out. A GET changes nothing.

// Test code fails loudly on broken preconditions (same reason as the api tests' allow).
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "test code fails loudly on broken preconditions; R6's ban is for library code"
)]

mod support;

use std::collections::BTreeSet;

use axum::http::header::LOCATION;
use axum::http::{Method, StatusCode};
use jiff::SignedDuration;
use letopis_core::admin::{ClientView, ProviderView};
use letopis_core::api_client::Scope;
use letopis_testkit::fixtures;
use letopis_web::pages::settings::apply::APPLY_WARNING;
use support::{
    App, app, body_text, code_now, cookie_form, form_body, login, send, session_cookie_value,
};

/// The canned clients: collector is the untrusted live one, hermes the trusted
/// one, old the revoked one.
fn clients() -> Vec<ClientView> {
    vec![
        view("collector", false, &["collect", "read"], None),
        view("hermes", true, &["read"], None),
        view("old", false, &["read"], Some("2026-12-06T08:30:00Z")),
    ]
}

/// One canned client view: the scope texts parsed, the times via `fixtures::ts`.
fn view(name: &str, trusted: bool, scopes: &[&str], revoked: Option<&str>) -> ClientView {
    ClientView {
        name: name.to_string(),
        trusted,
        scopes: scopes
            .iter()
            .map(|scope| scope.parse::<Scope>().unwrap())
            .collect::<BTreeSet<Scope>>(),
        created_at: fixtures::ts("2026-12-07T10:00:00Z"),
        revoked_at: revoked.map(fixtures::ts),
        last_call: None,
    }
}

/// The canned providers: cloud is the untrusted one, home the trusted one.
fn providers() -> Vec<ProviderView> {
    vec![provider("cloud", false), provider("home", true)]
}

/// One canned provider view.
fn provider(name: &str, trusted: bool) -> ProviderView {
    ProviderView {
        name: name.to_string(),
        up: true,
        trusted,
        detail: None,
        local: false,
        host: Some("api.example.com".to_string()),
        model: Some("gpt-x".to_string()),
    }
}

/// The logged-in app with the canned clients and providers.
async fn canned() -> (App, String, String) {
    let app = app().await;
    app.admin.set_clients(Ok(clients()));
    app.admin.set_providers(Ok(providers()));
    let (token, csrf) = login(&app).await;
    (app, token, csrf)
}

/// A GET of `uri` with the session cookie: the status and the body.
async fn get(app: &App, token: &str, uri: &str) -> (StatusCode, String) {
    let response = send(&app.router, cookie_form(token, Method::GET, uri, "")).await;
    let status = response.status();
    (status, body_text(response).await)
}

/// The step-up of `next` with a fresh code: the rotated session and its csrf.
/// The step-up itself leads to `next` — that is where the user lands.
async fn step_up(app: &App, token: &str, csrf: &str, next: &str) -> (String, String) {
    app.clock.advance(SignedDuration::from_secs(30));
    let code = code_now(&app.clock);
    let response = send(
        &app.router,
        cookie_form(
            token,
            Method::POST,
            "/stepup",
            &form_body(&[("csrf", csrf), ("code", &code), ("next", next)]),
        ),
    )
    .await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    assert_eq!(
        response.headers()[LOCATION],
        next,
        "the step-up leads to next"
    );
    let fresh = session_cookie_value(&response).expect("the step-up rotated the cookie");
    let page = body_text(send(&app.router, cookie_form(&fresh, Method::GET, "/", "")).await).await;
    let csrf = support::csrf_of(&page).expect("the page carries the csrf token");
    (fresh, csrf)
}

/// The percent-encoding of a query's own text, as the step-up link carries it.
fn pct(text: &str) -> String {
    let mut out = String::new();
    for byte in text.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                out.push(byte as char);
            }
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

/// 1. Revoke asks first and names the client: the client page's Revoke… is a
///    link to the question (no button stands in the
///    row), the question names the client it looked up, and its form posts
///    the revoke route with the name from the record.
#[tokio::test]
async fn revoke_asks_first_and_names_the_client() {
    let (app, token, _csrf) = canned().await;
    let page = get(&app, &token, "/clients/c/collector").await.1;
    assert!(
        page.contains("href=\"/clients/revoke?name=collector\""),
        "{page}"
    );
    let (status, question) = get(&app, &token, "/clients/revoke?name=collector").await;
    assert_eq!(status, StatusCode::OK);
    assert!(
        question.contains("<h1>Revoke collector?</h1>"),
        "{question}"
    );
    assert!(
        question.contains("action=\"/clients/revoke\""),
        "{question}"
    );
    one_look(&question);
    assert!(
        question.contains("name=\"name\" value=\"collector\""),
        "{question}"
    );
    assert!(
        question.contains("name=\"confirm\" value=\"yes\""),
        "{question}"
    );
    // the question keeps both sentences.
    assert!(
        question.contains("Its token stops working at once. This cannot be undone."),
        "{question}"
    );
    assert!(question.contains(">Revoke</button>"), "{question}");
    // Cancel goes back to the client's page.
    assert!(
        question.contains("<a class=\"btn btn-quiet\" href=\"/clients/c/collector\">Cancel</a>"),
        "{question}"
    );
    assert!(
        app.admin.revoke_client_call_log().is_empty(),
        "nothing revoked"
    );
}

/// 2. Trusting a client says what it will see, word for word, and a client that
///    is already trusted is the 303 back to the list.
#[tokio::test]
async fn trusting_a_client_says_what_it_will_see() {
    let (app, token, _csrf) = canned().await;
    let (status, page) = get(&app, &token, "/clients/trust?name=collector").await;
    assert_eq!(status, StatusCode::OK);
    assert!(page.contains("<h1>Trust collector?</h1>"), "{page}");
    assert!(
        page.contains("this client may then be shown sensitive personal data"),
        "{page}"
    );
    assert!(page.contains("name=\"confirm\" value=\"yes\""), "{page}");
    assert!(page.contains("action=\"/clients/trust\""), "{page}");
    one_look(&page);
    // Cancel of the trust question goes back to the
    // client's page, like the revoke's.
    assert!(
        page.contains("<a class=\"btn btn-quiet\" href=\"/clients/c/collector\">Cancel</a>"),
        "{page}"
    );
    assert!(
        app.admin.trust_client_call_log().is_empty(),
        "nothing trusted"
    );
    let trusted = send(
        &app.router,
        cookie_form(&token, Method::GET, "/clients/trust?name=hermes", ""),
    )
    .await;
    assert_eq!(trusted.status(), StatusCode::SEE_OTHER);
    // the already-trusted note lands on the client's page.
    assert_eq!(trusted.headers()[LOCATION], "/clients/c/hermes");
    assert!(
        app.admin.trust_client_call_log().is_empty(),
        "nothing trusted"
    );
}

/// 3. Trusting a provider says what it will get, word for word, and names it.
#[tokio::test]
async fn trusting_a_provider_says_what_it_will_get() {
    let (app, token, _csrf) = canned().await;
    let (status, page) = get(&app, &token, "/trust/trust?provider=cloud").await;
    assert_eq!(status, StatusCode::OK);
    assert!(page.contains("<h1>Trust cloud?</h1>"), "{page}");
    assert!(
        page.contains("cloud may then receive sensitive personal data (health, money, identity …)"),
        "{page}"
    );
    assert!(page.contains("name=\"confirm\" value=\"yes\""), "{page}");
    assert!(page.contains("action=\"/trust/trust\""), "{page}");
    one_look(&page);
    // The way back leads to `/ai`, and the menu marks
    // "AI connections" as the page it stands under.
    assert!(
        page.contains("<a class=\"btn btn-quiet\" href=\"/ai\">Cancel</a>"),
        "{page}"
    );
    assert!(
        page.contains("<a href=\"/ai\" aria-current=\"page\">AI connections</a>"),
        "{page}"
    );
    assert!(app.admin.trust_call_log().is_empty(), "nothing trusted");
    let trusted = send(
        &app.router,
        cookie_form(&token, Method::GET, "/trust/trust?provider=home", ""),
    )
    .await;
    assert_eq!(trusted.status(), StatusCode::SEE_OTHER);
    assert_eq!(trusted.headers()[LOCATION], "/ai");
    assert!(app.admin.trust_call_log().is_empty(), "nothing trusted");
}

/// 4. Apply says what stops: the whole warning on the confirm page and the
///    hidden `confirm=yes`; the settings index's quiet link is the
///    link to it.
#[tokio::test]
async fn apply_says_what_stops() {
    let (app, token, csrf) = canned().await;
    let index = get(&app, &token, "/settings").await.1;
    assert!(index.contains("href=\"/settings/apply\""), "{index}");
    assert!(index.contains(">Restart Letopis…</a>"), "{index}");
    let (status, page) = get(&app, &token, "/settings/apply").await;
    assert_eq!(status, StatusCode::OK);
    assert!(page.contains("<h1>Restart Letopis?</h1>"), "{page}");
    assert!(page.contains(APPLY_WARNING), "{page}");
    assert!(page.contains("name=\"confirm\" value=\"yes\""), "{page}");
    assert!(page.contains("action=\"/settings/apply\""), "{page}");
    one_look(&page);
    assert_eq!(
        support::csrf_of(&page).as_deref(),
        Some(csrf.as_str()),
        "the form carries the session's token"
    );
    assert_eq!(app.admin.apply_call_log(), 0, "nothing applied");
}

/// 5. Without a fresh code the question comes back after it: the GET and the
///    POST both go through the step-up to the confirm page's own address, and
///    the page that follows the step-up is that question, with nothing changed.
#[tokio::test]
async fn without_a_fresh_code_the_question_comes_back_after_it() {
    let (app, token, csrf) = canned().await;
    let mut token = token;
    let mut csrf = csrf;
    let questions = [
        (
            "/clients/trust",
            "name=collector",
            "Trust collector?",
            vec![("name", "collector")],
        ),
        (
            "/trust/trust",
            "provider=cloud",
            "Trust cloud?",
            vec![("provider", "cloud")],
        ),
        ("/settings/apply", "", "Restart Letopis?", Vec::new()),
    ];
    for (path, query, heading, fields) in questions {
        // The code has run out again before every question: each round starts
        // from a session that is not stepped up.
        app.clock.advance(SignedDuration::from_secs(301));
        let uri = if query.is_empty() {
            path.to_string()
        } else {
            format!("{path}?{query}")
        };
        let back_to_stepup = format!("/stepup?next={}", pct(&uri));
        // The GET of the question with the code run out: the step-up, and the
        // question's own address as the way back to it.
        let stale = send(&app.router, cookie_form(&token, Method::GET, &uri, "")).await;
        assert_eq!(stale.status(), StatusCode::SEE_OTHER, "{path}");
        assert_eq!(stale.headers()[LOCATION], back_to_stepup, "{path}");
        let mut body: Vec<(&str, &str)> = vec![("csrf", &csrf), ("confirm", "yes")];
        body.extend_from_slice(&fields);
        let response = send(
            &app.router,
            cookie_form(&token, Method::POST, path, &form_body(&body)),
        )
        .await;
        assert_eq!(response.status(), StatusCode::SEE_OTHER, "{path}");
        let next = response
            .headers()
            .get(LOCATION)
            .and_then(|value| value.to_str().ok())
            .unwrap_or_default()
            .to_string();
        assert_eq!(next, back_to_stepup, "{path}");
        let (fresh, fresh_csrf) = step_up(&app, &token, &csrf, &uri).await;
        token = fresh;
        csrf = fresh_csrf;
        let (status, page) = get(&app, &token, &uri).await;
        assert_eq!(status, StatusCode::OK, "{path}");
        assert!(
            page.contains(&format!("<h1>{heading}</h1>")),
            "{path}: {page}"
        );
    }
    assert!(
        app.admin.trust_client_call_log().is_empty()
            && app.admin.trust_call_log().is_empty()
            && app.admin.apply_call_log() == 0,
        "nothing changed"
    );
}

/// 6. A GET never changes anything: all four pages, with a fresh code, leave
///    every changing call's log empty.
#[tokio::test]
async fn a_get_never_changes_anything() {
    let (app, token, _csrf) = canned().await;
    for uri in [
        "/clients/revoke?name=collector",
        "/clients/trust?name=collector",
        "/trust/trust?provider=cloud",
        "/settings/apply",
    ] {
        let (status, _) = get(&app, &token, uri).await;
        assert_eq!(status, StatusCode::OK, "{uri}");
    }
    assert!(
        app.admin.revoke_client_call_log().is_empty(),
        "nothing revoked"
    );
    assert!(
        app.admin.trust_client_call_log().is_empty(),
        "no client trusted"
    );
    assert!(app.admin.trust_call_log().is_empty(), "no provider trusted");
    assert_eq!(app.admin.apply_call_log(), 0, "nothing applied");
}

/// 7. An unknown name is not found: no client, a revoked one, a name over the
///    cap and a provider that is not there are all the 404, and the name never
///    reaches the page.
#[tokio::test]
async fn an_unknown_name_is_not_found() {
    let (app, token, _csrf) = canned().await;
    let long = "a".repeat(41);
    for uri in [
        "/clients/trust?name=ghost".to_string(),
        "/clients/revoke?name=ghost".to_string(),
        "/clients/trust?name=old".to_string(),
        format!("/clients/trust?name={long}"),
        "/trust/trust?provider=ghost".to_string(),
        "/trust/trust?provider=".to_string(),
    ] {
        let (status, page) = get(&app, &token, &uri).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{uri}");
        assert!(!page.contains(&long), "{uri}");
        assert!(!page.contains("ghost"), "{uri}");
    }
    assert!(
        app.admin.trust_client_call_log().is_empty(),
        "nothing trusted"
    );
    assert!(
        app.admin.revoke_client_call_log().is_empty(),
        "nothing revoked"
    );
    assert!(app.admin.trust_call_log().is_empty(), "nothing trusted");
}

/// 8. The step-up's `next` stays under the 200 bytes [`safe_next`] keeps: a
///    provider name that would push the confirm page's address over it falls
///    back to `/ai`, where the user can still act.
#[tokio::test]
async fn a_next_over_the_caps_length_falls_back_to_the_list() {
    let app = app().await;
    let long = "é".repeat(64);
    app.admin.set_providers(Ok(vec![provider(&long, false)]));
    let (token, csrf) = login(&app).await;
    app.clock.advance(SignedDuration::from_secs(301));
    let response = send(
        &app.router,
        cookie_form(
            &token,
            Method::POST,
            "/trust/trust",
            &form_body(&[("csrf", &csrf), ("provider", &long), ("confirm", "yes")]),
        ),
    )
    .await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    assert_eq!(response.headers()[LOCATION], "/stepup?next=%2Fai");
    assert!(app.admin.trust_call_log().is_empty(), "nothing trusted");
}

/// The one look the four confirm pages share: the
/// warning in its own paragraph, the action's button with the quiet Cancel link
/// on one row, and no page rule of another page's riding along.
fn one_look(page: &str) {
    assert!(page.contains("<p class=\"confirm-text\">"), "{page}");
    assert!(page.contains("<div class=\"confirm-actions\">"), "{page}");
    assert!(page.contains("<a class=\"btn btn-quiet\" href="), "{page}");
    assert!(!page.contains("client-form"), "{page}");
    assert!(!page.contains("trust-form"), "{page}");
    assert!(!page.contains("setting-apply"), "{page}");
}
