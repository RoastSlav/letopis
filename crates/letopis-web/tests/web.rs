//! The web shell over an in-memory store: health, the static assets, the 404 page,
//! the security headers on every response and the layout's escaping.

// Test code fails loudly on broken preconditions (same reason as the api tests' allow).
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "test code fails loudly on broken preconditions; R6's ban is for library code"
)]

mod auth_support;
mod support;

use axum::body::Body;
use axum::http::{HeaderValue, Method, Request, StatusCode, header};
use axum::response::Response;
use http_body_util::BodyExt;
use letopis_core::chat::ButtonAction;
use letopis_core::ids::{CaptureId, RunId};
use letopis_web::layout;
use letopis_web::router;
use support::{app, cookie_form, form_body, login, login_request, send, session_cookie_value};
use tower::ServiceExt;

/// One request through the router over fresh test state.
async fn get(path: &str) -> Response {
    router(support::state())
        .oneshot(Request::builder().uri(path).body(Body::empty()).unwrap())
        .await
        .unwrap()
}

/// The response body as text.
async fn body_text(response: Response) -> String {
    String::from_utf8(
        response
            .into_body()
            .collect()
            .await
            .unwrap()
            .to_bytes()
            .to_vec(),
    )
    .unwrap()
}

/// The markup between `from` and `to`, empty when `from` is not there: the
/// menu rows are told apart by their `aria-label`.
fn between(page: &str, from: &str, to: &str) -> String {
    let rest = match page.split_once(from) {
        Some((_, rest)) => rest,
        None => return String::new(),
    };
    match rest.split_once(to) {
        Some((head, _)) => head.to_string(),
        None => rest.to_string(),
    }
}

/// One group's words: everything before its closing
/// `</div>`, so a group never holds the one after it.
fn group_words(part: &str) -> &str {
    part.split_once("</div>").map_or(part, |(group, _)| group)
}

/// The sheet without its comments: the comments may hold braces and words the
/// parsed rules must never see. An unterminated comment gives nothing after
/// it — the text before it stands once, not twice.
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
            None => break, // unterminated: nothing after the `/*` stands
        }
    }
    out
}

/// The index of the `}` matching the `{` at `open`, or `None` when the sheet
/// ends inside the block.
fn matching_brace(sheet: &str, open: usize) -> Option<usize> {
    let mut depth = 0;
    let mut i = open;
    while let Some(offset) = sheet[i..].find(['{', '}']) {
        i += offset;
        if sheet[i..].starts_with('{') {
            depth += 1;
        } else {
            depth -= 1;
            if depth == 0 {
                return Some(i);
            }
        }
        i += 1;
    }
    None
}

/// One leaf rule: the `@media` condition it stands under — empty at the top
/// level — its selector list and its body.
struct Rule<'a> {
    media: &'a str,
    selector: &'a str,
    body: &'a str,
}

/// The leaf rules of a comment-free sheet: every `{ … }` that holds no nested
/// brace, in order. `@media` wrappers are stepped into, so their rules carry
/// the wrapper's condition, and a rule after a wrapper keeps a clean selector.
fn leaf_rules(sheet: &str) -> Vec<Rule<'_>> {
    let mut rules = Vec::new();
    walk(sheet, "", &mut rules);
    rules
}

/// One block level: its rules and wrappers in order. `media` is the condition
/// the level stands under; a wrapper carries its own `@media` condition down.
fn walk<'a>(block: &'a str, media: &'a str, rules: &mut Vec<Rule<'a>>) {
    let mut scan = 0;
    while let Some(offset) = block[scan..].find('{') {
        let open = scan + offset;
        let Some(close) = matching_brace(block, open) else {
            break;
        };
        let selector = block[scan..open].trim();
        let body = &block[open + 1..close];
        if body.contains('{') {
            let condition = match media {
                "" => selector
                    .strip_prefix("@media")
                    .map(str::trim)
                    .unwrap_or(selector),
                inherited => inherited,
            };
            walk(body, condition, rules);
        } else {
            rules.push(Rule {
                media,
                selector,
                body,
            });
        }
        scan = close + 1;
    }
}

/// The value of `property` in the last rule under `media` that declares
/// `selector`: every body is split on `;`, each declaration trimmed and
/// compared by its whole property name; a selector list counts for each of
/// its parts, and the last declaration wins, as in a browser. `sheet` is the
/// comment-free sheet. `None` when nothing under that condition declares it.
fn declared<'a>(sheet: &'a str, media: &str, selector: &str, property: &str) -> Option<&'a str> {
    let mut found = None;
    for rule in leaf_rules(sheet) {
        if rule.media != media {
            continue;
        }
        if !rule.selector.split(',').any(|one| one.trim() == selector) {
            continue;
        }
        for declaration in rule.body.split(';') {
            let declaration = declaration.trim();
            if let Some((name, value)) = declaration.split_once(':')
                && name.trim() == property
            {
                found = Some(value.trim());
            }
        }
    }
    found
}

/// The specificity of one selector as `(ids, classes, elements)` — the same
/// helper `src/assets.rs`'s tests use: ids; classes, attributes and
/// pseudo-classes; elements and pseudo-elements; `:not(…)` and `:has(…)` count
/// their content, `:where(…)` counts nothing.
fn specificity(selector: &str) -> (u32, u32, u32) {
    let chars: Vec<char> = selector.chars().collect();
    let mut ids = 0;
    let mut classes = 0;
    let mut elements = 0;
    let mut i = 0;
    while i < chars.len() {
        match chars[i] {
            '#' => {
                ids += 1;
                i = ident_end(&chars, i + 1);
            }
            '.' => {
                classes += 1;
                i = ident_end(&chars, i + 1);
            }
            '[' => {
                classes += 1;
                i = chars[i..]
                    .iter()
                    .position(|c| *c == ']')
                    .map_or(chars.len(), |p| i + p + 1);
            }
            ':' if chars.get(i + 1) == Some(&':') => {
                elements += 1;
                i = ident_end(&chars, i + 2);
            }
            ':' => {
                let name_end = ident_end(&chars, i + 1);
                let name: String = chars[i + 1..name_end].iter().collect();
                if chars.get(name_end) == Some(&'(') {
                    let close = paren_end(&chars, name_end);
                    let inner: String = chars[name_end + 1..close].iter().collect();
                    if name != "where" {
                        let (a, b, c) = specificity(&inner);
                        ids += a;
                        classes += b;
                        elements += c;
                    }
                    i = close + 1;
                } else {
                    classes += 1;
                    i = name_end;
                }
            }
            c if c.is_alphanumeric() || c == '-' || c == '*' => {
                if c != '*' {
                    elements += 1;
                }
                i = ident_end(&chars, i);
            }
            _ => i += 1,
        }
    }
    (ids, classes, elements)
}

/// The index where the identifier starting at `from` ends.
fn ident_end(chars: &[char], from: usize) -> usize {
    let mut i = from;
    while i < chars.len() && (chars[i].is_alphanumeric() || chars[i] == '-' || chars[i] == '_') {
        i += 1;
    }
    i
}

/// The index of the `)` matching the `(` at `open`.
fn paren_end(chars: &[char], open: usize) -> usize {
    let mut depth = 0;
    let mut i = open;
    while i < chars.len() {
        match chars[i] {
            '(' => depth += 1,
            ')' => {
                depth -= 1;
                if depth == 0 {
                    return i;
                }
            }
            _ => {}
        }
        i += 1;
    }
    chars.len()
}

/// One length from a sheet's own units, in px: `rem` and `em`
/// of the two text sizes given, `%` of `of`, a bare number and `px` as px.
/// `calc(…)` adds its parts, `min(…)` and `max(…)` take the smallest and the
/// largest. `None` for anything else.
fn len_px(value: &str, root: f64, em: f64, of: f64) -> Option<f64> {
    let value = value.trim();
    if let Some(inner) = value
        .strip_prefix("calc(")
        .and_then(|v| v.strip_suffix(')'))
    {
        let mut total = 0.0;
        for part in inner.split('+') {
            total += len_px(part, root, em, of)?;
        }
        return Some(total);
    }
    for (name, pick) in [
        ("min", f64::min as fn(f64, f64) -> f64),
        ("max", f64::max as fn(f64, f64) -> f64),
    ] {
        let Some(inner) = value
            .strip_prefix(&format!("{name}("))
            .and_then(|v| v.strip_suffix(')'))
        else {
            continue;
        };
        let parts: Option<Vec<f64>> = inner
            .split(',')
            .map(|part| len_px(part, root, em, of))
            .collect();
        return parts?.into_iter().reduce(pick);
    }
    let split = value.find(|c: char| !c.is_ascii_digit() && c != '.')?;
    let (number, unit) = value.split_at(split);
    let number: f64 = number.parse().ok()?;
    match unit.trim() {
        "" | "px" => Some(number),
        "rem" => Some(number * root),
        "em" => Some(number * em),
        "%" => Some(number / 100.0 * of),
        _ => None,
    }
}

/// 0. The parser helpers on small made-up sheets: the media
///    condition each rule stands under and the clean selector of a rule after
///    a wrapper; the unterminated comment that gives nothing after it; and
///    `declared`: whole property names, the last declaration winning, a
///    selector list counting for each part, the condition told apart.
#[test]
fn the_parser_helpers_read_conditions_and_last_declarations() {
    let sheet =
        "a { color: red; }\n@media (max-width: 600px) { b { color: blue; } }\nc { color: green; }";
    let seen: Vec<(&str, &str)> = leaf_rules(sheet)
        .iter()
        .map(|rule| (rule.media, rule.selector))
        .collect();
    assert_eq!(
        seen,
        vec![("", "a"), ("(max-width: 600px)", "b"), ("", "c")],
        "the conditions and the clean selector after the wrapper"
    );

    let unterminated = without_comments("a { color: red; } /* never closed b { color: blue; }");
    let rules = leaf_rules(&unterminated);
    assert_eq!(
        rules.len(),
        1,
        "the unterminated comment gives nothing after it"
    );
    assert_eq!(rules[0].selector, "a");

    let repeated = "table { margin: 1rem 0; }\ntable { margin: 0; }\n@media (max-width: 600px) { table { margin: 0.5rem; } }";
    assert_eq!(
        declared(repeated, "", "table", "margin"),
        Some("0"),
        "the last declaration wins"
    );
    assert_eq!(
        declared(repeated, "(max-width: 600px)", "table", "margin"),
        Some("0.5rem"),
        "the condition is told apart"
    );
    assert_eq!(
        declared(repeated, "", "table", "margin-top"),
        None,
        "whole property names only"
    );

    let list = "a, b { color: red; }";
    assert_eq!(
        declared(list, "", "a", "color"),
        Some("red"),
        "the list counts for its first part"
    );
    assert_eq!(
        declared(list, "", "b", "color"),
        Some("red"),
        "and for its second"
    );
    assert_eq!(
        declared(list, "", "c", "color"),
        None,
        "and for nothing else"
    );
}

/// The session token of one login on the app: several pages of one test read
/// through the same session (a second login is refused).
async fn token_of(app: &support::App) -> String {
    login(app).await.0
}

/// One page as that session sees it.
async fn page_with(app: &support::App, token: &str, uri: &str) -> String {
    body_text(send(&app.router, cookie_form(token, Method::GET, uri, "")).await).await
}

/// One page as the logged-in owner sees it.
async fn page_of(app: &support::App, uri: &str) -> String {
    page_with(app, &token_of(app).await, uri).await
}

/// 1. `GET /healthz` is 200 `ok`, plain text, no cookie.
#[tokio::test]
async fn health_answers_ok_in_plain_text_without_a_cookie() {
    let response = get("/healthz").await;
    assert_eq!(response.status(), StatusCode::OK);
    let content_type = response.headers()[header::CONTENT_TYPE]
        .to_str()
        .unwrap()
        .to_string();
    assert!(content_type.starts_with("text/plain"), "{content_type}");
    assert!(!response.headers().contains_key(header::SET_COOKIE));
    assert_eq!(body_text(response).await, "ok");
}

/// 1b. The start mark: the same process answers the same mark
/// twice, the mark is 32 lowercase hex, and two processes (two states) carry
/// different marks.
#[tokio::test]
async fn the_health_answer_has_a_mark_that_stays() {
    let app = app().await;
    let request = || {
        Request::builder()
            .uri("/healthz")
            .body(Body::empty())
            .unwrap()
    };
    let first = send(&app.router, request()).await;
    let second = send(&app.router, request()).await;
    let mark_of = |response: &Response| {
        response
            .headers()
            .get("x-letopis-start")
            .unwrap()
            .to_str()
            .unwrap()
            .to_string()
    };
    assert_eq!(
        mark_of(&first),
        mark_of(&second),
        "the mark stays over one process"
    );
    let mark = mark_of(&first);
    assert_eq!(mark.len(), 32, "128 bits as hex");
    assert!(
        mark.chars()
            .all(|c| c.is_ascii_digit() || ('a'..='f').contains(&c)),
        "lowercase hex: {mark}"
    );
    let other_app = support::app().await;
    let other_mark = mark_of(&send(&other_app.router, request()).await);
    assert_ne!(mark, other_mark, "two processes carry two marks");
}

/// 2. The static assets serve with their content types and `no-cache`.
#[tokio::test]
async fn static_assets_serve_with_their_types() {
    let css = get("/static/app.css").await;
    assert_eq!(css.status(), StatusCode::OK);
    assert!(
        css.headers()[header::CONTENT_TYPE]
            .to_str()
            .unwrap()
            .starts_with("text/css")
    );
    let js = get("/static/app.js").await;
    assert_eq!(js.status(), StatusCode::OK);
    assert!(
        js.headers()[header::CONTENT_TYPE]
            .to_str()
            .unwrap()
            .starts_with("text/javascript")
    );
}

/// 3. An unknown static name 404s.
#[tokio::test]
async fn an_unknown_static_name_is_404() {
    assert_eq!(get("/static/nope").await.status(), StatusCode::NOT_FOUND);
}

/// 4. Cache-Control: `no-cache` on the assets, `no-store` everywhere else.
#[tokio::test]
async fn cache_control_depends_on_the_route() {
    assert_eq!(
        get("/static/app.css").await.headers()[header::CACHE_CONTROL],
        "no-cache"
    );
    assert_eq!(
        get("/healthz").await.headers()[header::CACHE_CONTROL],
        "no-store"
    );
    assert_eq!(
        get("/nope").await.headers()[header::CACHE_CONTROL],
        "no-store"
    );
}

/// 5. The four security headers on every response: health, static, 404.
#[tokio::test]
async fn every_response_carries_the_security_headers() {
    for path in ["/healthz", "/static/app.css", "/nope"] {
        let headers = get(path).await.headers().clone();
        assert_eq!(
            headers[header::CONTENT_SECURITY_POLICY],
            "default-src 'self'; frame-ancestors 'none'; base-uri 'none'; form-action 'self'",
            "{path}"
        );
        assert_eq!(headers[header::X_FRAME_OPTIONS], "DENY", "{path}");
        assert_eq!(headers[header::REFERRER_POLICY], "same-origin", "{path}");
        assert_eq!(headers[header::X_CONTENT_TYPE_OPTIONS], "nosniff", "{path}");
    }
}

/// 6. `POST /healthz` is 405 and still carries the four headers (the header layer
///    is last on the router, so it covers the 405 too). The request carries the
///    origin guard's matching `Host` and `Origin`.
#[tokio::test]
async fn post_to_healthz_is_405_with_the_security_headers() {
    let response = router(support::state())
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/healthz")
                .header(header::HOST, "letopis.test")
                .header(header::ORIGIN, "http://letopis.test")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::METHOD_NOT_ALLOWED);
    let headers = response.headers();
    assert_eq!(
        headers[header::CONTENT_SECURITY_POLICY],
        "default-src 'self'; frame-ancestors 'none'; base-uri 'none'; form-action 'self'"
    );
    assert_eq!(headers[header::X_FRAME_OPTIONS], "DENY");
    assert_eq!(headers[header::REFERRER_POLICY], "same-origin");
    assert_eq!(headers[header::X_CONTENT_TYPE_OPTIONS], "nosniff");
}

/// 7. The layout escapes the title and an injected body string.
#[test]
fn the_layout_escapes_title_and_body() {
    let injected = "<script>alert(1)</script>";
    let body = maud::html! { (injected) };
    let html = layout::page(&layout::Ctx::anonymous(), injected, None, body).0;
    assert!(html.contains("&lt;script&gt;"), "{html}");
    assert!(!html.contains("<script>alert(1)</script>"), "{html}");
}

/// 8. The side menu marks exactly one current link: the page's own
///    link carries `aria-current="page"` on `/`, and no other does.
#[tokio::test]
async fn the_side_menu_marks_exactly_one_current_link() {
    let app = app().await;
    let page = page_of(&app, "/").await;
    let menu = between(&page, "aria-label=\"Main\"", "</nav>");
    assert_eq!(menu.matches("aria-current=\"page\"").count(), 1, "{menu}");
    assert!(
        menu.contains("<a href=\"/\" aria-current=\"page\">"),
        "{menu}"
    );
}

