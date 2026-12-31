//! The settings edit tests: the controls follow the value type, the
//! set POST sends the port what it should and nothing it should not, results are
//! flash redirects, secrets and plugin paths are refused without a call, and the
//! log never carries a typed value.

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
use letopis_core::admin::{
    AdminReply, BootstrapKind, KeyLayer, KeyView, SectionSource, SectionView, SettingsDone,
    ValueKind, ValueType,
};
use letopis_core::ids::ChangeId;
use std::str::FromStr;
use support::{App, app, body_text, cookie_form, form_body, login, send};

/// One canned key, every field the page reads.
fn key(
    path: &str,
    value: &str,
    kind: ValueKind,
    layer: KeyLayer,
    ty: ValueType,
    items: &[&str],
) -> KeyView {
    KeyView {
        path: path.to_string(),
        value: value.to_string(),
        kind,
        layer,
        ty,
        items: items.iter().map(|item| item.to_string()).collect(),
    }
}

/// One canned section.
fn section(
    name: &str,
    source: SectionSource,
    bootstrap: BootstrapKind,
    keys: Vec<KeyView>,
) -> SectionView {
    SectionView {
        name: name.to_string(),
        source,
        bootstrap,
        keys,
    }
}

/// The canned sections: a string and a file-only one, a bool, a number, a list
/// and a complex, a reference and a hidden secret, an env-decided key and a whole
/// bootstrap section with no keys.
fn canned() -> Vec<SectionView> {
    vec![
        section(
            "general",
            SectionSource::DbAndFile,
            BootstrapKind::No,
            vec![
                key(
                    "general.name",
                    "letopis",
                    ValueKind::Plain,
                    KeyLayer::Db,
                    ValueType::Text,
                    &[],
                ),
                key(
                    "general.time_zone",
                    "UTC",
                    ValueKind::Plain,
                    KeyLayer::File,
                    ValueType::Text,
                    &[],
                ),
            ],
        ),
        section(
            "flags",
            SectionSource::Db,
            BootstrapKind::No,
            vec![key(
                "flags.notify",
                "true",
                ValueKind::Plain,
                KeyLayer::Db,
                ValueType::Bool,
                &[],
            )],
        ),
        section(
            "limits",
            SectionSource::Db,
            BootstrapKind::No,
            vec![key(
                "limits.max_items",
                "30",
                ValueKind::Plain,
                KeyLayer::Db,
                ValueType::Number,
                &[],
            )],
        ),
        section(
            "vault",
            SectionSource::Db,
            BootstrapKind::No,
            vec![
                key(
                    "vault.exclude",
                    "[\"drafts\"]",
                    ValueKind::Plain,
                    KeyLayer::Db,
                    ValueType::List,
                    &["drafts"],
                ),
                key(
                    "vault.meta",
                    "[{ x = 1 }]",
                    ValueKind::Plain,
                    KeyLayer::Db,
                    ValueType::Complex,
                    &[],
                ),
            ],
        ),
        section(
            "tokens",
            SectionSource::File,
            BootstrapKind::No,
            vec![
                key(
                    "tokens.token",
                    "secret:discord_token",
                    ValueKind::Reference,
                    KeyLayer::File,
                    ValueType::Text,
                    &[],
                ),
                key(
                    "tokens.backup",
                    "<literal hidden>",
                    ValueKind::Hidden,
                    KeyLayer::File,
                    ValueType::Text,
                    &[],
                ),
            ],
        ),
        section(
            "providers",
            SectionSource::Db,
            BootstrapKind::No,
            vec![key(
                "providers.codex.timeout",
                "30",
                ValueKind::Plain,
                KeyLayer::Env,
                ValueType::Number,
                &[],
            )],
        ),
        section(
            "plugins",
            SectionSource::Db,
            BootstrapKind::No,
            vec![key(
                "plugins.finance.enabled",
                "false",
                ValueKind::Plain,
                KeyLayer::Db,
                ValueType::Bool,
                &[],
            )],
        ),
        section(
            "database",
            SectionSource::File,
            BootstrapKind::Whole,
            Vec::new(),
        ),
    ]
}

/// The app with the canned sections, logged in; the token and the CSRF token.
async fn canned_app() -> (App, String, String) {
    let app = app().await;
    app.admin.set_sections(Ok(canned()));
    let (token, csrf) = login(&app).await;
    (app, token, csrf)
}

