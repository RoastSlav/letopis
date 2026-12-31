//! The collector settings page tests: the cards over the canned
//! [`FakeAdmin`] — the live `collect` clients and the stored sections, the plain
//! words, the empty state, the escaping of hostile names, paths and hosts — and
//! the save: one write per save, an empty form removing the section, a refusal
//! coming back as 422 with what was typed, the CSRF and origin guards, the
//! session, and the undo of the save's history entry.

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
use axum::http::header::{CACHE_CONTROL, CONTENT_TYPE, COOKIE, HOST, LOCATION, ORIGIN, SET_COOKIE};
use axum::http::{HeaderValue, Method, StatusCode};
use axum::response::Response;
use jiff::Timestamp;
use letopis_core::admin::{
    AdminReply, BootstrapKind, ClientView, KeyLayer, KeyView, SectionSource, SectionView,
    SettingsDone, ValueKind, ValueType,
};
use letopis_core::api_client::Scope;
use letopis_core::ids::ChangeId;
use std::str::FromStr;
use support::{App, app, body_text, cookie_form, form_body, login, send, send_bare};

/// One stored key as the hub's section list answers it: plain, decided by the
/// database (the layer the page reads).
fn key(path: &str, ty: ValueType, value: &str, items: &[&str]) -> KeyView {
    KeyView {
        path: path.to_string(),
        value: value.to_string(),
        kind: ValueKind::Plain,
        layer: KeyLayer::Db,
        ty,
        items: items.iter().map(|item| item.to_string()).collect(),
    }
}

/// One section of the port's list.
fn section(name: &str, keys: Vec<KeyView>) -> SectionView {
    SectionView {
        name: name.to_string(),
        source: SectionSource::Db,
        bootstrap: BootstrapKind::No,
        keys,
    }
}

/// One client view: `revoked` marks it stopped.
fn client(name: &str, scopes: &[Scope], revoked: bool) -> ClientView {
    ClientView {
        name: name.to_string(),
        trusted: false,
        scopes: scopes.iter().cloned().collect(),
        created_at: Timestamp::UNIX_EPOCH,
        revoked_at: revoked.then_some(Timestamp::UNIX_EPOCH),
        last_call: None,
    }
}

/// The canned data: `laptop` a live collector with a stored section, `gone` a
/// stored section with no live client, `hermes` a live client without the collect
/// scope and `old` a revoked collector.
fn canned() -> (Vec<ClientView>, Vec<SectionView>) {
    let clients = vec![
        client("laptop", &[Scope::Read, Scope::Collect], false),
        client("hermes", &[Scope::Read, Scope::Write], false),
        client("old", &[Scope::Collect], true),
    ];
    let sections = vec![section(
        "collector",
        vec![
            key(
                "collector.laptop.firefox.enabled",
                ValueType::Bool,
                "true",
                &[],
            ),
            key(
                "collector.laptop.firefox.exclude_hosts",
                ValueType::List,
                "[\"bank.bg\"]",
                &["bank.bg"],
            ),
            key(
                "collector.gone.folders.paths",
                ValueType::List,
                "[\"~/notes\"]",
                &["~/notes"],
            ),
        ],
    )];
    (clients, sections)
}

/// The same collector section with `laptop`'s values changed: the fingerprint of its stored object differs from the rendered one.
fn changed() -> Vec<SectionView> {
    vec![section(
        "collector",
        vec![
            key(
                "collector.laptop.firefox.enabled",
                ValueType::Bool,
                "false",
                &[],
            ),
            key(
                "collector.gone.folders.paths",
                ValueType::List,
                "[\"~/notes\"]",
                &["~/notes"],
            ),
        ],
    )]
}

/// The app with the canned clients and sections, logged in: the token and the
/// CSRF token.
async fn canned_app() -> (App, String, String) {
    let app = app().await;
    let (clients, sections) = canned();
    app.admin.set_clients(Ok(clients));
    app.admin.set_sections(Ok(sections));
    let (token, csrf) = login(&app).await;
    (app, token, csrf)
}

/// The collector page as the logged-in owner sees it.
async fn page_of(app: &App, token: &str) -> String {
    body_text(
        send(
            &app.router,
            cookie_form(token, Method::GET, "/collector", ""),
        )
        .await,
    )
    .await
}

/// The fingerprint the page's card for `client` carries in its hidden field.
fn fingerprint_of(page: &str, client: &str) -> String {
    let card = page
        .split_once(&format!("id=\"client-{client}\""))
        .map_or("", |(_, rest)| rest);
    let rest = card
        .split_once("name=\"fingerprint\" value=\"")
        .map_or("", |(_, rest)| rest);
    rest.split_once('"')
        .map_or("", |(value, _)| value)
        .to_string()
}

/// A `POST /collector/save` with the fields, the session cookie and the origin the
/// tests send through.
async fn post_save(app: &App, token: &str, csrf: &str, fields: &[(&str, &str)]) -> Response {
    let mut all: Vec<(&str, &str)> = vec![("csrf", csrf)];
    all.extend_from_slice(fields);
    send(
        &app.router,
        cookie_form(token, Method::POST, "/collector/save", &form_body(&all)),
    )
    .await
}