/// 9. The side menu holds the two groups' eight links and the Log out form — the form wears the door-and-arrow icon and
///    none of the settings area's own pages stands among them.
#[tokio::test]
async fn the_side_menu_holds_the_eight_entries_and_no_area_pages() {
    let app = app().await;
    let page = page_of(&app, "/").await;
    let menu = between(&page, "aria-label=\"Main\"", "</nav>");
    assert_eq!(menu.matches("<a href=").count(), 8, "{menu}");
    let logout = between(&menu, "action=\"/logout\"", "</form>");
    assert!(logout.contains("<svg"), "{menu}");
    for away in [
        "Trust",
        "Clients",
        "Collector",
        "Secrets",
        "Plugins",
        "AI connections",
        "AI tasks",
        "Usage",
    ] {
        assert!(!menu.contains(&format!("{away}</a>")), "{menu}");
    }
}

/// 10. An unknown path without a session redirects to the login page (the 404
///     page itself waits for a session — the router's shape).
#[tokio::test]
async fn an_unknown_path_redirects_to_login_without_a_session() {
    let response = get("/nope").await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    assert_eq!(response.headers()[header::LOCATION], "/login?next=%2Fnope");
}

/// 10b. With a session, an unknown path is the 404 page: HTML with the
///     layout's stylesheet and script.
#[tokio::test]
async fn the_authenticated_404_page_is_html_with_the_layout_assets() {
    let app = app().await;
    let code = auth_support::code_now(&app.clock);
    let login = send(
        &app.router,
        login_request(auth_support::PASSWORD, &code, "/"),
    )
    .await;
    let token = session_cookie_value(&login).expect("the login set a cookie");
    let csrf = app
        .service
        .authenticate(&token)
        .await
        .expect("auth")
        .expect("a live session")
        .csrf_token;
    let response = send(
        &app.router,
        cookie_form(&token, axum::http::Method::GET, "/definitely/not/here", ""),
    )
    .await;
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    assert!(
        response.headers()[header::CONTENT_TYPE]
            .to_str()
            .unwrap()
            .starts_with("text/html")
    );
    let text = body_text(response).await;
    assert!(text.contains("href=\"/static/app.css\""), "{text}");
    assert!(text.contains("script src=\"/static/app.js\""), "{text}");
    // The page renders with the session's controls: the Log out form.
    assert!(text.contains("action=\"/logout\""), "{text}");
    assert!(
        text.contains(&format!("name=\"csrf\" value=\"{csrf}\"")),
        "{text}"
    );
}

/// 11. The served stylesheet carries the form rules: the label block rule and
///     the login box's width.
#[tokio::test]
async fn the_stylesheet_styles_forms() {
    let response = get("/static/app.css").await;
    let css = body_text(response).await;
    assert!(css.contains(".login-box"), "{css}");
    assert!(css.contains("form label"), "{css}");
    assert!(css.contains("max-width: 22rem"), "{css}");
}

/// 11b. The login card's look: the card on the shared
///      surface — the same rule as the tiles and the panels — and the brand
///      line with the mark and the name on one line. The step-up stands left,
///      where the content of every other page begins: no centring margin.
///      Exact values.
#[tokio::test]
async fn the_login_card_and_stepup_declare_their_look() {
    let css = body_text(get("/static/app.css").await).await;
    let sheet = without_comments(&css);
    assert_eq!(
        declared(&sheet, "", ".login-box", "border"),
        Some("1px solid var(--line)")
    );
    assert_eq!(
        declared(&sheet, "", ".login-box", "background"),
        Some("var(--surface)")
    );
    assert_eq!(
        declared(&sheet, "", ".login-box .brand-line", "display"),
        Some("flex")
    );
    assert_eq!(
        declared(&sheet, "", ".login-box .brand-line", "gap"),
        Some("var(--s2)")
    );
    assert_eq!(
        declared(&sheet, "", ".stepup-box", "max-width"),
        Some("22rem")
    );
    assert_eq!(
        declared(&sheet, "", ".stepup-box", "margin"),
        None,
        "the step-up keeps no centring margin"
    );
}

/// 11c. The login form's hint spacing: the label
///      before the hint keeps no bottom margin, the hint carries `--s1` above
///      and `--s3` below — and the label rule outranks the shared `form label`
///      rule, so its margin loses here alone. Exact values.
#[tokio::test]
async fn the_login_hint_spaces_around_itself() {
    let css = body_text(get("/static/app.css").await).await;
    let sheet = without_comments(&css);
    assert_eq!(
        declared(
            &sheet,
            "",
            "form.login-form label:has(+ .hint)",
            "margin-bottom"
        ),
        Some("0")
    );
    assert_eq!(
        declared(&sheet, "", "form.login-form .hint", "margin"),
        Some("var(--s1) 0 var(--s3)")
    );
    assert!(
        specificity("form.login-form label:has(+ .hint)") > specificity("form label"),
        "the login form's label rule outranks the shared one"
    );
}

/// 12. The served stylesheet puts the session's forms in their frame places: the switch in the header at the right end, Log out at the side
///     menu's end — inline at the button's height, not stacked.
#[tokio::test]
async fn the_stylesheet_inlines_the_session_forms_in_their_frame_places() {
    let css = body_text(get("/static/app.css").await).await;
    let sheet = without_comments(&css);
    assert_eq!(declared(&sheet, "", "header.top form", "margin"), Some("0"));
    assert_eq!(declared(&sheet, "", "nav.side form", "margin"), Some("0"));
    assert_eq!(
        declared(&sheet, "", "header.top .nav-session", "margin-left"),
        Some("auto")
    );
}

/// the page's source line belongs to its block — a
/// quarter step under the block's words and a full step above the next block,
/// single or folded alike — and the block's paragraphs carry no bottom margin
/// of their own. Whole values.
#[tokio::test]
async fn the_page_sources_belong_to_their_paragraph() {
    let css = body_text(get("/static/app.css").await).await;
    let sheet = without_comments(&css);
    assert_eq!(
        declared(&sheet, "", ":where(.block) p", "margin-bottom"),
        Some("0")
    );
    // The exclusion carries no weight: the source
    // line's own bottom margin wins over it.
    assert!(specificity(".source-line") > specificity(":where(.block) p"));
    assert_eq!(
        declared(&sheet, "", ".source-line", "margin-top"),
        Some("var(--s1)")
    );
    assert_eq!(
        declared(&sheet, "", ".source-line", "margin-bottom"),
        Some("var(--s4)")
    );
    assert_eq!(
        declared(&sheet, "", "details.sources", "margin-top"),
        Some("var(--s1)")
    );
    assert_eq!(
        declared(&sheet, "", "details.sources", "margin-bottom"),
        Some("var(--s4)")
    );
}

/// 12b. The served stylesheet gives the frame its look: the skip link
///      hidden until focus, the current link accent-soft with accent text and
///      weight 600, the shown switch warn-soft, the side menu a sticky column
///      from 60rem up and the chat a 100dvh grid there. Whole values.
#[tokio::test]
async fn the_stylesheet_styles_the_menus_current_links() {
    let css = body_text(get("/static/app.css").await).await;
    let sheet = without_comments(&css);
    assert_eq!(
        declared(&sheet, "", "a.skip", "transform"),
        Some("translateY(-120%)")
    );
    assert_eq!(
        declared(&sheet, "", "a.skip:focus", "transform"),
        Some("none")
    );
    assert_eq!(
        declared(
            &sheet,
            "",
            "nav.side a[aria-current=\"page\"]",
            "background"
        ),
        Some("var(--accent-soft)")
    );
    assert_eq!(
        declared(&sheet, "", "nav.side a[aria-current=\"page\"]", "color"),
        Some("var(--accent)")
    );
    assert_eq!(
        declared(
            &sheet,
            "",
            "nav.side a[aria-current=\"page\"]",
            "font-weight"
        ),
        Some("600")
    );
    assert_eq!(
        declared(&sheet, "", ".btn.nav-sensitive.is-on", "background"),
        Some("var(--warn-soft)")
    );
    assert_eq!(
        declared(
            &sheet,
            "(min-width: 60rem)",
            "body:where(:has(> nav.side))",
            "grid-template-columns"
        ),
        Some("13rem minmax(0, 1fr)")
    );
    assert_eq!(
        declared(&sheet, "(min-width: 60rem)", "nav.side", "position"),
        Some("sticky")
    );
    assert_eq!(
        declared(&sheet, "(min-width: 60rem)", "main", "max-width"),
        Some("60rem")
    );
    assert_eq!(
        declared(
            &sheet,
            "(min-width: 60rem)",
            "body:where(:has(> nav.side))",
            "max-width"
        ),
        Some("77rem")
    );
    assert_eq!(
        declared(&sheet, "(min-width: 60rem)", "main", "width"),
        Some("100%")
    );
    assert_eq!(
        declared(&sheet, "(min-width: 60rem)", "main", "margin"),
        Some("0")
    );
    assert_eq!(
        declared(
            &sheet,
            "(min-width: 60rem)",
            "body:has(.chat)",
            "grid-template-rows"
        ),
        Some("auto minmax(0, 1fr)")
    );
    assert_eq!(
        declared(
            &sheet,
            "(min-width: 60rem)",
            "body:has(.chat) main",
            "min-height"
        ),
        Some("0")
    );
    // The 60rem menu's look: the groups and Log out --s4
    // apart with a --line rule above the last two, the menu's own --s1 padding
    // so the focus ring is not cut off, the subpage's background filling its
    // row, and Log out in line with the links. the second group stands
    // in the More sheet, so the rule reads the sheet's group, not a sibling.
    assert_eq!(
        declared(&sheet, "(min-width: 60rem)", "nav.side", "gap"),
        Some("var(--s4)")
    );
    assert_eq!(
        declared(&sheet, "(min-width: 60rem)", "nav.side", "padding"),
        Some("var(--s1)")
    );
    assert_eq!(
        declared(
            &sheet,
            "(min-width: 60rem)",
            "nav.side .nav-sheet .nav-group",
            "border-top"
        ),
        Some("1px solid var(--line)")
    );
    // The --s2 below the rule, so the line never touches the row it stands
    // above.
    assert_eq!(
        declared(
            &sheet,
            "(min-width: 60rem)",
            "nav.side .nav-sheet .nav-group",
            "padding-top"
        ),
        Some("var(--s2)")
    );
    assert_eq!(
        declared(
            &sheet,
            "(min-width: 60rem)",
            "nav.side .nav-logout",
            "padding-top"
        ),
        Some("var(--s2)")
    );
    assert_eq!(
        declared(
            &sheet,
            "(min-width: 60rem)",
            "nav.side .nav-logout",
            "border-top"
        ),
        Some("1px solid var(--line)")
    );
    assert_eq!(
        declared(
            &sheet,
            "(min-width: 60rem)",
            "nav.side .nav-area",
            "align-items"
        ),
        Some("stretch")
    );
    assert_eq!(
        declared(
            &sheet,
            "(min-width: 60rem)",
            "nav.side .nav-logout button",
            "padding"
        ),
        Some("var(--s1) var(--s2)")
    );
    assert_eq!(
        declared(
            &sheet,
            "(min-width: 60rem)",
            "nav.side .nav-logout button",
            "width"
        ),
        Some("100%")
    );
    // The logout button's own look: no border, which made
    // it 2 px taller than the links, and the icon's gap at every width.
    assert_eq!(
        declared(
            &sheet,
            "(min-width: 60rem)",
            "nav.side .nav-logout button",
            "border"
        ),
        Some("0")
    );
    assert_eq!(
        declared(&sheet, "", "nav.side .nav-logout button", "gap"),
        Some("var(--s1)")
    );
    // The logout button's words stand at the start of the row, as the links'
    // do.
    assert_eq!(
        declared(
            &sheet,
            "(min-width: 60rem)",
            "nav.side .nav-logout button",
            "justify-content"
        ),
        Some("flex-start")
    );
}

/// 12d. The edit form's look: the Status / Due / Due time row
///      with its controls as wide as their content needs and 12 rem at most —
///      beating the shared full-width rule on specificity — the phone's split
///      (Status alone, Due and Due time sharing one row), and the Body field's
///      content sizing with its six-row minimum and 60dvh cap. Whole values.
#[tokio::test]
async fn the_edit_form_styles_hold() {
    let css = body_text(get("/static/app.css").await).await;
    let sheet = without_comments(&css);
    assert_eq!(declared(&sheet, "", ".edit-row", "display"), Some("flex"));
    assert_eq!(
        declared(&sheet, "", ".edit-row", "align-items"),
        Some("flex-start"),
        "the row's fields align at the top when one holds a message"
    );
    let control = "form .edit-row input:not([type=\"hidden\"])";
    assert_eq!(declared(&sheet, "", control, "width"), Some("auto"));
    assert_eq!(declared(&sheet, "", control, "max-width"), Some("12rem"));
    assert_eq!(
        declared(&sheet, "", "form .edit-row select", "width"),
        Some("auto")
    );
    assert!(
        specificity(control) > specificity("form input:not([type=\"hidden\"])"),
        "the row's control beats the shared full-width rule"
    );
    assert!(
        specificity("form .edit-row select") > specificity("form select"),
        "the row's select beats the shared full-width rule"
    );
    assert_eq!(
        declared(
            &sheet,
            "(max-width: 40rem)",
            ".edit-row .edit-field:first-child",
            "flex"
        ),
        Some("1 0 100%"),
        "Status stands on its own row on a phone"
    );
    // Status keeps the whole line on a phone — the 12rem
    // cap would let Due share its line and drop the time below — and the
    // row's boxes carry no margin of their own, the gap does it.
    assert_eq!(
        declared(
            &sheet,
            "(max-width: 40rem)",
            ".edit-row .edit-field:first-child",
            "max-width"
        ),
        Some("100%")
    );
    assert_eq!(
        declared(&sheet, "", ".edit-row .edit-field", "margin-bottom"),
        Some("0")
    );
    assert_eq!(
        declared(
            &sheet,
            "(max-width: 40rem)",
            ".edit-row .edit-field:not(:first-child)",
            "flex"
        ),
        Some("1 1 calc(50% - var(--s3))"),
        "Due and Due time share one row, each half less the gap"
    );
    // The field's box and its error line: the box caps
    // the field and its message at 12 rem in the row, and the message's icon
    // and first line share one baseline.
    assert_eq!(
        declared(&sheet, "", ".edit-row .edit-field", "max-width"),
        Some("12rem")
    );
    assert_eq!(
        declared(&sheet, "", ".edit-field > .is-bad", "display"),
        Some("grid")
    );
    assert_eq!(
        declared(&sheet, "", ".edit-field > .is-bad", "align-items"),
        Some("baseline")
    );
    let body = "form textarea[name=\"body\"]";
    assert_eq!(declared(&sheet, "", body, "field-sizing"), Some("content"));
    assert_eq!(
        declared(&sheet, "", body, "min-height"),
        Some("calc(6lh + var(--s1) * 2 + 2px)"),
        "six lines inside the control's padding and border"
    );
    assert_eq!(declared(&sheet, "", body, "max-height"), Some("60dvh"));
    // The error state: the bad border on the control itself,
    // beating the shared full-width rule on specificity.
    let bad = "form input:not([type=\"hidden\"])[aria-invalid=\"true\"]";
    assert_eq!(
        declared(&sheet, "", bad, "border-color"),
        Some("var(--bad)")
    );
    assert!(
        specificity(bad) > specificity("form input:not([type=\"hidden\"])"),
        "the error border beats the shared rule"
    );
    assert_eq!(
        declared(
            &sheet,
            "",
            "form textarea[aria-invalid=\"true\"]",
            "border-color"
        ),
        Some("var(--bad)")
    );
}

/// 12c. The shown switch keeps its warn look under the pointer: warn-soft background, warn border and plain text at rest; one
///      step darker with color-mix under hover and active — the hover outranks
///      the component's hover, the active ties it and comes later in the sheet,
///      so the component never sinks the open state.
#[tokio::test]
async fn the_shown_switch_keeps_its_warn_look_under_the_pointer() {
    let css = body_text(get("/static/app.css").await).await;
    let sheet = without_comments(&css);
    let darker = "color-mix(in srgb, var(--warn-soft) 85%, black)";
    assert_eq!(
        declared(&sheet, "", ".btn.nav-sensitive.is-on", "background"),
        Some("var(--warn-soft)")
    );
    assert_eq!(
        declared(&sheet, "", ".btn.nav-sensitive.is-on", "border-color"),
        Some("var(--warn)")
    );
    assert_eq!(
        declared(&sheet, "", ".btn.nav-sensitive.is-on", "color"),
        Some("var(--text)")
    );
    assert_eq!(
        declared(
            &sheet,
            "",
            ".btn.nav-sensitive.is-on:hover:where(:not(:disabled))",
            "background"
        ),
        Some(darker)
    );
    assert_eq!(
        declared(
            &sheet,
            "",
            ".btn.nav-sensitive.is-on:active:where(:not(:disabled))",
            "background"
        ),
        Some(darker)
    );
    // The weights against the component's own rules: the hover outranks, the
    // active ties and stands later, so both win.
    let component_hover = ".btn:hover:not(.btn-primary):where(:not(:disabled))";
    let component_active = ".btn:hover:not(.btn-primary):where(:not(:disabled)):active";
    let mine_hover = ".btn.nav-sensitive.is-on:hover:where(:not(:disabled))";
    let mine_active = ".btn.nav-sensitive.is-on:active:where(:not(:disabled))";
    assert!(
        specificity(mine_hover) > specificity(component_hover),
        "the switch's hover outranks the component's"
    );
    assert_eq!(
        specificity(mine_active),
        specificity(component_active),
        "the switch's active ties the component's"
    );
    let at = |needle: &str| {
        css.find(needle)
            .unwrap_or_else(|| panic!("{needle} is in the sheet"))
    };
    assert!(
        at(mine_active) > at(component_active),
        "the sheet holds the switch's active after the component's"
    );
}

