//! The passive history page tests: the search form and results
//! over a memory store with records upserted through the collector's port — the
//! sensitivity gate (the store is never asked without the toggle), the page's own
//! check for a bad date, the engine's own sentences for a bad query or kind, the
//! narrowing, the cut, the escaping and the form's echo.

// Test code fails loudly on broken preconditions (same reason as the api tests' allow).
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "test code fails loudly on broken preconditions; R6's ban is for library code"
)]

mod support;

use axum::extract::Request;
use axum::http::Method;
use axum::http::StatusCode;
use letopis_core::passive::{NewPassiveRecord, PassiveKind};
use letopis_core::ports::{Clock, PassiveRepo};
use serde_json::json;
use support::{App, app, body_text, cookie_form, form_body, login, send};

/// The page at `uri` for a session.
async fn page(app: &App, token: &str, uri: &str) -> String {
    body_text(send(&app.router, cookie_form(token, Method::GET, uri, "")).await).await
}

/// Turn the session's "show sensitive" on: `303` to the page.
async fn turn_sensitive_on(app: &App, token: &str, csrf: &str) {
    let response = send(
        &app.router,
        cookie_form(
            token,
            Method::POST,
            "/session/sensitive",
            &form_body(&[("csrf", csrf), ("on", "1"), ("next", "/history")]),
        ),
    )
    .await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
}

/// One record of `kind` with `title`, `location` and `text`, at the `at` day.
async fn seed(
    app: &App,
    kind: PassiveKind,
    key: &str,
    title: &str,
    location: &str,
    text: &str,
    at: &str,
) {
    app.store
        .upsert_passive(
            "test",
            &[NewPassiveRecord {
                kind,
                key: key.to_string(),
                title: title.to_string(),
                location: location.to_string(),
                text: text.to_string(),
                at: at.parse().expect("the timestamp parses"),
                meta: json!({}),
            }],
            app.clock.now(),
        )
        .await
        .expect("the record upserts");
}

/// 1. Without the toggle the page holds no form at all: the sentence
///    and the "Show sensitive things" button, which comes back to this address
///    with what was in it (a short query kept whole). A matching record's
///    title and text are absent from the body.
#[tokio::test]
async fn the_switched_off_page_has_no_form() {
    let app = app().await;
    seed(
        &app,
        PassiveKind::Visit,
        "v1",
        "Heat pumps",
        "https://example.com/heat-pumps",
        "about heat pumps and their efficiency",
        "2026-12-08T09:00:00Z",
    )
    .await;
    let (token, _csrf) = login(&app).await;
    let text = page(&app, &token, "/history?q=heat").await;
    assert!(
        !text.contains("<form method=\"get\""),
        "the switched-off page has no search form: {text}"
    );
    assert!(
        text.contains("<div class=\"msg msg-note\">"),
        "the sentence is a Note message: {text}"
    );
    assert!(
        text.contains("Saved history is sensitive. Show sensitive things to search it."),
        "{text}"
    );
    assert!(text.contains("Show sensitive things"), "{text}");
    assert!(
        text.contains("name=\"next\" value=\"/history?q=heat\""),
        "the button comes back with the query: {text}"
    );
    assert!(!text.contains("Heat pumps"), "{text}");
    assert!(!text.contains("about heat pumps"), "{text}");
    assert!(!text.contains("Nothing in the saved history"), "{text}");
}