/// A `POST /collector/save` with a complete form: every
/// field of the page is present — the yes/no selects and the modes on "Use the
/// computer's own file", the values empty — then `overrides` on top. `None` takes
/// a field out, so a test can post an incomplete one on purpose.
async fn post_complete(
    app: &App,
    token: &str,
    csrf: &str,
    client: &str,
    fingerprint: &str,
    overrides: &[(&str, Option<&str>)],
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
        if value.is_none() {
            fields.retain(|(key, _)| key != name);
        }
    }
    for (name, value) in overrides {
        if let Some(value) = value {
            match fields.iter_mut().find(|(key, _)| key == name) {
                Some((_, current)) => *current = value.to_string(),
                None => fields.push((name.to_string(), value.to_string())),
            }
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

/// 1. The page lists the live `collect` clients and every stored section: the
///    cards for `laptop` and `gone`, none for `hermes` (no collect scope) or `old`
///    (revoked), the two fieldsets and the plain words above the cards, and the
///    nav's "Collector" entry in the settings area.
#[tokio::test]
async fn the_page_lists_collect_clients_and_stored_sections() {
    let (app, token, _csrf) = canned_app().await;
    let page = page_of(&app, &token).await;
    assert!(page.contains("id=\"client-laptop\""), "{page}");
    assert!(page.contains("id=\"client-gone\""), "{page}");
    assert!(!page.contains(">hermes<"), "{page}");
    assert!(!page.contains(">old<"), "{page}");
    // The settled wording.
    for text in [
        "The collector picks changes up on its next run",
        "A collector that cannot read its settings sends nothing",
        "Read Firefox history",
        "Never send these sites",
        "Keep the part of the address after ?",
        "Read folders",
        "Folders to read",
        "Skip these names",
        "File endings to read the text of",
        "At most this many files",
        "Follow links to other folders",
        "Use the computer's own file",
        "Set here",
    ] {
        assert!(page.contains(text), "{text} missing from the page");
    }
    // The stored values are shown in their fields, in `set` mode.
    assert!(page.contains(">bank.bg</textarea>"), "{page}");
    assert!(page.contains(">~/notes</textarea>"), "{page}");
    // A yes/no setting is one select with three answers, and no checkbox anywhere.
    assert!(page.contains("<select name=\"firefox_enabled\""), "{page}");
    assert!(page.contains("value=\"yes\""), "{page}");
    assert!(page.contains("value=\"no\""), "{page}");
    assert!(!page.contains("type=\"checkbox\""), "{page}");
    assert!(!page.contains("_mode\" name=\"firefox_enabled\""), "{page}");
    assert!(
        page.contains("<option value=\"yes\" selected=\"selected\">Yes</option>"),
        "{page}"
    );
    // A list and the number stand in a wrapper the script hides while the field
    // is on the computer's own file.
    assert!(
        page.contains("<div class=\"collector-value\" data-value=\"\">"),
        "{page}"
    );
    // The form never lets the browser restore a value into a hidden field.
    assert!(page.contains("autocomplete=\"off\""), "{page}");
    // A stored section with no live client is marked in words and can be removed.
    assert!(
        page.contains("This client is not a collector any more"),
        "{page}"
    );
    assert!(page.contains("Remove these settings"), "{page}");
    // the removal acts at once — no popup question on the page.
    assert!(!page.contains("data-confirm="), "{page}");
    // The nav entry, in the settings area's row.
    assert!(page.contains("href=\"/collector\""), "{page}");
    assert!(page.contains(">Collector</a>"), "{page}");
    assert!(page.contains("aria-current=\"page\""), "{page}");
}

/// 2. The empty state: no collector and no stored section says so and links to the
///    Clients page.
#[tokio::test]
async fn no_collector_says_so_and_links_to_clients() {
    let app = app().await;
    let (token, _csrf) = login(&app).await;
    let page = page_of(&app, &token).await;
    assert!(page.contains("No collector has access yet."), "{page}");
    assert!(page.contains("href=\"/clients\""), "{page}");
}

/// 3. A save writes one client's whole object in one call: the path is
///    `collector.<client>`, the text is the inline TOML table of the fields in
///    `set` mode, and there is exactly one write — one history entry.
#[tokio::test]
async fn saving_writes_one_collector_section_with_one_history_entry() {
    let (app, token, csrf) = canned_app().await;
    let page = page_of(&app, &token).await;
    let fingerprint = fingerprint_of(&page, "laptop");
    assert!(!fingerprint.is_empty(), "the card carries a fingerprint");
    let response = post_complete(
        &app,
        &token,
        &csrf,
        "laptop",
        &fingerprint,
        &[
            ("firefox_enabled", Some("yes")),
            ("firefox_exclude_hosts_mode", Some("set")),
            ("firefox_exclude_hosts", Some("bank.bg\nx.bg")),
            ("folders_paths_mode", Some("set")),
            ("folders_paths", Some("~/notes")),
        ],
    )
    .await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    assert_eq!(
        response.headers()[LOCATION],
        "/collector",
        "a save lands back at the page's top (no anchor)"
    );
    let calls = app.admin.set_call_log();
    assert_eq!(calls.len(), 1, "{calls:?}");
    let (path, raw) = &calls[0];
    assert_eq!(path, "collector.laptop");
    let parsed: toml::Table =
        toml::from_str(&format!("v = {raw}")).expect("the written text is TOML");
    let expected = toml::Value::Table(toml::Table::from_iter([
        (
            "firefox".to_string(),
            toml::Value::Table(toml::Table::from_iter([
                ("enabled".to_string(), toml::Value::Boolean(true)),
                (
                    "exclude_hosts".to_string(),
                    toml::Value::Array(vec![
                        toml::Value::String("bank.bg".to_string()),
                        toml::Value::String("x.bg".to_string()),
                    ]),
                ),
            ])),
        ),
        (
            "folders".to_string(),
            toml::Value::Table(toml::Table::from_iter([(
                "paths".to_string(),
                toml::Value::Array(vec![toml::Value::String("~/notes".to_string())]),
            )])),
        ),
    ]));
    assert_eq!(parsed.get("v"), Some(&expected), "{raw}");
    assert!(app.admin.unset_call_log().is_empty());
}

/// The value of the response's flash cookie, raw.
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

/// Follow a flash redirect: GET its `Location` carrying the session and the
/// new flash cookie; the body of that page.
async fn follow_flash(app: &App, token: &str, response: Response) -> String {
    let location = response.headers()[LOCATION].to_str().unwrap().to_string();
    let cookie = flash_cookie(&response).expect("the flash cookie");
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

/// 3b. a collector save carries its change log row's id as the
///     flash cookie's undo part, and the page's message offers Undo for it —
///     the session's token, the fixed route, the id from the typed part.
#[tokio::test]
async fn a_collector_save_offers_undo_with_its_row() {
    let (app, token, csrf) = canned_app().await;
    let id = "019b2c6e-7b0a-7c5d-8e4f-a1b2c3d4e5f6";
    app.admin.canned_set_reply(AdminReply::Done(SettingsDone {
        text: "set collector.laptop (change abcd1234)".into(),
        change: Some(ChangeId::from_str(id).unwrap().0),
    }));
    let page = page_of(&app, &token).await;
    let fingerprint = fingerprint_of(&page, "laptop");
    let response = post_complete(
        &app,
        &token,
        &csrf,
        "laptop",
        &fingerprint,
        &[
            ("firefox_enabled", Some("yes")),
            ("folders_paths_mode", Some("set")),
            ("folders_paths", Some("~/notes")),
        ],
    )
    .await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    assert_eq!(
        app.admin.set_call_log().len(),
        1,
        "the save wrote the section"
    );
    let cookie = flash_cookie(&response).expect("the flash cookie");
    assert!(cookie.contains(&format!("!setting:{id}")), "{cookie}");
    // The message on the page the save lands on carries the Undo form.
    let text = follow_flash(&app, &token, response).await;
    assert!(text.contains("Saved the settings for laptop."), "{text}");
    assert!(text.contains("msg-action"), "{text}");
    assert!(text.contains("action=\"/settings/undo\""), "{text}");
    assert!(
        text.contains(&format!("name=\"change\" value=\"{id}\"")),
        "{text}"
    );
}

/// 3c. the success messages say what happened and to
///     which computer — "Saved the settings for laptop." after a save,
///     "Removed the settings for laptop." after a removal — and the redirect
///     carries no anchor, so a phone stays where the message stands.
#[tokio::test]
async fn the_success_messages_name_the_computer() {
    let (app, token, csrf) = canned_app().await;
    let page = page_of(&app, &token).await;
    let fingerprint = fingerprint_of(&page, "laptop");
    // A save says what it saved and to which computer.
    let save = post_complete(
        &app,
        &token,
        &csrf,
        "laptop",
        &fingerprint,
        &[
            ("folders_paths_mode", Some("set")),
            ("folders_paths", Some("~/notes")),
        ],
    )
    .await;
    assert_eq!(save.status(), StatusCode::SEE_OTHER);
    assert_eq!(save.headers()[LOCATION], "/collector", "no anchor");
    let text = follow_flash(&app, &token, save).await;
    assert!(text.contains("Saved the settings for laptop."), "{text}");
    // A removal says what it removed and to which computer.
    let remove = send(
        &app.router,
        cookie_form(
            &token,
            Method::POST,
            "/collector/save",
            &form_body(&[
                ("csrf", csrf.as_str()),
                ("client", "laptop"),
                ("fingerprint", fingerprint.as_str()),
                ("remove", "yes"),
            ]),
        ),
    )
    .await;
    assert_eq!(remove.status(), StatusCode::SEE_OTHER);
    assert_eq!(remove.headers()[LOCATION], "/collector", "no anchor");
    let text = follow_flash(&app, &token, remove).await;
    assert!(text.contains("Removed the settings for laptop."), "{text}");
}

/// 4. An empty form removes the section: one `unset_setting` and no write.
#[tokio::test]
async fn saving_an_empty_form_removes_the_section() {
    let (app, token, csrf) = canned_app().await;
    let page = page_of(&app, &token).await;
    let fingerprint = fingerprint_of(&page, "laptop");
    // Every field on "Use the computer's own file" is the empty form (a post that is not complete never changes anything).
    let response = post_complete(&app, &token, &csrf, "laptop", &fingerprint, &[]).await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    assert_eq!(
        app.admin.unset_call_log(),
        vec!["collector.laptop".to_string()]
    );
    assert!(app.admin.set_call_log().is_empty());
    // The message says what
    // happened — a save with every field on the computer's own file removes the
    // section, and says "Removed".
    let text = follow_flash(&app, &token, response).await;
    assert!(text.contains("Removed the settings for laptop."), "{text}");
}

/// 5. A refusal loses nothing: the page's own limit (max_files 0) is refused with
///    the field's name and no port call at all, and the settings layer's refusal
///    comes back the same way with its own words.
#[tokio::test]
async fn a_refused_value_is_shown_and_nothing_is_written() {
    let (app, token, csrf) = canned_app().await;
    let page = page_of(&app, &token).await;
    let fingerprint = fingerprint_of(&page, "laptop");
    let response = post_complete(
        &app,
        &token,
        &csrf,
        "laptop",
        &fingerprint,
        &[
            ("folders_max_files_mode", Some("set")),
            ("folders_max_files", Some("0")),
        ],
    )
    .await;
    assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY);
    let text = body_text(response).await;
    assert!(text.contains("At most this many files"), "{text}");
    assert!(text.contains("folders.max_files"), "{text}");
    assert!(text.contains("role=\"alert\""), "{text}");
    assert!(
        app.admin.set_call_log().is_empty(),
        "{:?}",
        app.admin.set_call_log()
    );
    assert!(app.admin.unset_call_log().is_empty());

    app.admin.canned_set_reply(AdminReply::Refused(
        "collector.laptop.folders.paths: enabling folders needs a non-empty paths list here".into(),
    ));
    let response = post_complete(
        &app,
        &token,
        &csrf,
        "laptop",
        &fingerprint,
        &[("folders_enabled", Some("yes"))],
    )
    .await;
    assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY);
    let text = body_text(response).await;
    assert!(
        text.contains("enabling folders needs a non-empty paths list here"),
        "{text}"
    );
    assert_eq!(app.admin.set_call_log().len(), 1);
}

/// 6. What was typed stays on the page: every posted value differs from the stored
///    one (the stored `firefox.enabled` is true and `firefox.exclude_hosts` is
///    `bank.bg`), and the refused card shows them — the lists, the number and the
///    yes/no — with the refusal at the top of that card.
#[tokio::test]
async fn a_refused_save_keeps_what_was_typed() {
    let (app, token, csrf) = canned_app().await;
    let page = page_of(&app, &token).await;
    let fingerprint = fingerprint_of(&page, "laptop");
    let response = post_complete(
        &app,
        &token,
        &csrf,
        "laptop",
        &fingerprint,
        &[
            ("firefox_enabled", Some("no")),
            ("folders_max_files_mode", Some("set")),
            ("folders_max_files", Some("0")),
            ("folders_paths_mode", Some("set")),
            ("folders_paths", Some("~/typed")),
            ("folders_exclude_mode", Some("set")),
            ("folders_exclude", Some("build")),
            ("firefox_exclude_hosts_mode", Some("set")),
            ("firefox_exclude_hosts", Some("typed.bg")),
        ],
    )
    .await;
    assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY);
    let text = body_text(response).await;
    // The lists, the number and the yes/no, all different from what is stored.
    assert!(text.contains(">~/typed</textarea>"), "{text}");
    assert!(text.contains(">build</textarea>"), "{text}");
    assert!(text.contains(">typed.bg</textarea>"), "{text}");
    assert!(text.contains("value=\"0\""), "{text}");
    assert!(
        text.contains("<option value=\"no\" selected=\"selected\">No</option>"),
        "{text}"
    );
    assert!(
        text.contains("value=\"set\" selected=\"selected\""),
        "{text}"
    );
    assert!(text.contains("role=\"alert\""), "{text}");
    // The field the reason names is marked beside it.
    assert!(text.contains("aria-invalid=\"true\""), "{text}");
    assert!(text.contains("aria-describedby="), "{text}");
    // A form refused for a field keeps the fingerprint it was posted with.
    assert_eq!(fingerprint_of(&text, "laptop"), fingerprint);
}