/// 13. The served stylesheet makes wide tables scroll inside the column via
///     the list's own wrapper (`.list-wrap` took the place of the old
///     `.table-wrap`), so the table keeps its table semantics for screen
///     readers.
#[tokio::test]
async fn the_stylesheet_makes_wide_tables_scroll() {
    let css = body_text(get("/static/app.css").await).await;
    let sheet = without_comments(&css);
    assert_eq!(
        declared(&sheet, "", ".list-wrap", "overflow-x"),
        Some("auto")
    );
    assert_eq!(declared(&sheet, "", ".list-wrap", "width"), Some("100%"));
    assert!(!sheet.contains(".table-wrap"), "{css}");
}

/// no page draws a table of its own — every list on every page renders
/// through the one list component (`src/list.rs`). The test reads the sources
/// under `src/pages`: a maud `table` element stands as `table {` or
/// `table class=` with the word standing alone, so `@if editable {` (a longer
/// word ending in "table") does not count.
#[test]
fn no_page_draws_its_own_table() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/pages");
    let mut files = Vec::new();
    collect_rust_files(&root, &mut files);
    assert!(!files.is_empty(), "the pages were found");
    for file in &files {
        let source = std::fs::read_to_string(file).unwrap();
        for needle in ["table {", "table class=", "table role=", "table scope="] {
            assert!(
                !source
                    .match_indices(needle)
                    .any(|(at, _)| stands_alone(&source, at)),
                "{} draws a table of its own ({needle})",
                file.display()
            );
        }
    }
}

/// Every `.rs` under `dir`, in order (the directories walk depth-first).
fn collect_rust_files(dir: &std::path::Path, files: &mut Vec<std::path::PathBuf>) {
    let mut entries: Vec<std::path::PathBuf> = std::fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .collect();
    entries.sort();
    for entry in entries {
        if entry.is_dir() {
            collect_rust_files(&entry, files);
        } else if entry.extension().is_some_and(|ext| ext == "rs") {
            files.push(entry);
        }
    }
}

/// Whether the needle's match at byte `at` stands as its own word: the char
/// before it is none, or not a letter, digit or underscore.
fn stands_alone(source: &str, at: usize) -> bool {
    source[..at]
        .chars()
        .next_back()
        .is_none_or(|c| !c.is_alphanumeric() && c != '_')
}

/// 14. The served stylesheet gives the kind filter row a flex gap, so the
///     links render apart (browser check).
#[tokio::test]
async fn the_stylesheet_gives_the_filter_row_a_gap() {
    let css = body_text(get("/static/app.css").await).await;
    assert!(css.contains("nav.filters"), "{css}");
    assert!(css.contains("gap: var(--s3)"), "{css}");
}

/// 15. The served stylesheet carries the reusable `form.filters` row and gives
///     checkboxes and radios one known size, never the text-input styling
///     (browser check: they rendered as 36 px empty boxes on their own
///     rows: one size everywhere, 1.25rem).
#[tokio::test]
async fn the_stylesheet_has_the_filter_row_and_free_checkboxes() {
    let css = body_text(get("/static/app.css").await).await;
    let sheet = without_comments(&css);
    assert!(css.contains("form.filters"), "{css}");
    assert!(css.contains("align-items: end"), "{css}");
    assert!(css.contains("min-width: 10rem"), "{css}");
    assert!(css.contains("input[type=checkbox]"), "{css}");
    assert_eq!(
        declared(&sheet, "", "input[type=checkbox]", "width"),
        Some("1.25rem"),
        "one tick-box size"
    );
    assert_eq!(
        declared(&sheet, "", "input[type=radio]", "height"),
        Some("1.25rem"),
        "one size for radios too"
    );
    // The label is a flex row and long words squeeze the box:
    // `flex: none` keeps the one size on a phone.
    assert_eq!(
        declared(&sheet, "", "input[type=checkbox]", "flex"),
        Some("none")
    );
    assert_eq!(
        declared(&sheet, "", "input[type=radio]", "flex"),
        Some("none")
    );
}

/// 16. The served stylesheet gives the item page's field list its two-column
///     grid (browser check: the default `dl` rendered
///     labels and values on alternating lines with a 40 px indent).
#[tokio::test]
async fn the_stylesheet_grids_the_item_field_list() {
    let css = body_text(get("/static/app.css").await).await;
    assert!(css.contains("dl.fields"), "{css}");
    assert!(
        css.contains("grid-template-columns: max-content 1fr"),
        "{css}"
    );
    assert!(css.contains("gap: var(--s1) var(--s5)"), "{css}");
    assert!(css.contains("font-weight: 600"), "{css}");
    assert!(css.contains("overflow-wrap: anywhere"), "{css}");
}

/// the AI tasks' role cell declares its grid and its gap — the
/// sentence, the chain and the thinking line stand one under the other.
#[tokio::test]
async fn the_stylesheet_stacks_the_role_lines() {
    let css = body_text(get("/static/app.css").await).await;
    let sheet = without_comments(&css);
    assert_eq!(declared(&sheet, "", ".role-lines", "display"), Some("grid"));
    assert_eq!(
        declared(&sheet, "", ".role-lines", "gap"),
        Some("var(--s1)")
    );
}

/// 17. The served stylesheet gives the reusable `form.filters` row a bottom
///     margin, so the results below it are not flush against the form.
///     The assertion reads the rule's own body:
///     `margin-bottom: 1rem` also sits in the nav rule.
#[tokio::test]
async fn the_stylesheet_gives_the_filter_row_a_bottom_margin() {
    let css = body_text(get("/static/app.css").await).await;
    let rule = css
        .split("form.filters {")
        .nth(1)
        .and_then(|rest| rest.split('}').next())
        .unwrap_or_default();
    assert!(rule.contains("margin-bottom: var(--s4)"), "{rule}");
}

/// the history filter row's declared rules — the row
/// aligns at its top, the date boxes carry no margin and stand as wide as the
/// kind's select, the Search button keeps the inputs' height — with the search
/// field's own line, the phone shares and the log's sticky day heading: sticky over the rows, the page background, below the bars.
#[tokio::test]
async fn the_history_row_and_the_log_heading_declare_their_values() {
    let css = body_text(get("/static/app.css").await).await;
    let sheet = without_comments(&css);
    assert_eq!(
        declared(&sheet, "", "form.filters.history-form", "align-items"),
        Some("flex-start")
    );
    assert_eq!(
        declared(
            &sheet,
            "",
            "form.filters.history-form .edit-field",
            "margin-bottom"
        ),
        Some("0")
    );
    assert_eq!(
        declared(&sheet, "", "form.filters.history-form .edit-field", "width"),
        Some("10rem")
    );
    assert_eq!(
        declared(
            &sheet,
            "",
            "form.filters.history-form button[type=\"submit\"]",
            "margin-top"
        ),
        Some("calc(1lh + var(--s1))")
    );
    assert_eq!(
        declared(&sheet, "", "form.filters label.history-search", "flex"),
        Some("1 0 100%")
    );
    let phone = "(max-width: 40rem)";
    assert_eq!(
        declared(
            &sheet,
            phone,
            "form.filters.history-form label:not(.history-search)",
            "flex"
        ),
        Some("1 1 calc(50% - var(--s3))")
    );
    assert_eq!(
        declared(
            &sheet,
            phone,
            "form.filters.history-form .edit-field",
            "min-width"
        ),
        Some("0")
    );
    assert_eq!(
        declared(
            &sheet,
            phone,
            "form.filters.history-form label.history-kind",
            "flex"
        ),
        Some("1 0 100%")
    );
    assert_eq!(
        declared(
            &sheet,
            phone,
            "form.filters.history-form button[type=\"submit\"]",
            "margin-top"
        ),
        Some("0")
    );
    assert_eq!(
        declared(&sheet, "", ".log-day h2", "position"),
        Some("sticky")
    );
    assert_eq!(declared(&sheet, "", ".log-day h2", "top"), Some("0"));
    assert_eq!(declared(&sheet, "", ".log-day h2", "z-index"), Some("4"));
    assert_eq!(
        declared(&sheet, "", ".log-day h2", "background"),
        Some("var(--bg)")
    );
    assert_eq!(
        declared(&sheet, "(max-width: 59.99rem)", ".log-day h2", "top"),
        Some("3rem")
    );
}

/// The history record reads as one thing — the
/// `--s3` steps above and below, the `--s1` gaps between title, line and text,
/// no paragraph margins — the phone's two-line cut of a long place — and no
/// `.record p` / `.record h3` margin rule stands anywhere.
#[tokio::test]
async fn the_history_record_declares_its_rhythm() {
    let css = body_text(get("/static/app.css").await).await;
    let sheet = without_comments(&css);
    assert_eq!(
        declared(&sheet, "", ".history-record", "margin"),
        Some("var(--s3) 0")
    );
    assert_eq!(
        declared(&sheet, "", ".history-record", "overflow-wrap"),
        Some("anywhere")
    );
    // The shared record rules reach the article as well: the dividing line
    // and the padding stand.
    assert_eq!(
        declared(&sheet, "", "article.record", "border-top"),
        Some("1px solid var(--line)")
    );
    assert_eq!(
        declared(&sheet, "", ".history-record h3", "margin"),
        Some("0")
    );
    assert_eq!(
        declared(&sheet, "", ".history-record p", "margin"),
        Some("0")
    );
    assert_eq!(
        declared(&sheet, "", ".history-record h3 + p", "margin-top"),
        Some("var(--s1)")
    );
    assert_eq!(
        declared(&sheet, "", ".history-record p + p", "margin-top"),
        Some("var(--s1)")
    );
    let phone = "(max-width: 40rem)";
    assert_eq!(
        declared(
            &sheet,
            phone,
            ".history-record p.muted a",
            "-webkit-line-clamp"
        ),
        Some("2")
    );
    assert_eq!(
        declared(&sheet, phone, ".history-record p.muted a", "overflow"),
        Some("hidden")
    );
    // The plugins page's blocks keep their own margins: no margin rule stands
    // on their heading or paragraphs.
    assert_eq!(declared(&sheet, "", ".record h3", "margin"), None);
    assert_eq!(declared(&sheet, "", ".record p", "margin"), None);
}

/// 18. The served stylesheet frames the edit preview (`section.preview`) and
///     styles the field hint (`small.hint`) —, so the
///     rendered body reads as a preview and the hint stays quiet.
#[tokio::test]
async fn the_stylesheet_frames_the_preview_and_styles_the_hint() {
    let css = body_text(get("/static/app.css").await).await;
    let preview = css
        .split("section.preview {")
        .nth(1)
        .and_then(|rest| rest.split('}').next())
        .unwrap_or_default();
    assert!(
        preview.contains("border: 1px solid var(--line)"),
        "{preview}"
    );
    assert!(preview.contains("border-radius: var(--r2)"), "{preview}");
    assert!(
        preview.contains("padding: var(--s3) var(--s4)"),
        "{preview}"
    );
    assert!(preview.contains("margin-top: var(--s4)"), "{preview}");
    let hint = css
        .split("small.hint {")
        .nth(1)
        .and_then(|rest| rest.split('}').next())
        .unwrap_or_default();
    assert!(hint.contains("display: block"), "{hint}");
    assert!(hint.contains("color: var(--muted)"), "{hint}");
}

/// 19. The served stylesheet lays the settings entry out as a wrapping flex row: from 40rem up the name column (14rem)
///     stands beside the box column, whose 12rem floor makes the row wrap — the
///     name on its own line, the box and Save sharing the next — when the two
///     do not fit side by side; Save keeps its own height beside a tall name or
///     textarea, the form itself wraps so Save moves under the box when both do
///     not fit, and on a phone the name takes the whole line above the box
///     column ('s real bases, never zero).
#[tokio::test]
async fn the_stylesheet_lays_out_the_settings_entry() {
    let css = body_text(get("/static/app.css").await).await;
    let sheet = without_comments(&css);
    assert_eq!(
        declared(&sheet, "", ".setting-entry", "display"),
        Some("flex")
    );
    assert_eq!(
        declared(&sheet, "", ".setting-entry", "flex-wrap"),
        Some("wrap")
    );
    assert_eq!(
        declared(&sheet, "", ".setting-entry", "align-items"),
        Some("flex-start")
    );
    assert_eq!(
        declared(&sheet, "", ".setting-entry", "gap"),
        Some("var(--s1) var(--s3)")
    );
    assert_eq!(
        declared(&sheet, "", ".setting-name", "flex"),
        Some("0 0 14rem")
    );
    assert_eq!(
        declared(&sheet, "", ".setting-body", "display"),
        Some("flex")
    );
    assert_eq!(
        declared(&sheet, "", ".setting-body", "flex-direction"),
        Some("column")
    );
    assert_eq!(
        declared(&sheet, "", ".setting-body", "gap"),
        Some("var(--s1)")
    );
    assert_eq!(
        declared(&sheet, "", ".setting-body", "flex"),
        Some("1 1 12rem")
    );
    assert_eq!(
        declared(&sheet, "", ".setting-body", "min-width"),
        Some("12rem")
    );
    assert_eq!(
        declared(
            &sheet,
            "",
            ".setting-entry form.setting-form button",
            "align-self"
        ),
        Some("start")
    );
    // The form wraps and the box's basis 4 rem: Save moves under the box when
    // both do not fit at doubled text on a phone.
    assert_eq!(
        declared(&sheet, "", ".setting-entry form.setting-form", "flex-wrap"),
        Some("wrap")
    );
    assert_eq!(
        declared(
            &sheet,
            "",
            ".setting-entry form.setting-form input:not([type=\"hidden\"])",
            "flex"
        ),
        Some("1 1 4rem")
    );
    assert_eq!(
        declared(
            &sheet,
            "",
            ".setting-entry form.setting-form select",
            "flex"
        ),
        Some("1 1 4rem")
    );
    // The textarea joins the rule: its generic `width:
    // 100%` would take the whole row and drop Save under it.
    assert_eq!(
        declared(
            &sheet,
            "",
            ".setting-entry form.setting-form textarea",
            "flex"
        ),
        Some("1 1 4rem")
    );
    // The phone: the name on its own line above, the box column under it, with
    // no minimum of its own.
    assert_eq!(
        declared(
            &sheet,
            "(max-width: 40rem)",
            ".setting-entry > .setting-name",
            "flex"
        ),
        Some("1 1 100%")
    );
    assert_eq!(
        declared(
            &sheet,
            "(max-width: 40rem)",
            ".setting-entry > .setting-body",
            "flex"
        ),
        Some("1 1 100%")
    );
    assert_eq!(
        declared(
            &sheet,
            "(max-width: 40rem)",
            ".setting-entry > .setting-body",
            "min-width"
        ),
        Some("0")
    );
}

/// 20. The served stylesheet grows the settings edit form and zeroes its
///     controls' top margin, so the control stretches to the Save button's
///     height (the row is the entry's
///     own form).
#[tokio::test]
async fn the_stylesheet_grows_the_settings_edit_form() {
    let css = body_text(get("/static/app.css").await).await;
    let form = css
        .split(".setting-entry form.setting-form {")
        .nth(1)
        .and_then(|rest| rest.split('}').next())
        .unwrap_or_default();
    assert!(form.contains("display: flex"), "{form}");
    assert!(form.contains("align-items: stretch"), "{form}");
    let control = css
        .split(".setting-entry form.setting-form input")
        .nth(1)
        .and_then(|rest| rest.split('}').next())
        .unwrap_or_default();
    assert!(control.contains("margin-top: 0"), "{control}");
    assert!(control.contains("flex: 1 1 auto"), "{control}");
}

/// 20b. The served stylesheet is the nine parts joined in serve order:
///     it starts with the tokens and holds one known selector of every part, in
///     order.
#[tokio::test]
async fn the_stylesheet_is_its_parts_in_order() {
    let css = body_text(get("/static/app.css").await).await;
    assert!(css.starts_with(":root {"), "the tokens come first");
    let parts = [
        ":root {",          // tokens.css
        "body {",           // base.css
        "a.skip {",         // frame.css
        "form label {",     // controls.css
        ".msg {",           // messages.css
        "table {",          // lists.css
        ".login-box {",     // pages.css
        ".chat-row {",      // chat.css
        ".collector-set {", // collector.css
    ];
    let mut before: Option<usize> = None;
    for part in parts {
        let at = css
            .find(part)
            .unwrap_or_else(|| panic!("{part} is in the served sheet"));
        if let Some(prev) = before {
            assert!(at > prev, "{part} stands out of its part's order");
        }
        before = Some(at);
    }
}

/// 20b. The closed "Not set here" part's summary keeps the 44 px tap box at
///      every text size: a rem height doubled with the text and
///      left a ~40 px blank strip under a card that ends with the closed part,
///      where a Save button would stand.
#[tokio::test]
async fn the_closed_part_keeps_its_44_px_tap_box() {
    let css = body_text(get("/static/app.css").await).await;
    let sheet = without_comments(&css);
    assert_eq!(
        declared(
            &sheet,
            "",
            ".collector-card details.system summary",
            "min-height"
        ),
        Some("44px")
    );
}

