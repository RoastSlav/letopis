//! The settings history page tests: the page over the canned
//! [`FakeAdmin`] — newest first with time, by, section, summary and diff lines,
//! the undo row, the empty note, the escaping, the secret text, the History
//! links and the route's precedence over the `{section}` capture.

// Test code fails loudly on broken preconditions (same reason as the api tests' allow).
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "test code fails loudly on broken preconditions; R6's ban is for library code"
)]

mod support;

use axum::http::{Method, StatusCode};
use letopis_core::admin::{
    BootstrapKind, ChangeKind, DiffLine, SectionSource, SectionView, SettingsChangeDiff,
    SettingsChangeView,
};
use letopis_testkit::fixtures;
use support::{App, app, body_text, cookie_form, login, send};

/// One canned change.
fn change(
    id: &str,
    short: &str,
    at: &str,
    by: &str,
    section: &str,
    kind: ChangeKind,
) -> SettingsChangeView {
    SettingsChangeView {
        id: id.to_string(),
        short_id: short.to_string(),
        at: fixtures::ts(at),
        by: by.to_string(),
        section: section.to_string(),
        kind,
    }
}

/// One canned diff.
fn diff(id: &str, lines: Vec<DiffLine>) -> SettingsChangeDiff {
    SettingsChangeDiff {
        id: id.to_string(),
        lines,
    }
}

/// The added/removed/changed line helpers, so the tests read like the page.
fn added(path: &str, value: &str) -> DiffLine {
    DiffLine::Added {
        path: path.to_string(),
        value: value.to_string(),
    }
}

fn removed(path: &str, value: &str) -> DiffLine {
    DiffLine::Removed {
        path: path.to_string(),
        value: value.to_string(),
    }
}

/// The changed line helper, so the tests read like the page.
fn changed(path: &str, from: &str, to: &str) -> DiffLine {
    DiffLine::Changed {
        path: path.to_string(),
        from: from.to_string(),
        to: to.to_string(),
    }
}

/// The three canned changes: a set (oldest), an unset, and the undo of the
/// first (newest), each with its diff lines.
fn canned_history() -> (Vec<SettingsChangeView>, Vec<SettingsChangeDiff>) {
    (
        vec![
            change(
                "aaaaaaaaaaaaaaaaaaaaaaaaaaaa0003",
                "00000003",
                "2026-12-19T10:02:00Z",
                "web",
                "general",
                ChangeKind::UndoOf {
                    short_id: "00000001".into(),
                },
            ),
            change(
                "aaaaaaaaaaaaaaaaaaaaaaaaaaaa0002",
                "00000002",
                "2026-12-19T10:01:00Z",
                "discord",
                "schedule",
                ChangeKind::Unset,
            ),
            change(
                "aaaaaaaaaaaaaaaaaaaaaaaaaaaa0001",
                "00000001",
                "2026-12-19T10:00:00Z",
                "web",
                "general",
                ChangeKind::Set,
            ),
        ],
        vec![
            diff(
                "aaaaaaaaaaaaaaaaaaaaaaaaaaaa0003",
                vec![removed("general.time_zone", "\"Europe/Sofia\"")],
            ),
            diff(
                "aaaaaaaaaaaaaaaaaaaaaaaaaaaa0002",
                vec![removed("schedule.morning", "\"08:30\"")],
            ),
            diff(
                "aaaaaaaaaaaaaaaaaaaaaaaaaaaa0001",
                vec![added("general.time_zone", "\"Europe/Sofia\"")],
            ),
        ],
    )
}

/// The app with the canned history and diffs, logged in; the token.
async fn history_app() -> (App, String) {
    let app = app().await;
    let (history, diffs) = canned_history();
    app.admin.set_history(Ok(history));
    app.admin.set_diffs(Ok(diffs));
    let (token, _csrf) = login(&app).await;
    (app, token)
}

/// 1. The page lists the newest first: time (the user's zone, the shared
///    local format), by, the section link, the summary and the diff lines, one
///    row per change.
#[tokio::test]
async fn history_lists_newest_first_with_time_by_section_summary_and_diff() {
    let (app, token) = history_app().await;
    let text = body_text(
        send(
            &app.router,
            cookie_form(&token, Method::GET, "/settings/history", ""),
        )
        .await,
    )
    .await;
    assert!(text.contains("<h1>Settings history</h1>"), "{text}");
    // Newest first: the undo row's time comes before the unset's and the set's.
    // The fake clock runs in Sofia (December is UTC+2), so 10:02Z is 12:02;
    // the date reads in full in the one time element.
    let undo_at = text
        .find("<time datetime=\"2026-12-19T12:02\">2026-12-19 12:02</time>")
        .expect("the undo time");
    let unset_at = text
        .find("<time datetime=\"2026-12-19T12:01\">2026-12-19 12:01</time>")
        .expect("the unset time");
    let set_at = text
        .find("<time datetime=\"2026-12-19T12:00\">2026-12-19 12:00</time>")
        .expect("the set time");
    assert!(undo_at < unset_at && unset_at < set_at, "{text}");
    assert!(text.contains(">you, on the web</td>"), "{text}");
    assert!(text.contains(">you, on Discord</td>"), "{text}");
    assert!(
        text.contains("href=\"/settings/general\">General</a>"),
        "{text}"
    );
    assert!(
        text.contains("href=\"/settings/schedule\">Schedule</a>"),
        "{text}"
    );
    // The diff lines, in words and escaped by maud (the quotes of the TOML
    // text included).
    assert!(
        text.contains("Added general.time_zone: &quot;Europe/Sofia&quot;"),
        "{text}"
    );
    assert!(
        text.contains("Removed schedule.morning: &quot;08:30&quot;"),
        "{text}"
    );
    // Every row carries its Undo button with the full change id.
    assert_eq!(
        text.matches("action=\"/settings/undo\"").count(),
        3,
        "{text}"
    );
    assert!(
        text.contains("name=\"change\" value=\"aaaaaaaaaaaaaaaaaaaaaaaaaaaa0003\""),
        "{text}"
    );
}