/// 7. A save whose fingerprint is not the stored one is refused with the fixed
///    words: the store changes between the render and the save, and the refused
///    card carries the new fingerprint in its hidden field. No write happens.
#[tokio::test]
async fn a_stale_fingerprint_is_refused() {
    let (app, token, csrf) = canned_app().await;
    let page = page_of(&app, &token).await;
    let fingerprint = fingerprint_of(&page, "laptop");
    app.admin.set_sections(Ok(changed()));
    let response = post_save(
        &app,
        &token,
        &csrf,
        &[
            ("client", "laptop"),
            ("fingerprint", &fingerprint),
            ("firefox_enabled", "yes"),
        ],
    )
    .await;
    assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY);
    let text = body_text(response).await;
    assert!(
        text.contains("These settings changed since you opened the page."),
        "{text}"
    );
    assert!(app.admin.set_call_log().is_empty());
    assert!(app.admin.unset_call_log().is_empty());
    assert_ne!(
        fingerprint_of(&text, "laptop"),
        fingerprint,
        "the refused card carries the new fingerprint"
    );
}

/// 23. The two-saves check comes first: render, change the
///     store, THEN post a bad field — the "changed since you opened" words come
///     back and not the field's error, and nothing is written. On the old order
///     (fields first) the field's error would come back instead.
#[tokio::test]
async fn the_two_saves_check_comes_first() {
    let (app, token, csrf) = canned_app().await;
    let page = page_of(&app, &token).await;
    let fingerprint = fingerprint_of(&page, "laptop");
    // The store changes between the render and the save.
    app.admin.set_sections(Ok(changed()));
    let response = post_complete(
        &app,
        &token,
        &csrf,
        "laptop",
        &fingerprint,
        &[
            ("folders_max_files_mode", Some("set")),
            ("folders_max_files", Some("0")),
        ],
    )
    .await;
    assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY);
    let text = body_text(response).await;
    assert!(
        text.contains("These settings changed since you opened the page."),
        "{text}"
    );
    // The field's error is not what comes back: ": from 1 to" stands only in the
    // refusal for the out-of-range number, never in the page's own labels.
    assert!(
        !text.contains(": from 1 to"),
        "the field's error came back instead of the changed words: {text}"
    );
    assert_ne!(
        fingerprint_of(&text, "laptop"),
        fingerprint,
        "the refused card carries the new fingerprint"
    );
    assert!(app.admin.set_call_log().is_empty());
    assert!(app.admin.unset_call_log().is_empty());
}

/// 8. A POST without the session's CSRF token is 403 and reaches no port.
#[tokio::test]
async fn a_post_without_csrf_is_403() {
    let (app, token, _csrf) = canned_app().await;
    let response = post_save(&app, &token, "wrong-token", &[("client", "laptop")]).await;
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    assert!(app.admin.set_call_log().is_empty());
    assert!(app.admin.unset_call_log().is_empty());
}

/// 9. A POST from a foreign origin is 403 (the origin guard, over everything).
#[tokio::test]
async fn a_foreign_origin_is_403() {
    let (app, token, csrf) = canned_app().await;
    let mut request = cookie_form(
        &token,
        Method::POST,
        "/collector/save",
        &form_body(&[("csrf", csrf.as_str()), ("client", "laptop")]),
    );
    request
        .headers_mut()
        .insert(HOST, HeaderValue::from_static("letopis.test"));
    request
        .headers_mut()
        .insert(ORIGIN, HeaderValue::from_static("http://evil.test"));
    assert_eq!(
        send_bare(&app.router, request).await.status(),
        StatusCode::FORBIDDEN
    );
    assert!(app.admin.set_call_log().is_empty());
}

/// 10. The page needs a session: without a cookie it is the login redirect.
#[tokio::test]
async fn the_page_needs_a_session() {
    let app = app().await;
    let response = send(
        &app.router,
        Request::builder()
            .method(Method::GET)
            .uri("/collector")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    let location = response.headers()[LOCATION].to_str().unwrap();
    assert!(location.starts_with("/login"), "{location}");
}

/// 11. The save's history entry is undone through the settings history's own
///     route: one `undo_setting` call with the change id, a flash redirect back.
#[tokio::test]
async fn undoing_the_history_entry_restores_the_previous_section() {
    const FULL_ID: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaa0001";
    let (app, token, csrf) = canned_app().await;
    let page = page_of(&app, &token).await;
    let fingerprint = fingerprint_of(&page, "laptop");
    let response = post_complete(
        &app,
        &token,
        &csrf,
        "laptop",
        &fingerprint,
        &[
            ("folders_max_files_mode", Some("set")),
            ("folders_max_files", Some("50000")),
        ],
    )
    .await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    assert_eq!(app.admin.set_call_log().len(), 1, "one entry to undo");
    let response = send(
        &app.router,
        cookie_form(
            &token,
            Method::POST,
            "/settings/undo",
            &form_body(&[("csrf", csrf.as_str()), ("change", FULL_ID)]),
        ),
    )
    .await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    assert_eq!(response.headers()[LOCATION], "/settings/history");
    assert_eq!(app.admin.undo_call_log(), vec![FULL_ID.to_string()]);
}

/// 12. Hostile names, paths, hosts and extensions are escaped: the HTML carries
///     the `&lt;` forms and none of the raw strings.
#[tokio::test]
async fn client_names_paths_and_hosts_are_escaped() {
    let app = app().await;
    app.admin.set_clients(Ok(vec![client(
        "<script>alert(1)</script>",
        &[Scope::Collect],
        false,
    )]));
    app.admin.set_sections(Ok(vec![section(
        "collector",
        vec![
            key(
                "collector.laptop.firefox.exclude_hosts",
                ValueType::List,
                "[\"<script>alert(1)</script>\"]",
                &["<script>alert(1)</script>"],
            ),
            key(
                "collector.laptop.folders.paths",
                ValueType::List,
                "[\"\"><img src=x onerror=y>\"]",
                &["\"><img src=x onerror=y>"],
            ),
            key(
                "collector.laptop.folders.text_extensions",
                ValueType::List,
                "[\"<script>\"]",
                &["<script>"],
            ),
        ],
    )]));
    let (token, _csrf) = login(&app).await;
    let page = page_of(&app, &token).await;
    assert!(page.contains("&lt;script&gt;"), "{page}");
    assert!(page.contains("&lt;img src=x onerror=y&gt;"), "{page}");
    assert!(!page.contains("<script>alert(1)</script>"), "{page}");
    assert!(!page.contains("\"><img src=x onerror=y>"), "{page}");
}

/// 13. A refusal's text — the settings layer's words — is escaped like every other
///     value: the `&lt;` forms and never the raw markup.
#[tokio::test]
async fn the_flash_text_is_escaped() {
    let (app, token, csrf) = canned_app().await;
    app.admin
        .canned_set_reply(AdminReply::Refused("<script>alert(2)</script>".into()));
    let page = page_of(&app, &token).await;
    let fingerprint = fingerprint_of(&page, "laptop");
    let response = post_complete(
        &app,
        &token,
        &csrf,
        "laptop",
        &fingerprint,
        &[
            ("folders_max_files_mode", Some("set")),
            ("folders_max_files", Some("50000")),
        ],
    )
    .await;
    assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY);
    let text = body_text(response).await;
    assert!(
        text.contains("&lt;script&gt;alert(2)&lt;/script&gt;"),
        "{text}"
    );
    assert!(!text.contains("<script>alert(2)</script>"), "{text}");
}

/// The script's own text, as the page serves it.
const COLLECTOR_JS: &str = include_str!("../assets/collector.js");

/// The stylesheet's text, as the page serves it: the crate's joined parts.
use letopis_web::assets::APP_CSS;

/// The text between the first `open` and the first `close` after it.
fn between(page: &str, open: &str, close: &str) -> String {
    page.split_once(open).map_or_else(String::new, |(_, rest)| {
        rest.split_once(close)
            .map_or_else(|| rest.to_string(), |(head, _)| head.to_string())
    })
}