/// 20d. The controls' borders are visible (moved to the button
///     component in): every control that is not an accent fill takes
///     `--control` — the text inputs and the `.btn` component (its base and
///     `.btn-secondary` alike) — and the gap after a check box or radio is
///     `--s2`, so the box never sticks to its word. The values
///     are compared whole: `1px solid var(--control)` and not a
///     prefix of it.
#[tokio::test]
async fn controls_have_a_visible_border() {
    let css = body_text(get("/static/app.css").await).await;
    let sheet = without_comments(&css);
    for selector in [
        "form input:not([type=\"hidden\"])",
        "form select",
        "form textarea",
        ".btn",
        ".btn-secondary",
    ] {
        assert_eq!(
            declared(&sheet, "", selector, "border"),
            Some("1px solid var(--control)"),
            "{selector} has no visible border"
        );
    }
    assert_eq!(
        declared(&sheet, "", "form input[type=checkbox]", "margin"),
        Some("0 var(--s2) 0 0"),
        "the check box sticks to its word"
    );
}

/// 20d. The headings carry the type scale and the heading rhythm: sizes, line heights, weights, margins and balanced wrapping
///     for h1–h3, the adjacent-heading rule, the boxed headings at their box's
///     top edge and the small Markdown headings at body size. Whole values:
///    `line-height: 1.2` is not `1.25`.
#[tokio::test]
async fn the_headings_have_their_scale_and_space() {
    let css = body_text(get("/static/app.css").await).await;
    let sheet = without_comments(&css);
    assert_eq!(
        declared(&sheet, "", "h1", "font-size"),
        Some("var(--t-2xl)")
    );
    assert_eq!(declared(&sheet, "", "h1", "line-height"), Some("1.2"));
    assert_eq!(declared(&sheet, "", "h1", "font-weight"), Some("650"));
    assert_eq!(declared(&sheet, "", "h1", "margin"), Some("0 0 var(--s4)"));
    assert_eq!(declared(&sheet, "", "h1", "text-wrap"), Some("balance"));
    assert_eq!(declared(&sheet, "", "h2", "font-size"), Some("var(--t-xl)"));
    assert_eq!(declared(&sheet, "", "h2", "line-height"), Some("1.3"));
    assert_eq!(declared(&sheet, "", "h2", "font-weight"), Some("600"));
    assert_eq!(
        declared(&sheet, "", "h2", "margin"),
        Some("var(--s6) 0 var(--s3)")
    );
    assert_eq!(declared(&sheet, "", "h3", "font-size"), Some("var(--t-lg)"));
    assert_eq!(declared(&sheet, "", "h3", "line-height"), Some("1.35"));
    assert_eq!(declared(&sheet, "", "h3", "font-weight"), Some("600"));
    assert_eq!(
        declared(&sheet, "", "h3", "margin"),
        Some("var(--s5) 0 var(--s3)")
    );
    assert_eq!(
        declared(&sheet, "", "h1 + h2", "margin-top"),
        Some("var(--s4)")
    );
    assert_eq!(
        declared(&sheet, "", "h1 + h3", "margin-top"),
        Some("var(--s4)")
    );
    assert_eq!(
        declared(&sheet, "", "h2 + h3", "margin-top"),
        Some("var(--s4)")
    );
    assert_eq!(
        declared(&sheet, "", "section.preview h2", "margin-top"),
        Some("0")
    );
    assert_eq!(
        declared(&sheet, "", ".md h4", "font-size"),
        Some("var(--t-md)")
    );
    assert_eq!(declared(&sheet, "", ".md h4", "font-weight"), Some("600"));
    assert_eq!(
        declared(&sheet, "", ".md h4", "margin"),
        Some("var(--s4) 0 var(--s2)")
    );
    assert_eq!(
        declared(&sheet, "", ".md h5", "font-size"),
        Some("var(--t-md)")
    );
    assert_eq!(declared(&sheet, "", ".md h5", "font-weight"), Some("600"));
    assert_eq!(
        declared(&sheet, "", ".md h5", "margin"),
        Some("var(--s4) 0 var(--s2)")
    );
    assert_eq!(
        declared(&sheet, "", ".md h6", "font-size"),
        Some("var(--t-md)")
    );
    assert_eq!(declared(&sheet, "", ".md h6", "font-weight"), Some("600"));
    assert_eq!(
        declared(&sheet, "", ".md h6", "margin"),
        Some("var(--s4) 0 var(--s2)")
    );
}

/// 20e. The list wrapper holds the outer margin and the table itself none
///     (`.list-wrap` took the place of `.table-wrap`): one
///     `--s3` above and below each list, not two. Whole values:
///    `margin: 0` is not `0.75rem 0`.
#[tokio::test]
async fn the_list_wrap_holds_the_margin() {
    let css = body_text(get("/static/app.css").await).await;
    let sheet = without_comments(&css);
    assert_eq!(
        declared(&sheet, "", ".list-wrap", "margin"),
        Some("var(--s3) 0")
    );
    assert_eq!(declared(&sheet, "", "table", "margin"), Some("0"));
    assert_eq!(
        declared(&sheet, "", "table", "background"),
        Some("var(--surface)")
    );
}

/// 20f. The browser parts are themed: selection on accent-soft, the
///     caret and the controls' accent colour, the scrollbar from `--line`, the
///     links' offset and thin underline, tabular figures in tables (the list
///     component's number role carries the rest). Whole values.
#[tokio::test]
async fn the_browser_parts_are_themed() {
    let css = body_text(get("/static/app.css").await).await;
    let sheet = without_comments(&css);
    assert_eq!(
        declared(&sheet, "", "::selection", "background"),
        Some("var(--accent-soft)")
    );
    assert_eq!(
        declared(&sheet, "", "body", "caret-color"),
        Some("var(--accent)")
    );
    assert_eq!(
        declared(&sheet, "", "body", "accent-color"),
        Some("var(--accent)")
    );
    assert_eq!(
        declared(&sheet, "", "html", "scrollbar-color"),
        Some("var(--line) transparent")
    );
    assert_eq!(
        declared(&sheet, "", "a", "text-underline-offset"),
        Some("0.15em")
    );
    assert_eq!(
        declared(&sheet, "", "a", "text-decoration-thickness"),
        Some("from-font")
    );
    assert_eq!(
        declared(&sheet, "", "table", "font-variant-numeric"),
        Some("tabular-nums")
    );
}

/// 20g. Prose is limited and the chart's labels are not: `main p` and `.md` at 70ch with pretty wrapping; `.chart-days`
///     spans the chart, so the last date stands at its end. Whole values.
#[tokio::test]
async fn prose_is_limited_and_chart_labels_are_not() {
    let css = body_text(get("/static/app.css").await).await;
    let sheet = without_comments(&css);
    assert_eq!(declared(&sheet, "", "main p", "max-width"), Some("70ch"));
    assert_eq!(declared(&sheet, "", "main p", "text-wrap"), Some("pretty"));
    assert_eq!(declared(&sheet, "", ".md", "max-width"), Some("70ch"));
    assert_eq!(
        declared(&sheet, "", ".chart-days", "max-width"),
        Some("none")
    );
}

/// 20h. The cards stand on the surface: every card — the
///     chat rows, the cards of the shared `.card` surface the collector page
///     rides, the usage tiles and the preview — takes `--surface`, the
///     page stays on `--bg`. The usage page's panels — the month and
///     the charts — stand on the same surface as the tiles. The
///     page's parts carry no width cap — they end where the tables end.
#[tokio::test]
async fn the_cards_stand_on_the_surface() {
    let css = body_text(get("/static/app.css").await).await;
    let sheet = without_comments(&css);
    for selector in [
        ".chat-row",
        ".card",
        "ul.tiles li",
        ".panel",
        "section.preview",
    ] {
        assert_eq!(
            declared(&sheet, "", selector, "background"),
            Some("var(--surface)"),
            "{selector} does not stand on the surface"
        );
    }
    for selector in [".panel", "ul.tiles"] {
        assert_eq!(
            declared(&sheet, "", selector, "max-width"),
            None,
            "{selector} carries a width cap the page does not want"
        );
    }
}

/// 20i. The month's budget bar stands on the tokens alone: the sum
///     large at `--t-xl`, the bar's parts on `--sunken`, `--accent`, `--bad`
///     and `--text`, the state's words in warn or bad — and the old
///     `<progress>` rule is gone with the bar it drew. The
///     card's first row carries no margin above it, `--s2` between its rows.
///     Whole values.
#[tokio::test]
async fn the_month_budget_bar_stands_on_the_tokens() {
    let css = body_text(get("/static/app.css").await).await;
    let sheet = without_comments(&css);
    assert_eq!(
        declared(&sheet, "", ".month-sum", "font-size"),
        Some("var(--t-xl)")
    );
    assert_eq!(
        declared(&sheet, "", "svg.budget-chart .budget-track", "fill"),
        Some("var(--sunken)")
    );
    assert_eq!(
        declared(&sheet, "", "svg.budget-chart .budget-fill", "fill"),
        Some("var(--accent)")
    );
    assert_eq!(
        declared(&sheet, "", "svg.budget-chart .budget-over", "fill"),
        Some("var(--bad)")
    );
    assert_eq!(
        declared(&sheet, "", "svg.budget-chart .budget-mark", "fill"),
        Some("var(--text)")
    );
    assert_eq!(
        declared(&sheet, "", ".month-near", "color"),
        Some("var(--warn)")
    );
    assert_eq!(
        declared(&sheet, "", ".month-over", "color"),
        Some("var(--bad)")
    );
    assert_eq!(declared(&sheet, "", "progress", "accent-color"), None);
    // no margin above the card's first row, --s2 between its
    // rows.
    assert_eq!(
        declared(&sheet, "", "div.panel > *", "margin-top"),
        Some("0")
    );
    assert_eq!(
        declared(&sheet, "", "div.panel > * + *", "margin-top"),
        Some("var(--s2)")
    );
}

/// 20j. The charts stand on the tokens: the plot is a grid with the
///     guide values as HTML text at the left, the guide line on `--line`, the
///     failed segment on `--bad`, the legend's swatches on the status colours
///     and the day table's drawer a pointer summary. Whole values.
#[tokio::test]
async fn the_charts_stand_on_the_tokens() {
    let css = body_text(get("/static/app.css").await).await;
    let sheet = without_comments(&css);
    assert_eq!(declared(&sheet, "", ".chart-plot", "display"), Some("grid"));
    assert_eq!(
        declared(&sheet, "", ".chart-scale", "color"),
        Some("var(--muted)")
    );
    // The guide's texts start at the plot's left edge, like the first
    // day and the legend.
    assert_eq!(
        declared(&sheet, "", ".chart-scale", "justify-items"),
        Some("start")
    );
    assert_eq!(
        declared(&sheet, "", "svg.chart .chart-guide", "fill"),
        Some("var(--line)")
    );
    assert_eq!(
        declared(&sheet, "", "svg.chart .bar-failed", "fill"),
        Some("var(--bad)")
    );
    assert_eq!(
        declared(&sheet, "", ".chart-legend .swatch-failed", "background"),
        Some("var(--bad)")
    );
    assert_eq!(
        declared(&sheet, "", ".chart-legend .swatch-calls", "background"),
        Some("var(--accent)")
    );
    assert_eq!(
        declared(&sheet, "", "details.day-details summary", "cursor"),
        Some("pointer")
    );
}

/// 20k. The tiles' numbers and the model list stand on the tokens: the number first, large and tabular; the provider inline and muted
/// after " · ", never a block; the split list's text columns share the free
/// width and its numbers stay on one line from 52rem up. The
/// text cells wrap anywhere, so a long id never pushes the table wider.
/// Whole values.
#[tokio::test]
async fn the_tile_numbers_and_the_provider_stand_on_the_tokens() {
    let css = body_text(get("/static/app.css").await).await;
    let sheet = without_comments(&css);
    assert_eq!(
        declared(&sheet, "", "ul.tiles .tile-num", "font-variant-numeric"),
        Some("tabular-nums")
    );
    assert_eq!(
        declared(&sheet, "", "ul.tiles .tile-num", "font-size"),
        Some("var(--t-xl)")
    );
    assert_eq!(
        declared(&sheet, "", "ul.tiles .tile-sub", "color"),
        Some("var(--muted)")
    );
    assert_eq!(
        declared(&sheet, "", ".model-provider", "color"),
        Some("var(--muted)")
    );
    assert_eq!(declared(&sheet, "", ".model-provider", "display"), None);
    assert_eq!(
        declared(&sheet, "", ".list-split table.list .list-title", "width"),
        Some("auto")
    );
    assert_eq!(
        declared(
            &sheet,
            "",
            ".list-split table.list .list-text",
            "overflow-wrap"
        ),
        Some("anywhere")
    );
    assert_eq!(
        declared(
            &sheet,
            "",
            ".list-split table.list .list-num",
            "white-space"
        ),
        Some("nowrap")
    );
    assert_eq!(
        declared(
            &sheet,
            "@container (max-width: 51.99rem)",
            ".list-split table.list .list-num",
            "white-space"
        ),
        Some("normal")
    );
}

/// 21. The side menu has the two groups in order: the first holds
///     Home, Chat, Inbox, Items, Pages, the second History, Log, Settings —
///     each link with its icon and word, Home current on `/`, Log out inside
///     the menu, none of the settings area's own pages in it, and no count
///     span anywhere until fills it.
#[tokio::test]
async fn the_menu_has_two_groups_in_order() {
    let app = app().await;
    let page = page_of(&app, "/").await;
    let menu = between(&page, "aria-label=\"Main\"", "</nav>");
    let groups: Vec<&str> = menu.split("<div class=\"nav-group\">").skip(1).collect();
    assert_eq!(groups.len(), 2, "{menu}");
    let (first, second) = (group_words(groups[0]), group_words(groups[1]));
    for label in ["Home", "Chat", "Inbox", "Items", "Pages"] {
        assert!(first.contains(&format!(">{label}")), "{first}");
        assert!(!second.contains(&format!(">{label}")), "{second}");
    }
    for label in ["History", "Log", "Settings"] {
        assert!(second.contains(&format!(">{label}")), "{second}");
        assert!(!first.contains(&format!(">{label}")), "{first}");
    }
    // The labels' positions increase inside each group.
    for (part, labels) in [
        (
            first,
            ["Home", "Chat", "Inbox", "Items", "Pages"].as_slice(),
        ),
        (second, ["History", "Log", "Settings"].as_slice()),
    ] {
        let mut last = 0;
        for label in labels {
            let at = part
                .find(&format!(">{label}"))
                .unwrap_or_else(|| panic!("{label} is missing: {part}"));
            assert!(at > last, "{label} is out of order: {part}");
            last = at;
        }
    }
    // Every main link wears its icon.
    for href in [
        "/",
        "/chat",
        "/inbox",
        "/items",
        "/pages",
        "/history",
        "/log",
        "/settings",
    ] {
        let link = between(&menu, &format!("<a href=\"{href}\""), "</a>");
        assert!(link.contains("<svg"), "{href}: {menu}");
    }
    assert!(
        menu.contains("<a href=\"/\" aria-current=\"page\">"),
        "{menu}"
    );
    // Log out stands inside the side menu, not in the header.
    assert!(menu.contains("action=\"/logout\""), "{menu}");
    let header = between(&page, "<header", "</header>");
    assert!(!header.contains("action=\"/logout\""), "{header}");
    for away in [
        "Trust",
        "Clients",
        "Secrets",
        "Plugins",
        "AI connections",
        "AI tasks",
    ] {
        assert!(!menu.contains(&format!("{away}</a>")), "{menu}");
    }
    // The count span stands nowhere until: an empty one makes a gap.
    assert!(!page.contains("nav-count"), "{page}");
}

/// 21b. Every page of a session carries the skip link: the first stop
///     of the keyboard, "Skip to the content", to `main#content` — the main
///     with `id="content"` and `tabindex="-1"` — and it stands before the
///     header. The login page carries none (test 24).
#[tokio::test]
async fn every_page_has_a_skip_link_to_its_content() {
    let app = app().await;
    let token = token_of(&app).await;
    for path in [
        "/",
        "/inbox",
        "/items",
        "/pages",
        "/history",
        "/log",
        "/settings",
        "/clients",
        "/ai",
        "/usage",
    ] {
        let page = page_with(&app, &token, path).await;
        assert!(
            page.contains("<a class=\"skip\" href=\"#content\">Skip to the content</a>"),
            "{path}: {page}"
        );
        assert!(
            page.contains("<main id=\"content\" tabindex=\"-1\">"),
            "{path}: {page}"
        );
        let skip_at = page
            .find("class=\"skip\"")
            .unwrap_or_else(|| panic!("{path}: the skip link"));
        let header_at = page
            .find("<header")
            .unwrap_or_else(|| panic!("{path}: the header"));
        assert!(skip_at < header_at, "{path}: the skip link stands first");
    }
}

