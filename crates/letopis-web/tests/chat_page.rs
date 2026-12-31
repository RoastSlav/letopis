//! The chat page's HTML tests: the page holds no message text, the
//! CSRF token sits in a `data-` attribute and never in a URL, the script loads from
//! `/static/chat.js` with no inline code, the page allows the microphone only for
//! itself, the nav carries the Chat entry and the state lines say what the script
//! would otherwise show. The script's own string tests live further down this file.

// Test code fails loudly on broken preconditions (same reason as the api tests' allow).
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "test code fails loudly on broken preconditions; R6's ban is for library code"
)]

mod support;

use std::sync::Arc;

use async_trait::async_trait;
use axum::body::Body;
use axum::extract::Request;
use axum::http::header::{CACHE_CONTROL, CONTENT_TYPE, COOKIE};
use axum::http::{HeaderValue, Method, StatusCode};
use jiff::Timestamp;
use jiff::tz::{Offset, TimeZone};
use letopis_core::chat::{ChannelRef, Inbound};
use letopis_core::ports::{AppDirection, AppOutbox, Clock, InboundHandler, NewAppMessage};
use letopis_testkit::fixtures;
use letopis_web::WebState;
use letopis_web::chat::AppInbound;
use support::{App, TestFiles, app, app_with_chat, body_text, deps, login, send, with_router};

/// A handler that does nothing: the page tests never send anything.
struct Noop;

#[async_trait]
impl InboundHandler for Noop {
    async fn handle(&self, _: Inbound) {}
}

/// The chat page app: the chat routes wired over a no-op handler.
async fn chat_app() -> App {
    app_with_chat(&app().await, Arc::new(Noop), Arc::new(TestFiles::default()))
}

/// A session's cookie and CSRF token.
async fn session(app: &App) -> (String, String) {
    login(app).await
}

/// A `GET /chat` with the session cookie.
fn page_request(token: &str) -> Request {
    Request::builder()
        .method(Method::GET)
        .uri("/chat")
        .header(
            COOKIE,
            HeaderValue::from_str(&format!("__Host-letopis_session={token}")).unwrap(),
        )
        .body(Body::empty())
        .unwrap()
}

/// The chat page's body over a fresh app.
async fn page_body(app: &App) -> String {
    let (token, _csrf) = session(app).await;
    body_text(send(&app.router, page_request(&token)).await).await
}

/// 1. The page holds no message text: a seeded row's markup never appears, the
/// title is the fixed `Chat` and the list starts empty.
#[tokio::test]
async fn the_chat_page_holds_no_message_text() {
    let app = chat_app().await;
    let (token, _csrf) = session(&app).await;
    app.store
        .add_app_message(
            NewAppMessage {
                channel: ChannelRef::app("owner"),
                direction: AppDirection::Out,
                text: "<b>x</b>".to_string(),
                buttons: Vec::new(),
                lines: Vec::new(),
                images: Vec::new(),
                reply_to: None,
            },
            app.clock.now(),
        )
        .await
        .unwrap();
    let body = body_text(send(&app.router, page_request(&token)).await).await;
    assert!(
        !body.contains("<b>x</b>"),
        "the raw text is not in the page"
    );
    assert!(
        !body.contains("&lt;b&gt;x&lt;/b&gt;"),
        "not even escaped: {body}"
    );
    assert!(body.contains("<title>Chat · Letopis</title>"), "{body}");
    assert!(body.contains("<ol id=\"messages\""), "{body}");
}

/// Every `href="…"` and `action="…"` value in the body, in order.
fn attribute_values(body: &str, attribute: &str) -> Vec<String> {
    let needle = format!("{attribute}=\"");
    let mut values = Vec::new();
    let mut rest = body;
    while let Some(at) = rest.find(&needle) {
        rest = &rest[at + needle.len()..];
        let Some((value, after)) = rest.split_once('"') else {
            break;
        };
        values.push(value.to_string());
        rest = after;
    }
    values
}

/// 2. The CSRF token is in the page's `data-csrf` attribute; no link or form action
/// carries it (the token never stands in a URL).
#[tokio::test]
async fn the_csrf_token_is_in_a_data_attribute_not_the_url() {
    let app = chat_app().await;
    let (token, csrf) = session(&app).await;
    let body = body_text(send(&app.router, page_request(&token)).await).await;
    assert!(
        body.contains(&format!("data-csrf=\"{csrf}\"")),
        "the token is a data attribute"
    );
    for value in attribute_values(&body, "href")
        .into_iter()
        .chain(attribute_values(&body, "action"))
    {
        assert!(!value.contains(&csrf), "the token is in a URL: {value}");
    }
}

/// 3. The page loads `/static/chat.js` as a module and carries no inline code:
///    every script tag has a `src` and no body, no `style=` attribute, no
///    `onclick=` (the script is a module, so it may import
///    `chat-mic.js`).
#[tokio::test]
async fn the_page_loads_the_script_with_no_inline_code() {
    let body = page_body(&chat_app().await).await;
    assert!(
        body.contains("<script type=\"module\" src=\"/static/chat.js\"></script>"),
        "{body}"
    );
    let mut scripts = 0;
    let mut rest = body.as_str();
    while let Some(at) = rest.find("<script") {
        rest = &rest[at + "<script".len()..];
        let Some(close) = rest.find('>') else {
            panic!("an unterminated script tag");
        };
        let tag = &rest[..close];
        assert!(tag.contains("src="), "a script without src: {tag}");
        assert!(
            rest[close + 1..].starts_with("</script>"),
            "a script with a body: {tag}"
        );
        scripts += 1;
        rest = &rest[close + 1..];
    }
    assert!(scripts >= 2, "the layout's app.js and the chat's chat.js");
    assert!(!body.contains("style="), "no inline style: {body}");
    assert!(!body.contains("onclick="), "no inline handler: {body}");
}