/// 14. The script never builds HTML: not one of the markup doors is in its text
///     (rule), and it never touches `.disabled`:
///     it hides the value wrapper with `hidden` instead, so every value posts.
#[test]
fn collector_js_never_builds_html() {
    for door in [
        "innerHTML",
        "outerHTML",
        "insertAdjacentHTML",
        "document.write",
        "eval(",
        "new Function",
        ".disabled",
    ] {
        assert!(
            !COLLECTOR_JS.contains(door),
            "{door} is in the collector script"
        );
    }
    assert!(COLLECTOR_JS.contains("[data-field]"), "{COLLECTOR_JS}");
    assert!(COLLECTOR_JS.contains("[data-value]"), "{COLLECTOR_JS}");
    assert!(COLLECTOR_JS.contains("hidden"), "{COLLECTOR_JS}");
    assert!(COLLECTOR_JS.contains("pageshow"), "{COLLECTOR_JS}");
}

/// 15. The page loads the script from `/static` and carries no inline code: every
///     `<script>` on it has a `src`, and no element carries an event attribute.
#[tokio::test]
async fn the_page_loads_the_script_without_inline_code() {
    let (app, token, _csrf) = canned_app().await;
    let page = page_of(&app, &token).await;
    assert!(
        page.contains("<script src=\"/static/collector.js\">"),
        "{page}"
    );
    let scripts: Vec<&str> = page.split("<script").skip(1).collect();
    assert!(!scripts.is_empty(), "{page}");
    for script in scripts {
        assert!(script.starts_with(" src="), "{script}");
        assert!(script.contains("</script>"), "{script}");
    }
    for handler in ["onclick=", "onchange=", "onsubmit=", "onload="] {
        assert!(!page.contains(handler), "{handler} is on the page");
    }
}

/// 16. The static route serves the script: 200, a JavaScript content type, the
///     no-cache header, the name in `ASSETS`, and the mode rule in the
///     body — a value is enabled only while its mode says "set".
#[tokio::test]
async fn the_static_route_serves_collector_js() {
    let app = app().await;
    let response = send(
        &app.router,
        Request::builder()
            .method(Method::GET)
            .uri("/static/collector.js")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers()[CONTENT_TYPE], "text/javascript");
    assert_eq!(response.headers()[CACHE_CONTROL], "no-cache");
    assert!(
        letopis_web::assets::ASSETS
            .iter()
            .any(|(asset, _, _)| *asset == "collector.js"),
        "collector.js is in ASSETS"
    );
    let text = body_text(response).await;
    assert!(text.contains("select.value !== \"set\""), "{text}");
    assert!(text.contains("value.hidden"), "{text}");
}

/// 17. The phone layout: in the column layout every child
///     takes its own height and the full width — `flex: none; width: 100%` — the
///     selects and buttons are at least 44 px high at 600 px and below, and the
///     text areas are four lines high at every width.
#[test]
fn the_phone_layout_gives_every_child_its_own_height() {
    let start = APP_CSS
        .find("The collector settings page")
        .expect("the collector styles are in the stylesheet");
    let styles = &APP_CSS[start..];
    assert!(styles.contains("@media (max-width: 600px)"), "{styles}");
    assert!(styles.contains(".collector-row > *"), "{styles}");
    assert!(styles.contains(".collector-row > [data-value]"), "{styles}");
    assert!(styles.contains("flex: none;"), "{styles}");
    assert!(styles.contains("width: 100%;"), "{styles}");
    assert!(styles.contains("min-height: 44px"), "{styles}");
    // Save and "Remove these settings" both stand at least 44 px high, and the
    // remove button keeps 0.75rem of space above it: the card's own selectors, which beat the page's rules.
    assert!(
        styles.contains(".collector-card .collector-actions button"),
        "{styles}"
    );
    assert!(
        styles.contains(".collector-card .collector-remove button"),
        "{styles}"
    );
    // choices and numbers stand at most 16rem wide, the cap never past
    // the row at doubled text, the number's box is 8rem, and the
    // lists are four lines at least and grow with their content.
    assert!(styles.contains("max-width: min(16rem, 100%)"), "{styles}");
    assert!(styles.contains("width: 8rem"), "{styles}");
    assert!(styles.contains("field-sizing: content"), "{styles}");
    assert!(styles.contains("min-height: 4lh"), "{styles}");
    // The remove form rides the card grid's own gap: no margin of its
    // own any more.
    assert!(
        !styles.contains(".collector-card > form.collector-remove"),
        "{styles}"
    );
}

/// 18. Every text area is four lines high, at every width.
#[tokio::test]
async fn the_text_areas_are_four_lines_high() {
    let (app, token, _csrf) = canned_app().await;
    let page = page_of(&app, &token).await;
    assert!(page.contains("rows=\"4\""), "{page}");
    assert!(!page.contains("rows=\"3\""), "{page}");
}

/// 19. A `set` field whose value did not arrive is refused and writes nothing, and
///     only a field that is present and empty means `[]`.
#[tokio::test]
async fn a_set_field_without_its_value_is_refused() {
    let (app, token, csrf) = canned_app().await;
    let page = page_of(&app, &token).await;
    let fingerprint = fingerprint_of(&page, "laptop");
    // The value field taken out of the complete form.
    let response = post_complete(
        &app,
        &token,
        &csrf,
        "laptop",
        &fingerprint,
        &[("folders_paths_mode", Some("set")), ("folders_paths", None)],
    )
    .await;
    assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY);
    let text = body_text(response).await;
    assert!(text.contains("did not arrive, reload the page"), "{text}");
    assert!(
        app.admin.set_call_log().is_empty(),
        "{:?}",
        app.admin.set_call_log()
    );
    assert!(app.admin.unset_call_log().is_empty());

    // The same field, present and empty, is the real empty override.
    let response = post_complete(
        &app,
        &token,
        &csrf,
        "laptop",
        &fingerprint,
        &[
            ("folders_paths_mode", Some("set")),
            ("folders_paths", Some("")),
        ],
    )
    .await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    let calls = app.admin.set_call_log();
    assert_eq!(calls.len(), 1, "{calls:?}");
    assert!(calls[0].1.contains("paths = []"), "{}", calls[0].1);
}

/// 20. A field on the computer's own file keeps the text it was posted with when
///     the save is refused.
#[tokio::test]
async fn a_local_field_keeps_its_text_when_the_save_is_refused() {
    let (app, token, csrf) = canned_app().await;
    let page = page_of(&app, &token).await;
    let fingerprint = fingerprint_of(&page, "laptop");
    let response = post_complete(
        &app,
        &token,
        &csrf,
        "laptop",
        &fingerprint,
        &[
            ("folders_max_files_mode", Some("set")),
            ("folders_max_files", Some("0")),
            ("folders_exclude_mode", Some("local")),
            ("folders_exclude", Some("build")),
            ("firefox_exclude_hosts_mode", Some("local")),
            ("firefox_exclude_hosts", Some("bank.bg")),
        ],
    )
    .await;
    assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY);
    let text = body_text(response).await;
    assert!(text.contains(">build</textarea>"), "{text}");
    assert!(text.contains(">bank.bg</textarea>"), "{text}");
}

/// 21. Every value field has its own accessible name, the hints stand under the
///     lists and, after a refusal, the value is described by the error too.
#[tokio::test]
async fn every_value_field_is_named_and_described() {
    let (app, token, csrf) = canned_app().await;
    let page = page_of(&app, &token).await;
    for label in [
        "Never send these sites",
        "Folders to read",
        "Skip these names",
        "File endings to read the text of",
        "At most this many files",
    ] {
        assert!(
            page.contains(&format!("aria-label=\"{label}: ")),
            "{label} has no accessible name"
        );
    }
    assert!(
        page.contains(">One per line, e.g. bank.bg. firefox.exclude_hosts in the file</p>"),
        "{page}"
    );
    assert!(
        page.contains(
            ">One per line, e.g. build. Empty means none. folders.exclude in the file</p>"
        ),
        "{page}"
    );
    // The hint stands outside the wrapper the script hides: under the
    // row, never under a hidden list's selector.
    let wrapper = between(
        &page,
        "<div class=\"collector-value\" data-value=\"\">",
        "</div>",
    );
    assert!(wrapper.contains("<textarea"), "{wrapper}");
    assert!(!wrapper.contains("in the file"), "{wrapper}");
    assert!(
        page.contains("aria-describedby=\"collector-firefox_exclude_hosts-hint\""),
        "{page}"
    );
    // The visible name labels the selector; the value has its own name.
    assert!(
        page.contains("<label for=\"collector-folders_paths-mode\">"),
        "{page}"
    );
    assert!(
        page.contains("<label for=\"collector-firefox_enabled\">"),
        "{page}"
    );

    let fingerprint = fingerprint_of(&page, "laptop");
    let response = post_complete(
        &app,
        &token,
        &csrf,
        "laptop",
        &fingerprint,
        &[
            ("folders_max_files_mode", Some("set")),
            ("folders_max_files", Some("0")),
        ],
    )
    .await;
    let text = body_text(response).await;
    // The value is described by its hint and, after a refusal, by the error too
    // (every field has a hint line now).
    assert!(
        text.contains(
            "aria-describedby=\"collector-folders_max_files-hint collector-folders_max_files-error\""
        ),
        "{text}"
    );
    assert!(text.contains("aria-invalid=\"true\""), "{text}");
}