/// 21c. The settings area's nav stands under Settings on the area's
///     pages only: the eight subpages indented under the area's door, the page's
///     own current; no such nav on a page outside the area.
#[tokio::test]
async fn the_settings_pages_stand_under_settings_only_there() {
    let app = app().await;
    let token = token_of(&app).await;
    let settings = page_with(&app, &token, "/settings").await;
    let ai = page_with(&app, &token, "/ai").await;
    let items = page_with(&app, &token, "/items").await;
    for page in [&settings, &ai] {
        let area = between(page, "aria-label=\"Settings\"", "</nav>");
        assert_eq!(area.matches("<a href=").count(), 8, "{area}");
        // It stands under the area's door: the door comes before the nav.
        let door_at = page
            .find("href=\"/settings\" aria-current=\"true\"")
            .unwrap_or_else(|| panic!("the area's door: {page}"));
        let nav_at = page
            .find("aria-label=\"Settings\"")
            .unwrap_or_else(|| panic!("the area's nav: {page}"));
        assert!(door_at < nav_at, "{page}");
    }
    assert!(
        settings.contains("<a href=\"/settings\" aria-current=\"page\">All settings</a>"),
        "{settings}"
    );
    assert!(
        ai.contains("<a href=\"/ai\" aria-current=\"page\">AI connections</a>"),
        "{ai}"
    );
    assert!(!items.contains("aria-label=\"Settings\""), "{items}");
}

/// 21d. The title names the page and the app: "Home · Letopis" on `/`,
///     "Inbox · Letopis" on `/inbox`, and the login page too — fixed words,
///     never a page's own text.
#[tokio::test]
async fn the_title_names_the_app() {
    let app = app().await;
    let token = token_of(&app).await;
    assert!(
        page_with(&app, &token, "/")
            .await
            .contains("<title>Home · Letopis</title>"),
        "the status page's title"
    );
    assert!(
        page_with(&app, &token, "/inbox")
            .await
            .contains("<title>Inbox · Letopis</title>"),
        "the inbox page's title"
    );
    let login = body_text(get("/login").await).await;
    assert!(login.contains("<title>Log in · Letopis</title>"), "{login}");
}

/// 22. A settings-area page shows the area's nav under its door with the eight
///     entries, the page's own one marked `aria-current="page"` and the
///     door's "Settings" marked `aria-current="true"` — both levels.
#[tokio::test]
async fn a_settings_area_page_shows_the_second_row_and_marks_both_levels() {
    let app = app().await;
    let token = token_of(&app).await;
    let page = page_with(&app, &token, "/settings").await;
    let door = between(&page, "aria-label=\"Main\"", "aria-label=\"Settings\"");
    assert!(
        door.contains("<a href=\"/settings\" aria-current=\"true\">"),
        "{door}"
    );
    assert!(!door.contains("aria-current=\"page\""), "{door}");
    let area = between(&page, "aria-label=\"Settings\"", "</nav>");
    assert_eq!(area.matches("<a href=").count(), 8, "{area}");
    assert!(
        area.contains("<a href=\"/settings\" aria-current=\"page\">All settings</a>"),
        "{area}"
    );
    for label in [
        "Clients",
        "Collector",
        "Secrets",
        "Plugins",
        "AI connections",
        "AI tasks",
        "Usage",
    ] {
        assert!(area.contains(&format!("{label}</a>")), "{area}");
    }
    let ai = page_with(&app, &token, "/ai").await;
    let ai_area = between(&ai, "aria-label=\"Settings\"", "</nav>");
    assert!(
        ai_area.contains("<a href=\"/ai\" aria-current=\"page\">AI connections</a>"),
        "{ai_area}"
    );
    assert!(
        between(&ai, "aria-label=\"Main\"", "aria-label=\"Settings\"")
            .contains("aria-current=\"true\""),
        "{ai}"
    );
}

/// 23. A page outside the area has no area nav: its own top link keeps
///    `aria-current="page"` and there is no `aria-label="Settings"` nav.
#[tokio::test]
async fn a_page_outside_the_area_has_no_second_row() {
    let app = app().await;
    let token = token_of(&app).await;
    let page = page_with(&app, &token, "/items").await;
    assert!(!page.contains("aria-label=\"Settings\""), "{page}");
    assert!(
        page.contains("<a href=\"/items\" aria-current=\"page\">"),
        "{page}"
    );
    let log = page_with(&app, &token, "/log").await;
    assert!(!log.contains("aria-label=\"Settings\""), "{log}");
    assert!(
        log.contains("<a href=\"/log\" aria-current=\"page\">"),
        "{log}"
    );
}

/// 24. The login page shows no menu links at all — only the word "Letopis" —
///    and no header, so a stranger has no way into the site from it.
#[tokio::test]
async fn the_login_page_has_no_menu_links() {
    let page = body_text(
        send(
            &app().await.router,
            login_request(support::PASSWORD, "", "/"),
        )
        .await,
    )
    .await;
    assert!(page.contains("Letopis"), "{page}");
    assert!(!page.contains("<nav"), "{page}");
    assert!(!page.contains("<a "), "{page}");
    assert!(!page.contains("<header"), "{page}");
}

/// 25. An unknown address with a session is the 404 error page: the
///     layout, the menu, the plain sentence and the way back — and never the
///     query that led there.
#[tokio::test]
async fn an_unknown_address_with_a_session_renders_the_layout_and_404() {
    let app = app().await;
    let token = token_of(&app).await;
    let response = send(
        &app.router,
        cookie_form(&token, Method::GET, "/no/such/page?kept=SECRETMARKER", ""),
    )
    .await;
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    let text = body_text(response).await;
    assert!(text.contains("<h1>Page not found</h1>"), "{text}");
    assert!(text.contains("Nothing lives at this address."), "{text}");
    assert!(
        text.contains("<a href=\"/\">Back to the start</a>"),
        "{text}"
    );
    assert!(text.contains("href=\"/static/app.css\""), "{text}");
    assert!(text.contains("action=\"/logout\""), "{text}");
    assert!(!text.contains("SECRETMARKER"), "{text}");
}

/// 26. An unknown address without a session keeps today's answer: the `303` to
///     the login page, no page and no new information.
#[tokio::test]
async fn an_unknown_address_without_a_session_answers_as_before() {
    let response = get("/no/such/page").await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    assert_eq!(
        response.headers()[header::LOCATION],
        "/login?next=%2Fno%2Fsuch%2Fpage"
    );
}

/// 27. A form the server cannot use is the 400 error page: the menu
///     is there, and neither the posted value nor the bad bytes are echoed.
#[tokio::test]
async fn a_bad_form_answers_400_with_the_page_and_no_posted_value() {
    let app = app().await;
    let (token, csrf) = login(&app).await;
    let response = send(
        &app.router,
        cookie_form(
            &token,
            Method::POST,
            "/plugins/disable",
            &form_body(&[("csrf", &csrf), ("name", "BAD NAME")]),
        ),
    )
    .await;
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    let text = body_text(response).await;
    assert!(text.contains("<h1>That did not work</h1>"), "{text}");
    assert!(
        text.contains("The form was incomplete or out of date. Go back and try again."),
        "{text}"
    );
    assert!(text.contains("action=\"/logout\""), "{text}");
    assert!(!text.contains("BAD NAME"), "{text}");
}

/// 28. The error page keeps `no-store` and the four security headers: the layer
///     that adds them runs last, over the page too.
#[tokio::test]
async fn error_pages_keep_no_store_and_the_security_headers() {
    let app = app().await;
    let token = token_of(&app).await;
    let response = send(
        &app.router,
        cookie_form(&token, Method::GET, "/no/such/page", ""),
    )
    .await;
    let headers = response.headers().clone();
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    assert_eq!(headers[header::CACHE_CONTROL], "no-store");
    assert_eq!(
        headers[header::CONTENT_SECURITY_POLICY],
        "default-src 'self'; frame-ancestors 'none'; base-uri 'none'; form-action 'self'"
    );
    assert_eq!(headers[header::X_FRAME_OPTIONS], "DENY");
    assert_eq!(headers[header::REFERRER_POLICY], "same-origin");
    assert_eq!(headers[header::X_CONTENT_TYPE_OPTIONS], "nosniff");
    let text = body_text(response).await;
    assert!(text.contains("<h1>Page not found</h1>"), "{text}");
}

/// 29. A method the page does not take is the 405 error page too:
///     the status stays, the page is the layout's.
#[tokio::test]
async fn a_method_the_page_does_not_take_is_405_with_the_page() {
    let app = app().await;
    let token = token_of(&app).await;
    let response = send(&app.router, cookie_form(&token, Method::POST, "/", "")).await;
    assert_eq!(response.status(), StatusCode::METHOD_NOT_ALLOWED);
    let text = body_text(response).await;
    assert!(text.contains("<h1>Not allowed</h1>"), "{text}");
    assert!(text.contains("Back to the start"), "{text}");
}

/// 30. After an error on a form-only address the page's forms post back to `/`,
///     not to that address: `/inbox/press` has no GET, so the menu's "Sensitive"
///     switch would land on a 405 there.
#[tokio::test]
async fn an_error_on_a_form_only_address_posts_back_to_the_start() {
    let app = app().await;
    let (token, csrf) = login(&app).await;
    let response = send(
        &app.router,
        cookie_form(
            &token,
            Method::POST,
            "/inbox/press",
            &form_body(&[("csrf", &csrf), ("button", "nonsense")]),
        ),
    )
    .await;
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    let text = body_text(response).await;
    assert!(text.contains("<h1>That did not work</h1>"), "{text}");
    assert!(text.contains("name=\"next\" value=\"/\""), "{text}");
    assert!(
        !text.contains("name=\"next\" value=\"/inbox/press\""),
        "{text}"
    );
}

/// 31. The favicon: `GET /favicon.ico` answers without a session —
///     200, the SVG content type, a day of caching and an SVG body — and the
///     login page, anonymous through the layout, carries the icon link.
#[tokio::test]
async fn the_favicon_is_served_without_a_session() {
    let response = get("/favicon.ico").await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers()[header::CONTENT_TYPE], "image/svg+xml");
    assert_eq!(
        response.headers()[header::CACHE_CONTROL],
        "public, max-age=86400"
    );
    assert!(body_text(response).await.starts_with("<svg"));
    let login = body_text(get("/login").await).await;
    assert!(
        login.contains("rel=\"icon\" href=\"/favicon.ico\" type=\"image/svg+xml\""),
        "{login}"
    );
}

/// The script without its `//` comments: the busy-submit assertions read the
/// code, never the words a comment holds.
fn without_js_comments(script: &str) -> String {
    script
        .lines()
        .map(|line| match line.find("//") {
            Some(at) => line[..at].trim_end(),
            None => line,
        })
        .collect::<Vec<&str>>()
        .join("\n")
}

/// 32. The busy submit script: the served script marks the
///     pressed button with `aria-disabled` and `aria-busy` (the spinner),
///     keeps the persisted-page reset (Back never leaves a dead button), the
///     15 s timer, and never sets `disabled` — the button's name=value must
///     still go with the post. String checks are all we have without a
///     browser (the browser tests cover both browsers); `aria-disabled` is
///     the only "disabled" in the script. The assertions run on the script
///     without its comments.
#[tokio::test]
async fn the_busy_submit_script_resets_and_never_disables() {
    let served = body_text(get("/static/app.js").await).await;
    let script = without_js_comments(&served);
    assert!(script.contains("pageshow"), "{script}");
    assert!(script.contains("persisted"), "{script}");
    assert!(script.contains("aria-busy"), "{script}");
    assert!(script.contains("aria-disabled"), "{script}");
    assert!(script.contains("300"), "{script}");
    assert!(script.contains("15000"), "{script}");
    assert!(script.contains("chat-form"), "{script}");
    assert!(!script.contains(".disabled"), "{script}");
    assert!(!script.contains("setAttribute(\"disabled\""), "{script}");
    // each form has its own 15 s timer that frees only that
    // form's button, and the timer starts even when there is no submitter.
    // the browser's question is gone, so the running-submit check
    // stands alone and the script asks nothing (`confirm(` is checked in
    // `no_page_asks_through_the_browser`).
    let timer_at = script
        .find("setTimeout(() => release(form), 15000)")
        .expect("the form's own 15 s timer");
    let submitter_at = script.find("event.submitter").expect("the submitter");
    assert!(
        timer_at < submitter_at,
        "the timer starts even when there is no submitter"
    );
    assert!(script.contains("markedByForm"), "{script}");
    // the 300 ms callback reads the form's marked list at
    // the callback, so a freed button never gets a spinner; the 15 s timer's id
    // is kept per form and cleared in release, so an old timer never frees a
    // newer submit.
    assert!(
        script.contains("markedByForm.get(form)?.includes(button)"),
        "{script}"
    );
    assert!(
        script.contains("clearTimeout(timerByForm.get(form))"),
        "{script}"
    );
    assert!(
        script.contains("timerByForm.set(form, setTimeout"),
        "{script}"
    );
}

/// 33. The chat's scripts give every button they build the component's
///     classes: the card buttons and the Reload, Send
///     again and Remove are `btn btn-secondary`, the Discard is
///     `btn btn-quiet`. String checks are all we have without a browser; the
///     browser tests cover the chat in both browsers.
#[tokio::test]
async fn the_chat_scripts_give_their_buttons_the_component_classes() {
    let chat_js = body_text(get("/static/chat.js").await).await;
    assert!(
        chat_js.contains("chat-button btn btn-secondary"),
        "{chat_js}"
    );
    assert!(
        chat_js.contains("reload.className = \"btn btn-secondary\";"),
        "{chat_js}"
    );
    let mic_js = body_text(get("/static/chat-mic.js").await).await;
    assert!(
        mic_js.contains("again.className = \"btn btn-secondary\";"),
        "{mic_js}"
    );
    assert!(
        mic_js.contains("discard.className = \"btn btn-quiet\";"),
        "{mic_js}"
    );
    let send_js = body_text(get("/static/chat-send.js").await).await;
    assert!(
        send_js.contains("remove.className = \"btn btn-secondary\";"),
        "{send_js}"
    );
}

/// 34. A refused press says its own why: the handler's fixed sentence
///     on the 400 page, not the general one — the refusal type can only hold
///     a fixed string, so nothing typed can come back.
#[tokio::test]
async fn a_refused_press_says_why() {
    let app = app().await;
    let (token, csrf) = login(&app).await;
    let golden = ButtonAction::AddGolden {
        capture: CaptureId::new(),
        run: RunId::new(),
    }
    .encode();
    let response = send(
        &app.router,
        cookie_form(
            &token,
            Method::POST,
            "/inbox/press",
            &form_body(&[("csrf", &csrf), ("button", &golden)]),
        ),
    )
    .await;
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    let text = body_text(response).await;
    assert!(text.contains("That button is not for the inbox."), "{text}");
    assert!(
        !text.contains("The form was incomplete or out of date."),
        "{text}"
    );
}

/// 35. A plain 400 keeps the general sentence: a form the framework
///     itself cannot parse answers with its own plain text, which the page
///     never shows. No assert on the posted value: the middleware replaces the
///     whole framework body with the page, so nothing of the body can reach the
///     text at all — an absence assert there could never fail.
#[tokio::test]
async fn a_plain_400_keeps_the_general_sentence() {
    let app = app().await;
    let (token, _csrf) = login(&app).await;
    let mut request = cookie_form(&token, Method::POST, "/inbox/press", "MARKER=not-a-form");
    request
        .headers_mut()
        .insert(header::CONTENT_TYPE, HeaderValue::from_static("text/plain"));
    let response = send(&app.router, request).await;
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    let text = body_text(response).await;
    assert!(
        text.contains("The form was incomplete or out of date. Go back and try again."),
        "{text}"
    );
}

/// 36. The way back is only a safe path: a `Referer`
///     of another origin is no usable referrer — the link says "Back to the
///     start", never that origin's page.
#[tokio::test]
async fn the_way_back_is_only_a_safe_path() {
    let app = app().await;
    let (token, csrf) = login(&app).await;
    let mut request = cookie_form(
        &token,
        Method::POST,
        "/inbox/press",
        &form_body(&[("csrf", &csrf), ("button", "nonsense")]),
    );
    request.headers_mut().insert(
        header::REFERER,
        HeaderValue::from_static("http://evil.test/inbox"),
    );
    let response = send(&app.router, request).await;
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    let text = body_text(response).await;
    assert!(
        text.contains("<a href=\"/\">Back to the start</a>"),
        "{text}"
    );
    assert!(!text.contains("evil.test"), "{text}");
}

/// 37. The way back is the form's page: a same-origin `Referer` gives
///     its path and query, through `safe_next`.
#[tokio::test]
async fn the_way_back_is_the_forms_page() {
    let app = app().await;
    let (token, csrf) = login(&app).await;
    let mut request = cookie_form(
        &token,
        Method::POST,
        "/inbox/press",
        &form_body(&[("csrf", &csrf), ("button", "nonsense")]),
    );
    request.headers_mut().insert(
        header::REFERER,
        HeaderValue::from_static("http://letopis.test/inbox?x=1"),
    );
    let response = send(&app.router, request).await;
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    let text = body_text(response).await;
    assert!(
        text.contains("<a href=\"/inbox?x=1\">Go back</a>"),
        "{text}"
    );
}