/// 4. The page allows the microphone only for itself (the response's header).
#[tokio::test]
async fn the_page_allows_the_microphone_only_for_itself() {
    let app = chat_app().await;
    let (token, _csrf) = session(&app).await;
    let response = send(&app.router, page_request(&token)).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response.headers()["permissions-policy"],
        "microphone=(self)"
    );
}

/// 5. The nav carries the Chat entry: second in the menu's first group after
///    Home, its own label and href, and not in the settings area.
#[test]
fn the_nav_has_a_chat_entry() {
    use letopis_web::layout::Nav;
    assert_eq!(Nav::FIRST.first(), Some(&Nav::Status));
    assert_eq!(Nav::FIRST.get(1), Some(&Nav::Chat));
    assert_eq!(Nav::Chat.label(), "Chat");
    assert_eq!(Nav::Chat.href(), "/chat");
    assert_eq!(Nav::Chat.area(), None);
    assert!(!Nav::SETTINGS_AREA.contains(&Nav::Chat));
}

/// 6. The state lines: "Loading…" while the chat runs, the routes' own sentence
///    when it does not, and the `<noscript>` line for the page without JavaScript.
#[tokio::test]
async fn the_state_lines_say_what_the_script_would_show() {
    let running = page_body(&chat_app().await).await;
    assert!(running.contains("Loading…"), "{running}");
    let stopped = page_body(&app().await).await;
    assert!(
        stopped.contains("The app chat is not running."),
        "{stopped}"
    );
    assert!(running.contains("<noscript>"), "{running}");
    assert!(running.contains("The chat needs JavaScript."), "{running}");
}

/// 6b. The chat without JavaScript: the markup carries the state
///     line and the send form hidden, and `chat.js` takes both off at its start,
///     before the send form is wired — so a page without the script keeps only
///     the noscript sentence, not "Loading…" over a form that cannot send.
#[tokio::test]
async fn the_chat_without_javascript_keeps_only_the_sentence() {
    let body = page_body(&chat_app().await).await;
    assert!(
        body.contains("id=\"state\" class=\"chat-state\" role=\"status\" hidden"),
        "{body}"
    );
    assert!(
        body.contains("<form id=\"chat-form\" class=\"chat-form\" hidden"),
        "{body}"
    );
    assert!(
        body.contains("<noscript>The chat needs JavaScript.</noscript>"),
        "{body}"
    );
    let state_at = CHAT_JS
        .find("stateLine.hidden = false;")
        .expect("the script shows the state line");
    let form_at = CHAT_JS
        .find("form.hidden = false;")
        .expect("the script shows the send form");
    let wired_at = CHAT_JS.find("wireSend({").expect("the send form is wired");
    assert!(state_at < form_at, "both stand off together at the start");
    assert!(form_at < wired_at, "the form stands off before the wiring");
}

/// The scripts' own text, as the build embeds them: the string tests below read
/// them straight from the files (rule: the checks live with the script).
const CHAT_JS: &str = include_str!("../assets/chat.js");
const CHAT_MIC_JS: &str = include_str!("../assets/chat-mic.js");
const CHAT_SEND_JS: &str = include_str!("../assets/chat-send.js");
const CHAT_KEYBOARD_JS: &str = include_str!("../assets/chat-keyboard.js");
const CHAT_ICONS_JS: &str = include_str!("../assets/chat-icons.js");
const CHAT_DAYS_JS: &str = include_str!("../assets/chat-days.js");
const CHAT_OLDER_JS: &str = include_str!("../assets/chat-older.js");