/// 2. Without the toggle a bad query is not validated: the punctuation-only query
///    the engine would answer with 400 comes back 200 with the notice, proving
///    `api_reads::history` is never called.
#[tokio::test]
async fn without_the_toggle_a_bad_query_is_not_validated() {
    let app = app().await;
    let (token, _csrf) = login(&app).await;
    let response = send(
        &app.router,
        cookie_form(
            &token,
            Method::GET,
            "/history?q=...&kind=nope&since=yesterday",
            "",
        ),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    let text = body_text(response).await;
    assert!(text.contains("Saved history is sensitive."), "{text}");
    assert!(!text.contains("query needs"), "{text}");
    assert!(!text.contains("query must be"), "{text}");
}

/// 3. With the toggle a query lists the matching records: the title
///    first, then the muted "kind · date · place" line with the web address
///    place as a link, then the record text cut to 400 characters.
#[tokio::test]
async fn with_the_toggle_a_query_lists_matching_records() {
    let app = app().await;
    seed(
        &app,
        PassiveKind::Visit,
        "v1",
        "Heat pumps",
        "https://example.com/heat-pumps",
        "about heat pumps and their efficiency",
        "2026-12-08T09:00:00Z",
    )
    .await;
    seed(
        &app,
        PassiveKind::File,
        "f1",
        "Heat manual",
        "/home/owner/notes.txt",
        &format!("{}TAIL", "word ".repeat(300)),
        "2026-12-08T08:00:00Z",
    )
    .await;
    // a record without a title — it starts with its
    // line, no empty heading above it.
    seed(
        &app,
        PassiveKind::Visit,
        "v2",
        "",
        "https://example.com/untitled",
        "about heat pumps too",
        "2026-12-08T07:30:00Z",
    )
    .await;
    let (token, csrf) = login(&app).await;
    turn_sensitive_on(&app, &token, &csrf).await;
    let text = page(&app, &token, "/history?q=heat").await;
    // 09:00 UTC in Sofia is 11:00.
    assert!(text.contains("<h3>Heat pumps</h3>"), "{text}");
    assert_eq!(text.matches("<h3>").count(), 2, "{text}");
    assert!(
        text.contains("Visit · 2026-12-08 09:30"),
        "the untitled record's line stands: {text}"
    );
    assert!(
        text.contains("<a href=\"https://example.com/untitled\""),
        "the untitled record's place is a link: {text}"
    );
    assert!(
        text.contains("Visit · 2026-12-08 11:00"),
        "the muted kind and date line: {text}"
    );
    assert!(
        text.contains("<a href=\"https://example.com/heat-pumps\" rel=\"noreferrer noopener\">https://example.com/heat-pumps</a>"),
        "the web address place is a link: {text}"
    );
    assert!(text.contains("about heat pumps"), "{text}");
    // The second record's text is cut: the tail beyond the cut is absent.
    assert!(text.contains("…"), "{text}");
    assert!(!text.contains("TAIL"), "{text}");
    assert!(text.contains("<h3>Heat manual</h3>"), "{text}");
    assert!(
        text.contains("File · 2026-12-08 10:00"),
        "the second record's line: {text}"
    );
    // A path place stays text in `<code>`: no link around it.
    assert!(
        text.contains("<code>/home/owner/notes.txt</code>"),
        "{text}"
    );
}

/// 4. The kind select is `All` plus one option per [`PassiveKind::ALL`] wire
///    name — from the enum, never a fixed word list.
#[tokio::test]
async fn the_kind_select_comes_from_passive_kind_all() {
    let app = app().await;
    let (token, csrf) = login(&app).await;
    turn_sensitive_on(&app, &token, &csrf).await;
    let text = page(&app, &token, "/history").await;
    for kind in PassiveKind::ALL {
        assert!(
            text.contains(&format!("value=\"{}\"", kind.as_wire())),
            "{text}"
        );
    }
    // The `All` option plus one per kind, nothing else.
    assert_eq!(
        text.matches("<option").count(),
        PassiveKind::ALL.len() + 1,
        "{text}"
    );
    assert!(!text.contains("selected=\"false\""), "{text}");
    // The nav carries the active History link.
    assert!(
        text.contains("href=\"/history\" aria-current=\"page\""),
        "{text}"
    );
}

/// 5. The kind and the dates narrow the results: only the file with `kind=file`,
///    only the 12-08 record with `since`, only the 12-07 one with `until`.
#[tokio::test]
async fn kind_since_until_narrow_the_results() {
    let app = app().await;
    seed(
        &app,
        PassiveKind::Visit,
        "v1",
        "Heat pumps",
        "https://example.com/a",
        "about heat pumps",
        "2026-12-08T09:00:00Z",
    )
    .await;
    seed(
        &app,
        PassiveKind::File,
        "f1",
        "Heat manual",
        "/home/owner/manual.txt",
        "the heat manual",
        "2026-12-07T09:00:00Z",
    )
    .await;
    let (token, csrf) = login(&app).await;
    turn_sensitive_on(&app, &token, &csrf).await;
    let kind = page(&app, &token, "/history?q=heat&kind=file").await;
    assert!(kind.contains("Heat manual"), "{kind}");
    assert!(!kind.contains("Heat pumps"), "{kind}");
    let since = page(&app, &token, "/history?q=heat&since=2026-12-08").await;
    assert!(since.contains("Heat pumps"), "{since}");
    assert!(!since.contains("Heat manual"), "{since}");
    let until = page(&app, &token, "/history?q=heat&until=2026-12-07").await;
    assert!(until.contains("Heat manual"), "{until}");
    assert!(!until.contains("Heat pumps"), "{until}");
}

/// 6. Without a query the page shows the form alone: no results, no empty-state
///    sentence.
#[tokio::test]
async fn no_query_shows_only_the_form() {
    let app = app().await;
    seed(
        &app,
        PassiveKind::Visit,
        "v1",
        "Heat pumps",
        "https://example.com/a",
        "about heat pumps",
        "2026-12-08T09:00:00Z",
    )
    .await;
    let (token, csrf) = login(&app).await;
    turn_sensitive_on(&app, &token, &csrf).await;
    let text = page(&app, &token, "/history").await;
    assert!(
        text.contains("<form method=\"get\" action=\"/history\""),
        "{text}"
    );
    assert!(
        text.contains("<label class=\"history-search\">Search"),
        "the search field's label reads Search: {text}"
    );
    assert!(!text.contains("<article"), "{text}");
    assert!(!text.contains("Nothing in the saved history"), "{text}");
    assert!(!text.contains("Saved history is sensitive"), "{text}");
}

/// 7. A bad query is 400 with the engine's own sentence: the punctuation-only
///    query and the 501-character one, each with the form on the page.
#[tokio::test]
async fn a_bad_query_is_400_with_the_engine_sentence() {
    let app = app().await;
    let (token, csrf) = login(&app).await;
    turn_sensitive_on(&app, &token, &csrf).await;
    let response = send(
        &app.router,
        cookie_form(&token, Method::GET, "/history?q=...", ""),
    )
    .await;
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    let text = body_text(response).await;
    assert!(
        text.contains("query needs at least one letter or digit"),
        "{text}"
    );
    assert!(
        text.contains("<form method=\"get\" action=\"/history\""),
        "{text}"
    );
    let long = "a".repeat(501);
    let response = send(
        &app.router,
        cookie_form(&token, Method::GET, &format!("/history?q={long}"), ""),
    )
    .await;
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    let text = body_text(response).await;
    assert!(text.contains("query must be 1 to 500 characters"), "{text}");
}

/// 8. A bad date is told at its field: 400, the typed text kept in a
///    text input with `aria-invalid`, and the message under the field — the
///    engine's own sentence is not shown, because the engine is never asked.
///    A good date keeps the picker.
#[tokio::test]
async fn a_bad_date_is_told_at_its_field() {
    let app = app().await;
    let (token, csrf) = login(&app).await;
    turn_sensitive_on(&app, &token, &csrf).await;
    let response = send(
        &app.router,
        cookie_form(&token, Method::GET, "/history?q=heat&since=yesterday", ""),
    )
    .await;
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    let text = body_text(response).await;
    assert!(
        text.contains("<input type=\"text\" name=\"since\" value=\"yesterday\""),
        "the typed text stays, in a text input: {text}"
    );
    assert!(text.contains("aria-invalid=\"true\""), "{text}");
    assert!(
        text.contains("This is not a date. Use the picker or YYYY-MM-DD."),
        "{text}"
    );
    assert!(
        !text.contains("must be a date in the form"),
        "the engine's sentence is not shown: {text}"
    );
    // The same for `until`, with the typed text kept.
    let until = page(&app, &token, "/history?q=heat&until=2026-13-40").await;
    assert!(
        until.contains("<input type=\"text\" name=\"until\" value=\"2026-13-40\""),
        "{until}"
    );
    // A date jiff accepts but the engine refuses keeps its typed text too:
    // the page requires the date to come back as typed.
    for typed in ["20261208", "2026-12-08T10:00"] {
        let text = page(&app, &token, &format!("/history?q=heat&since={typed}")).await;
        assert!(
            text.contains(&format!(
                "<input type=\"text\" name=\"since\" value=\"{typed}\""
            )),
            "{typed} keeps its text: {text}"
        );
        assert!(
            text.contains("This is not a date. Use the picker or YYYY-MM-DD."),
            "{typed}: {text}"
        );
    }
    // A good date keeps the picker and its value.
    let good = page(&app, &token, "/history?q=heat&since=2026-12-01").await;
    assert!(
        good.contains("<input type=\"date\" name=\"since\" value=\"2026-12-01\""),
        "{good}"
    );
    assert!(!good.contains("This is not a date"), "{good}");
}

/// the form sends `since=&until=` and `kind=` for the fields left
/// empty — an empty date or kind is absent, so the search answers 200 over the
/// records, never a 400 over the empty text.
#[tokio::test]
async fn a_search_with_blank_dates_works() {
    let app = app().await;
    seed(
        &app,
        PassiveKind::Visit,
        "v1",
        "Heat pumps",
        "https://example.com/a",
        "about heat pumps",
        "2026-12-08T09:00:00Z",
    )
    .await;
    let (token, csrf) = login(&app).await;
    turn_sensitive_on(&app, &token, &csrf).await;
    let response = send(
        &app.router,
        cookie_form(
            &token,
            Method::GET,
            "/history?q=heat&kind=&since=&until=",
            "",
        ),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    let text = body_text(response).await;
    assert!(text.contains("Heat pumps"), "{text}");
    assert!(!text.contains("This is not a date"), "{text}");
}

/// 9. No match says the one sentence and nothing else: no article, and no
///    "0 records" above it.
#[tokio::test]
async fn no_match_says_nothing_in_the_saved_history() {
    let app = app().await;
    let (token, csrf) = login(&app).await;
    turn_sensitive_on(&app, &token, &csrf).await;
    let text = page(&app, &token, "/history?q=zzznothing").await;
    assert!(
        text.contains("Nothing in the saved history for that."),
        "{text}"
    );
    assert!(!text.contains("<article"), "{text}");
    assert!(!text.contains("0 records"), "{text}");
}

/// 10. Twenty records come back from twenty-five matches: twenty show and the
///     page says to narrow the search.
#[tokio::test]
async fn a_full_result_says_to_narrow_the_search() {
    let app = app().await;
    for i in 0..25 {
        seed(
            &app,
            PassiveKind::Visit,
            &format!("v{i}"),
            &format!("Heat {i}"),
            &format!("https://example.com/{i}"),
            "about heat",
            "2026-12-08T09:00:00Z",
        )
        .await;
    }
    let (token, csrf) = login(&app).await;
    turn_sensitive_on(&app, &token, &csrf).await;
    let text = page(&app, &token, "/history?q=heat").await;
    assert_eq!(
        text.matches("<article class=\"record history-record\">")
            .count(),
        20,
        "{text}"
    );
    assert!(
        text.contains("Showing up to 20 of the best matches; narrow the search to see others."),
        "{text}"
    );
}

/// 11. The record's fields are escaped and a place is a link only for `http`
///     and `https`: a `javascript:`, `file:` and `data:` location stays
///     text inside `<code>`, and no `href` starts with any of them.
#[tokio::test]
async fn a_place_is_a_link_only_for_http_and_https() {
    let app = app().await;
    seed(
        &app,
        PassiveKind::Visit,
        "v1",
        "<img src=x onerror=1>",
        "javascript:alert(1)",
        "heat <b>bold</b>",
        "2026-12-08T09:00:00Z",
    )
    .await;
    seed(
        &app,
        PassiveKind::File,
        "f1",
        "Heat manual",
        "file:///home/owner/notes.txt",
        "the heat manual",
        "2026-12-08T08:30:00Z",
    )
    .await;
    seed(
        &app,
        PassiveKind::Chat,
        "c1",
        "Heat chat",
        "data:text/plain,hello",
        "about heat",
        "2026-12-08T08:00:00Z",
    )
    .await;
    let (token, csrf) = login(&app).await;
    turn_sensitive_on(&app, &token, &csrf).await;
    let text = page(&app, &token, "/history?q=heat").await;
    assert!(text.contains("&lt;img src=x onerror=1&gt;"), "{text}");
    assert!(!text.contains("<img src=x"), "{text}");
    assert!(text.contains("<code>javascript:alert(1)</code>"), "{text}");
    assert!(
        text.contains("<code>file:///home/owner/notes.txt</code>"),
        "{text}"
    );
    assert!(
        text.contains("<code>data:text/plain,hello</code>"),
        "{text}"
    );
    assert!(!text.contains("href=\"javascript"), "{text}");
    assert!(!text.contains("href=\"file:"), "{text}");
    assert!(!text.contains("href=\"data:"), "{text}");
    assert!(text.contains("&lt;b&gt;bold&lt;/b&gt;"), "{text}");
}

/// 12. The query is echoed only inside the form's escaped `value` attribute: the
///     markup stays text, never a tag.
#[tokio::test]
async fn the_query_is_echoed_only_inside_an_escaped_attribute() {
    let app = app().await;
    let (token, csrf) = login(&app).await;
    turn_sensitive_on(&app, &token, &csrf).await;
    let text = page(&app, &token, "/history?q=%3Cscript%3E").await;
    assert!(text.contains("value=\"&lt;script&gt;\""), "{text}");
    assert!(!text.contains("<script>"), "{text}");
    // Nothing else carries the query as text.
    assert_eq!(text.matches("&lt;script&gt;").count(), 1, "{text}");
}

/// 13. The form keeps what was typed: the query, the selected kind and both
///     dates come back in their attributes.
#[tokio::test]
async fn the_form_keeps_what_was_typed() {
    let app = app().await;
    seed(
        &app,
        PassiveKind::Visit,
        "v1",
        "Heat pumps",
        "https://example.com/a",
        "about heat pumps",
        "2026-12-08T09:00:00Z",
    )
    .await;
    let (token, csrf) = login(&app).await;
    turn_sensitive_on(&app, &token, &csrf).await;
    let text = page(
        &app,
        &token,
        "/history?q=heat&kind=file&since=2026-12-01&until=2026-12-07",
    )
    .await;
    assert!(text.contains("value=\"heat\""), "{text}");
    assert!(
        text.contains("<option value=\"file\" selected>File</option>"),
        "the option reads its label, not the wire name: {text}"
    );
    assert!(text.contains("value=\"2026-12-01\""), "{text}");
    assert!(text.contains("value=\"2026-12-07\""), "{text}");
}

/// 14. The history route needs a session: without a cookie it redirects to the
///     login page (the `PROTECTED` table in `auth_http.rs` lists it too).
#[tokio::test]
async fn the_history_route_needs_a_session() {
    let app = app().await;
    let response = send(
        &app.router,
        Request::builder()
            .method(Method::GET)
            .uri("/history?q=heat")
            .body(axum::body::Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
}

/// 15. A search shows how many records it found between the form and the
///     results: two matches read `2 records`, one match `1 record`.
#[tokio::test]
async fn a_search_shows_the_record_count() {
    let app = app().await;
    seed(
        &app,
        PassiveKind::Visit,
        "v1",
        "Heat pumps",
        "https://example.com/a",
        "about heat pumps",
        "2026-12-08T09:00:00Z",
    )
    .await;
    seed(
        &app,
        PassiveKind::File,
        "f1",
        "Heat manual",
        "/home/owner/manual.txt",
        "the heat manual",
        "2026-12-08T08:00:00Z",
    )
    .await;
    seed(
        &app,
        PassiveKind::Chat,
        "c1",
        "Bike chat",
        "chat:gpt",
        "about bikes",
        "2026-12-07T09:00:00Z",
    )
    .await;
    let (token, csrf) = login(&app).await;
    turn_sensitive_on(&app, &token, &csrf).await;
    let two = page(&app, &token, "/history?q=heat").await;
    assert!(two.contains("2 records"), "{two}");
    let one = page(&app, &token, "/history?q=bikes").await;
    assert!(one.contains("1 record"), "{one}");
    assert!(!one.contains("2 records"), "{one}");
}

/// The `next` value the page's own `inbox-reveal` form carries:
/// the top bar carries its own `next` with the same fallback, so a
/// plain `contains` would pass whatever the page's form does — the assert has
/// to read the form's field and nothing else.
fn reveal_next(text: &str) -> &str {
    let start = text
        .find("class=\"inbox-reveal\"")
        .unwrap_or_else(|| panic!("the page has an inbox-reveal form"));
    let form = &text[start..];
    let form = &form[..form.find("</form>").unwrap_or(form.len())];
    let marker = "name=\"next\" value=\"";
    let at = form
        .find(marker)
        .unwrap_or_else(|| panic!("the reveal form carries a next"));
    let rest = &form[at + marker.len()..];
    rest.split_once('"').map_or(rest, |(value, _)| value)
}

/// (scoped, c): the page's
/// "Show sensitive things" form comes back to the page it shows. A query over
/// the 200-byte `next` limit is refused by `safe_next`, which answers `/` — so
/// the page keeps only the part before `?`, the plain history page. A short
/// query is kept whole. The top bar's own `next` stands aside: only the
/// `inbox-reveal` form's field is read.
#[tokio::test]
async fn a_long_query_keeps_only_the_page_in_next() {
    let app = app().await;
    let (token, _csrf) = login(&app).await;
    // 34 Cyrillic letters, percent-encoded: 204 bytes over the limit.
    let long = format!("/history?q={}", "%D0%90".repeat(34));
    let text = page(&app, &token, &long).await;
    assert_eq!(reveal_next(&text), "/history");
    let text = page(&app, &token, "/history?q=abc").await;
    assert_eq!(reveal_next(&text), "/history?q=abc");
}