/// 38. A protocol-relative `Referer` is no way back: `http://<host>//evil.test/x` reads as another host to
///     the browser, so `safe_next` refuses it — a refusal gives no way back
///     at all, and the link says "Back to the start".
#[tokio::test]
async fn the_way_back_refuses_a_protocol_relative_referer() {
    let app = app().await;
    let (token, csrf) = login(&app).await;
    let mut request = cookie_form(
        &token,
        Method::POST,
        "/inbox/press",
        &form_body(&[("csrf", &csrf), ("button", "nonsense")]),
    );
    request.headers_mut().insert(
        header::REFERER,
        HeaderValue::from_static("http://letopis.test//evil.test/x"),
    );
    let response = send(&app.router, request).await;
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    let text = body_text(response).await;
    assert!(
        text.contains("<a href=\"/\">Back to the start</a>"),
        "{text}"
    );
    assert!(!text.contains("evil.test"), "{text}");
}

/// 39. A form's own address is no page to go back to:
///     a `Referer` of `/inbox/press` gives the inbox, the known pair.
#[tokio::test]
async fn the_way_back_maps_a_form_address_to_its_page() {
    let app = app().await;
    let (token, csrf) = login(&app).await;
    let mut request = cookie_form(
        &token,
        Method::POST,
        "/inbox/press",
        &form_body(&[("csrf", &csrf), ("button", "nonsense")]),
    );
    request.headers_mut().insert(
        header::REFERER,
        HeaderValue::from_static("http://letopis.test/inbox/press"),
    );
    let response = send(&app.router, request).await;
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    let text = body_text(response).await;
    assert!(text.contains("<a href=\"/inbox\">Go back</a>"), "{text}");
}

/// 40. An over-long `Referer` is refused by `safe_next` and gives no way back: the link says "Back to the start", never the
///     long path.
#[tokio::test]
async fn the_way_back_of_an_over_long_referer_says_back_to_the_start() {
    let app = app().await;
    let (token, csrf) = login(&app).await;
    let long = format!("http://letopis.test/{}", "a".repeat(250));
    let mut request = cookie_form(
        &token,
        Method::POST,
        "/inbox/press",
        &form_body(&[("csrf", &csrf), ("button", "nonsense")]),
    );
    request.headers_mut().insert(
        header::REFERER,
        HeaderValue::from_str(&long).expect("the long referer is valid header text"),
    );
    let response = send(&app.router, request).await;
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    let text = body_text(response).await;
    assert!(
        text.contains("<a href=\"/\">Back to the start</a>"),
        "{text}"
    );
    assert!(!text.contains("aaaa"), "{text}");
}

/// 41. The collector's save address is no page either:
///     a `Referer` of `/collector/save` gives the collector page, the known
///     pair.
#[tokio::test]
async fn the_way_back_maps_the_collector_save() {
    let app = app().await;
    let (token, csrf) = login(&app).await;
    let mut request = cookie_form(
        &token,
        Method::POST,
        "/inbox/press",
        &form_body(&[("csrf", &csrf), ("button", "nonsense")]),
    );
    request.headers_mut().insert(
        header::REFERER,
        HeaderValue::from_static("http://letopis.test/collector/save"),
    );
    let response = send(&app.router, request).await;
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    let text = body_text(response).await;
    assert!(
        text.contains("<a href=\"/collector\">Go back</a>"),
        "{text}"
    );
}

/// 42. The sensitivity POST has no page of its own: a
///     `Referer` of `/items/{id}/sensitivity` gives the item's edit form —
///     the id from the address, through the path's parts.
#[tokio::test]
async fn the_way_back_maps_the_sensitivity_post_to_the_edit_form() {
    let app = app().await;
    let (token, csrf) = login(&app).await;
    let mut request = cookie_form(
        &token,
        Method::POST,
        "/inbox/press",
        &form_body(&[("csrf", &csrf), ("button", "nonsense")]),
    );
    request.headers_mut().insert(
        header::REFERER,
        HeaderValue::from_static(
            "http://letopis.test/items/01a2a87c-82a5-7384-8f15-0857168f926f/sensitivity",
        ),
    );
    let response = send(&app.router, request).await;
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    let text = body_text(response).await;
    assert!(
        text.contains("<a href=\"/items/01a2a87c-82a5-7384-8f15-0857168f926f/edit\">Go back</a>"),
        "{text}"
    );
}

/// 43. The served stylesheet gives the inbox count its badge: the accent fill with the on-accent word, a small tabular
///     number, and at the right end of the row from 60rem up; the hidden
///     "waiting" word absolute inside the badge, the same hidden pattern as
///     the message's kind word. Whole values; no second rule stands on the
///     count's span, so nothing needs a `specificity` comparison here.
#[tokio::test]
async fn the_stylesheet_gives_the_inbox_count_its_look() {
    let css = body_text(get("/static/app.css").await).await;
    let sheet = without_comments(&css);
    // The badge: the accent pill with the on-accent word.
    assert_eq!(
        declared(&sheet, "", "nav.side .nav-count", "background"),
        Some("var(--accent)")
    );
    assert_eq!(
        declared(&sheet, "", "nav.side .nav-count", "color"),
        Some("var(--on-accent)")
    );
    assert_eq!(
        declared(&sheet, "", "nav.side .nav-count", "font-size"),
        Some("var(--t-xs)")
    );
    assert_eq!(
        declared(&sheet, "", "nav.side .nav-count", "font-weight"),
        Some("600")
    );
    assert_eq!(
        declared(&sheet, "", "nav.side .nav-count", "line-height"),
        Some("1.25rem")
    );
    assert_eq!(
        declared(&sheet, "", "nav.side .nav-count", "min-width"),
        Some("1.25rem")
    );
    assert_eq!(
        declared(&sheet, "", "nav.side .nav-count", "padding"),
        Some("0 var(--s1)")
    );
    assert_eq!(
        declared(&sheet, "", "nav.side .nav-count", "border-radius"),
        Some("0.625rem")
    );
    assert_eq!(
        declared(&sheet, "", "nav.side .nav-count", "text-align"),
        Some("center")
    );
    assert_eq!(
        declared(&sheet, "", "nav.side .nav-count", "font-variant-numeric"),
        Some("tabular-nums")
    );
    assert_eq!(
        declared(&sheet, "", "nav.side .nav-count", "position"),
        Some("relative")
    );
    // The hidden word: absolute inside the badge, out of the flow — overflow,
    // clip-path and white-space keep it out of sight and out of the line.
    assert_eq!(
        declared(&sheet, "", "nav.side .nav-count-word", "position"),
        Some("absolute")
    );
    assert_eq!(
        declared(&sheet, "", "nav.side .nav-count-word", "width"),
        Some("1px")
    );
    assert_eq!(
        declared(&sheet, "", "nav.side .nav-count-word", "overflow"),
        Some("hidden")
    );
    assert_eq!(
        declared(&sheet, "", "nav.side .nav-count-word", "clip-path"),
        Some("inset(50%)")
    );
    assert_eq!(
        declared(&sheet, "", "nav.side .nav-count-word", "white-space"),
        Some("nowrap")
    );
    // From 60rem up the badge stands at the right end of the row.
    assert_eq!(
        declared(
            &sheet,
            "(min-width: 60rem)",
            "nav.side .nav-count",
            "margin-left"
        ),
        Some("auto")
    );
}

/// The part without the settings area's nav: the area's nine
/// links stand in their own nav; the once-count reads the menu around it.
fn without_area_nav(part: &str) -> String {
    let Some(start) = part.find("<nav class=\"nav-area\"") else {
        return part.to_string();
    };
    let Some(end) = part[start..].find("</nav>") else {
        // The slice ends inside the area's nav: everything from its opening
        // on stands out of the count.
        return part[..start].to_string();
    };
    let mut out = String::with_capacity(part.len());
    out.push_str(&part[..start]);
    out.push_str(&part[start + end + "</nav>".len()..]);
    out
}

/// 44. Each main link stands in the page once: the links of
///     `nav.side` outside the settings area's nav — the brand, the "Settings /
///     AI connections" line and "All settings" also link into the site, so the count
///     reads the menu without the area's nav, and the area's own pages once in
///     it. The count reads the whole `nav.side`, down to
///     `main` — not a slice already cut at the area nav's end — so a link
///     repeated after the area nav is seen. The page carries
///     `viewport-fit=cover`.
#[tokio::test]
async fn each_main_link_is_in_the_page_once() {
    let app = app().await;
    let token = token_of(&app).await;
    for path in ["/items", "/clients", "/settings"] {
        let page = page_with(&app, &token, path).await;
        let menu = between(&page, "aria-label=\"Main\"", "<main");
        let outside = without_area_nav(&menu);
        assert!(
            page.contains("viewport-fit=cover"),
            "{path}: the viewport meta covers the safe area"
        );
        for href in [
            "/",
            "/chat",
            "/inbox",
            "/items",
            "/log",
            "/pages",
            "/history",
            "/settings",
        ] {
            let needle = format!("href=\"{href}\"");
            assert_eq!(
                outside.matches(&needle).count(),
                1,
                "{path}: {href}: {menu}"
            );
        }
    }
    let ai = page_with(&app, &token, "/ai").await;
    let area = between(&ai, "aria-label=\"Settings\"", "</nav>");
    for href in [
        "/settings",
        "/clients",
        "/collector",
        "/secrets",
        "/plugins",
        "/ai",
        "/tasks",
        "/usage",
    ] {
        let needle = format!("href=\"{href}\"");
        assert_eq!(area.matches(&needle).count(), 1, "/ai: {href}: {area}");
    }
}

/// 45. The More button controls the sheet: its `popovertarget`
///     names an element that exists and wears `popover` — the browser's own
///     popover mechanism, no script. The button takes the current-page look
///     when the page stands in the sheet; from 60rem up the button hides and
///     the sheet stands in place, its own popover style reset.
#[tokio::test]
async fn the_more_button_controls_the_sheet() {
    let app = app().await;
    let token = token_of(&app).await;
    let page = page_with(&app, &token, "/").await;
    let at = page
        .find("popovertarget=\"")
        .expect("the More button names the sheet");
    let id = page[at + "popovertarget=\"".len()..]
        .split_once('"')
        .map_or("", |(id, _)| id);
    assert_eq!(id, "more-sheet", "{page}");
    let id_at = page
        .find(&format!("id=\"{id}\""))
        .expect("the sheet element exists");
    let tag_start = page[..id_at].rfind('<').expect("the sheet's tag");
    let tag_end = page[id_at..].find('>').map_or(id_at, |off| id_at + off);
    let tag = &page[tag_start..tag_end];
    assert!(tag.contains("popover"), "{tag}");
    assert!(tag.contains("nav-sheet"), "{tag}");
    // The button: the More word, no current look on a bar page.
    let open_at = page[..at].rfind("<button").expect("the button's tag");
    let open_tag = &page[open_at..at];
    assert!(open_tag.contains("nav-more"), "{open_tag}");
    assert!(!open_tag.contains("is-current"), "{open_tag}");
    let words_end = page[at..]
        .find("</button>")
        .map(|off| at + off + "</button>".len())
        .expect("the button's end");
    assert!(page[at..words_end].contains(">More<"), "{page}");
    // On a page of the sheet the button takes the current-page look.
    let pages = page_with(&app, &token, "/pages").await;
    let at = pages
        .find("popovertarget=\"")
        .expect("the More button names the sheet");
    let open_at = pages[..at].rfind("<button").expect("the button's tag");
    assert!(
        pages[open_at..at].contains("is-current"),
        "the button's current look: {pages}"
    );
    // The sheet's place from 60rem up.
    let css = body_text(get("/static/app.css").await).await;
    let sheet = without_comments(&css);
    assert_eq!(
        declared(
            &sheet,
            "(min-width: 60rem)",
            "nav.side .nav-more",
            "display"
        ),
        Some("none")
    );
    assert_eq!(
        declared(
            &sheet,
            "(min-width: 60rem)",
            "nav.side .nav-sheet",
            "display"
        ),
        Some("flex")
    );
    assert_eq!(
        declared(
            &sheet,
            "(min-width: 60rem)",
            "nav.side .nav-sheet",
            "position"
        ),
        Some("static")
    );
    assert_eq!(
        declared(
            &sheet,
            "(min-width: 60rem)",
            "nav.side .nav-sheet",
            "overflow"
        ),
        Some("visible")
    );
    assert_eq!(
        declared(
            &sheet,
            "(min-width: 60rem)",
            "nav.side .nav-sheet",
            "background"
        ),
        Some("transparent")
    );
    // The button's own look below 60rem: plain text at rest,
    // the current-page look when the page stands in the sheet, under the
    // pointer and while pressed — each beats the component by weight.
    assert_eq!(
        declared(
            &sheet,
            "(max-width: 59.99rem)",
            "nav.side .nav-more",
            "color"
        ),
        Some("var(--text)")
    );
    for selector in [
        "nav.side .nav-more.is-current",
        "nav.side .nav-more.is-current:hover:where(:not(:disabled))",
        "nav.side .nav-more.is-current:active:where(:not(:disabled))",
    ] {
        assert_eq!(
            declared(&sheet, "(max-width: 59.99rem)", selector, "background"),
            Some("var(--accent-soft)"),
            "{selector}"
        );
        assert_eq!(
            declared(&sheet, "(max-width: 59.99rem)", selector, "color"),
            Some("var(--accent)"),
            "{selector}"
        );
        assert_eq!(
            declared(&sheet, "(max-width: 59.99rem)", selector, "font-weight"),
            Some("600"),
            "{selector}"
        );
    }
    assert!(
        specificity("nav.side .nav-more.is-current") > specificity(".btn-quiet"),
        "the current look beats the quiet component"
    );
    assert!(
        specificity("nav.side .nav-more.is-current:hover:where(:not(:disabled))")
            > specificity(".btn:hover:not(.btn-primary):where(:not(:disabled))"),
        "the hover keeps the look"
    );
    assert!(
        specificity("nav.side .nav-more.is-current:active:where(:not(:disabled))")
            > specificity(".btn:hover:not(.btn-primary):where(:not(:disabled)):active"),
        "the pressed keeps the look"
    );
    // The sheet's frame below 60rem: the browser's own border
    // is gone, the --line rule stands on top, the upper corners round and the
    // text takes its colour.
    assert_eq!(
        declared(
            &sheet,
            "(max-width: 59.99rem)",
            "nav.side .nav-sheet",
            "border"
        ),
        Some("0")
    );
    assert_eq!(
        declared(
            &sheet,
            "(max-width: 59.99rem)",
            "nav.side .nav-sheet",
            "border-top"
        ),
        Some("1px solid var(--line)")
    );
    assert_eq!(
        declared(
            &sheet,
            "(max-width: 59.99rem)",
            "nav.side .nav-sheet",
            "border-radius"
        ),
        Some("var(--r2) var(--r2) 0 0")
    );
    assert_eq!(
        declared(
            &sheet,
            "(max-width: 59.99rem)",
            "nav.side .nav-sheet",
            "color"
        ),
        Some("var(--text)")
    );
    // the order in the rule's text — `border: 0` before
    // `border-top`, or the browser's frame would stand again; `declared`
    // reads each alone, so the text is read.
    let rule_at = sheet.find("nav.side .nav-sheet {").expect("the sheet rule");
    let body_start = rule_at + "nav.side .nav-sheet {".len();
    let body_end = sheet[body_start..]
        .find('}')
        .map(|off| body_start + off)
        .expect("the rule closes");
    let body = &sheet[body_start..body_end];
    let zero_at = body.find("border: 0").expect("border: 0 in the rule");
    let top_at = body.find("border-top").expect("border-top in the rule");
    assert!(zero_at < top_at, "border: 0 stands before border-top");
    // The sheet's rows are one list below 60rem: the logout
    // form takes the full width, its button the links' padding and no border,
    // the area's links keep room for their words, and the rows stand one
    // --s1 apart with the safe area under them. The column and
    // the gap stand on the base rule, so the rows never jump while the sheet
    // slides out.
    assert_eq!(
        declared(
            &sheet,
            "(max-width: 59.99rem)",
            "nav.side .nav-sheet",
            "gap"
        ),
        Some("var(--s1)")
    );
    assert_eq!(
        declared(
            &sheet,
            "(max-width: 59.99rem)",
            "nav.side .nav-sheet",
            "flex-direction"
        ),
        Some("column")
    );
    // the closed sheet keeps the browser's display: none — its
    // links leave the tab order; only display: flex stands on :popover-open.
    assert!(
        declared(
            &sheet,
            "(max-width: 59.99rem)",
            "nav.side .nav-sheet",
            "display"
        )
        .is_none(),
        "the closed sheet keeps the browser's display: none"
    );
    assert_eq!(
        declared(
            &sheet,
            "(max-width: 59.99rem)",
            "nav.side .nav-sheet:popover-open",
            "display"
        ),
        Some("flex")
    );
    assert_eq!(
        declared(
            &sheet,
            "(max-width: 59.99rem)",
            "nav.side .nav-sheet .nav-logout",
            "width"
        ),
        Some("100%")
    );
    assert_eq!(
        declared(
            &sheet,
            "(max-width: 59.99rem)",
            "nav.side .nav-sheet .nav-logout button",
            "padding"
        ),
        Some("var(--s1) var(--s2)")
    );
    assert_eq!(
        declared(
            &sheet,
            "(max-width: 59.99rem)",
            "nav.side .nav-sheet .nav-logout button",
            "border"
        ),
        Some("0")
    );
    assert_eq!(
        declared(
            &sheet,
            "(max-width: 59.99rem)",
            "nav.side .nav-area a",
            "padding"
        ),
        Some("0 var(--s2)")
    );
    // the area nav's bottom margin made the gap before Log out
    // bigger than the other rows — the rows stand one --s1 apart.
    assert_eq!(
        declared(
            &sheet,
            "(max-width: 59.99rem)",
            "nav.side .nav-sheet .nav-area",
            "margin-bottom"
        ),
        Some("0")
    );
    assert_eq!(
        declared(
            &sheet,
            "(max-width: 59.99rem)",
            "nav.side .nav-sheet",
            "padding-bottom"
        ),
        Some("calc(var(--s1) + env(safe-area-inset-bottom))")
    );
    // The badge below 60rem :
    // on the icon's upper right corner, its left edge a
    // 0.3125rem step right of the link's middle and nothing pulling it back —
    // the old clamp by the badge's smallest width dragged it over the icon at
    // 200 % text. No right anchor — one grows left over the icon. In landscape
    // a normal inline badge after the word, in the row.
    assert_eq!(
        declared(
            &sheet,
            "(max-width: 59.99rem)",
            "nav.side .nav-count",
            "left"
        ),
        Some("calc(50% + 0.3125rem)")
    );
    assert!(
        declared(
            &sheet,
            "(max-width: 59.99rem)",
            "nav.side .nav-count",
            "right"
        )
        .is_none(),
        "no right anchor: the badge grows right, never over the icon"
    );
    assert_eq!(
        declared(
            &sheet,
            "(max-width: 59.99rem) and (max-height: 30rem)",
            "nav.side .nav-count",
            "position"
        ),
        Some("relative")
    );
    assert_eq!(
        declared(
            &sheet,
            "(max-width: 59.99rem) and (max-height: 30rem)",
            "nav.side .nav-count",
            "left"
        ),
        Some("auto")
    );
}