/// 24. A long list is saved, not lost to the global 16 KiB body limit:
///     the route carries its own 3 MiB limit, so a post over 16 KiB goes
///     through and writes what the page allows.
#[tokio::test]
async fn a_post_over_the_global_limit_is_saved() {
    let (app, token, csrf) = canned_app().await;
    let page = page_of(&app, &token).await;
    let fingerprint = fingerprint_of(&page, "laptop");
    let long: String = (1..=200)
        .map(|n| format!("{}{}", "x".repeat(490), n))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(long.len() > 16 * 1024, "the list is over the global limit");
    let response = post_complete(
        &app,
        &token,
        &csrf,
        "laptop",
        &fingerprint,
        &[
            ("folders_paths_mode", Some("set")),
            ("folders_paths", Some(&long)),
        ],
    )
    .await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    let calls = app.admin.set_call_log();
    assert_eq!(calls.len(), 1, "{calls:?}");
    assert!(
        calls[0].1.contains(long.lines().next().unwrap()),
        "{}",
        calls[0].1
    );
}

/// 22. A stored number over the page's limit is shown as it is, in "Set here" with
///     its text, and the save that posts it is refused with the field's name; a
///     stored value of the wrong type says "The stored value is not valid and is
///     ignored. Saving removes it.".
#[tokio::test]
async fn a_stored_number_over_the_limit_is_shown_and_refused_when_posted() {
    let app = app().await;
    app.admin
        .set_clients(Ok(vec![client("laptop", &[Scope::Collect], false)]));
    app.admin.set_sections(Ok(vec![section(
        "collector",
        vec![
            key(
                "collector.laptop.folders.max_files",
                ValueType::Number,
                "99999999",
                &[],
            ),
            key(
                "collector.laptop.firefox.keep_query",
                ValueType::Text,
                "yes",
                &[],
            ),
            key(
                "collector.laptop.folders.paths",
                ValueType::Text,
                "yes",
                &[],
            ),
        ],
    )]));
    let (token, csrf) = login(&app).await;
    let page = page_of(&app, &token).await;
    assert!(page.contains("value=\"99999999\""), "{page}");
    assert!(
        page.contains("<option value=\"set\" selected=\"selected\">Set here</option>"),
        "{page}"
    );
    assert!(
        page.contains("The stored value is not valid and is ignored. Saving removes it."),
        "{page}"
    );
    // The warning stands under its own field, linked by aria-describedby
    // (the hint id joins it).
    assert!(
        page.contains(
            "aria-describedby=\"collector-firefox_keep_query-hint collector-firefox_keep_query-ignored\""
        ),
        "{page}"
    );
    // An unusable stored list: the note's id stands on the mode selector too,
    // not only on the value the script hides in `local` mode.
    let mode = between(&page, "<select name=\"folders_paths_mode\"", ">");
    assert!(
        mode.contains("aria-describedby=\"collector-folders_paths-ignored\""),
        "{mode}"
    );
    // The value names the ignored note again: the textarea's
    // `aria-describedby` carries the note's id beside the hint's.
    let value = between(&page, "<textarea name=\"folders_paths\"", ">");
    assert!(
        value.contains(
            "aria-describedby=\"collector-folders_paths-hint collector-folders_paths-ignored\""
        ),
        "{value}"
    );
    let fingerprint = fingerprint_of(&page, "laptop");
    let response = post_complete(
        &app,
        &token,
        &csrf,
        "laptop",
        &fingerprint,
        &[
            ("folders_max_files_mode", Some("set")),
            ("folders_max_files", Some("99999999")),
        ],
    )
    .await;
    assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY);
    let text = body_text(response).await;
    assert!(text.contains("folders.max_files"), "{text}");
    assert!(text.contains(": from 1 to"), "{text}");
    // The ignored warning does not vanish after a refusal.
    assert!(
        text.contains("The stored value is not valid and is ignored. Saving removes it."),
        "{text}"
    );
    assert!(app.admin.set_call_log().is_empty());
}

/// 25. The save form carries `novalidate`: the browser
///     validates hidden boxes, cannot focus them and says nothing, so a hidden
///     number outside min/max must not block the post — the server validates and
///     answers in words.
#[tokio::test]
async fn the_save_form_does_not_let_the_browser_block_it() {
    let (app, token, _csrf) = canned_app().await;
    let page = page_of(&app, &token).await;
    assert!(page.contains("novalidate="), "{page}");
}

/// 26. A refused "Remove these settings" keeps the card's stored values: the remove post carries no fields, so the card is not
///     refilled from it — the stored list still shows, and the next Save would not
///     remove everything.
#[tokio::test]
async fn a_refused_remove_keeps_the_stored_values() {
    let (app, token, csrf) = canned_app().await;
    let page = page_of(&app, &token).await;
    let fingerprint = fingerprint_of(&page, "laptop");
    app.admin
        .canned_unset_reply(AdminReply::Refused("cannot remove these settings".into()));
    let response = send(
        &app.router,
        cookie_form(
            &token,
            Method::POST,
            "/collector/save",
            &form_body(&[
                ("csrf", csrf.as_str()),
                ("client", "laptop"),
                ("fingerprint", &fingerprint),
                ("remove", "yes"),
            ]),
        ),
    )
    .await;
    assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY);
    let text = body_text(response).await;
    assert!(text.contains("cannot remove these settings"), "{text}");
    // The stored list still shows in its field, not a blank card.
    assert!(text.contains(">bank.bg</textarea>"), "{text}");
    assert!(
        text.contains("<option value=\"set\" selected=\"selected\">Set here</option>"),
        "{text}"
    );
    assert_eq!(
        app.admin.unset_call_log(),
        vec!["collector.laptop".to_string()]
    );

    // A remove that is not refused removes the section.
    app.admin.canned_unset_reply(AdminReply::Done(SettingsDone {
        text: "removed".into(),
        change: None,
    }));
    let response = send(
        &app.router,
        cookie_form(
            &token,
            Method::POST,
            "/collector/save",
            &form_body(&[
                ("csrf", csrf.as_str()),
                ("client", "laptop"),
                ("fingerprint", &fingerprint),
                ("remove", "yes"),
            ]),
        ),
    )
    .await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    assert_eq!(
        app.admin.unset_call_log(),
        vec![
            "collector.laptop".to_string(),
            "collector.laptop".to_string()
        ]
    );
}

/// 27. "These settings changed" shows the change: a list
///     and a yes/no that were changed meanwhile come back as "Stored now:" lines,
///     escaped, in the fields' descriptions.
#[tokio::test]
async fn a_changed_save_shows_what_is_stored_now() {
    let (app, token, csrf) = canned_app().await;
    let page = page_of(&app, &token).await;
    let fingerprint = fingerprint_of(&page, "laptop");
    // Meanwhile laptop's stored firefox.enabled became false and its exclude
    // hosts became a hostile string.
    app.admin.set_sections(Ok(vec![section(
        "collector",
        vec![
            key(
                "collector.laptop.firefox.enabled",
                ValueType::Bool,
                "false",
                &[],
            ),
            key(
                "collector.laptop.firefox.exclude_hosts",
                ValueType::List,
                "[\"<b>new.bg</b>\"]",
                &["<b>new.bg</b>"],
            ),
        ],
    )]));
    let response = post_complete(
        &app,
        &token,
        &csrf,
        "laptop",
        &fingerprint,
        &[
            ("firefox_enabled", Some("yes")),
            ("firefox_exclude_hosts_mode", Some("set")),
            ("firefox_exclude_hosts", Some("typed.bg")),
        ],
    )
    .await;
    assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY);
    let text = body_text(response).await;
    assert!(
        text.contains("These settings changed since you opened the page."),
        "{text}"
    );
    // The yes/no and the list, stored as they are now, escaped.
    assert!(text.contains("Stored now: No"), "{text}");
    assert!(
        text.contains("Stored now: &lt;b&gt;new.bg&lt;/b&gt;"),
        "{text}"
    );
    assert!(!text.contains("Stored now: <b>"), "{text}");
    // The lines are in the fields' descriptions (the hint id leads).
    assert!(
        text.contains(
            "aria-describedby=\"collector-firefox_enabled-hint collector-firefox_enabled-stored\""
        ),
        "{text}"
    );
    assert!(
        text.contains("aria-describedby=\"collector-firefox_exclude_hosts-hint collector-firefox_exclude_hosts-stored\""),
        "{text}"
    );
    assert!(app.admin.set_call_log().is_empty());
    assert!(app.admin.unset_call_log().is_empty());
}

/// 28. An unchanged list is not marked as changed: the
///     browser posts `\r\n` between the lines, the list is compared as lines —
///     the same two entries post the same list, and no "Stored now:" line
///     stands.
#[tokio::test]
async fn an_unchanged_list_is_not_marked_as_changed() {
    let (app, token, csrf) = canned_app().await;
    let page = page_of(&app, &token).await;
    let fingerprint = fingerprint_of(&page, "laptop");
    // Meanwhile the stored exclude_hosts becomes two entries; the user posts
    // the same two, split by the browser's `\r\n`.
    app.admin.set_sections(Ok(vec![section(
        "collector",
        vec![
            key(
                "collector.laptop.firefox.enabled",
                ValueType::Bool,
                "true",
                &[],
            ),
            key(
                "collector.laptop.firefox.exclude_hosts",
                ValueType::List,
                "[\"a.bg\", \"b.bg\"]",
                &["a.bg", "b.bg"],
            ),
        ],
    )]));
    let response = post_complete(
        &app,
        &token,
        &csrf,
        "laptop",
        &fingerprint,
        &[
            ("firefox_enabled", Some("yes")),
            ("firefox_exclude_hosts_mode", Some("set")),
            ("firefox_exclude_hosts", Some("a.bg\r\nb.bg\n")),
        ],
    )
    .await;
    assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY);
    let text = body_text(response).await;
    assert!(
        text.contains("These settings changed since you opened the page."),
        "{text}"
    );
    assert!(!text.contains("Stored now:"), "{text}");
}

