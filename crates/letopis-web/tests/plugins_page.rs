//! The plugins page tests: the cards over the canned
//! [`FakeAdmin`] — the name, version and state tag, the Warn line per missing
//! secret, "Talks to:" / "No network", the "Runs:" lines with the last run in
//! the user's zone, the problem entry as a Broken card, the ordering (needs
//! the user first, then on, then off), the empty state, the escaping of every
//! manifest string, the fixed title and the nav entry.

// Test code fails loudly on broken preconditions (same reason as the api tests' allow).
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "test code fails loudly on broken preconditions; R6's ban is for library code"
)]

mod support;

use axum::http::Method;
use letopis_core::admin::{JobRun, PluginApprovalState, PluginJobView, PluginView};
use letopis_testkit::fixtures;
use support::{App, app, body_text, cookie_form, login, send};

/// One plugin block's worth of fields for the tests that do not care.
fn view(name: &str) -> PluginView {
    PluginView {
        name: name.to_string(),
        version: Some("0.1.0".to_string()),
        enabled: true,
        approval: PluginApprovalState::Approved,
        secrets: Vec::new(),
        network: Vec::new(),
        jobs: Vec::new(),
        problem: None,
    }
}

/// The canned plugins: an approved enabled one with a job that last ran ok and
/// secrets stored and missing, a not-approved disabled one, one whose files
/// changed (with a job that never ran), one unreadable and one `problem` entry.
fn canned() -> Vec<PluginView> {
    vec![
        PluginView {
            secrets: vec![
                ("echo_token".to_string(), true),
                ("other".to_string(), false),
            ],
            network: vec!["api.example.com".to_string()],
            jobs: vec![PluginJobView {
                name: "sync".to_string(),
                every_minutes: 15,
                last: Some(JobRun {
                    ok: true,
                    at: fixtures::ts("2026-12-19T12:05:00Z"),
                }),
            }],
            ..view("finance")
        },
        PluginView {
            enabled: false,
            approval: PluginApprovalState::NotApproved,
            ..view("unapproved")
        },
        PluginView {
            approval: PluginApprovalState::Changed,
            jobs: vec![PluginJobView {
                name: "tidy".to_string(),
                every_minutes: 30,
                last: None,
            }],
            ..view("changed")
        },
        PluginView {
            approval: PluginApprovalState::Unreadable("Permission denied".to_string()),
            ..view("unreadable")
        },
        PluginView {
            version: None,
            enabled: false,
            approval: PluginApprovalState::NotApproved,
            problem: Some("skipped: cannot read plugin.toml: entity not found".to_string()),
            ..view("broken")
        },
    ]
}

/// The page for the canned plugins, as the logged-in owner sees it.
async fn page() -> String {
    let app = app().await;
    app.admin.set_plugins(Ok(canned()));
    render(&app).await
}