/// 45b. The phone badge stays off the icon and inside its own link: at the normal text and at 200 % on a 390 px phone the
///      badge's left edge stands past the icon's middle, so the icon's left
///      two thirds stay clear, and its whole width — "99+", the widest word —
///      ends inside the link, so the neighbour's word is untouched. Every size
///      comes from the sheet's own declarations.
#[tokio::test]
async fn the_phone_badge_stays_off_the_icon_and_inside_its_own_link() {
    let css = body_text(get("/static/app.css").await).await;
    let sheet = without_comments(&css);
    let phone = "(max-width: 59.99rem)";
    let at = |property: &str| {
        declared(&sheet, phone, "nav.side .nav-count", property)
            .unwrap_or_else(|| panic!("the phone badge declares {property}"))
    };
    for root in [16.0, 32.0] {
        // 16 px: the normal text. 32 px: 200 % (the check sets the root's
        // font size to 200 %), where every rem doubles.
        let cell = 390.0 / 5.0; // the bar's five places on a 390 px phone
        let word = 0.8125 * root; // --t-xs: the bar's word
        let size = len_px(at("font-size"), root, word, cell).unwrap();
        let left = len_px(at("left"), root, word, cell).unwrap();
        let small = len_px(at("min-width"), root, size, cell).unwrap();
        let pad = len_px(
            at("padding").split_whitespace().last().unwrap(),
            root,
            size,
            cell,
        )
        .unwrap();
        let width = (3.0 * 0.6 * size + 2.0 * pad).max(small);
        // The icon: 20 px today, 1.25rem once it grows with the text (its own size on the phone bar) — the larger of the two,
        // so the check holds for both.
        let icon_half = 10.0_f64.max(0.625 * root);
        let clear = cell / 2.0 + icon_half / 3.0;
        assert!(
            left >= clear,
            "at {root} px the badge's left edge {left} covers the icon past its left two thirds ({clear})"
        );
        assert!(
            left + width <= cell,
            "at {root} px '99+' runs from {left} to {} — past its own link ({cell})",
            left + width
        );
    }
}

/// 45c. The icons grow with the text beside them: one shared
///      rule gives every svg 1.25em — 20 px at the normal text, the size the
///      markup carries as the fallback — and the rules that size one svg of
///      their own carry a class, so they outrank it and keep their sizes.
#[tokio::test]
async fn the_icons_grow_with_the_text_they_stand_in() {
    let css = body_text(get("/static/app.css").await).await;
    let sheet = without_comments(&css);
    assert_eq!(declared(&sheet, "", "svg", "width"), Some("1.25em"));
    assert_eq!(declared(&sheet, "", "svg", "height"), Some("1.25em"));
    // 1.25em of the normal text (--t-md, 1rem = 16px) is the 20px the markup
    // carries, so nothing moves at the normal size.
    assert_eq!(len_px("1.25em", 16.0, 16.0, 0.0), Some(20.0));
    // The markup keeps its 20 px as the fallback for a sheet that never loads.
    let app = app().await;
    let page = page_of(&app, "/").await;
    assert!(
        page.contains("width=\"20\" height=\"20\" viewBox=\"0 0 20 20\""),
        "{page}"
    );
    // The three rules with a size of their own stand above the shared one.
    assert!(specificity(".chat-line svg") > specificity("svg"));
    assert!(specificity("svg.chart") > specificity("svg"));
    assert!(specificity("svg.budget-chart") > specificity("svg"));
    assert_eq!(declared(&sheet, "", ".chat-line svg", "width"), Some("1em"));
    assert_eq!(declared(&sheet, "", "svg.chart", "width"), Some("100%"));
    assert_eq!(
        declared(&sheet, "", "svg.budget-chart", "height"),
        Some("var(--s3)")
    );
    // The phone bar's places: 1.25em of the bar's --t-xs word
    // shrank the icons to 16 px, so the places give them their own size —
    // 1.25rem, 20 px at the normal text and still growing with the text.
    let phone = "(max-width: 59.99rem)";
    for selector in [
        "nav.side > .nav-group > a svg",
        "nav.side > .nav-group > button svg",
    ] {
        assert!(specificity(selector) > specificity("svg"), "{selector}");
        assert_eq!(
            declared(&sheet, phone, selector, "width"),
            Some("1.25rem"),
            "{selector}"
        );
        assert_eq!(
            declared(&sheet, phone, selector, "height"),
            Some("1.25rem"),
            "{selector}"
        );
    }
    assert_eq!(len_px("1.25rem", 16.0, 0.0, 0.0), Some(20.0));
}

/// 46. The sheet is reachable without a script: the browser's
///     popover opens and closes it; the served script never opens it — it only
///     hides an open sheet when the window widens past 60rem.
#[tokio::test]
async fn the_sheet_is_reachable_without_a_script() {
    let app = app().await;
    let page = page_of(&app, "/").await;
    assert!(page.contains("popovertarget=\"more-sheet\""), "{page}");
    assert!(page.contains("<div popover"), "{page}");
    let js = body_text(get("/static/app.js").await).await;
    assert!(!js.contains("popovertarget"), "{js}");
    assert!(!js.contains("showPopover"), "{js}");
    assert!(js.contains("hidePopover"), "the widen cleanup: {js}");
    assert!(js.contains("(min-width: 60rem)"), "the widen cleanup: {js}");
}

/// 47. A settings-area page says where it is: "Settings / AI
///     connections" above the heading, "Settings" a link to the area; the
///     settings page itself and every page outside the area carry no line; from
///     60rem up the line hides.
#[tokio::test]
async fn a_settings_page_says_where_it_is() {
    let app = app().await;
    let token = token_of(&app).await;
    let ai = page_with(&app, &token, "/ai").await;
    assert!(
        ai.contains("<p class=\"where\"><a href=\"/settings\">Settings</a> / AI connections</p>"),
        "{ai}"
    );
    let settings = page_with(&app, &token, "/settings").await;
    assert!(!settings.contains("class=\"where\""), "{settings}");
    let items = page_with(&app, &token, "/items").await;
    assert!(!items.contains("class=\"where\""), "{items}");
    let css = body_text(get("/static/app.css").await).await;
    let sheet = without_comments(&css);
    assert_eq!(
        declared(&sheet, "(min-width: 60rem)", ".where", "display"),
        Some("none")
    );
}

/// 47b. The shared card: the list takes
///     the full column, one right edge with the tables, forms and headings —
///     the stacked list's wrapper too; a card stands on the common surface —
///     the border `--line`, the radius `--r2`, the padding `--s3`; below 40rem
///     it is one grid column and the actions stand last in the look; from
///     40rem up two columns — the head at the left, the actions at the top
///     right — and every further line over both; the name is the card's `h2`
///     at the small heading's look; the long name, state, model and sentence
///     wrap anywhere.
#[tokio::test]
async fn the_shared_cards_stand_on_the_common_surface() {
    let css = body_text(get("/static/app.css").await).await;
    let sheet = without_comments(&css);
    assert!(
        declared(&sheet, "", ".cards", "max-width").is_none(),
        "the cards take the full column"
    );
    assert!(
        declared(&sheet, "", ".list-wrap.list-stacked", "max-width").is_none(),
        "the stacked list's wrapper takes the full column too"
    );
    assert_eq!(declared(&sheet, "", ".card", "display"), Some("grid"));
    assert_eq!(
        declared(&sheet, "", ".card-head", "flex-wrap"),
        Some("wrap")
    );
    assert_eq!(
        declared(&sheet, "", ".card", "grid-template-columns"),
        Some("minmax(0, 1fr)")
    );
    assert_eq!(
        declared(&sheet, "", ".card", "border"),
        Some("1px solid var(--line)")
    );
    assert_eq!(
        declared(&sheet, "", ".card", "border-radius"),
        Some("var(--r2)")
    );
    assert_eq!(declared(&sheet, "", ".card", "padding"), Some("var(--s3)"));
    assert_eq!(
        declared(&sheet, "", ".card", "background"),
        Some("var(--surface)")
    );
    // Below 40rem the actions stand last in the look; from 40rem up the card
    // is two columns and the actions at the top of the second.
    assert_eq!(declared(&sheet, "", ".card-actions", "order"), Some("1"));
    assert_eq!(
        declared(
            &sheet,
            "(min-width: 40rem)",
            ".card",
            "grid-template-columns"
        ),
        Some("minmax(0, 1fr) auto")
    );
    assert_eq!(
        declared(&sheet, "(min-width: 40rem)", ".card-head", "grid-column"),
        Some("1")
    );
    assert_eq!(
        declared(&sheet, "(min-width: 40rem)", ".card-head", "align-self"),
        Some("baseline")
    );
    assert_eq!(
        declared(&sheet, "(min-width: 40rem)", ".card-actions", "grid-column"),
        Some("2")
    );
    assert_eq!(
        declared(&sheet, "(min-width: 40rem)", ".card-actions", "align-self"),
        Some("baseline")
    );
    // The name keeps the small heading's look: `.card-head h2` beats
    // base.css's `h2` on specificity, so the margins and the type stay the
    // card's own.
    assert_eq!(
        declared(&sheet, "", ".card-head h2", "font-size"),
        Some("var(--t-md)")
    );
    assert_eq!(
        declared(&sheet, "", ".card-head h2", "font-weight"),
        Some("600")
    );
    assert_eq!(declared(&sheet, "", ".card-head h2", "margin"), Some("0"));
    assert!(specificity(".card-head h2") > specificity("h2"));
    // Every further line stands over both columns, and the stop form keeps
    // its margins out of the actions' row.
    assert_eq!(
        declared(&sheet, "", ".card-line", "grid-column"),
        Some("1 / -1")
    );
    assert_eq!(
        declared(&sheet, "", ".card-actions form", "margin"),
        Some("0")
    );
    for selector in [".card-head h2", ".card-state", ".card-line"] {
        assert_eq!(
            declared(&sheet, "", selector, "overflow-wrap"),
            Some("anywhere"),
            "{selector} wraps a long word"
        );
    }
    // A message inside a card keeps its own margin out of the grid's gap: the rule beats the message's margin on
    // specificity, and the message stands over both columns.
    assert_eq!(declared(&sheet, "", ".card > .msg", "margin"), Some("0"));
    assert!(specificity(".card > .msg") > specificity(".msg"));
    assert_eq!(
        declared(&sheet, "", ".card > .msg", "grid-column"),
        Some("1 / -1")
    );
}

/// 48. The sheet's motion and the print rule: under reduced
///     motion the sheet only appears — its transition stops; printing hides
///     both bars and the side menu. The phone's padding and scroll padding
///     keep the bars clear of the content, landscape trims the bottom bar to
///     2.75rem, and the chat's heights subtract both bars.
#[tokio::test]
async fn the_sheet_motion_and_the_print_rule() {
    let css = body_text(get("/static/app.css").await).await;
    let sheet = without_comments(&css);
    assert_eq!(
        declared(
            &sheet,
            "(prefers-reduced-motion: reduce)",
            "nav.side .nav-sheet",
            "transition"
        ),
        Some("none")
    );
    assert_eq!(
        declared(
            &sheet,
            "(max-width: 59.99rem)",
            "nav.side .nav-sheet",
            "translate"
        ),
        Some("0 100%")
    );
    assert_eq!(
        declared(
            &sheet,
            "(max-width: 59.99rem)",
            "nav.side .nav-sheet[popover]",
            "translate"
        ),
        Some("0 100%"),
        "the slide-in starts below the edge"
    );
    // that starting value stands inside @starting-style,
    // and nowhere outside it.
    assert_eq!(
        sheet.matches("nav.side .nav-sheet[popover]").count(),
        1,
        "the starting rule stands once"
    );
    let starting_at = sheet
        .find("@starting-style")
        .expect("@starting-style stands in the sheet");
    let block = &sheet[starting_at..];
    let open = block.find('{').expect("the block opens");
    let rule_at = block
        .find("nav.side .nav-sheet[popover]")
        .expect("the rule stands after the marker");
    assert!(
        rule_at > open && !block[open..rule_at].contains('}'),
        "the rule stands inside @starting-style, not outside"
    );
    // below 60rem the top bar sticks and the bottom bar is
    // fixed, both at a z-index below the chat keyboard's 10.
    assert_eq!(
        declared(&sheet, "(max-width: 59.99rem)", "header.top", "position"),
        Some("sticky")
    );
    assert_eq!(
        declared(&sheet, "(max-width: 59.99rem)", "nav.side", "position"),
        Some("fixed")
    );
    let keyboard_z: u32 = declared(&sheet, "", ".chat.keyboard", "z-index")
        .expect("the keyboard's z-index")
        .parse()
        .expect("the keyboard's z-index is a number");
    for selector in ["header.top", "nav.side"] {
        let bar_z: u32 = declared(&sheet, "(max-width: 59.99rem)", selector, "z-index")
            .unwrap_or_else(|| panic!("{selector} has a z-index"))
            .parse()
            .expect("a number");
        assert!(
            bar_z < keyboard_z,
            "{selector}'s {bar_z} stands below the keyboard's {keyboard_z}"
        );
    }
    // the switch's words stand at every width —
    // "Sensitive" is never hidden, by the clip pattern or otherwise; it wraps
    // inside the button when it does not fit, never cut. The check stands at
    // the top level too: a rule there would hide the name at every width.
    let name = "header.top .nav-sensitive-name";
    for media in ["", "(max-width: 59.99rem)"] {
        for property in ["position", "clip-path", "display", "visibility"] {
            assert!(
                declared(&sheet, media, name, property).is_none(),
                "the name stays visible, never {property} (media {media:?})"
            );
        }
    }
    assert_eq!(
        declared(&sheet, "print", "header.top", "display"),
        Some("none")
    );
    assert_eq!(
        declared(&sheet, "print", "nav.side", "display"),
        Some("none")
    );
    // the grid would squeeze the page into the menu's column
    // on wide paper — the signed-in body goes back to one block.
    assert_eq!(
        declared(&sheet, "print", "body:where(:has(> nav.side))", "display"),
        Some("block")
    );
    assert_eq!(
        declared(&sheet, "print", "body:where(:has(> nav.side))", "padding"),
        Some("0")
    );
    // The phone's padding and scroll padding: content ends above the bottom
    // bar, a focused field is never under it.
    let above_bar = "calc(var(--bar-bottom) + env(safe-area-inset-bottom) + var(--s5))";
    assert_eq!(
        declared(
            &sheet,
            "(max-width: 59.99rem)",
            "body:where(:has(> nav.side))",
            "padding-bottom"
        ),
        Some(above_bar)
    );
    assert_eq!(
        declared(
            &sheet,
            "(max-width: 59.99rem)",
            "html",
            "scroll-padding-bottom"
        ),
        Some(above_bar)
    );
    // Landscape: the bottom bar is 2.75rem.
    assert_eq!(
        declared(&sheet, "(max-height: 30rem)", ":root", "--bar-bottom"),
        Some("2.75rem")
    );
    // The chat: the form keeps --s2 above the bottom bar, and the short
    // screen's height fills what is left between the two.
    assert_eq!(
        declared(
            &sheet,
            "(max-width: 59.99rem)",
            "body:has(.chat)",
            "padding-bottom"
        ),
        Some("calc(var(--bar-bottom) + env(safe-area-inset-bottom) + var(--s2))")
    );
    assert_eq!(
        declared(
            &sheet,
            "(max-width: 59.99rem) and (max-height: 500px)",
            ".chat",
            "height"
        ),
        Some(
            "max(14rem, calc(100dvh - var(--bar-top) - env(safe-area-inset-top) - var(--bar-bottom) - env(safe-area-inset-bottom) - var(--s4) - var(--s2)))"
        )
    );
}