/// 29. A stored empty list says "an empty list", not "the computer's own file".
#[tokio::test]
async fn a_stored_empty_list_says_an_empty_list() {
    let (app, token, csrf) = canned_app().await;
    let page = page_of(&app, &token).await;
    let fingerprint = fingerprint_of(&page, "laptop");
    // Meanwhile the stored exclude_hosts becomes an empty list.
    app.admin.set_sections(Ok(vec![section(
        "collector",
        vec![
            key(
                "collector.laptop.firefox.enabled",
                ValueType::Bool,
                "true",
                &[],
            ),
            key(
                "collector.laptop.firefox.exclude_hosts",
                ValueType::List,
                "[]",
                &[],
            ),
        ],
    )]));
    let response = post_complete(
        &app,
        &token,
        &csrf,
        "laptop",
        &fingerprint,
        &[("firefox_enabled", Some("yes"))],
    )
    .await;
    assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY);
    let text = body_text(response).await;
    assert!(text.contains("Stored now: an empty list"), "{text}");
}

/// 30. The stored entries are joined with ", ", not with a line break.
#[tokio::test]
async fn the_stored_entries_are_joined_with_a_comma() {
    let (app, token, csrf) = canned_app().await;
    let page = page_of(&app, &token).await;
    let fingerprint = fingerprint_of(&page, "laptop");
    app.admin.set_sections(Ok(vec![section(
        "collector",
        vec![
            key(
                "collector.laptop.firefox.enabled",
                ValueType::Bool,
                "true",
                &[],
            ),
            key(
                "collector.laptop.firefox.exclude_hosts",
                ValueType::List,
                "[\"a.bg\", \"b.bg\"]",
                &["a.bg", "b.bg"],
            ),
        ],
    )]));
    let response = post_complete(
        &app,
        &token,
        &csrf,
        "laptop",
        &fingerprint,
        &[
            ("firefox_enabled", Some("yes")),
            ("firefox_exclude_hosts_mode", Some("set")),
            ("firefox_exclude_hosts", Some("zz.bg")),
        ],
    )
    .await;
    assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY);
    let text = body_text(response).await;
    assert!(text.contains("Stored now: a.bg, b.bg"), "{text}");
}

/// 31. When the whole section is gone meanwhile, every field that was posted as
///     set gets "Stored now: the computer's own file": a
///     missing stored field is the default.
#[tokio::test]
async fn a_gone_section_marks_every_posted_set_field() {
    let (app, token, csrf) = canned_app().await;
    let page = page_of(&app, &token).await;
    let fingerprint = fingerprint_of(&page, "laptop");
    // A section list without any laptop key: the section is gone (`changed()` still holds a laptop key and would pass on the old
    // code).
    app.admin.set_sections(Ok(vec![section(
        "collector",
        vec![key(
            "collector.gone.folders.paths",
            ValueType::List,
            "[\"~/notes\"]",
            &["~/notes"],
        )],
    )]));
    let response = post_complete(
        &app,
        &token,
        &csrf,
        "laptop",
        &fingerprint,
        &[
            ("firefox_exclude_hosts_mode", Some("set")),
            ("firefox_exclude_hosts", Some("a.bg")),
            ("folders_paths_mode", Some("set")),
            ("folders_paths", Some("~/x")),
            ("folders_max_files_mode", Some("set")),
            ("folders_max_files", Some("50000")),
        ],
    )
    .await;
    assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY);
    let text = body_text(response).await;
    assert!(
        text.contains("These settings changed since you opened the page."),
        "{text}"
    );
    // The three fields posted as set, and nothing for the fields posted local.
    assert_eq!(
        text.matches("Stored now: the computer's own file").count(),
        3,
        "{text}"
    );
    assert!(
        !text.contains("collector-firefox_keep_query-stored"),
        "{text}"
    );
    assert!(app.admin.set_call_log().is_empty());
    assert!(app.admin.unset_call_log().is_empty());
}

/// 32. only the fields set here stand open; the rest sit in the
///     card's closed "Not set here" part, in the same groups. `laptop` has two
///     set (firefox.enabled and firefox.exclude_hosts), `gone` one (folders.paths).
#[tokio::test]
async fn only_set_fields_are_open() {
    let (app, token, _csrf) = canned_app().await;
    let page = page_of(&app, &token).await;
    let card = between(&page, "id=\"client-laptop\"", "</li>");
    let (open, folded) = card
        .split_once("<details")
        .map_or((card.as_str(), ""), |(head, rest)| (head, rest));
    // The two set fields stand open, with their values.
    assert!(open.contains("<select name=\"firefox_enabled\""), "{open}");
    assert!(
        open.contains("<option value=\"yes\" selected=\"selected\">Yes</option>"),
        "{open}"
    );
    assert!(open.contains(">bank.bg</textarea>"), "{open}");
    // The folded part holds the other seven, in their groups.
    assert!(
        folded.contains("<textarea name=\"folders_paths\""),
        "{folded}"
    );
    assert!(
        folded.contains("<select name=\"firefox_keep_query\""),
        "{folded}"
    );
    assert!(!open.contains("<textarea name=\"folders_paths\""), "{open}");
    assert!(folded.contains("Not set here (7)"), "{folded}");
    // A card with one set field: eight folded, the set one open.
    let gone = between(&page, "id=\"client-gone\"", "</li>");
    assert!(gone.contains("Not set here (8)"), "{gone}");
    let gone_open = gone
        .split_once("<details")
        .map_or(gone.as_str(), |(head, _)| head);
    assert!(gone_open.contains(">~/notes</textarea>"), "{gone}");
    assert!(
        !gone_open.contains("<select name=\"firefox_enabled\""),
        "{gone}"
    );
}

/// 33. a field the save refused stands open even when it is not
///     set here, and says why — the error in the edit form's look: the icon
///     outside the label, `aria-describedby`, `aria-invalid` and the autofocus.
#[tokio::test]
async fn a_refused_field_is_open_and_says_why() {
    let (app, token, csrf) = canned_app().await;
    let page = page_of(&app, &token).await;
    let fingerprint = fingerprint_of(&page, "laptop");
    // A bad answer on a field that is not set here: firefox.enabled stays local.
    let response = post_complete(
        &app,
        &token,
        &csrf,
        "laptop",
        &fingerprint,
        &[("firefox_enabled", Some("maybe"))],
    )
    .await;
    assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY);
    let text = body_text(response).await;
    let card = between(&text, "id=\"client-laptop\"", "</li>");
    let (open, folded) = card
        .split_once("<details")
        .map_or((card.as_str(), ""), |(head, rest)| (head, rest));
    assert!(
        open.contains("Read Firefox history: choose Yes, No or the computer's own file"),
        "{open}"
    );
    assert!(!folded.contains("Read Firefox history: choose"), "{folded}");
    // The error line: the icon beside the words, outside the label.
    assert!(
        open.contains("<p class=\"is-bad\" id=\"collector-firefox_enabled-error\">"),
        "{open}"
    );
    assert!(open.contains("aria-invalid=\"true\""), "{open}");
    assert!(open.contains("autofocus"), "{open}");
    assert!(
        open.contains(
            "aria-describedby=\"collector-firefox_enabled-hint collector-firefox_enabled-error\""
        ),
        "{open}"
    );
    // Nothing was written.
    assert!(app.admin.set_call_log().is_empty());
    assert!(app.admin.unset_call_log().is_empty());
}

/// 34. the sum counts the fields set here — "2 of 9 set here,
///     the rest comes from the computer's own file." on `laptop`, "1 of 9" on
///     `gone`.
#[tokio::test]
async fn the_sum_counts() {
    let (app, token, _csrf) = canned_app().await;
    let page = page_of(&app, &token).await;
    assert!(
        page.contains("2 of 9 set here, the rest comes from the computer's own file."),
        "{page}"
    );
    let gone = between(&page, "id=\"client-gone\"", "</li>");
    assert!(
        gone.contains("1 of 9 set here, the rest comes from the computer's own file."),
        "{gone}"
    );
}