/// 7. The static route serves the chat scripts: 200, a JavaScript content type
///    and the no-cache header; every name is in `ASSETS`.
#[tokio::test]
async fn the_static_route_serves_chat_js() {
    let app = app().await;
    for name in [
        "chat.js",
        "chat-mic.js",
        "chat-send.js",
        "chat-keyboard.js",
        "chat-icons.js",
        "chat-days.js",
        "chat-older.js",
    ] {
        let response = send(
            &app.router,
            Request::builder()
                .method(Method::GET)
                .uri(format!("/static/{name}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await;
        assert_eq!(response.status(), StatusCode::OK, "{name}");
        assert_eq!(
            response.headers()[CONTENT_TYPE],
            "text/javascript",
            "{name}"
        );
        assert_eq!(response.headers()[CACHE_CONTROL], "no-cache", "{name}");
        assert!(
            letopis_web::assets::ASSETS
                .iter()
                .any(|(asset, _, _)| *asset == name),
            "{name} is in ASSETS"
        );
    }
}

/// 8. No chat script builds HTML: not one of the markup doors is in any of
///    their texts.
#[test]
fn chat_js_never_builds_html() {
    for script in [
        CHAT_JS,
        CHAT_MIC_JS,
        CHAT_SEND_JS,
        CHAT_KEYBOARD_JS,
        CHAT_ICONS_JS,
        CHAT_DAYS_JS,
        CHAT_OLDER_JS,
    ] {
        for door in [
            "innerHTML",
            "outerHTML",
            "insertAdjacentHTML",
            "document.write",
            "eval(",
            "new Function",
        ] {
            assert!(!script.contains(door), "{door} is in a chat script");
        }
    }
}

/// 9. The sha check stands before the image URL is built: the URL is never built
///    from free text.
#[test]
fn chat_js_checks_the_sha_before_building_an_image_url() {
    let check = CHAT_JS
        .find("/^[0-9a-f]{64}$/")
        .expect("the sha check is in the script");
    let build = CHAT_JS
        .find("\"/chat/file/\"")
        .expect("the image URL build is in the script");
    assert!(check < build, "the check comes before the build");
}

/// 11. The upload's caps are checked before any request: a file over 12 MiB and a
///     recording over the cap stay in the page, an empty box sends nothing, and the
///     file goes as a `FormData` with no content type set by hand.
#[test]
fn chat_js_checks_the_upload_size() {
    assert!(
        CHAT_JS.contains("12 * 1024 * 1024"),
        "the file cap is the routes' own"
    );
    let check = CHAT_SEND_JS
        .find("chosenFile.size > maxFileBytes")
        .expect("the file size check");
    let post = CHAT_SEND_JS
        .find("fetch(uploadUrl")
        .expect("the upload post");
    assert!(check < post, "the check comes before the post");
    assert!(
        CHAT_MIC_JS.contains("secs > maxSecs"),
        "the recording cap is checked too"
    );
    assert!(
        CHAT_SEND_JS.contains("!text.trim() && !chosenFile"),
        "an empty box with no file sends nothing"
    );
    assert!(
        CHAT_SEND_JS.contains("new FormData()"),
        "the file goes as a form"
    );
}

/// 12. The mic (browser rules): hold-to-talk on pointer and Space —
///     Space only when the focus is on the mic button or nothing — Enter toggles it,
///     the recording's mime is the first supported of the four, a recording under
///     0.4 s is dropped and a browser without `mediaDevices` says "needs https".
#[test]
fn chat_js_holds_the_mic_only_where_space_is_safe() {
    assert!(CHAT_MIC_JS.contains("getUserMedia({ audio: true })"));
    assert!(CHAT_MIC_JS.contains("MediaRecorder"));
    for mime in [
        "audio/webm;codecs=opus",
        "audio/webm",
        "audio/ogg;codecs=opus",
        "audio/mp4",
    ] {
        assert!(CHAT_MIC_JS.contains(mime), "{mime} is a candidate");
    }
    assert!(CHAT_MIC_JS.contains("event.code !== \"Space\""));
    assert!(CHAT_MIC_JS.contains("event.repeat"));
    assert!(
        CHAT_MIC_JS.contains("active === button || active === document.body"),
        "Space works only on the mic button or nothing"
    );
    assert!(
        CHAT_MIC_JS.contains("secs < 0.4"),
        "a short recording is dropped"
    );
    assert!(CHAT_MIC_JS.contains("needs https"), "the title says why");
    assert!(CHAT_MIC_JS.contains("pointerdown"));
    assert!(
        CHAT_JS.contains("holdToTalk({"),
        "the page's script wires the mic in"
    );
    // The press is captured and the release ends it: `pointerleave` dropped the
    // recording when the line under the list pushed the form away.
    assert!(
        CHAT_MIC_JS.contains("setPointerCapture"),
        "the press is captured"
    );
    assert!(
        CHAT_MIC_JS.contains("pointercancel"),
        "a cancelled pointer ends it"
    );
    assert!(
        CHAT_MIC_JS.contains("lostpointercapture"),
        "a lost capture ends it"
    );
    assert!(
        !CHAT_MIC_JS.contains("pointerleave"),
        "pointerleave is gone"
    );
    let css = letopis_web::assets::APP_CSS;
    assert!(
        css.contains("touch-action: none"),
        "the mic never scrolls the page"
    );
    assert!(
        css.contains("user-select: none"),
        "the mic's text is never selected"
    );
}

/// 13. The lines stand above the form: the unsent
/// recordings, the chosen file, the recording's status and the error line are
/// between the list and the form, so none of them pushes the form — and the mic
/// button — away from the pointer.
#[tokio::test]
async fn the_chat_lines_stand_above_the_form() {
    let body = page_body(&chat_app().await).await;
    let list = body
        .find("id=\"messages\"")
        .expect("the message list is in the page");
    let form = body
        .find("id=\"chat-form\"")
        .expect("the send form is in the page");
    for line in [
        "id=\"unsent\"",
        "id=\"chosen\"",
        "id=\"rec-status\"",
        "id=\"form-error\"",
    ] {
        let at = body
            .find(line)
            .unwrap_or_else(|| panic!("{line} is missing from the page"));
        assert!(list < at, "{line} stands before the list");
        assert!(at < form, "{line} stands after the form");
    }
}

/// 16. The poll and the rows: the first poll waits nothing,
///     every request has a timeout, the online event retries at once, the poll cursor
///     is the answer's only, rows are placed by id and dated from their neighbours.
#[test]
fn chat_js_polls_and_orders_the_rows() {
    assert!(
        CHAT_JS.contains("loaded ? 20 : 0"),
        "the first poll waits nothing"
    );
    assert!(
        CHAT_JS.contains("AbortSignal.timeout(REQUEST_TIMEOUT_MS)"),
        "every request has a timeout"
    );
    assert!(
        CHAT_JS.contains("window.addEventListener(\"online\", online)"),
        "the online event retries at once"
    );
    assert!(
        !CHAT_JS.contains("if (row.seq > seq)"),
        "showRow does not move the poll cursor"
    );
    assert!(CHAT_JS.contains("data-seq"), "each row keeps its seq");
    assert!(
        CHAT_JS.contains("row.seq <= Number(known.getAttribute(\"data-seq\"))"),
        "a row that is not newer is ignored"
    );
    assert!(
        CHAT_JS.contains("row.id < oldestRow"),
        "rows older than the first answer's oldest are ignored"
    );
    assert!(
        !CHAT_JS.contains("messages.querySelector(\".chat-row\")"),
        "the guard no longer looks at the first shown row"
    );
    assert!(CHAT_JS.contains("insertRow"), "rows are placed by id");
    assert!(
        CHAT_JS.contains("syncDays"),
        "date lines come from the neighbours"
    );
}

/// 19. Focus: a pressed card button and Send carry
///     `aria-disabled` instead of `disabled`, so the focus stays; a 202 whose row
///     does not change within 10 s makes the buttons work again; a send by the
///     button ends in the text box and a failed press says its own words.
#[test]
fn chat_send_keeps_the_focus_where_it_was() {
    assert!(
        CHAT_SEND_JS.contains("sendButton.setAttribute(\"aria-disabled\", \"true\")"),
        "Send carries aria-disabled"
    );
    assert!(
        !CHAT_SEND_JS.contains("sendButton.disabled"),
        "Send keeps its focus"
    );
    assert!(
        CHAT_SEND_JS.contains("each.setAttribute(\"aria-disabled\", \"true\")"),
        "the card buttons carry aria-disabled"
    );
    assert!(
        !CHAT_SEND_JS.contains("each.disabled = true"),
        "the card buttons keep their focus"
    );
    assert!(
        CHAT_SEND_JS.contains("rowItem.isConnected"),
        "the ten-second check looks at the row"
    );
    assert!(
        CHAT_SEND_JS.contains("textInput.focus()"),
        "a send by the button ends in the text box"
    );
    assert!(
        CHAT_SEND_JS.contains("That did not reach Letopis. Try again."),
        "a failed press says its own words"
    );
}

/// 20. Screen readers: the state and error lines carry
///     their roles and the recording's running seconds stand in an aria-hidden
///     span. The scripts' half moved to the browser tests: the polite list
///     (structure.spec.ts 'every page stands to the structure') and the
///     announced start and end (chat-mic.spec.ts 'the status line announces
///     the start and the end, never the seconds').
#[tokio::test]
async fn chat_announces_only_what_matters() {
    let body = page_body(&chat_app().await).await;
    assert!(
        body.contains("id=\"state\" class=\"chat-state\" role=\"status\""),
        "{body}"
    );
    assert!(
        body.contains("id=\"form-error\" class=\"chat-error\" role=\"alert\" hidden"),
        "{body}"
    );
    assert!(
        body.contains("id=\"rec-seconds\" aria-hidden=\"true\""),
        "{body}"
    );
}

/// 21. The phone layout: at 600 px and below the text box
///     takes its own whole-width row and the buttons share the row below at 44px;
///     the heading is visually hidden there and below 600 px of height; below 500 px
///     of height the chat fills the screen and the focus scrolls it into view.
#[test]
fn chat_css_fits_the_phone() {
    let css = letopis_web::assets::APP_CSS;
    assert!(
        css.contains("@media (max-width: 600px)"),
        "the phone breakpoint"
    );
    assert!(
        css.contains("@media (max-height: 500px)"),
        "the short screen"
    );
    assert!(
        css.contains("flex: 1 1 100%"),
        "the text box takes its own row"
    );
    assert!(
        css.contains("clip-path: inset(50%)"),
        "the heading is visually hidden, still there for screen readers"
    );
    assert!(
        CHAT_KEYBOARD_JS.contains("scrollIntoView({ block: \"start\" })"),
        "the focus scrolls the chat into view"
    );
}

/// 23. Date lines, the walk's removal paths: the line
///     where the day is the same (`line.remove()`) and the second line standing
///     directly before another (`stacked.remove()`). A duplicate line only
///     arises from a DOM state the page cannot be driven into and the seed
///     cannot hold, so these two stay string tests; the creation and the repair
///     stand in the browser (chat.spec.ts 'the day lines stand once per day
///     change, out of the announcement').
#[test]
fn chat_js_dates_only_what_changed() {
    let sync = CHAT_DAYS_JS.find("function syncDays").expect("syncDays");
    let after = &CHAT_DAYS_JS[sync..sync + 1400];
    assert!(
        after.contains("line.remove()"),
        "the line where the day is the same is removed"
    );
    assert!(
        after.contains("stacked.remove()"),
        "a second line directly before another line is removed too"
    );
}

/// corrected by The rows read the user's zone
/// when it has an IANA name — the page carries `data-tz` and both formatters
/// take it as `timeZone` — 24-hour `HH:MM` with `hourCycle: "h23"`, and the
/// days are compared as calendar days in that zone, never the locale's default.
/// The lines and the runs the zone draws moved to the browser tests:
/// chat.spec.ts 'the day lines stand once per day change' and 'two owner
/// messages within five minutes stand as one run'. The heading is visually
/// hidden at every size by the shared class.
#[tokio::test]
async fn chat_rows_read_the_browser_clock_and_their_days() {
    let body = page_body(&chat_app().await).await;
    assert!(
        body.contains("<h1 class=\"visually-hidden\">Chat</h1>"),
        "the heading is visually hidden at every size: {body}"
    );
    assert!(
        body.contains("data-tz=\"Europe/Sofia\""),
        "the page carries the zone when it has a name: {body}"
    );
    assert!(
        CHAT_DAYS_JS.contains("timeZone: ZONE"),
        "both formatters take the page's zone"
    );
    assert!(
        CHAT_DAYS_JS.contains("formatToParts"),
        "the days are compared from the zone's own parts"
    );
    assert!(
        CHAT_DAYS_JS.contains("Date.UTC"),
        "yesterday is calendar arithmetic, never a minus of 24 hours"
    );
    // the split must not weaken the two "never the
    // locale's default" asserts — they run over EVERY served chat script.
    for script in [
        CHAT_JS,
        CHAT_MIC_JS,
        CHAT_SEND_JS,
        CHAT_KEYBOARD_JS,
        CHAT_ICONS_JS,
        CHAT_DAYS_JS,
        CHAT_OLDER_JS,
    ] {
        assert!(
            !script.contains("toLocaleTimeString([]"),
            "the time is not the locale's default clock"
        );
        assert!(
            !script.contains("toLocaleDateString([]"),
            "the day is not the locale's default date"
        );
    }
    assert!(
        CHAT_DAYS_JS.contains("hourCycle: \"h23\""),
        "the time is 24-hour HH:MM"
    );
}

/// A clock over a fixed-offset zone: `iana_name()` is `None`, so the page
/// carries no zone name. Its time is the fake clock's
/// start, so the session's codes still match.
struct FixedZoneClock;

impl Clock for FixedZoneClock {
    fn now(&self) -> Timestamp {
        fixtures::ts("2026-12-08T10:00:00Z")
    }
    fn time_zone(&self) -> TimeZone {
        TimeZone::fixed(Offset::constant(2))
    }
}

/// the zone attribute with and without a name —
/// the fake clock's Europe/Sofia carries `data-tz="Europe/Sofia"`; a clock over
/// a fixed-offset zone has no IANA name, so the page carries no `data-tz`
/// attribute at all and the script's caught fallback gives the browser's zone.
#[tokio::test]
async fn the_page_carries_the_zone_only_when_it_has_a_name() {
    let base = app().await;
    let clock = Arc::new(FixedZoneClock);
    let state = WebState::new(
        deps(base.store.clone(), clock.clone()),
        base.service.clone(),
        base.admin.clone(),
    )
    .with_chat(Arc::new(AppInbound::new(
        base.store.clone(),
        Arc::new(Noop),
        clock,
    )));
    let named = with_router(&base, state);
    let (token, _csrf) = login(&base).await;
    let unnamed = body_text(send(&named.router, page_request(&token)).await).await;
    assert!(
        !unnamed.contains("data-tz"),
        "no IANA name: no attribute at all: {unnamed}"
    );
    let running = page_body(&chat_app().await).await;
    assert!(
        running.contains("data-tz=\"Europe/Sofia\""),
        "the named zone stands: {running}"
    );
}

/// the year is added when the row is from another year
/// than now, so two days with one name never share a line; the year line is the
/// day line plus the year, never a comma between them ("Mon 7 Dec 2025"). The
/// en-GB words moved to the browser test (chat.spec.ts 'the day lines stand
/// once per day change'); the seed holds no row from another year, so the year
/// stays a string test.
#[test]
fn chat_day_lines_read_english_and_add_the_year() {
    assert!(
        CHAT_DAYS_JS.contains("DAY.format(date) + \" \" + YEAR.format(date)"),
        "another year adds the year to the day line, no comma"
    );
}

/// a run stands only when the times are at most five
/// minutes apart in either direction — the browser test (chat.spec.ts 'two
/// owner messages within five minutes stand as one run, and one after does not')
/// walks the gap; the comparison itself stays a string test. A run never goes
/// over a day line: the walk sees the day lines and ends any run there — no
/// seeded rows stand on both sides of one within five minutes, so that stays a
/// string test too.
#[test]
fn runs_never_go_over_a_day_line() {
    assert!(
        CHAT_DAYS_JS.contains("Math.abs(secs - at)"),
        "five minutes apart in either direction"
    );
    assert!(
        CHAT_DAYS_JS.contains("if (child.classList.contains(\"chat-day\"))"),
        "the walk sees the day lines and ends any run there"
    );
}

/// 27. The scroll listener: only the user's scrolling up
///     may unpin — `top < lastScrollTop`. The browser tests walk the listener
///     whole (chat.spec.ts 'scrolling back to the bottom re-pins and the
///     resize holds it'); the comparison itself stays a string test.
#[test]
fn chat_js_only_the_owner_unpins() {
    let scroll = CHAT_JS
        .find("messages.addEventListener(\"scroll\"")
        .expect("the scroll listener");
    let inside = &CHAT_JS[scroll..scroll + 400];
    assert!(
        inside.contains("top < lastScrollTop"),
        "scrolling up unpins"
    );
}

/// every button on the page carries a name — an `aria-label`
/// or words of its own. The attach button is an icon button (its word stands
/// from 40rem up), so its `aria-label` names it at every width; the mic keeps
/// its word; nothing icon-only stands unnamed.
#[tokio::test]
async fn every_icon_button_has_a_name() {
    let body = page_body(&chat_app().await).await;
    assert!(
        body.contains("aria-label=\"Attach\""),
        "the icon button is named: {body}"
    );
    assert!(body.contains("Hold to talk"), "the mic keeps its word");
    let mut rest = body.as_str();
    let mut buttons = 0;
    while let Some(at) = rest.find("<button") {
        rest = &rest[at + "<button".len()..];
        let Some(close) = rest.find('>') else {
            panic!("an unterminated button tag");
        };
        let tag = &rest[..close];
        let inner = &rest[close + 1..];
        let Some(end) = inner.find("</button>") else {
            panic!("an unterminated button");
        };
        buttons += 1;
        if tag.contains("aria-label=") {
            continue;
        }
        // The words outside any tag: the button's own text.
        let mut words = String::new();
        for (index, chunk) in inner[..end].split('<').enumerate() {
            if index == 0 {
                words.push_str(chunk);
            } else if let Some((_, after)) = chunk.split_once('>') {
                words.push_str(after);
            }
        }
        assert!(
            !words.trim().is_empty(),
            "an icon button without a name: {tag}"
        );
    }
    assert!(buttons >= 5, "the page's buttons: {buttons}");
}

/// 24. The recording nobody holds: leaving the window
///     stops a pending start unless Enter toggled it, a hidden page ends every
///     recording, only the primary button starts, a second press starts fresh,
///     the moment words go after five seconds, and a 201 with an unreadable
///     body counts as sent.
#[test]
fn chat_mic_lets_go_of_what_nobody_holds() {
    assert!(
        CHAT_MIC_JS.contains("if (starting && (all || starter !== \"enter\"))"),
        "a pending start is stopped when the page is left"
    );
    assert!(
        CHAT_MIC_JS.contains("leavePage(true)"),
        "a hidden page ends every recording"
    );
    assert!(
        CHAT_MIC_JS.contains("event.button !== 0"),
        "only the primary button starts"
    );
    assert!(
        CHAT_MIC_JS.contains("token !== startToken"),
        "a second press starts fresh"
    );
    assert!(
        CHAT_MIC_JS.contains("}, 5000)"),
        "the moment words go after five seconds"
    );
    assert!(
        CHAT_MIC_JS.contains("if (body && body.message)"),
        "an unreadable 201 body throws nothing"
    );
}

/// 25. Upload timeouts: uploads get five minutes — 12 MiB
///     in 35 s needs 3 Mbit/s — while text and press keep thirty-five seconds.
#[test]
fn chat_js_uploads_get_five_minutes() {
    assert!(
        CHAT_JS.contains("5 * 60 * 1000"),
        "the upload timeout is five minutes"
    );
    assert!(
        CHAT_SEND_JS.contains("AbortSignal.timeout(uploadTimeoutMs)"),
        "the file upload carries it"
    );
    assert!(
        CHAT_MIC_JS.contains("AbortSignal.timeout(uploadTimeoutMs)"),
        "the recording upload carries it"
    );
    assert!(
        CHAT_SEND_JS.contains("AbortSignal.timeout(timeoutMs)"),
        "text and press keep thirty-five seconds"
    );
}

/// 26. The phone's keyboard: the window's and the visual viewport's resize scroll the chat into
///     view again while the box has the focus on a short screen; the viewport's
///     scroll has its own handler that returns while the page is zoomed; the
///     baseline is read once when the script starts; the unsent block's cap is
///     three tenths of the section's `--chat-height` — 100dvh while the
///     keyboard is closed, a third of the screen — and it
///     scrolls; its hidden state is the sheet's one `[hidden]` rule, since `display: flex` would beat `hidden`.
#[test]
fn chat_css_and_js_survive_the_keyboard() {
    let css = letopis_web::assets::APP_CSS;
    assert!(
        css.contains("[hidden] {\n  display: none !important;\n}"),
        "the sheet's hidden rule hides the capped block"
    );
    assert!(
        css.contains("max-height: calc(var(--chat-height, 100dvh) * 0.3)"),
        "the cap is three tenths of the section's height, the keyboard closed or open"
    );
    assert!(css.contains("overflow-y: auto"), "the capped block scrolls");
    assert!(
        CHAT_KEYBOARD_JS
            .contains("window.visualViewport.addEventListener(\"resize\", keyboardOpen)"),
        "the visual viewport's resize re-scrolls the chat into view"
    );
    assert!(
        CHAT_KEYBOARD_JS.contains("window.innerHeight < 500"),
        "the scroll into view stays on a short screen"
    );
    assert!(
        CHAT_KEYBOARD_JS.contains("scroll\", viewportMoved"),
        "the viewport's scroll has its own handler"
    );
    assert!(
        CHAT_KEYBOARD_JS.contains("scale ?? 1) >= 1.05"),
        "the scroll handler returns while the page is zoomed"
    );
    assert!(
        CHAT_KEYBOARD_JS.contains("let baseHeight = window.innerHeight"),
        "the baseline is read once when the script starts"
    );
    assert!(
        CHAT_KEYBOARD_JS.contains("document.activeElement === textInput"),
        "only while the box has the focus"
    );
}

/// 28. The phone's keyboard: the visual
///     viewport's height and top drive the fixed `keyboard` class; a coarse
///     pointer whose visual height falls below three quarters of the landscape
///     baseline — the largest `window.innerHeight` at the current width,
///     renewed when the width changes — and is not pinch-zoomed counts as
///     covered; the viewport's resize and scroll drive it, and no listener on
///     the box losing focus — a tap on Send takes the focus first and would
///     lose the tap.
#[test]
fn chat_js_and_css_know_the_real_keyboard() {
    assert!(
        CHAT_KEYBOARD_JS.contains("viewport ? viewport.height : window.innerHeight"),
        "the visual viewport's height is used"
    );
    assert!(
        CHAT_KEYBOARD_JS.contains("matchMedia(\"(pointer: coarse)\")"),
        "a coarse pointer's keyboard counts as covering"
    );
    assert!(
        CHAT_KEYBOARD_JS.contains("baseHeight * 0.75"),
        "covered is below three quarters of the landscape baseline, not a fixed number"
    );
    assert!(
        CHAT_KEYBOARD_JS.contains("width !== baseWidth"),
        "the baseline renews when the width changes"
    );
    assert!(
        CHAT_KEYBOARD_JS.contains("(viewport?.scale ?? 1) < 1.05"),
        "a pinch-zoom does not count"
    );
    assert!(
        CHAT_KEYBOARD_JS.contains("root.style.setProperty(\"--chat-top\""),
        "the section's top is the viewport's offset"
    );
    assert!(
        CHAT_KEYBOARD_JS
            .contains("window.visualViewport.addEventListener(\"scroll\", viewportMoved)"),
        "the viewport's scroll drives it too, through its own handler"
    );
    assert!(
        !CHAT_KEYBOARD_JS.contains("blur"),
        "no listener on the box losing focus: a tap would be lost"
    );
    let css = letopis_web::assets::APP_CSS;
    assert!(
        css.contains("position: fixed"),
        "the section leaves the document flow"
    );
    assert!(
        css.contains("top: var(--chat-top, 0px)"),
        "the section takes the viewport's top"
    );
    assert!(
        css.contains("height: var(--chat-height);"),
        "the section takes the viewport's height"
    );
}

/// One function's source of a chat script: from its declaration line to the
/// next `function` or `async function` line at the declaration's own indent
/// or less — the indent comes from the script (the white space before the
/// match on its line), never from the declaration string, and the slice is
/// never a fixed byte window (every behaviour is asserted in its own function).
fn function_source(script: &str, declaration: &str) -> String {
    let start = script
        .find(declaration)
        .unwrap_or_else(|| panic!("{declaration} is missing from the script"));
    let line_start = script[..start].rfind('\n').map_or(0, |newline| newline + 1);
    let indent = script[line_start..start].len();
    let mut taken = Vec::new();
    for (index, line) in script[line_start..].lines().enumerate() {
        if index > 0 {
            let trimmed = line.trim_start();
            let line_indent = line.len() - trimmed.len();
            if line_indent <= indent
                && (trimmed.starts_with("function ") || trimmed.starts_with("async function "))
            {
                break;
            }
        }
        taken.push(line);
    }
    taken.join("\n")
}

/// the helper's own test — a made-up script of two
/// functions: the slice of the first holds its own lines and stops at the
/// second, and the indent comes from the script, never from the declaration.
#[test]
fn function_source_cuts_to_the_next_function() {
    let script =
        "  function first() {\n    inner();\n  }\n  function second() {\n    other();\n  }\n";
    let slice = function_source(script, "function first() {");
    assert_eq!(slice, "  function first() {\n    inner();\n  }");
    assert!(
        !slice.contains("second"),
        "the slice stops at the next function"
    );
    // A nested function at a deeper indent does not cut the slice.
    let nested = "function outer() {\n  function inner() {}\n}\n";
    assert_eq!(
        function_source(nested, "function outer() {"),
        "function outer() {\n  function inner() {}\n}"
    );
}

/// the "Show older messages" button stands above the list,
/// hidden, and the answer's `more` is the only thing that raises it; a click
/// loads the page below the oldest row held — the same placeRow, the same day
/// and run walks — keeps the place on the screen by the height of the rows
/// added above, puts the rows in quiet (`aria-live="off"`), and on the last
/// page hands the focus from the button to the list. String tests, as the
/// page needs no more: the look is checked in a browser.
#[test]
fn chat_offers_older_messages_without_moving_the_page() {
    assert!(
        CHAT_JS.contains("getElementById(\"older\")"),
        "the button is read from the page"
    );
    // The answer's `more` drives the button in both places, each asserted in
    // its own function: the first poll raises it, the last page hides it.
    let render = function_source(CHAT_JS, "function renderAnswer(answer) {");
    assert!(
        render.contains("olderButton.hidden = answer.more !== true;"),
        "the first poll's `more` raises the button"
    );
    let load = function_source(CHAT_OLDER_JS, "async function loadOlder() {");
    assert!(
        load.contains("if (answer.more !== true)"),
        "the last page is the answer's `more`"
    );
    assert!(
        load.contains("if (loading || getOldestRow() === null)"),
        "one page loads at a time: no second request"
    );
    assert!(
        load.contains("?before=${getOldestRow()}"),
        "the oldest row held is the cursor"
    );
    assert!(
        load.contains("lowerOldestRow(row.id)"),
        "the oldest row reaches down as the pages come in"
    );
    assert!(
        load.contains("placeRow(row, false, true)"),
        "older rows go in through the same placeRow, quiet"
    );
    assert!(
        load.contains("syncDays();"),
        "the day walk runs over the older rows"
    );
    assert!(
        load.contains("syncSenders();"),
        "the run walk runs over the older rows"
    );
    assert!(
        load.contains("top + messages.scrollHeight - height"),
        "the place on the screen is kept by the rows added above"
    );
    assert!(
        load.contains("errorLine.textContent === FAILED"),
        "a failed line goes when a new try starts"
    );
    assert!(
        load.contains("showLine(\"Your session has expired.\", true)"),
        "an expired session shows the page's own words with Reload"
    );
    assert!(
        load.contains("loading = true;"),
        "the guard is armed while the page loads"
    );
    assert!(
        load.contains("hideLine();"),
        "the failed line is hidden when the try starts"
    );
    assert!(
        load.contains("olderButton.setAttribute(\"aria-busy\", \"true\")"),
        "the button is busy while it loads"
    );
    assert_eq!(
        load.matches("olderButton.removeAttribute(\"aria-busy\")")
            .count(),
        2,
        "both ends take the busy off: the failure and the answer"
    );
    let hidden = load.find("olderButton.hidden = true").expect("the hide");
    let restore = load.find("messages.scrollTop = next").expect("the restore");
    assert!(
        hidden < restore,
        "the last page hides the button before the scroll is restored"
    );
    assert!(
        load.contains("getBoundingClientRect"),
        "the button's place in the column is counted"
    );
    assert!(
        load.contains("messages.focus()"),
        "the focus goes to the list, not to the page"
    );
    assert!(
        load.contains("if (focused)"),
        "the focus moves only when the button had it"
    );
    assert!(!load.contains("seq ="), "the poll's cursor never moves");
    // The quiet row, in buildRow's own function.
    let build = function_source(CHAT_JS, "function buildRow(row, quiet) {");
    assert!(
        build.contains("if (quiet)"),
        "the quiet row is out of the announcement"
    );
    // The oldest row's guard, in its own function.
    let lower = function_source(CHAT_JS, "function lowerOldestRow(id) {");
    assert!(
        lower.contains("Math.min(oldestRow, id)"),
        "the guard compares with the oldest row loaded so far"
    );
}

/// the page carries the button above the list, hidden like the
/// "New messages" button, with the component's classes and its own words, and
/// the sheet keeps only its place in the column — the component styles it.
#[tokio::test]
async fn the_page_carries_the_older_button_above_the_list() {
    let body = page_body(&chat_app().await).await;
    let button = body
        .find("<button id=\"older\" type=\"button\" class=\"chat-older btn btn-secondary\" hidden>")
        .unwrap_or_else(|| panic!("the older button: {body}"));
    assert!(body.contains("Show older messages"), "{body}");
    let list = body.find("id=\"messages\"").expect("the message list");
    assert!(button < list, "the button stands above the list");
    assert!(
        body.contains("id=\"messages\" role=\"log\" aria-live=\"polite\" aria-label=\"Messages\" tabindex=\"-1\""),
        "the list can take the focus the hidden button leaves: {body}"
    );
    assert!(
        letopis_web::assets::APP_CSS
            .contains(".chat-new,\n.chat-older {\n  align-self: center;\n}"),
        "the button keeps only its place in the column: {}",
        letopis_web::assets::APP_CSS
    );
}

/// the day-lines and older-messages
/// assets end with a newline, as the sheet's parts do — `assets.rs` asserts it
/// for them.
#[test]
fn chat_assets_end_with_a_newline() {
    assert!(
        CHAT_DAYS_JS.ends_with('\n'),
        "chat-days.js ends with a newline"
    );
    assert!(
        CHAT_OLDER_JS.ends_with('\n'),
        "chat-older.js ends with a newline"
    );
}

/// 14. The recording's start and stop: only the press that
///     started it ends it, Space needs no modifier, Escape cancels, a held recording
///     ends when the window is left, the cap stops it by itself, the recorder's
///     bitrate keeps 600 s under the file cap, and a short tap says what to do.
#[test]
fn chat_mic_starts_and_stops_by_the_same_press() {
    assert!(CHAT_MIC_JS.contains("startRecording(\"pointer\")"));
    assert!(CHAT_MIC_JS.contains("startRecording(\"space\")"));
    assert!(CHAT_MIC_JS.contains("startRecording(\"enter\")"));
    assert!(
        CHAT_MIC_JS.contains("starter === by"),
        "only the same press stops it"
    );
    assert!(
        CHAT_MIC_JS.contains("event.ctrlKey || event.altKey || event.metaKey"),
        "Space needs no modifier"
    );
    assert!(
        CHAT_MIC_JS.contains("endRecording(false)"),
        "Escape cancels"
    );
    assert!(CHAT_MIC_JS.contains("Recording cancelled."));
    assert!(
        CHAT_MIC_JS.contains("window.addEventListener(\"blur\", () => leavePage(false))"),
        "a held recording ends when the window is left"
    );
    assert!(
        CHAT_MIC_JS.contains("document.hidden"),
        "and when the page is hidden"
    );
    assert!(
        CHAT_MIC_JS.contains("maxSecs * 1000"),
        "the cap stops it by itself"
    );
    assert!(
        CHAT_MIC_JS.contains("audioBitsPerSecond: 64000"),
        "600 s fit under the cap"
    );
    assert!(
        CHAT_MIC_JS.contains("blob.size > maxFileBytes"),
        "a big blob is refused before the request"
    );
    assert!(CHAT_MIC_JS.contains("Hold the button while you talk."));
    assert!(
        CHAT_MIC_JS.contains("Math.min((Date.now() - startedAt) / 1000, maxSecs)"),
        "the length never passes the cap"
    );
}