/// 48b. The two-row header at doubled text: the header
///      wraps to two rows when the brand and the switch do not fit one row, so the scroll padding counts `--bar-top` twice — a
///      focused field and the skip link's target stay clear of the whole
///      header. The chat's short-screen height counts it once: on the short
///      screen the header stands one row. The header stays
///      sticky: two rows of `--bar-top` at doubled text are under a quarter of
///      the screen.
#[tokio::test]
async fn the_two_row_header_is_counted_by_the_scroll_padding() {
    let css = body_text(get("/static/app.css").await).await;
    let sheet = without_comments(&css);
    let phone = "(max-width: 59.99rem)";
    assert_eq!(
        declared(&sheet, phone, "html", "scroll-padding-top"),
        Some("calc(2 * var(--bar-top) + env(safe-area-inset-top) + var(--s2))")
    );
    assert_eq!(
        declared(
            &sheet,
            "(max-width: 59.99rem) and (max-height: 500px)",
            ".chat",
            "height"
        ),
        Some(
            "max(14rem, calc(100dvh - var(--bar-top) - env(safe-area-inset-top) - var(--bar-bottom) - env(safe-area-inset-bottom) - var(--s4) - var(--s2)))"
        )
    );
    // The header keeps its sticky look and one row as its minimum.
    assert_eq!(
        declared(&sheet, phone, "header.top", "position"),
        Some("sticky")
    );
    assert_eq!(
        declared(&sheet, phone, "header.top", "min-height"),
        Some("var(--bar-top)")
    );
    // Two rows at doubled text (the root's 32px) on a 390x844 phone: 192px
    // against a quarter of 211px — the header stays under it, so it stays
    // sticky. Over a quarter it would not.
    let bar = len_px(
        declared(&sheet, "", ":root", "--bar-top").unwrap(),
        32.0,
        0.0,
        0.0,
    )
    .unwrap();
    assert!(
        2.0 * bar <= 844.0 / 4.0,
        "two rows of --bar-top ({}) at doubled text take more than a quarter of the screen",
        2.0 * bar
    );
}

/// 49. The landscape rules stay below 60rem: at 1280x450
///     the menu keeps its look — the bar rules stand under the combined
///     condition and none under the bare height one; the token override in
///     tokens.css stays.
#[tokio::test]
async fn the_landscape_rules_stay_below_60rem() {
    let css = body_text(get("/static/app.css").await).await;
    let sheet = without_comments(&css);
    let both = "(max-width: 59.99rem) and (max-height: 30rem)";
    assert_eq!(
        declared(&sheet, both, "nav.side > .nav-group > a", "flex-direction"),
        Some("row"),
        "the word stands beside the icon below 60rem"
    );
    assert!(
        declared(
            &sheet,
            "(max-height: 30rem)",
            "nav.side > .nav-group > a",
            "flex-direction"
        )
        .is_none(),
        "nothing bar-shaped stands under the bare height condition"
    );
    assert_eq!(
        declared(&sheet, "(max-height: 30rem)", ":root", "--bar-bottom"),
        Some("2.75rem"),
        "the token override stays"
    );
}

/// 50. The bars and the safe area below 60rem: a
///     signed-in body starts at the top bar — no strip of empty page above it;
///     the top bar carries the top safe area and the scroll padding counts it;
///     in landscape the sides keep the insets for the bar, the bottom bar and
///     the page.
#[tokio::test]
async fn the_bars_keep_the_safe_area() {
    let css = body_text(get("/static/app.css").await).await;
    let sheet = without_comments(&css);
    let phone = "(max-width: 59.99rem)";
    let both = "(max-width: 59.99rem) and (max-height: 30rem)";
    assert_eq!(
        declared(&sheet, phone, "body:where(:has(> nav.side))", "padding-top"),
        Some("0")
    );
    assert_eq!(
        declared(&sheet, phone, "header.top", "padding-top"),
        Some("env(safe-area-inset-top)")
    );
    assert_eq!(
        declared(&sheet, phone, "html", "scroll-padding-top"),
        Some("calc(2 * var(--bar-top) + env(safe-area-inset-top) + var(--s2))"),
        "the header's two rows at doubled text"
    );
    for selector in ["body:where(:has(> nav.side))", "header.top", "nav.side"] {
        assert_eq!(
            declared(&sheet, both, selector, "padding-inline"),
            Some(
                "max(var(--s4), env(safe-area-inset-left)) max(var(--s4), env(safe-area-inset-right))"
            ),
            "{selector}"
        );
    }
    // The top bar takes back the insets the body pads, so its
    // surface reaches the screen's edge; the sheet's rows keep them too.
    assert_eq!(
        declared(&sheet, both, "header.top", "margin-inline"),
        Some(
            "calc(-1 * max(var(--s4), env(safe-area-inset-left))) calc(-1 * max(var(--s4), env(safe-area-inset-right)))"
        )
    );
    assert_eq!(
        declared(&sheet, both, "nav.side .nav-sheet", "padding-inline"),
        Some(
            "max(var(--s1), env(safe-area-inset-left)) max(var(--s1), env(safe-area-inset-right))"
        )
    );
    // the items fill the bar — a nowrap row stretched to its
    // full height, so the current page's background and the tap area reach
    // the bar's edge, without the safe area.
    assert_eq!(
        declared(&sheet, phone, "nav.side", "align-items"),
        Some("stretch")
    );
    assert_eq!(
        declared(&sheet, phone, "nav.side", "flex-wrap"),
        Some("nowrap")
    );
}

/// 51. The chat's form above the bar: below 60rem the
///     page keeps --s2 between the form and the bottom bar; on a short screen
///     the chat fills what is left between the two bars — the space under the
///     top bar and above the bottom bar counted, never less than 14rem.
///     no scroll-margin-top on the chat — html's scroll-padding-top is
///     the only clearance, counted once.
#[tokio::test]
async fn the_chat_form_stays_above_the_bar() {
    let css = body_text(get("/static/app.css").await).await;
    let sheet = without_comments(&css);
    let phone = "(max-width: 59.99rem)";
    let short = "(max-width: 59.99rem) and (max-height: 500px)";
    assert_eq!(
        declared(&sheet, phone, "body:has(.chat)", "padding-bottom"),
        Some("calc(var(--bar-bottom) + env(safe-area-inset-bottom) + var(--s2))")
    );
    assert_eq!(
        declared(&sheet, short, ".chat", "height"),
        Some(
            "max(14rem, calc(100dvh - var(--bar-top) - env(safe-area-inset-top) - var(--bar-bottom) - env(safe-area-inset-bottom) - var(--s4) - var(--s2)))"
        )
    );
    assert!(
        declared(&sheet, phone, ".chat", "scroll-margin-top").is_none(),
        "the bar counts once: html's scroll-padding-top clears it"
    );
}

/// 52. Large text stays inside the page:
///     the filter's select and its label never exceed the page and a wide
///     button wraps inside — the header's switch wraps its
///     words inside the button when they do not fit, never cut.
#[tokio::test]
async fn the_large_text_stays_inside_the_page() {
    let css = body_text(get("/static/app.css").await).await;
    let sheet = without_comments(&css);
    assert_eq!(
        declared(&sheet, "", "form.filters select", "max-width"),
        Some("100%")
    );
    assert_eq!(
        declared(&sheet, "", "form.filters label", "max-width"),
        Some("100%")
    );
    assert_eq!(
        declared(&sheet, "", "form.filters label", "min-width"),
        Some("0")
    );
    assert_eq!(declared(&sheet, "", ".btn", "max-width"), Some("100%"));
    assert_eq!(
        declared(&sheet, "", "header.top button", "white-space"),
        None,
        "the switch's words wrap inside the button"
    );
}

/// 53. no page asks through the browser — no `data-confirm` on
///     any rendered page and no `confirm(` in any served script. A page that must
///     ask has a page of its own; the run-undo pages keep their
///     own asserts in `log_page.rs` and `edit_page.rs`.
#[tokio::test]
async fn no_page_asks_through_the_browser() {
    let app = app().await;
    let token = token_of(&app).await;
    // The provider's confirm page stands in the list now that `/trust` only
    // redirects.
    app.admin
        .set_providers(Ok(vec![letopis_core::admin::ProviderView {
            name: "home".into(),
            up: true,
            trusted: false,
            detail: None,
            local: false,
            host: None,
            model: None,
        }]));
    for uri in [
        "/",
        "/settings",
        "/settings/history",
        "/clients",
        "/trust/trust?provider=home",
        "/plugins",
        "/secrets",
        "/items",
        "/log",
        "/inbox",
        "/collector",
        "/usage",
        "/tasks",
        "/ai",
        "/chat",
    ] {
        let page = page_with(&app, &token, uri).await;
        assert!(!page.contains("data-confirm"), "{uri}");
    }
    for (name, _, body) in letopis_web::assets::ASSETS {
        assert!(!body.contains("confirm("), "{name}");
    }
}

/// every rule that moves — a `transition`, an `animation` or an
/// `animation-duration` whose value is not `none` or `0` — is covered by the
/// reduced-motion block: the block's `*` rules reach every element and
/// pseudo-element. A new moving rule the block does not reach fails here.
#[tokio::test]
async fn every_animation_has_a_reduced_rule() {
    let css = body_text(get("/static/app.css").await).await;
    let sheet = without_comments(&css);
    let rules = leaf_rules(&sheet);
    let mut reduced: Vec<String> = Vec::new();
    let mut reaches_elements = false;
    let mut reaches_pseudos = false;
    for rule in rules
        .iter()
        .filter(|rule| rule.media.contains("prefers-reduced-motion"))
    {
        for part in rule.selector.split(',').map(|part| part.trim()) {
            reduced.push(part.to_string());
            match part {
                "*" => reaches_elements = true,
                "*::before" | "*::after" => reaches_pseudos = true,
                _ => {}
            }
        }
    }
    assert!(reaches_elements && reaches_pseudos, "the blanket stands");
    for rule in rules.iter() {
        let moves = rule.body.split(';').any(|declaration| {
            let Some((name, value)) = declaration.split_once(':') else {
                return false;
            };
            let name = name.trim();
            let mut value = value.trim();
            if let Some(rest) = value.strip_suffix("!important") {
                value = rest.trim();
            }
            (name == "transition" || name == "animation" || name == "animation-duration")
                && value != "none"
                && value != "0s"
                && value != "0ms"
        });
        if !moves {
            continue;
        }
        let covered = rule
            .selector
            .split(',')
            .map(|part| part.trim())
            .any(|part| {
                if reduced.iter().any(|one| one == part) {
                    return true;
                }
                match part.find("::") {
                    None => reaches_elements,
                    Some(at) if &part[at..] == "::before" || &part[at..] == "::after" => {
                        reaches_pseudos
                    }
                    Some(_) => false,
                }
            });
        assert!(
            covered,
            "{}: {} moves and the reduced block does not cover it",
            rule.media, rule.selector
        );
    }
}

/// the details marker and the paper — the
/// drawn shape turns a quarter turn in `--dur-fast` when the part opens, printing is
/// black on white with no buttons and no link addresses, no part of the sheet
/// holds a view transition (pages change dozens of
/// times a day and the two pictures of the frame can lie over each other), and
/// printing from a dark screen stays light (the dark palette stands only
/// under `screen and (prefers-color-scheme: dark)`, the paper declares
/// `color-scheme: light` and the muted text prints black). The marker
/// is a drawn triangle, never a glyph, and the summary in a big heading carries
/// the heading's size.
#[tokio::test]
async fn the_marker_turns_and_the_paper_stays_plain() {
    let css = body_text(get("/static/app.css").await).await;
    let sheet = without_comments(&css);
    // The drawn shape: the browser's stands off; the
    // marker is a triangle in the text's colour, no glyph and no size of its
    // own — it takes the summary's, centred on the line.
    assert_eq!(
        declared(&sheet, "", "details > summary", "list-style"),
        Some("none")
    );
    assert_eq!(
        declared(&sheet, "", "details > summary::before", "content"),
        Some("\"\"")
    );
    assert_eq!(
        declared(&sheet, "", "details > summary::before", "width"),
        Some("0.6em")
    );
    assert_eq!(
        declared(&sheet, "", "details > summary::before", "height"),
        Some("0.7em")
    );
    assert_eq!(
        declared(&sheet, "", "details > summary::before", "background"),
        Some("currentColor")
    );
    assert_eq!(
        declared(&sheet, "", "details > summary::before", "clip-path"),
        Some("polygon(0 0, 100% 50%, 0 100%)")
    );
    assert_eq!(
        declared(&sheet, "", "details > summary::before", "font-size"),
        None,
        "no size of its own: the shape follows the summary's"
    );
    assert_eq!(
        declared(&sheet, "", "details > summary::before", "vertical-align"),
        Some("middle")
    );
    assert_eq!(
        declared(&sheet, "", "details > summary::before", "margin-right"),
        Some("0.35em")
    );
    // The shape is a background now, so print keeps it.
    assert_eq!(
        declared(
            &sheet,
            "",
            "details > summary::before",
            "print-color-adjust"
        ),
        Some("exact")
    );
    assert_eq!(
        declared(&sheet, "", "details > summary::before", "transition"),
        Some("transform var(--dur-fast) var(--ease-out)")
    );
    assert_eq!(
        declared(&sheet, "", "details[open] > summary::before", "transform"),
        Some("rotate(90deg)")
    );
    // In forced colours the shape keeps the text colour.
    assert_eq!(
        declared(
            &sheet,
            "(forced-colors: active)",
            "details > summary::before",
            "forced-color-adjust"
        ),
        Some("none")
    );
    assert_eq!(
        declared(
            &sheet,
            "(forced-colors: active)",
            "details > summary::before",
            "background"
        ),
        Some("CanvasText")
    );
    // The summary beside "System" and "Add a key" carries the h2's own size,
    // so the marker never stands larger than the heading.
    assert_eq!(
        declared(&sheet, "", "details.system summary", "font-size"),
        Some("var(--t-xl)")
    );
    assert_eq!(declared(&sheet, "", "h2", "font-size"), Some("var(--t-xl)"));
    // No extra marker rule: the summary beside "System"
    // and "Add a key" carries the heading's size through `details.system
    // summary` itself — a one-off on `:has(> h2)` would make the marker larger
    // than the heading again.
    assert_eq!(
        declared(&sheet, "", "details.system summary:has(> h2)", "font-size"),
        None,
        "the round-3 summary rule stays gone"
    );
    // No page change anywhere in the sheet.
    assert!(!css.contains("view-transition"), "{css}");
    // Every rule under the dark palette stands under `screen and`, so
    // printing from a dark screen gets the light palette.
    assert_eq!(
        declared(
            &sheet,
            "screen and (prefers-color-scheme: dark)",
            ":root",
            "--bg"
        ),
        Some("#111418"),
        "the dark palette stands under screen and"
    );
    for rule in leaf_rules(&sheet)
        .iter()
        .filter(|rule| rule.media.contains("prefers-color-scheme: dark"))
    {
        assert!(
            rule.media.starts_with("screen and"),
            "the dark palette is screen-only: {}",
            rule.media
        );
    }
    // The paper: black on white, no buttons, no addresses, light and with the
    // muted text black.
    assert_eq!(
        declared(&sheet, "print", ":root", "color-scheme"),
        Some("light")
    );
    assert_eq!(
        declared(&sheet, "print", ":root", "--muted"),
        Some("CanvasText")
    );
    assert_eq!(
        declared(&sheet, "print", "body", "color"),
        Some("CanvasText")
    );
    assert_eq!(declared(&sheet, "print", "a", "color"), Some("inherit"));
    assert_eq!(declared(&sheet, "print", "button", "display"), Some("none"));
    assert_eq!(declared(&sheet, "print", ".btn", "display"), Some("none"));
    assert_eq!(
        declared(&sheet, "print", "a[href]::after", "content"),
        Some("none")
    );
}

/// the message's fade and rise — the `msg-in` keyframes
/// take the message from opacity 0 at 4 px below to opacity 1, and
/// `.msg.msg-in` rides them in `--dur-in` with the ease-out curve. Without the
/// keyframes or the animation value the class stands still and this fails.
#[tokio::test]
async fn the_message_fades_and_rises() {
    let css = body_text(get("/static/app.css").await).await;
    let sheet = without_comments(&css);
    assert_eq!(
        declared(&sheet, "@keyframes msg-in", "from", "opacity"),
        Some("0")
    );
    assert_eq!(
        declared(&sheet, "@keyframes msg-in", "from", "transform"),
        Some("translateY(4px)")
    );
    assert_eq!(
        declared(&sheet, "@keyframes msg-in", "to", "opacity"),
        Some("1")
    );
    assert_eq!(
        declared(&sheet, "@keyframes msg-in", "to", "transform"),
        Some("none")
    );
    assert_eq!(
        declared(&sheet, "", ".msg.msg-in", "animation"),
        Some("msg-in var(--dur-in) var(--ease-out)")
    );
}