/// 35. the fold does not change what posts — every field keeps
///     its own name and id, open or folded, so the posted form is the same one.
#[tokio::test]
async fn the_posted_names_are_unchanged() {
    let (app, token, _csrf) = canned_app().await;
    let page = page_of(&app, &token).await;
    for name in [
        "firefox_enabled",
        "firefox_keep_query",
        "folders_enabled",
        "folders_follow_symlinks",
    ] {
        assert!(page.contains(&format!("name=\"{name}\"")), "{name} missing");
        assert!(
            page.contains(&format!("id=\"collector-{name}\"")),
            "{name} missing"
        );
    }
    for name in [
        "firefox_exclude_hosts",
        "folders_paths",
        "folders_exclude",
        "folders_text_extensions",
        "folders_max_files",
    ] {
        assert!(page.contains(&format!("name=\"{name}\"")), "{name} missing");
        assert!(
            page.contains(&format!("name=\"{name}_mode\"")),
            "{name}_mode missing"
        );
        assert!(
            page.contains(&format!("id=\"collector-{name}\"")),
            "{name} missing"
        );
        assert!(
            page.contains(&format!("id=\"collector-{name}-mode\"")),
            "{name}-mode missing"
        );
    }
}

/// 36. after a refused save the sum counts what is stored,
///     not what was typed — a newly set field in the refused post does not raise
///     the sum.
#[tokio::test]
async fn a_refused_save_keeps_the_stored_sum() {
    let (app, token, csrf) = canned_app().await;
    let page = page_of(&app, &token).await;
    let fingerprint = fingerprint_of(&page, "laptop");
    let response = post_complete(
        &app,
        &token,
        &csrf,
        "laptop",
        &fingerprint,
        &[
            ("firefox_keep_query", Some("yes")),
            ("firefox_enabled", Some("local")),
            ("folders_paths_mode", Some("set")),
            ("folders_paths", Some("~/typed")),
            ("folders_max_files_mode", Some("set")),
            ("folders_max_files", Some("0")),
        ],
    )
    .await;
    assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY);
    let text = body_text(response).await;
    // The stored two (firefox.enabled, firefox.exclude_hosts), not the three
    // the post typed (keep_query, paths, max_files).
    assert!(
        text.contains("2 of 9 set here, the rest comes from the computer's own file."),
        "{text}"
    );
}

/// 37. a field the section sets, posted as the computer's
///     own file in a refused save, stands open — it is a change that waits — and
///     the sum still counts what is stored.
#[tokio::test]
async fn a_stored_field_posted_local_stands_open() {
    let (app, token, csrf) = canned_app().await;
    let page = page_of(&app, &token).await;
    let fingerprint = fingerprint_of(&page, "laptop");
    // firefox.enabled is stored true; the post moves it to the computer's own
    // file and breaks max_files.
    let response = post_complete(
        &app,
        &token,
        &csrf,
        "laptop",
        &fingerprint,
        &[
            ("firefox_enabled", Some("local")),
            ("folders_max_files_mode", Some("set")),
            ("folders_max_files", Some("0")),
        ],
    )
    .await;
    assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY);
    let text = body_text(response).await;
    assert!(text.contains("2 of 9 set here"), "{text}");
    let card = between(&text, "id=\"client-laptop\"", "</li>");
    let (open, _folded) = card
        .split_once("<details")
        .map_or((card.as_str(), ""), |(head, rest)| (head, rest));
    // The stored field stands open, on the computer's own file.
    assert!(open.contains("<select name=\"firefox_enabled\""), "{open}");
    assert!(
        open.contains("<option value=\"local\" selected=\"selected\">"),
        "{open}"
    );
}

/// 38. a refused number marks the value's control only —
///     `aria-invalid`, the hint and the error in `aria-describedby`, the
///     autofocus — and the mode select stays unmarked.
#[tokio::test]
async fn a_refused_number_marks_the_value_only() {
    let (app, token, csrf) = canned_app().await;
    let page = page_of(&app, &token).await;
    let fingerprint = fingerprint_of(&page, "laptop");
    let response = post_complete(
        &app,
        &token,
        &csrf,
        "laptop",
        &fingerprint,
        &[
            ("folders_max_files_mode", Some("set")),
            ("folders_max_files", Some("0")),
        ],
    )
    .await;
    assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY);
    let text = body_text(response).await;
    let card = between(&text, "id=\"client-laptop\"", "</li>");
    let input = between(
        &card,
        "<input type=\"number\" name=\"folders_max_files\"",
        ">",
    );
    assert!(input.contains("aria-invalid=\"true\""), "{input}");
    assert!(
        input.contains(
            "aria-describedby=\"collector-folders_max_files-hint collector-folders_max_files-error\""
        ),
        "{input}"
    );
    assert!(input.contains("autofocus"), "{input}");
    let mode = between(&card, "<select name=\"folders_max_files_mode\"", ">");
    assert!(!mode.contains("aria-invalid"), "{mode}");
    assert!(!mode.contains("autofocus"), "{mode}");
    assert!(!mode.contains("-error"), "{mode}");
}

/// 39. a refused list (201 lines) marks the text area
///     only; the mode select stays unmarked.
#[tokio::test]
async fn a_refused_list_marks_the_value_only() {
    let (app, token, csrf) = canned_app().await;
    let page = page_of(&app, &token).await;
    let fingerprint = fingerprint_of(&page, "laptop");
    let many: String = (1..=201)
        .map(|n| format!("h{n}.bg"))
        .collect::<Vec<_>>()
        .join("\n");
    let response = post_complete(
        &app,
        &token,
        &csrf,
        "laptop",
        &fingerprint,
        &[
            ("folders_paths_mode", Some("set")),
            ("folders_paths", Some(&many)),
        ],
    )
    .await;
    assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY);
    let text = body_text(response).await;
    let card = between(&text, "id=\"client-laptop\"", "</li>");
    let area = between(&card, "<textarea name=\"folders_paths\"", ">");
    assert!(area.contains("aria-invalid=\"true\""), "{area}");
    assert!(
        area.contains(
            "aria-describedby=\"collector-folders_paths-hint collector-folders_paths-error\""
        ),
        "{area}"
    );
    assert!(area.contains("autofocus"), "{area}");
    let mode = between(&card, "<select name=\"folders_paths_mode\"", ">");
    assert!(!mode.contains("aria-invalid"), "{mode}");
    assert!(!mode.contains("autofocus"), "{mode}");
    assert!(!mode.contains("-error"), "{mode}");
}

/// 40. a bad mode marks the mode select — `aria-invalid`,
///     the hint and the error in `aria-describedby`, the autofocus — and the
///     value stays unmarked.
#[tokio::test]
async fn a_bad_mode_marks_the_mode_select() {
    let (app, token, csrf) = canned_app().await;
    let page = page_of(&app, &token).await;
    let fingerprint = fingerprint_of(&page, "laptop");
    let response = post_complete(
        &app,
        &token,
        &csrf,
        "laptop",
        &fingerprint,
        &[("folders_paths_mode", Some("maybe"))],
    )
    .await;
    assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY);
    let text = body_text(response).await;
    let card = between(&text, "id=\"client-laptop\"", "</li>");
    let mode = between(&card, "<select name=\"folders_paths_mode\"", ">");
    assert!(mode.contains("aria-invalid=\"true\""), "{mode}");
    assert!(
        mode.contains(
            "aria-describedby=\"collector-folders_paths-hint collector-folders_paths-error\""
        ),
        "{mode}"
    );
    assert!(mode.contains("autofocus"), "{mode}");
    let area = between(&card, "<textarea name=\"folders_paths\"", ">");
    assert!(!area.contains("aria-invalid=\"true\""), "{area}");
    assert!(!area.contains("autofocus"), "{area}");
    assert!(!area.contains("-error"), "{area}");
}

/// The app with `laptop` (one stored field) and `fresh` (a live collector with
/// nothing stored), logged in.
async fn fresh_app() -> (App, String, String) {
    let app = app().await;
    app.admin.set_clients(Ok(vec![
        client("laptop", &[Scope::Read, Scope::Collect], false),
        client("fresh", &[Scope::Collect], false),
    ]));
    app.admin.set_sections(Ok(vec![section(
        "collector",
        vec![key(
            "collector.laptop.firefox.enabled",
            ValueType::Bool,
            "true",
            &[],
        )],
    )]));
    let (token, csrf) = login(&app).await;
    (app, token, csrf)
}

/// 41. the "removes these settings" line stands only when
///     something is stored — not on a computer with nothing stored.
#[tokio::test]
async fn the_removes_line_stands_only_when_something_is_stored() {
    let (app, token, _csrf) = fresh_app().await;
    let page = page_of(&app, &token).await;
    assert_eq!(
        page.matches("Saving with every field on the computer's own file removes these settings.")
            .count(),
        1,
        "{page}"
    );
    let fresh = between(&page, "id=\"client-fresh\"", "</li>");
    assert!(!fresh.contains("removes these settings"), "{fresh}");
}

/// 42. a save with every field on the computer's own file
///     on a computer without stored settings says "Nothing is set here for
///     <name>." and writes nothing.
#[tokio::test]
async fn an_empty_save_on_a_computer_with_nothing_stored_writes_nothing() {
    let (app, token, csrf) = fresh_app().await;
    let page = page_of(&app, &token).await;
    let fingerprint = fingerprint_of(&page, "fresh");
    let response = post_complete(&app, &token, &csrf, "fresh", &fingerprint, &[]).await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    assert!(app.admin.set_call_log().is_empty());
    assert!(app.admin.unset_call_log().is_empty());
    let text = follow_flash(&app, &token, response).await;
    assert!(text.contains("Nothing is set here for fresh."), "{text}");
}