/// The row is about the section: the Section cell is
/// the list's Title — the phone's heading — and "What" the Status beside it,
/// not the other way round.
#[tokio::test]
async fn the_section_cell_is_the_title_and_what_the_status() {
    let (app, token) = history_app().await;
    let text = body_text(
        send(
            &app.router,
            cookie_form(&token, Method::GET, "/settings/history", ""),
        )
        .await,
    )
    .await;
    assert!(
        text.contains("<td role=\"cell\" data-label=\"Section\" class=\"list-title\"><a href=\"/settings/general\">General</a></td>"),
        "{text}"
    );
    assert!(
        text.contains("<td role=\"cell\" data-label=\"What\" class=\"list-status\">Saved</td>"),
        "{text}"
    );
}

/// the history names old and new in words — "Added k: v",
/// "Removed k: v", "Changed k: a → b", one line per change — and a change with
/// no diff lines still has its row and its Undo. The masked literals are the
/// hub's (test 5 keeps the page's own secret rule).
#[tokio::test]
async fn the_history_names_old_and_new() {
    let app = app().await;
    app.admin.set_history(Ok(vec![
        change(
            "dddddddddddddddddddddddddddd0001",
            "00000001",
            "2026-12-19T10:00:00Z",
            "web",
            "general",
            ChangeKind::Set,
        ),
        change(
            "dddddddddddddddddddddddddddd0002",
            "00000002",
            "2026-12-19T10:01:00Z",
            "web",
            "general",
            ChangeKind::Set,
        ),
        change(
            "dddddddddddddddddddddddddddd0003",
            "00000003",
            "2026-12-19T10:02:00Z",
            "web",
            "schedule",
            ChangeKind::Unset,
        ),
        change(
            "dddddddddddddddddddddddddddd0004",
            "00000004",
            "2026-12-19T10:03:00Z",
            "web",
            "schedule",
            ChangeKind::Unset,
        ),
    ]));
    app.admin.set_diffs(Ok(vec![
        diff(
            "dddddddddddddddddddddddddddd0001",
            vec![added("general.time_zone", "\"UTC\"")],
        ),
        diff(
            "dddddddddddddddddddddddddddd0002",
            vec![changed("general.time_zone", "\"UTC\"", "\"Europe/Sofia\"")],
        ),
        diff(
            "dddddddddddddddddddddddddddd0003",
            vec![removed("schedule.morning", "\"08:30\"")],
        ),
        // 0004: no diff lines — its row and its Undo stand anyway.
    ]));
    let (token, _csrf) = login(&app).await;
    let text = body_text(
        send(
            &app.router,
            cookie_form(&token, Method::GET, "/settings/history", ""),
        )
        .await,
    )
    .await;
    assert!(
        text.contains("Added general.time_zone: &quot;UTC&quot;"),
        "{text}"
    );
    // The diff's cell carries the "Change" label.
    assert!(
        text.contains("<td role=\"cell\" data-label=\"Change\" class=\"list-text\"><pre class=\"change-diff\">Added general.time_zone"),
        "{text}"
    );
    assert!(
        text.contains("Changed general.time_zone: &quot;UTC&quot; → &quot;Europe/Sofia&quot;"),
        "{text}"
    );
    assert!(
        text.contains("Removed schedule.morning: &quot;08:30&quot;"),
        "{text}"
    );
    // The old signs are gone.
    assert!(!text.contains("+ general"), "{text}");
    assert!(!text.contains("- schedule"), "{text}");
    assert!(!text.contains("~ general"), "{text}");
    // Every row carries its Undo, the one with no lines too.
    assert_eq!(
        text.matches("action=\"/settings/undo\"").count(),
        4,
        "{text}"
    );
    assert!(
        text.contains("name=\"change\" value=\"dddddddddddddddddddddddddddd0004\""),
        "{text}"
    );
}