/// A `POST /settings/set` with the fields, the session cookie and the origin the
/// tests send through.
async fn post_set(app: &App, token: &str, csrf: &str, fields: &[(&str, &str)]) -> Response {
    let mut all: Vec<(&str, &str)> = vec![("csrf", csrf)];
    all.extend_from_slice(fields);
    send(
        &app.router,
        cookie_form(token, Method::POST, "/settings/set", &form_body(&all)),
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

/// Follow a flash redirect: GET its `Location` carrying the session and the new
/// flash cookie; the body of that page.
async fn follow_flash(app: &App, token: &str, response: Response) -> String {
    let location = response
        .headers()
        .get(LOCATION)
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default()
        .to_string();
    let cookie = flash_cookie_value(&response).unwrap_or_default();
    let request = Request::builder()
        .method(Method::GET)
        .uri(&location)
        .header(
            COOKIE,
            format!("__Host-letopis_session={token}; __Host-letopis_flash={cookie}"),
        )
        .body(Body::empty())
        .unwrap();
    body_text(send(&app.router, request).await).await
}

/// 1. The control follows the value type: a bool a `<select>`
///    labelled On / Off with its current option selected, a number and a string
///    a text input carrying the value (the number one with `inputmode="decimal"`),
///    a list a `<textarea>` with the TOML array text, a complex value read-only
///    text pointing at the command line — no form.
#[tokio::test]
async fn controls_follow_the_value_type() {
    let (app, token, _csrf) = canned_app().await;
    let text = body_text(
        send(
            &app.router,
            cookie_form(&token, Method::GET, "/settings/flags", ""),
        )
        .await,
    )
    .await;
    assert!(
        text.contains("<select name=\"value\" aria-label=\"flags.notify\">"),
        "{text}"
    );
    assert!(text.contains("value=\"true\" selected"), "{text}");
    assert!(!text.contains("value=\"false\" selected"), "{text}");
    assert!(text.contains(">On</option>"), "{text}");
    assert!(text.contains(">Off</option>"), "{text}");
    let text = body_text(
        send(
            &app.router,
            cookie_form(&token, Method::GET, "/settings/limits", ""),
        )
        .await,
    )
    .await;
    assert!(
        text.contains(
            "<input type=\"text\" name=\"value\" aria-label=\"limits.max_items\" inputmode=\"decimal\" value=\"30\">"
        ),
        "{text}"
    );
    let text = body_text(
        send(
            &app.router,
            cookie_form(&token, Method::GET, "/settings/general", ""),
        )
        .await,
    )
    .await;
    assert!(
        text.contains(
            "<input type=\"text\" name=\"value\" aria-label=\"general.name\" value=\"letopis\">"
        ),
        "{text}"
    );
    let text = body_text(
        send(
            &app.router,
            cookie_form(&token, Method::GET, "/settings/vault", ""),
        )
        .await,
    )
    .await;
    assert!(text.contains("<textarea name=\"value\""), "{text}");
    assert!(text.contains("[&quot;drafts&quot;]"), "{text}");
    assert!(text.contains("letopis settings set"), "{text}");
    // The complex key's own entry offers no edit form: only the quiet removal,
    // for a key saved here.
    let meta_entry = text
        .split("<span class=\"setting-name\">meta</span>")
        .nth(1)
        .map(|rest| rest.split("</section>").next().unwrap_or(rest))
        .unwrap_or_default()
        .to_string();
    assert!(
        !meta_entry.contains("action=\"/settings/set\""),
        "{meta_entry}"
    );
}

/// 2. Env entries and bootstrap sections offer no control: no edit form on the
///    env-decided key's page, none on the whole-bootstrap section's page.
#[tokio::test]
async fn env_entries_and_bootstrap_sections_have_no_control() {
    let (app, token, _csrf) = canned_app().await;
    let text = body_text(
        send(
            &app.router,
            cookie_form(&token, Method::GET, "/settings/providers", ""),
        )
        .await,
    )
    .await;
    assert!(!text.contains("name=\"path\""), "{text}");
    assert!(
        text.contains("set by the environment; can't be changed here"),
        "{text}"
    );
    let text = body_text(
        send(
            &app.router,
            cookie_form(&token, Method::GET, "/settings/database", ""),
        )
        .await,
    )
    .await;
    assert!(!text.contains("name=\"path\""), "{text}");
    assert!(!text.contains("<select"), "{text}");
}

/// 3. A hidden key renders an EMPTY text input with the placeholder, never a
///    value; a reference input is pre-filled with its reference.
#[tokio::test]
async fn a_hidden_key_has_an_empty_input_with_a_placeholder() {
    let (app, token, _csrf) = canned_app().await;
    let text = body_text(
        send(
            &app.router,
            cookie_form(&token, Method::GET, "/settings/tokens", ""),
        )
        .await,
    )
    .await;
    assert!(
        text.contains("<input type=\"text\" name=\"value\" aria-label=\"tokens.backup\" placeholder=\"&lt;literal hidden&gt;\">"),
        "{text}"
    );
    assert!(
        text.contains("<input type=\"text\" name=\"value\" aria-label=\"tokens.token\" value=\"secret:discord_token\">"),
        "{text}"
    );
    assert!(!text.contains("value=\"&lt;literal hidden&gt;\""), "{text}");
}

/// 3b. Every value control on the page carries an aria-label with the key's
///     full path (b): the edit inputs, the bool selects and the
///     list textareas have no visible label of their own. The add-a-key form's
///     value field keeps its visible label and is the one exception.
#[tokio::test]
async fn every_value_control_has_an_aria_label() {
    let (app, token, _csrf) = canned_app().await;
    for section in ["general", "flags", "limits", "vault", "tokens", "plugins"] {
        let text = body_text(
            send(
                &app.router,
                cookie_form(&token, Method::GET, &format!("/settings/{section}"), ""),
            )
            .await,
        )
        .await;
        let mut rest = text.as_str();
        let mut checked = 0;
        while let Some((before, after)) = rest.split_once("name=\"value\"") {
            let tag_start = before.rfind('<').unwrap_or(0);
            let tag_end = after.find('>').unwrap_or(0);
            let tag = format!(
                "{}name=\"value\"{}",
                &before[tag_start..],
                &after[..tag_end]
            );
            if !tag.contains("id=\"add-value\"") {
                assert!(
                    tag.contains("aria-label=\""),
                    "no aria-label in {tag:?} on /settings/{section}"
                );
            }
            checked += 1;
            rest = after;
        }
        assert!(checked > 0, "/settings/{section} has no value control");
    }
}

/// 4. Values in attributes are escaped: a string value `"><script>x</script>`
///    never appears raw, inside the input's `value` attribute either.
#[tokio::test]
async fn values_in_attributes_are_escaped() {
    let app = app().await;
    app.admin.set_sections(Ok(vec![section(
        "weird",
        SectionSource::Db,
        BootstrapKind::No,
        vec![key(
            "weird.note",
            "\"><script>x</script>",
            ValueKind::Plain,
            KeyLayer::Db,
            ValueType::Text,
            &[],
        )],
    )]));
    let (token, _csrf) = login(&app).await;
    let text = body_text(
        send(
            &app.router,
            cookie_form(&token, Method::GET, "/settings/weird", ""),
        )
        .await,
    )
    .await;
    assert!(!text.contains("\"><script>"), "{text}");
    assert!(
        text.contains("value=\"&quot;&gt;&lt;script&gt;x&lt;/script&gt;\""),
        "{text}"
    );
}

/// 5. A string keeps its type: the value `123` for a string entry reaches the
///    port as the raw text `"123"`, quoted, so the CLI's reader keeps it a string.
#[tokio::test]
async fn a_string_keeps_its_type() {
    let (app, token, csrf) = canned_app().await;
    let response = post_set(
        &app,
        &token,
        &csrf,
        &[
            ("path", "general.name"),
            ("kind", "string"),
            ("value", "123"),
        ],
    )
    .await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    assert_eq!(response.headers()[LOCATION], "/settings/general");
    assert_eq!(
        app.admin.set_call_log(),
        vec![("general.name".to_string(), "\"123\"".to_string())]
    );
}

/// 6. Bool, number and array reach the port raw: `true`, `42` and `[1, 2]` as
///    typed.
#[tokio::test]
async fn bool_number_and_array_reach_the_port_raw() {
    let (app, token, csrf) = canned_app().await;
    for (path, kind, value) in [
        ("flags.notify", "bool", "true"),
        ("limits.max_items", "number", "42"),
        ("vault.exclude", "array", "[1, 2]"),
    ] {
        let response = post_set(
            &app,
            &token,
            &csrf,
            &[("path", path), ("kind", kind), ("value", value)],
        )
        .await;
        assert_eq!(response.status(), StatusCode::SEE_OTHER, "{path}");
    }
    assert_eq!(
        app.admin.set_call_log(),
        vec![
            ("flags.notify".to_string(), "true".to_string()),
            ("limits.max_items".to_string(), "42".to_string()),
            ("vault.exclude".to_string(), "[1, 2]".to_string()),
        ]
    );
}

/// 7. A bad bool or an unknown kind is 400; a bad number or array is a flash
///    error — in both cases the port is not called.
#[tokio::test]
async fn a_bad_bool_or_kind_is_400_and_a_bad_number_or_array_is_a_flash_error_without_a_call() {
    let (app, token, csrf) = canned_app().await;
    let bad_bool = post_set(
        &app,
        &token,
        &csrf,
        &[("path", "flags.notify"), ("kind", "bool"), ("value", "yes")],
    )
    .await;
    assert_eq!(bad_bool.status(), StatusCode::BAD_REQUEST);
    let bad_kind = post_set(
        &app,
        &token,
        &csrf,
        &[("path", "general.name"), ("kind", "weird"), ("value", "x")],
    )
    .await;
    assert_eq!(bad_kind.status(), StatusCode::BAD_REQUEST);
    assert_eq!(app.admin.set_call_log().len(), 0);
    let bad_number = post_set(
        &app,
        &token,
        &csrf,
        &[
            ("path", "limits.max_items"),
            ("kind", "number"),
            ("value", "abc"),
        ],
    )
    .await;
    assert_eq!(bad_number.status(), StatusCode::SEE_OTHER);
    assert_eq!(
        response_flash(&bad_number),
        Some("That is not a number.".to_string())
    );
    let bad_array = post_set(
        &app,
        &token,
        &csrf,
        &[
            ("path", "vault.exclude"),
            ("kind", "array"),
            ("value", "1,2"),
        ],
    )
    .await;
    assert_eq!(bad_array.status(), StatusCode::SEE_OTHER);
    assert!(
        response_flash(&bad_array)
            .unwrap_or_default()
            .contains("not a TOML array")
    );
    assert_eq!(app.admin.set_call_log().len(), 0);
}

/// The flash cookie's decoded text from a response, via the crate's own reader.
fn response_flash(response: &Response) -> Option<String> {
    let value = flash_cookie_value(response)?;
    let mut headers = axum::http::HeaderMap::new();
    headers.insert(
        COOKIE,
        axum::http::HeaderValue::from_str(&format!("__Host-letopis_flash={value}")).ok()?,
    );
    let flash = letopis_web::flash::read(&headers)?;
    Some(flash.text)
}

/// 8. A refusal is shown as an error flash: 303 back to the section, the port's
///    text on the next GET, escaped and never altered.
#[tokio::test]
async fn a_refusal_is_shown_as_an_error_flash() {
    let (app, token, csrf) = canned_app().await;
    app.admin
        .canned_set_reply(AdminReply::Refused("no way <b>not</b>".into()));
    let response = post_set(
        &app,
        &token,
        &csrf,
        &[("path", "general.name"), ("kind", "string"), ("value", "x")],
    )
    .await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    assert_eq!(response.headers()[LOCATION], "/settings/general");
    assert_eq!(
        response_flash(&response),
        Some("no way <b>not</b>".to_string())
    );
    let text = follow_flash(&app, &token, response).await;
    assert!(text.contains("no way &lt;b&gt;not&lt;/b&gt;"), "{text}");
    assert!(
        text.contains("<div class=\"msg msg-error msg-in\" role=\"alert\">"),
        "{text}"
    );
}

/// 9. Success flashes the port's text: 303, an ok flash, the text on the next
///    GET.
#[tokio::test]
async fn success_flashes_the_ports_text() {
    let (app, token, csrf) = canned_app().await;
    app.admin.canned_set_reply(AdminReply::Done(SettingsDone {
        text: "set general.name (change abcd1234). It takes effect after a restart.".into(),
        change: None,
    }));
    let response = post_set(
        &app,
        &token,
        &csrf,
        &[("path", "general.name"), ("kind", "string"), ("value", "x")],
    )
    .await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    assert_eq!(response.headers()[LOCATION], "/settings/general");
    let text = follow_flash(&app, &token, response).await;
    assert!(
        text.contains("set general.name (change abcd1234). It takes effect after a restart."),
        "{text}"
    );
    assert!(
        text.contains("<div class=\"msg msg-ok msg-in\" role=\"status\">"),
        "{text}"
    );
}

/// 9b. a write that logged a row carries it as the flash cookie's
///     undo part, and the message on the section page offers Undo for it — the
///     session's token, the fixed route, the id from the typed part. A write
///     that logged no row carries no part and offers no Undo.
#[tokio::test]
async fn a_written_setting_offers_undo_with_its_row() {
    let (app, token, csrf) = canned_app().await;
    let id = "019b2c6e-7b0a-7c5d-8e4f-a1b2c3d4e5f6";
    app.admin.canned_set_reply(AdminReply::Done(SettingsDone {
        text: "set general.name (change abcd1234). It takes effect after a restart.".into(),
        change: Some(ChangeId::from_str(id).unwrap().0),
    }));
    let response = post_set(
        &app,
        &token,
        &csrf,
        &[("path", "general.name"), ("kind", "string"), ("value", "x")],
    )
    .await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    let cookie = flash_cookie_value(&response).expect("the flash cookie");
    assert!(cookie.contains(&format!("!setting:{id}")), "{cookie}");
    let text = follow_flash(&app, &token, response).await;
    assert!(text.contains("action=\"/settings/undo\""), "{text}");
    assert!(
        text.contains(&format!("name=\"change\" value=\"{id}\"")),
        "{text}"
    );
    assert!(text.contains("msg-action"), "{text}");
    // A write that logged no row: no undo part, no Undo form.
    app.admin.canned_set_reply(AdminReply::Done(SettingsDone {
        text: "set general.name; nothing written".into(),
        change: None,
    }));
    let response = post_set(
        &app,
        &token,
        &csrf,
        &[("path", "general.name"), ("kind", "string"), ("value", "x")],
    )
    .await;
    let cookie = flash_cookie_value(&response).expect("the flash cookie");
    assert!(!cookie.contains('!'), "{cookie}");
    let text = follow_flash(&app, &token, response).await;
    assert!(!text.contains("msg-action"), "{text}");
}

/// 9c. an unset that logged a row offers Undo too — the
///     cookie holds `!setting:<id>` and the followed page's message carries the
///     `/settings/undo` form with that id.
#[tokio::test]
async fn an_unset_offers_undo_with_its_row() {
    let (app, token, csrf) = canned_app().await;
    let id = "019b2c6e-7b0a-7c5d-8e4f-a1b2c3d4e5f6";
    app.admin.canned_unset_reply(AdminReply::Done(SettingsDone {
        text: "unset general.name (change abcd1234). It takes effect after a restart.".into(),
        change: Some(ChangeId::from_str(id).unwrap().0),
    }));
    let response = post_unset(&app, &token, &csrf, &[("path", "general.name")]).await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    let cookie = flash_cookie_value(&response).expect("the flash cookie");
    assert!(cookie.contains(&format!("!setting:{id}")), "{cookie}");
    let text = follow_flash(&app, &token, response).await;
    assert!(text.contains("action=\"/settings/undo\""), "{text}");
    assert!(
        text.contains(&format!("name=\"change\" value=\"{id}\"")),
        "{text}"
    );
}

/// One quoted value of `block` after `needle` — the test's own form reading: what the page's form carries, as it stands.
fn field_of(block: &str, needle: &str) -> String {
    block
        .split_once(needle)
        .map(|(_, rest)| {
            rest.split_once('"')
                .map_or("", |(value, _)| value)
                .to_string()
        })
        .unwrap_or_default()
}

/// 9d. pressing the Undo form as it stands — its action,
///     the csrf and the change id taken from the page — undoes the set:
///     `undo_setting` is called with that id, and the answer page carries the
///     undo's message with no new Undo.
#[tokio::test]
async fn pressing_the_undo_form_undoes_the_set() {
    let (app, token, csrf) = canned_app().await;
    let id = "019b2c6e-7b0a-7c5d-8e4f-a1b2c3d4e5f6";
    app.admin.canned_set_reply(AdminReply::Done(SettingsDone {
        text: "set general.name (change abcd1234). It takes effect after a restart.".into(),
        change: Some(ChangeId::from_str(id).unwrap().0),
    }));
    let response = post_set(
        &app,
        &token,
        &csrf,
        &[("path", "general.name"), ("kind", "string"), ("value", "x")],
    )
    .await;
    let page = follow_flash(&app, &token, response).await;
    // The form as it stands: its action, the csrf and the change id.
    let block = page
        .split_once("<div class=\"msg-action\">")
        .expect("the message's action box")
        .1
        .split_once("</div>")
        .expect("the form")
        .0;
    let action = field_of(block, "action=\"");
    let posted_csrf = field_of(block, "name=\"csrf\" value=\"");
    let change = field_of(block, "name=\"change\" value=\"");
    assert_eq!(action, "/settings/undo");
    let undo = send(
        &app.router,
        cookie_form(
            &token,
            Method::POST,
            &action,
            &form_body(&[("csrf", posted_csrf.as_str()), ("change", change.as_str())]),
        ),
    )
    .await;
    assert_eq!(undo.status(), StatusCode::SEE_OTHER);
    assert_eq!(undo.headers()[LOCATION], "/settings/history");
    assert_eq!(app.admin.undo_call_log(), vec![id.to_string()]);
    let text = follow_flash(&app, &token, undo).await;
    assert!(text.contains("undone"), "{text}");
    assert!(!text.contains("msg-action"), "no new Undo: {text}");
}

// Test 10 (the secret-literal log test) lives in `tests/settings_log.rs`: its
// log capture needs the handler's call sites to register under its own guard
// alone, which a one-test binary gives.

/// 11. A POST without a CSRF token is 403 and the port is not called.
#[tokio::test]
async fn a_post_without_a_csrf_token_is_403_and_the_port_is_not_called() {
    let (app, token, _csrf) = canned_app().await;
    let response = send(
        &app.router,
        cookie_form(
            &token,
            Method::POST,
            "/settings/set",
            &form_body(&[("path", "general.name"), ("kind", "string"), ("value", "x")]),
        ),
    )
    .await;
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    assert_eq!(app.admin.set_call_log().len(), 0);
}

/// 12. The trust guard's message is shown as it comes from the port, in the
///    error flash — the port's web wording.
#[tokio::test]
async fn the_trust_guard_message_is_shown_as_is() {
    let (app, token, csrf) = canned_app().await;
    app.admin.canned_set_reply(AdminReply::Refused(
        "that would make qwen trusted with sensitive data: trust it on the AI connections page"
            .into(),
    ));
    let response = post_set(
        &app,
        &token,
        &csrf,
        &[
            ("path", "providers.codex.timeout"),
            ("kind", "number"),
            ("value", "31"),
        ],
    )
    .await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    let text = follow_flash(&app, &token, response).await;
    assert!(
        text.contains("trust it on the AI connections page"),
        "{text}"
    );
}

/// 13. A plugin-enable path is refused without a call — `plugins.x.enabled` for
///    set and unset; `plugins.x.enabled.y` and `plugins.x.version` are passed
///    through.
#[tokio::test]
async fn a_plugin_enabled_path_is_refused_without_a_call() {
    let (app, token, csrf) = canned_app().await;
    let response = post_set(
        &app,
        &token,
        &csrf,
        &[
            ("path", "plugins.x.enabled"),
            ("kind", "bool"),
            ("value", "true"),
        ],
    )
    .await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    assert_eq!(
        response_flash(&response),
        Some("Enable and disable plugins on the Plugins page.".to_string())
    );
    assert_eq!(app.admin.set_call_log().len(), 0);
    for path in ["plugins.x.enabled.y", "plugins.x.version"] {
        let response = post_set(
            &app,
            &token,
            &csrf,
            &[("path", path), ("kind", "string"), ("value", "v")],
        )
        .await;
        assert_eq!(response.status(), StatusCode::SEE_OTHER, "{path}");
    }
    let log = app.admin.set_call_log();
    assert_eq!(log.len(), 2, "{log:?}");
    assert_eq!(log[0].0, "plugins.x.enabled.y");
    assert_eq!(log[1].0, "plugins.x.version");
    let refused = post_unset(&app, &token, &csrf, &[("path", "plugins.x.enabled")]).await;
    assert_eq!(refused.status(), StatusCode::SEE_OTHER);
    assert_eq!(
        response_flash(&refused),
        Some("Enable and disable plugins on the Plugins page.".to_string())
    );
    assert_eq!(app.admin.unset_call_log().len(), 0);
    let passed = post_unset(&app, &token, &csrf, &[("path", "plugins.x.enabled.y")]).await;
    assert_eq!(passed.status(), StatusCode::SEE_OTHER);
    assert_eq!(
        app.admin.unset_call_log(),
        vec!["plugins.x.enabled.y".to_string()]
    );
}

/// 14. The section page percent-encodes its own name in the page path: a section
///     named `a b` posts back to `/settings/a%20b` in the toggle's `next`.
#[tokio::test]
async fn the_section_page_encodes_its_own_name() {
    let app = app().await;
    app.admin.set_sections(Ok(vec![section(
        "a b",
        SectionSource::Db,
        BootstrapKind::No,
        vec![key(
            "a b.note",
            "x",
            ValueKind::Plain,
            KeyLayer::Db,
            ValueType::Text,
            &[],
        )],
    )]));
    let (token, _csrf) = login(&app).await;
    let text = body_text(
        send(
            &app.router,
            cookie_form(&token, Method::GET, "/settings/a%20b", ""),
        )
        .await,
    )
    .await;
    assert!(
        text.contains("name=\"next\" value=\"/settings/a%20b\""),
        "{text}"
    );
    assert!(!text.contains("/settings/a b"), "{text}");
}

/// A `POST /settings/unset` with the fields, the session cookie and the origin
/// the tests send through.
async fn post_unset(app: &App, token: &str, csrf: &str, fields: &[(&str, &str)]) -> Response {
    let mut all: Vec<(&str, &str)> = vec![("csrf", csrf)];
    all.extend_from_slice(fields);
    send(
        &app.router,
        cookie_form(token, Method::POST, "/settings/unset", &form_body(&all)),
    )
    .await
}

/// 15. Only stored entries have an unset button: the layer-`db` keys carry the
///     unset form, the file-only and env-decided keys carry none.
#[tokio::test]
async fn only_stored_entries_have_an_unset_button() {
    let (app, token, _csrf) = canned_app().await;
    let general = body_text(
        send(
            &app.router,
            cookie_form(&token, Method::GET, "/settings/general", ""),
        )
        .await,
    )
    .await;
    assert_eq!(
        general.matches("action=\"/settings/unset\"").count(),
        1,
        "one stored key, one unset form"
    );
    assert!(
        general.contains("name=\"path\" value=\"general.name\""),
        "{general}"
    );
    let flags = body_text(
        send(
            &app.router,
            cookie_form(&token, Method::GET, "/settings/flags", ""),
        )
        .await,
    )
    .await;
    assert_eq!(
        flags.matches("action=\"/settings/unset\"").count(),
        1,
        "{flags}"
    );
    let tokens = body_text(
        send(
            &app.router,
            cookie_form(&token, Method::GET, "/settings/tokens", ""),
        )
        .await,
    )
    .await;
    assert_eq!(
        tokens.matches("action=\"/settings/unset\"").count(),
        0,
        "{tokens}"
    );
    let providers = body_text(
        send(
            &app.router,
            cookie_form(&token, Method::GET, "/settings/providers", ""),
        )
        .await,
    )
    .await;
    assert_eq!(
        providers.matches("action=\"/settings/unset\"").count(),
        0,
        "{providers}"
    );
}

/// 16. Unset calls the port and flashes: 303 to the section, the path in the
///     port's log, the port's text as an ok flash.
#[tokio::test]
async fn unset_calls_the_port_and_flashes() {
    let (app, token, csrf) = canned_app().await;
    app.admin.canned_unset_reply(AdminReply::Done(SettingsDone {
        text: "unset general.name (change abcd1234). It takes effect after a restart.".into(),
        change: None,
    }));
    let response = post_unset(&app, &token, &csrf, &[("path", "general.name")]).await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    assert_eq!(response.headers()[LOCATION], "/settings/general");
    assert_eq!(app.admin.unset_call_log(), vec!["general.name".to_string()]);
    let text = follow_flash(&app, &token, response).await;
    assert!(
        text.contains("unset general.name (change abcd1234). It takes effect after a restart."),
        "{text}"
    );
    assert!(
        text.contains("<div class=\"msg msg-ok msg-in\" role=\"status\">"),
        "{text}"
    );
}

/// 17. Unsetting a file-only value flashes the port's note: an ordinary `Done`
///     reply, shown as an ok flash.
#[tokio::test]
async fn unset_of_a_file_only_value_flashes_the_ports_note() {
    let (app, token, csrf) = canned_app().await;
    app.admin.canned_unset_reply(AdminReply::Done(SettingsDone {
        text: "general.time_zone is only in the file; nothing to unset".into(),
        change: None,
    }));
    let response = post_unset(&app, &token, &csrf, &[("path", "general.time_zone")]).await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    assert_eq!(
        app.admin.unset_call_log(),
        vec!["general.time_zone".to_string()]
    );
    let text = follow_flash(&app, &token, response).await;
    assert!(
        text.contains("general.time_zone is only in the file; nothing to unset"),
        "{text}"
    );
}

/// 18. Unset needs the CSRF token: missing is 403 and the port is not called.
#[tokio::test]
async fn unset_needs_csrf() {
    let (app, token, _csrf) = canned_app().await;
    let response = send(
        &app.router,
        cookie_form(
            &token,
            Method::POST,
            "/settings/unset",
            &form_body(&[("path", "general.name")]),
        ),
    )
    .await;
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    assert_eq!(app.admin.unset_call_log().len(), 0);
}

/// A `POST /settings/set` with the add-key form's fields.
async fn post_add(
    app: &App,
    token: &str,
    csrf: &str,
    section: &str,
    key: &str,
    value: &str,
) -> Response {
    send(
        &app.router,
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
        ),
    )
    .await
}

/// 19. Add a key: the form sends `"<section>.<key>"` and the raw value — the
///     port reads it like the command line reads it.
#[tokio::test]
async fn add_key_sends_section_dot_key_and_the_raw_value() {
    let (app, token, csrf) = canned_app().await;
    let response = post_add(&app, &token, &csrf, "general", "extra.note", "hello world").await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    assert_eq!(
        app.admin.set_call_log(),
        vec![("general.extra.note".to_string(), "hello world".to_string())]
    );
}

/// 19b. the add path keeps its Undo — a `Done` with a
///      change log row's id answers `303` to the section with the flash's undo
///      part, like the edit path, and the followed page offers Undo for that
///      row.
#[tokio::test]
async fn the_add_path_keeps_its_undo() {
    let (app, token, csrf) = canned_app().await;
    let id = "019b2c6e-7b0a-7c5d-8e4f-a1b2c3d4e5f6";
    app.admin.canned_set_reply(AdminReply::Done(SettingsDone {
        text: "set general.extra (change abcd1234). It takes effect after a restart.".into(),
        change: Some(ChangeId::from_str(id).unwrap().0),
    }));
    let response = post_add(&app, &token, &csrf, "general", "extra", "v").await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    assert_eq!(response.headers()[LOCATION], "/settings/general");
    let cookie = flash_cookie_value(&response).expect("the flash cookie");
    assert!(cookie.contains(&format!("!setting:{id}")), "{cookie}");
    let text = follow_flash(&app, &token, response).await;
    assert!(text.contains("action=\"/settings/undo\""), "{text}");
    assert!(
        text.contains(&format!("name=\"change\" value=\"{id}\"")),
        "{text}"
    );
}

/// 20. A key with bad characters or empty segments comes back on the section
///     page at 400 with the message at the key field and the port is not called: `a..b`, `.x`, `x y`, `a/b`. An empty key is not here: it
///     comes back the same way with "Type a key first." (20b).
#[tokio::test]
async fn a_key_with_bad_characters_or_empty_segments_is_400() {
    let (app, token, csrf) = canned_app().await;
    for key in ["a..b", ".x", "x y", "a/b"] {
        let response = post_add(&app, &token, &csrf, "general", key, "v").await;
        assert_eq!(response.status(), StatusCode::BAD_REQUEST, "{key:?}");
        let text = body_text(response).await;
        assert!(
            text.contains("Letters, digits, - and _ only, in dotted parts."),
            "{key}: {text}"
        );
        assert!(
            text.contains(&format!("value=\"{key}\"")),
            "the key is kept: {key}"
        );
        assert!(!text.contains("value=\"v\""), "{text}");
    }
    assert_eq!(app.admin.set_call_log().len(), 0);
}

/// 20b. an empty key comes back on the section page at 400 with
///      "Type a key first." at the key field — never a flash carrying anything
///      and no port call; the field is `required` too.
#[tokio::test]
async fn an_empty_key_comes_back_to_the_section() {
    let (app, token, csrf) = canned_app().await;
    let response = post_add(&app, &token, &csrf, "general", "", "v").await;
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    assert!(flash_cookie_value(&response).is_none(), "no flash cookie");
    let text = body_text(response).await;
    assert!(text.contains("Type a key first."), "{text}");
    assert!(
        text.contains("<p class=\"is-bad\" id=\"add-key-error\">"),
        "{text}"
    );
    assert!(text.contains("required"), "{text}");
    assert_eq!(app.admin.set_call_log().len(), 0);
}

/// 21. An unknown section in the add form is 404 and the port is not called.
#[tokio::test]
async fn an_unknown_section_in_the_add_form_is_404() {
    let (app, token, csrf) = canned_app().await;
    let response = post_add(&app, &token, &csrf, "nope", "x", "v").await;
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    assert_eq!(app.admin.set_call_log().len(), 0);
}

/// 22. The hint line is on the page: TOML-shaped text is taken as such, the
///     rest as text; quote to force text.
#[tokio::test]
async fn the_hint_line_is_on_the_page() {
    let (app, token, _csrf) = canned_app().await;
    let text = body_text(
        send(
            &app.router,
            cookie_form(&token, Method::GET, "/settings/general", ""),
        )
        .await,
    )
    .await;
    assert!(
        text.contains(
            "Text that is TOML (3, true, [1,2]) is taken as such; anything else is text. Quote it to force text."
        ),
        "{text}"
    );
    assert!(text.contains("name=\"kind\" value=\"new\""), "{text}");
}

/// 23. a refused new key comes back on the section page at 400 —
///     the port's text at the key field, the key kept, the value field empty,
///     the details open; no flash cookie carries anything.
#[tokio::test]
async fn a_refused_new_key_comes_back_on_the_page() {
    let (app, token, csrf) = canned_app().await;
    app.admin
        .canned_set_reply(AdminReply::Refused("general.extra is refused".into()));
    let response = post_add(&app, &token, &csrf, "general", "extra", "v").await;
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    assert!(flash_cookie_value(&response).is_none(), "no flash cookie");
    let text = body_text(response).await;
    assert!(text.contains("general.extra is refused"), "{text}");
    assert!(
        text.contains("<p class=\"is-bad\" id=\"add-key-error\">"),
        "{text}"
    );
    assert!(text.contains("value=\"extra\""), "{text}");
    assert!(!text.contains("value=\"v\""), "{text}");
    assert!(text.contains("<details class=\"system\" open>"), "{text}");
}

/// No typed value ever comes
/// back — after any refusal the key is kept and the value field is always
/// empty, because the web cannot know whether a new key is a secret one. The
/// typed value appears nowhere in the body, the headers or a cookie.
#[tokio::test]
async fn a_bad_new_key_comes_back_with_its_key() {
    let (app, token, csrf) = canned_app().await;
    let response = post_add(&app, &token, &csrf, "general", "x y", "sk-live-typed").await;
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    let headers: Vec<(String, String)> = response
        .headers()
        .iter()
        .map(|(name, value)| {
            (
                name.to_string(),
                value.to_str().unwrap_or_default().to_string(),
            )
        })
        .collect();
    let text = body_text(response).await;
    // The message at the key field, the edit form's look and structure: the
    // line outside the label, aria-describedby, aria-invalid, the focus.
    assert!(
        text.contains("<p class=\"is-bad\" id=\"add-key-error\">"),
        "{text}"
    );
    assert!(
        text.contains("Letters, digits, - and _ only, in dotted parts."),
        "{text}"
    );
    assert!(text.contains("aria-invalid=\"true\""), "{text}");
    assert!(
        text.contains("aria-describedby=\"add-key-error\""),
        "{text}"
    );
    assert!(text.contains("autofocus"), "{text}");
    // The key kept, the value field empty, the details open around them.
    assert!(text.contains("value=\"x y\""), "{text}");
    assert!(!text.contains("value=\"sk-live-typed\""), "{text}");
    assert!(text.contains("<details class=\"system\" open>"), "{text}");
    // The typed value nowhere: body, headers, cookies.
    assert!(!text.contains("sk-live-typed"), "{text}");
    for (name, value) in &headers {
        assert!(!value.contains("sk-live-typed"), "{name}: {value}");
    }
    assert_eq!(app.admin.set_call_log().len(), 0);
}

/// 24. The add form cannot switch a plugin on:
///     the handler joins section and key and asks the port, which refuses — the
///     refusal comes back on the page at 400 at the key field; nothing else was
///     written.
#[tokio::test]
async fn the_add_form_cannot_switch_a_plugin_on() {
    let (app, token, csrf) = canned_app().await;
    app.admin.canned_set_reply(AdminReply::Refused(
        "settings: Plugins are switched on or off on the plugins page.".into(),
    ));
    let response = post_add(&app, &token, &csrf, "plugins", "x", "{enabled = true}").await;
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    assert_eq!(
        app.admin.set_call_log(),
        vec![("plugins.x".to_string(), "{enabled = true}".to_string())]
    );
    let text = body_text(response).await;
    assert!(
        text.contains("Plugins are switched on or off on the plugins page."),
        "{text}"
    );
    assert!(
        text.contains("<p class=\"is-bad\" id=\"add-key-error\">"),
        "{text}"
    );
}

/// 25. A padded path is 400 on set and unset and the port is not called: the whole posted path must be a clean dotted path —
///     a padded or empty segment never reaches the port.
#[tokio::test]
async fn a_padded_path_is_400_and_the_port_is_not_called() {
    let (app, token, csrf) = canned_app().await;
    for path in ["plugins.x.enabled ", "general. time_zone"] {
        let set = post_set(
            &app,
            &token,
            &csrf,
            &[("path", path), ("kind", "string"), ("value", "v")],
        )
        .await;
        assert_eq!(set.status(), StatusCode::BAD_REQUEST, "{path}");
        let unset = post_unset(&app, &token, &csrf, &[("path", path)]).await;
        assert_eq!(unset.status(), StatusCode::BAD_REQUEST, "{path}");
    }
    assert_eq!(app.admin.set_call_log().len(), 0);
    assert_eq!(app.admin.unset_call_log().len(), 0);
}

/// 26. Save stands beside its control and the removal is the quiet action in
///     the muted line (the variant is the
///     component's): the entry's edit form holds the control and the Save, the
///     muted line holds the source and, for a stored key, the quiet button
///     "Remove the saved value" — a key may exist only as saved, so the button
///     says what it does; its aria-label names the key. No "Unset" on the page.
#[tokio::test]
async fn save_sits_beside_its_control_and_the_removal_is_quiet() {
    let (app, token, _csrf) = canned_app().await;
    let text = body_text(
        send(
            &app.router,
            cookie_form(&token, Method::GET, "/settings/flags", ""),
        )
        .await,
    )
    .await;
    let form = text
        .split_once("<form method=\"post\" action=\"/settings/set\" class=\"setting-form\">")
        .expect("the edit form")
        .1
        .split_once("</form>")
        .expect("the form closes")
        .0;
    assert!(form.contains(">Save</button>"), "{form}");
    let muted = text
        .split_once("<div class=\"setting-muted\">")
        .expect("the muted line")
        .1
        .split_once("</div>")
        .expect("the line closes")
        .0;
    assert!(muted.contains(">saved here<"), "{muted}");
    assert!(muted.contains("class=\"btn btn-quiet\""), "{muted}");
    assert!(
        muted.contains(">Remove the saved value</button>"),
        "{muted}"
    );
    assert!(
        muted.contains("aria-label=\"Remove the saved value for flags.notify\""),
        "{muted}"
    );
    // No dot before the button: the button's own
    // side padding makes the gap, so its rings never cover the words.
    assert!(!muted.contains("·"), "{muted}");
    let span_end = muted.find("</span>").expect("the source span");
    let form_at = muted.find("<form").expect("the removal form");
    assert!(span_end < form_at, "{muted}");
    assert!(!text.contains("Unset"), "{text}");
}

/// 27. The served stylesheet carries the button component's secondary variant
///     and the entry's form rule.
#[tokio::test]
async fn the_served_css_has_the_secondary_button_and_row_rules() {
    let app = app().await;
    let text = body_text(
        send(
            &app.router,
            Request::builder()
                .method(Method::GET)
                .uri("/static/app.css")
                .body(Body::empty())
                .unwrap(),
        )
        .await,
    )
    .await;
    assert!(text.contains(".btn-secondary"), "{text}");
    assert!(text.contains(".setting-entry form.setting-form"), "{text}");
}

/// 28. The add-a-key form: the closed "Add a key" details whose
///     summary carries a real heading like the edit form's "More", the key and
///     value fields in edit-field boxes on one row with the button at their
///     foot, the key `required` with the server's own pattern, the hint under
///     the row.
#[tokio::test]
async fn the_add_form_has_labelled_fields_on_one_row() {
    let (app, token, _csrf) = canned_app().await;
    let text = body_text(
        send(
            &app.router,
            cookie_form(&token, Method::GET, "/settings/general", ""),
        )
        .await,
    )
    .await;
    assert!(text.contains("<details class=\"system\">"), "{text}");
    assert!(text.contains("<summary>"), "{text}");
    assert!(text.contains("<h2>Add a key</h2>"), "{text}");
    assert!(text.contains("<label>Key"), "{text}");
    assert!(text.contains("<label>Value"), "{text}");
    assert!(
        text.contains("pattern=\"[A-Za-z0-9_\\-]+(\\.[A-Za-z0-9_\\-]+)*\""),
        "{text}"
    );
    assert!(text.contains("<div class=\"setting-add-row\">"), "{text}");
    let row_start = text
        .find("<div class=\"setting-add-row\">")
        .expect("the add row");
    let row = &text[row_start..];
    let add_button = row.find(">Add key</button>").expect("the Add key button");
    let fields = &row[..add_button];
    assert!(fields.contains("name=\"key\""), "{fields}");
    assert!(fields.contains("name=\"value\""), "{fields}");
    assert!(fields.contains("required"), "{fields}");
    assert!(
        row.contains(
            "Text that is TOML (3, true, [1,2]) is taken as such; anything else is text. Quote it to force text."
        ),
        "{text}"
    );
}

/// 29. A stored key with a space, `:`, `@` or a non-Latin letter can be saved
///     and unset: the exact path reaches the port for set and unset.
///     The zero-width space inside a segment is allowed too — it is not a
///     control character — and the emoji key goes through the same way.
#[tokio::test]
async fn a_stored_key_with_spaces_or_symbols_can_be_saved_and_unset() {
    let (app, token, csrf) = canned_app().await;
    let paths = [
        "general.my key",
        "general.a@b:ю",
        "general.ключ",
        "general.k🎉",
        "general.a\u{200b}b",
    ];
    for path in paths {
        let response = post_set(
            &app,
            &token,
            &csrf,
            &[("path", path), ("kind", "string"), ("value", "v")],
        )
        .await;
        assert_eq!(response.status(), StatusCode::SEE_OTHER, "{path}");
    }
    assert_eq!(
        app.admin.set_call_log(),
        paths
            .iter()
            .map(|path| (path.to_string(), "\"v\"".to_string()))
            .collect::<Vec<_>>()
    );
    for path in paths {
        let response = post_unset(&app, &token, &csrf, &[("path", path)]).await;
        assert_eq!(response.status(), StatusCode::SEE_OTHER, "{path}");
    }
    assert_eq!(
        app.admin.unset_call_log(),
        paths
            .iter()
            .map(|path| path.to_string())
            .collect::<Vec<_>>()
    );
}

/// 30. Control characters, padding and empty segments are 400 on set and unset
///     and the port is not called: a no-break space at a segment edge
///     counts as padding — `trim` cuts it, so the segment is not unpadded.
#[tokio::test]
async fn control_characters_padding_and_empty_segments_are_400() {
    let (app, token, csrf) = canned_app().await;
    for path in [
        "general.\u{7}key",
        "general.\tkey",
        "general.\u{a0}x",
        "general..name",
        "general. name",
    ] {
        let set = post_set(
            &app,
            &token,
            &csrf,
            &[("path", path), ("kind", "string"), ("value", "v")],
        )
        .await;
        assert_eq!(set.status(), StatusCode::BAD_REQUEST, "{path:?}");
        let unset = post_unset(&app, &token, &csrf, &[("path", path)]).await;
        assert_eq!(unset.status(), StatusCode::BAD_REQUEST, "{path:?}");
    }
    assert_eq!(app.admin.set_call_log().len(), 0);
    assert_eq!(app.admin.unset_call_log().len(), 0);
}

/// 31. The add form still refuses a space: the strict `valid_key` stays
///     for new keys — only edit and unset take the wider `valid_path`.
#[tokio::test]
async fn the_add_form_still_refuses_a_space() {
    let (app, token, csrf) = canned_app().await;
    let response = post_add(&app, &token, &csrf, "general", "my key", "v").await;
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    assert_eq!(app.admin.set_call_log().len(), 0);
}