/// 43. a card with nothing set reads "Nothing set here,
///     everything comes from the computer's own file."; the stored card keeps
///     its count.
#[tokio::test]
async fn a_card_with_nothing_set_says_so() {
    let (app, token, _csrf) = fresh_app().await;
    let page = page_of(&app, &token).await;
    let fresh = between(&page, "id=\"client-fresh\"", "</li>");
    assert!(
        fresh.contains("Nothing set here, everything comes from the computer's own file."),
        "{fresh}"
    );
    let laptop = between(&page, "id=\"client-laptop\"", "</li>");
    assert!(laptop.contains("1 of 9 set here"), "{laptop}");
}

/// 44. a field with an ignored stored value stands open,
///     before the closed part, with its "Saving removes it" line.
#[tokio::test]
async fn an_ignored_field_stands_open() {
    let app = app().await;
    app.admin
        .set_clients(Ok(vec![client("laptop", &[Scope::Collect], false)]));
    app.admin.set_sections(Ok(vec![section(
        "collector",
        vec![key(
            "collector.laptop.firefox.keep_query",
            ValueType::Text,
            "yes",
            &[],
        )],
    )]));
    let (token, _csrf) = login(&app).await;
    let page = page_of(&app, &token).await;
    let card = between(&page, "id=\"client-laptop\"", "</li>");
    let (open, _folded) = card
        .split_once("<details")
        .map_or((card.as_str(), ""), |(head, rest)| (head, rest));
    assert!(
        open.contains("<select name=\"firefox_keep_query\""),
        "{open}"
    );
    assert!(
        open.contains("The stored value is not valid and is ignored. Saving removes it."),
        "{open}"
    );
}

/// 45. a field with a "Stored now:" note stands open,
///     before the closed part.
#[tokio::test]
async fn a_stored_now_field_stands_open() {
    let (app, token, csrf) = canned_app().await;
    let page = page_of(&app, &token).await;
    let fingerprint = fingerprint_of(&page, "laptop");
    // Meanwhile laptop's stored firefox.enabled became false.
    app.admin.set_sections(Ok(vec![section(
        "collector",
        vec![key(
            "collector.laptop.firefox.enabled",
            ValueType::Bool,
            "false",
            &[],
        )],
    )]));
    let response = post_complete(
        &app,
        &token,
        &csrf,
        "laptop",
        &fingerprint,
        &[("firefox_enabled", Some("yes"))],
    )
    .await;
    assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY);
    let text = body_text(response).await;
    let card = between(&text, "id=\"client-laptop\"", "</li>");
    let (open, _folded) = card
        .split_once("<details")
        .map_or((card.as_str(), ""), |(head, rest)| (head, rest));
    assert!(open.contains("<select name=\"firefox_enabled\""), "{open}");
    assert!(open.contains("Stored now: No"), "{open}");
}

/// 46. the closed part is exactly `<details
///     class="system">` (closed) with a real `h3` in its summary.
#[tokio::test]
async fn the_closed_part_is_a_system_details_with_a_heading() {
    let (app, token, _csrf) = canned_app().await;
    let page = page_of(&app, &token).await;
    assert!(page.contains("<details class=\"system\">"), "{page}");
    assert!(!page.contains("<details class=\"system\" open"), "{page}");
    assert!(page.contains("<summary><h3>Not set here"), "{page}");
}

/// 47. a card with nothing set has no open field and
///     folds all nine.
#[tokio::test]
async fn a_card_with_nothing_set_folds_all_nine() {
    let (app, token, _csrf) = fresh_app().await;
    let page = page_of(&app, &token).await;
    let fresh = between(&page, "id=\"client-fresh\"", "</li>");
    let (open, folded) = fresh
        .split_once("<details")
        .map_or((fresh.as_str(), ""), |(head, rest)| (head, rest));
    assert!(!open.contains("<select"), "{open}");
    assert!(!open.contains("<textarea"), "{open}");
    assert!(!open.contains("type=\"number\""), "{open}");
    assert!(folded.contains("Not set here (9)"), "{folded}");
}

/// 47b. a card with nothing set puts its Save inside the closed
///      "Not set here" part, after its fields — the filled button no longer
///      stands under a folded part with nothing to save above it. A card with
///      something set keeps its Save below the part. The part is a `<details>`,
///      so it works without a script.
#[tokio::test]
async fn a_card_with_nothing_set_puts_its_save_inside_the_folded_part() {
    let (app, token, _csrf) = fresh_app().await;
    let page = page_of(&app, &token).await;
    let fresh = between(&page, "id=\"client-fresh\"", "</li>");
    let (_, rest) = fresh
        .split_once("<details")
        .unwrap_or_else(|| panic!("the folded part stands: {fresh}"));
    let (part, after) = rest
        .split_once("</details>")
        .unwrap_or_else(|| panic!("the part closes: {rest}"));
    let (fields, actions) = part
        .split_once("collector-actions")
        .unwrap_or_else(|| panic!("the Save stands inside the part: {part}"));
    assert!(
        fields.contains("<select name=\"firefox_enabled\""),
        "{fields}"
    );
    assert!(
        fields.contains("<textarea name=\"folders_paths\""),
        "{fields}"
    );
    assert!(actions.contains(">Save<"), "{actions}");
    // Nothing of the Save stands below the part's own end.
    assert!(!after.contains("collector-actions"), "{after}");
    // The card with something set: its Save stands after the part.
    let laptop = between(&page, "id=\"client-laptop\"", "</li>");
    let (_, tail) = laptop
        .split_once("<details")
        .unwrap_or_else(|| panic!("the folded part stands: {laptop}"));
    let (inside, below) = tail
        .split_once("</details>")
        .unwrap_or_else(|| panic!("the part closes: {tail}"));
    assert!(!inside.contains("collector-actions"), "{inside}");
    assert!(below.contains("collector-actions"), "{below}");
}

/// 47c. a refused value opens its field on a card with nothing
///      set, so the Save stands below the closed part, not folded inside it —
///      the open field has something to save.
#[tokio::test]
async fn a_refused_value_on_a_fresh_card_keeps_the_save_below_the_part() {
    let (app, token, csrf) = fresh_app().await;
    let page = page_of(&app, &token).await;
    let fingerprint = fingerprint_of(&page, "fresh");
    let response = post_complete(
        &app,
        &token,
        &csrf,
        "fresh",
        &fingerprint,
        &[
            ("folders_max_files_mode", Some("set")),
            ("folders_max_files", Some("0")),
        ],
    )
    .await;
    assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY);
    let text = body_text(response).await;
    let fresh = between(&text, "id=\"client-fresh\"", "</li>");
    let (_, rest) = fresh
        .split_once("<details")
        .unwrap_or_else(|| panic!("the folded part stands: {fresh}"));
    let (part, after) = rest
        .split_once("</details>")
        .unwrap_or_else(|| panic!("the part closes: {rest}"));
    assert!(!part.contains("collector-actions"), "{part}");
    assert!(after.contains("collector-actions"), "{after}");
}

/// 47d. a stale fingerprint on a card with nothing set — the refusal
///      names no field, so no field opens, but the card's alert keeps the Save
///      below the folded part: the `card.alert.is_none()` half of.
#[tokio::test]
async fn a_stale_fingerprint_on_a_fresh_card_keeps_the_save_below_the_part() {
    let (app, token, csrf) = fresh_app().await;
    let response = post_complete(&app, &token, &csrf, "fresh", "not-the-fingerprint", &[]).await;
    assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY);
    let text = body_text(response).await;
    assert!(
        text.contains("These settings changed since you opened the page."),
        "{text}"
    );
    let fresh = between(&text, "id=\"client-fresh\"", "</li>");
    let (_, rest) = fresh
        .split_once("<details")
        .unwrap_or_else(|| panic!("the folded part stands: {fresh}"));
    let (part, after) = rest
        .split_once("</details>")
        .unwrap_or_else(|| panic!("the part closes: {rest}"));
    assert!(!part.contains("collector-actions"), "{part}");
    assert!(after.contains("collector-actions"), "{after}");
}

/// 48. all nine hints, each ending with the key's path.
#[tokio::test]
async fn every_hint_ends_with_its_path() {
    let (app, token, _csrf) = canned_app().await;
    let page = page_of(&app, &token).await;
    for (name, hint) in [
        ("firefox_enabled", "firefox.enabled in the file"),
        (
            "firefox_exclude_hosts",
            "One per line, e.g. bank.bg. firefox.exclude_hosts in the file",
        ),
        ("firefox_keep_query", "firefox.keep_query in the file"),
        ("folders_enabled", "folders.enabled in the file"),
        (
            "folders_paths",
            "One per line, e.g. ~/notes. folders.paths in the file",
        ),
        (
            "folders_exclude",
            "One per line, e.g. build. Empty means none. folders.exclude in the file",
        ),
        (
            "folders_text_extensions",
            "One per line, e.g. md. Empty means none. folders.text_extensions in the file",
        ),
        ("folders_max_files", "folders.max_files in the file"),
        (
            "folders_follow_symlinks",
            "folders.follow_symlinks in the file",
        ),
    ] {
        assert!(
            page.contains(&format!("collector-{name}-hint\">{hint}</p>")),
            "{name}: {hint} missing"
        );
    }
}