/// 2. The undo row says `undo of <short_id>`.
#[tokio::test]
async fn an_undo_row_says_undo_of_the_short_id() {
    let (app, token) = history_app().await;
    let text = body_text(
        send(
            &app.router,
            cookie_form(&token, Method::GET, "/settings/history", ""),
        )
        .await,
    )
    .await;
    assert!(text.contains("undo of 00000001"), "{text}");
    assert!(text.contains(">Saved</td>"), "{text}");
    assert!(text.contains(">Removed</td>"), "{text}");
}

/// 3. An empty history says so: no table, no undo buttons.
#[tokio::test]
async fn empty_history_says_so() {
    let app = app().await;
    let (token, _csrf) = login(&app).await;
    let text = body_text(
        send(
            &app.router,
            cookie_form(&token, Method::GET, "/settings/history", ""),
        )
        .await,
    )
    .await;
    assert!(text.contains("No settings changes yet."), "{text}");
    assert!(!text.contains("<table"), "{text}");
    assert!(!text.contains("action=\"/settings/undo\""), "{text}");
}

/// 4. Every value and section name is escaped: a `<script>` section and a
///    `"onmouseover=` value never appear raw; the section link is
///    percent-encoded.
#[tokio::test]
async fn every_value_and_section_name_is_escaped() {
    let app = app().await;
    app.admin.set_history(Ok(vec![change(
        "bbbbbbbbbbbbbbbbbbbbbbbbbbbb0001",
        "00000001",
        "2026-12-19T10:00:00Z",
        "web",
        "<script>",
        ChangeKind::Set,
    )]));
    app.admin.set_diffs(Ok(vec![diff(
        "bbbbbbbbbbbbbbbbbbbbbbbbbbbb0001",
        vec![added("<script>.onmouseover", "\"<script>=\"onmouseover=\"")],
    )]));
    let (token, _csrf) = login(&app).await;
    let text = body_text(
        send(
            &app.router,
            cookie_form(&token, Method::GET, "/settings/history", ""),
        )
        .await,
    )
    .await;
    assert!(!text.contains("<script>"), "{text}");
    assert!(text.contains("&lt;script&gt;"), "{text}");
    assert!(text.contains("&quot;onmouseover=&quot;"), "{text}");
    assert!(
        text.contains("href=\"/settings/%3Cscript%3E\">&lt;script&gt;</a>"),
        "{text}"
    );
}

/// 5. A `<literal hidden>` diff value renders as given (escaped); the page adds
///    no other secret text — a literal that never entered the diff is nowhere.
#[tokio::test]
async fn a_secret_reference_is_shown_but_the_page_adds_no_other_secret_text() {
    let app = app().await;
    app.admin.set_history(Ok(vec![change(
        "cccccccccccccccccccccccccccc0001",
        "00000001",
        "2026-12-19T10:00:00Z",
        "web",
        "tokens",
        ChangeKind::Set,
    )]));
    app.admin.set_diffs(Ok(vec![diff(
        "cccccccccccccccccccccccccccc0001",
        vec![added("tokens.token", "\"<literal hidden>\"")],
    )]));
    let (token, _csrf) = login(&app).await;
    let text = body_text(
        send(
            &app.router,
            cookie_form(&token, Method::GET, "/settings/history", ""),
        )
        .await,
    )
    .await;
    assert!(text.contains("&lt;literal hidden&gt;"), "{text}");
    assert!(!text.contains("hunter2"), "{text}");
    assert!(!text.contains("sk-live"), "{text}");
}

/// 6. The "History of changes" link stays on the index; the section
///    page carries the breadcrumb above its heading instead.
#[tokio::test]
async fn the_history_link_stays_on_the_index() {
    let app = app().await;
    app.admin.set_sections(Ok(vec![SectionView {
        name: "general".into(),
        source: SectionSource::Db,
        bootstrap: BootstrapKind::No,
        keys: Vec::new(),
    }]));
    let (token, _csrf) = login(&app).await;
    let index = body_text(
        send(
            &app.router,
            cookie_form(&token, Method::GET, "/settings", ""),
        )
        .await,
    )
    .await;
    assert!(index.contains("href=\"/settings/history\""), "{index}");
    let section = body_text(
        send(
            &app.router,
            cookie_form(&token, Method::GET, "/settings/general", ""),
        )
        .await,
    )
    .await;
    assert!(
        section.contains("<p class=\"where\"><a href=\"/settings\">Settings</a> / General</p>"),
        "{section}"
    );
    assert!(
        !section.contains("href=\"/settings/history\""),
        "the section page carries no History link: {section}"
    );
}

/// 7. `GET /settings/history` is the history page, not a section named
///    "history": the static segment beats the `{section}` capture.
#[tokio::test]
async fn history_is_not_taken_for_a_section_name() {
    let app = app().await;
    app.admin.set_sections(Ok(vec![SectionView {
        name: "history".into(),
        source: SectionSource::Db,
        bootstrap: BootstrapKind::No,
        keys: Vec::new(),
    }]));
    let (token, _csrf) = login(&app).await;
    let response = send(
        &app.router,
        cookie_form(&token, Method::GET, "/settings/history", ""),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    let text = body_text(response).await;
    assert!(text.contains("<h1>Settings history</h1>"), "{text}");
}