/// The page for one app's canned plugins, as the logged-in owner sees it.
async fn render(app: &App) -> String {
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

/// the last run is told in the user's zone — the time in the
/// owner's words through `fmt::date_cell` ("today 11:00") on the "Runs:" line,
/// the outcome as "fine" or "failed", the full local time in the `datetime`
/// attribute. The clock reads 2026-12-08T10:00Z (12:00 in Sofia): 09:00Z is
/// today 11:00.
#[tokio::test]
async fn the_last_run_is_told_in_the_owners_zone() {
    let app = app().await;
    app.admin.set_plugins(Ok(vec![PluginView {
        jobs: vec![
            PluginJobView {
                name: "sync".into(),
                every_minutes: 60,
                last: Some(JobRun {
                    ok: true,
                    at: fixtures::ts("2026-12-08T09:00:00Z"),
                }),
            },
            PluginJobView {
                name: "tidy".into(),
                every_minutes: 60,
                last: Some(JobRun {
                    ok: false,
                    at: fixtures::ts("2026-12-08T09:30:00Z"),
                }),
            },
        ],
        ..view("finance")
    }]));
    let page = render(&app).await;
    assert!(
        page.contains(
            "Runs: sync every hour, last <time datetime=\"2026-12-08T11:00\">today 11:00</time>, fine"
        ),
        "{page}"
    );
    assert!(
        page.contains(
            "Runs: tidy every hour, last <time datetime=\"2026-12-08T11:30\">today 11:30</time>, failed"
        ),
        "{page}"
    );
}

/// The one card whose text contains `needle`.
fn block_of(page: &str, needle: &str) -> String {
    page.split("<li class=\"card\"")
        .find(|part| part.contains(needle))
        .unwrap_or_default()
        .to_string()
}

/// 1. Every plugin shows its name, version and state tag — the five
///    states with the enum's words, never a raw state name.
#[tokio::test]
async fn shows_each_plugin_with_version_state_and_approval() {
    let page = page().await;
    for name in ["finance", "unapproved", "changed", "unreadable", "broken"] {
        assert!(page.contains(name), "{page}");
    }
    assert!(page.contains("0.1.0"), "{page}");
    let finance = block_of(&page, "finance");
    assert!(
        finance.contains("<span class=\"card-state\">On</span>"),
        "{finance}"
    );
    let unapproved = block_of(&page, "unapproved");
    assert!(
        unapproved.contains("<span class=\"card-state\">Needs your approval</span>"),
        "{unapproved}"
    );
    let changed = block_of(&page, "changed");
    assert!(
        changed.contains("<span class=\"card-state\">Program changed</span>"),
        "{changed}"
    );
    let unreadable = block_of(&page, "unreadable");
    assert!(
        unreadable.contains("<span class=\"card-state\">Broken</span>"),
        "{unreadable}"
    );
    assert!(
        unreadable.contains("cannot read the program: Permission denied"),
        "{unreadable}"
    );
}

/// 2. a missing secret gets a Warn line naming it and the
///    command that sets it; a stored one is nothing on the card — no line, no
///    link to `/secrets`.
#[tokio::test]
async fn a_missing_secret_names_the_command() {
    let page = page().await;
    let finance = block_of(&page, "finance");
    assert!(
        finance.contains("Missing secret other. Set it on the server:"),
        "{finance}"
    );
    assert!(
        finance.contains("<code>letopis secret set other</code>"),
        "{finance}"
    );
    assert!(finance.contains("msg-warn"), "{finance}");
    assert!(!finance.contains("echo_token"), "{finance}");
    assert!(!finance.contains("/secrets"), "{finance}");
}

/// cards that need the user come first — broken, changed,
/// needs approval — then on, then off; by name within each.
#[tokio::test]
async fn what_needs_the_owner_comes_first() {
    let app = app().await;
    app.admin.set_plugins(Ok(vec![
        view("on-late"),
        view("on-early"),
        PluginView {
            enabled: false,
            approval: PluginApprovalState::NotApproved,
            ..view("needs")
        },
        PluginView {
            approval: PluginApprovalState::Changed,
            ..view("changed")
        },
        PluginView {
            version: None,
            enabled: false,
            approval: PluginApprovalState::NotApproved,
            problem: Some("skipped: cannot read plugin.toml".to_string()),
            ..view("broken")
        },
        PluginView {
            enabled: false,
            ..view("off-early")
        },
    ]));
    let page = render(&app).await;
    let mut last = None;
    for name in [
        "broken",
        "changed",
        "needs",
        "on-early",
        "on-late",
        "off-early",
    ] {
        let at = page
            .find(name)
            .unwrap_or_else(|| panic!("{name} is on the page: {page}"));
        if let Some(previous) = last {
            assert!(previous < at, "{name} stands after its group: {page}");
        }
        last = Some(at);
    }
}

/// the "Review…" link stands only for a plugin the
/// review page can serve — no problem entry, a name the route accepts, an
/// approval missing or stale. A problem, an unreadable program and an invalid
/// name get no link; a not-approved one does.
#[tokio::test]
async fn the_review_link_is_for_a_reviewable_plugin_only() {
    let app = app().await;
    app.admin.set_plugins(Ok(vec![
        PluginView {
            version: None,
            enabled: false,
            approval: PluginApprovalState::NotApproved,
            problem: Some("skipped: cannot read plugin.toml".to_string()),
            ..view("broken")
        },
        PluginView {
            approval: PluginApprovalState::Unreadable("Permission denied".to_string()),
            ..view("unreadable")
        },
        PluginView {
            name: "Bad Name".to_string(),
            enabled: false,
            approval: PluginApprovalState::NotApproved,
            ..view("bad")
        },
        PluginView {
            enabled: false,
            approval: PluginApprovalState::NotApproved,
            ..view("needs")
        },
    ]));
    let page = render(&app).await;
    for needle in ["broken", "unreadable", "Bad Name"] {
        let card = block_of(&page, needle);
        assert!(
            !card.contains("/review"),
            "{needle} card holds a review link: {card}"
        );
    }
    assert!(
        block_of(&page, "needs").contains("/plugins/needs/review"),
        "the not-approved one links: {page}"
    );
}

/// the hidden names and the card's opening — the exact
/// markup: every action carries its plugin's name as a visually hidden word
/// ("Turn off weather"), the Review link reads like /ai's "Trust…" — "Review",
/// the hidden name, then the "…" — and the list opens the shared card shape.
#[tokio::test]
async fn the_hidden_names_and_the_card_opening_are_exact() {
    let app = app().await;
    app.admin.set_plugins(Ok(vec![
        view("weather"),
        PluginView {
            enabled: false,
            ..view("weather-off")
        },
        PluginView {
            enabled: false,
            approval: PluginApprovalState::NotApproved,
            ..view("unapproved")
        },
    ]));
    let page = render(&app).await;
    assert!(
        page.contains("<ul class=\"cards\"><li class=\"card\"><div class=\"card-head\"><h2>"),
        "the card's opening: {page}"
    );
    assert!(
        page.contains(">Turn off<span class=\"visually-hidden\"> weather</span></button>"),
        "{page}"
    );
    assert!(
        page.contains(">Turn on<span class=\"visually-hidden\"> weather-off</span></button>"),
        "{page}"
    );
    assert!(
        page.contains(">Review<span class=\"visually-hidden\"> unapproved</span>…</a>"),
        "{page}"
    );
}

/// a broken plugin shows its error and can be turned off —
/// every enabled plugin with a valid name gets Turn off, whatever its state.
#[tokio::test]
async fn a_broken_plugin_shows_its_error_and_can_be_turned_off() {
    let app = app().await;
    app.admin.set_plugins(Ok(vec![PluginView {
        name: "broken".to_string(),
        version: None,
        enabled: true,
        approval: PluginApprovalState::NotApproved,
        secrets: Vec::new(),
        network: Vec::new(),
        jobs: Vec::new(),
        problem: Some("skipped: cannot read plugin.toml: entity not found".to_string()),
    }]));
    let page = render(&app).await;
    let card = block_of(&page, "broken");
    assert!(
        card.contains("<span class=\"card-state\">Broken</span>"),
        "{card}"
    );
    assert!(
        card.contains("skipped: cannot read plugin.toml: entity not found"),
        "{card}"
    );
    assert!(card.contains("action=\"/plugins/disable\""), "{card}");
    assert!(card.contains(">Turn off"), "{card}");
}

/// 3. "Talks to:" / "No network", and one "Runs:" line per job with
///    its interval and last run in the user's zone, "fine" or "failed", or
///    "not run yet".
#[tokio::test]
async fn shows_network_and_jobs_with_the_last_run_text() {
    let page = page().await;
    let finance = block_of(&page, "finance");
    assert!(finance.contains("Talks to: api.example.com"), "{finance}");
    assert!(
        finance.contains(
            "Runs: sync every 15 minutes, last <time datetime=\"2026-12-19T14:05\">2026-12-19 14:05</time>, fine"
        ),
        "{finance}"
    );
    let changed = block_of(&page, "changed");
    assert!(
        changed.contains("Runs: tidy every 30 minutes, not run yet"),
        "{changed}"
    );
    let unapproved = block_of(&page, "unapproved");
    assert!(unapproved.contains("No network"), "{unapproved}");
}

/// 4. A problem entry is a Broken card: its problem text in the error
///    message — no version, no runs, no network line.
#[tokio::test]
async fn a_problem_entry_shows_its_text_only() {
    let page = page().await;
    let broken = block_of(&page, "broken");
    assert!(
        broken.contains("<span class=\"card-state\">Broken</span>"),
        "{broken}"
    );
    assert!(
        broken.contains("skipped: cannot read plugin.toml: entity not found"),
        "{broken}"
    );
    assert!(!broken.contains("Runs:"), "{broken}");
    assert!(!broken.contains("Talks to:"), "{broken}");
    assert!(!broken.contains("No network"), "{broken}");
}

/// 4b. A broken manifest's message is several lines with a caret:
///     the pre inside the bad box keeps the
///     newlines, so the caret stays under the offending column, and the text
///     is whole — cut nowhere.
#[tokio::test]
async fn a_two_line_problem_keeps_its_newline_inside_the_pre() {
    let app = app().await;
    app.admin.set_plugins(Ok(vec![PluginView {
        problem: Some("TOML parse error at line 3\n  expected `=`, found `=`".to_string()),
        ..view("broken")
    }]));
    let page = render(&app).await;
    let pre = page
        .split_once("<pre")
        .map(|(_, rest)| rest.split_once("</pre>").map_or(rest, |(inside, _)| inside))
        .unwrap_or_default();
    assert!(
        pre.contains("TOML parse error at line 3\n  expected `=`, found `=`"),
        "{pre}"
    );
}

/// 5. An empty list says so: "No plugins found."
#[tokio::test]
async fn no_plugins_says_so() {
    let app = app().await;
    app.admin.set_plugins(Ok(Vec::new()));
    let page = render(&app).await;
    assert!(page.contains("No plugins found."), "{page}");
    assert!(!page.contains("<li class=\"card\""), "{page}");
}

/// 6. Every manifest string is escaped: the raw `<script>` and the attribute
///    break-out `"><img onerror=` never appear in name, version, host, secret
///    name, job name or problem — only their escaped text. The last run
///    carries no text of its own: a time and an outcome only.
#[tokio::test]
async fn every_manifest_string_is_escaped() {
    let app = app().await;
    let hostile = PluginView {
        name: "<script>alert(1)</script>".to_string(),
        version: Some("\"><img onerror=x>".to_string()),
        enabled: true,
        approval: PluginApprovalState::Unreadable("<script>k</script>".to_string()),
        secrets: vec![("\"><img onerror=x>".to_string(), false)],
        network: vec!["evil.test\"><img onerror=x>".to_string()],
        jobs: vec![PluginJobView {
            name: "\"><img onerror=x>".to_string(),
            every_minutes: 15,
            last: None,
        }],
        problem: None,
    };
    let hostile_problem = PluginView {
        name: "broken".to_string(),
        version: None,
        enabled: false,
        approval: PluginApprovalState::NotApproved,
        secrets: Vec::new(),
        network: Vec::new(),
        jobs: Vec::new(),
        problem: Some("skipped: <script>alert(2)</script>".to_string()),
    };
    app.admin.set_plugins(Ok(vec![hostile, hostile_problem]));
    let page = render(&app).await;
    assert!(!page.contains("<script>"), "{page}");
    assert!(!page.contains("<img"), "{page}");
    assert!(
        page.contains("&lt;script&gt;alert(1)&lt;/script&gt;"),
        "{page}"
    );
    assert!(page.contains("&quot;&gt;&lt;img onerror=x&gt;"), "{page}");
    assert!(
        page.contains("skipped: &lt;script&gt;alert(2)&lt;/script&gt;"),
        "{page}"
    );
}

/// 7. The title is the fixed "Plugins".
#[tokio::test]
async fn the_page_title_is_fixed() {
    let page = page().await;
    assert!(page.contains("<title>Plugins · Letopis</title>"), "{page}");
}

/// 8. The nav carries the Plugins entry, active on the page.
#[tokio::test]
async fn the_nav_entry_is_there() {
    let page = page().await;
    assert!(
        page.contains("<a href=\"/plugins\" aria-current=\"page\">"),
        "{page}"
    );
}
