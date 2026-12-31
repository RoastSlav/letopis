//! The status page tests: the routes over a logged-in session and the
//! canned [`FakeAdmin`], then the page's sections, the show-sensitive rule for
//! the failed jobs and the escaping rules.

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
use axum::http::{HeaderValue, Method, StatusCode, header};
use letopis_core::admin::{PluginApprovalState, PluginView};
use letopis_core::change::{ChangeOp, ChangeSet, ItemDraft, RunKind};
use letopis_core::error::StoreError;
use letopis_core::ids::JobId;
use letopis_core::item::{ItemKind, Sensitivity};
use letopis_core::job::{FailedJob, JobCount, JobKind, JobsOverview};
use letopis_core::model::ProviderStatus;
use letopis_core::ports::{AdminError, CallSpend, Clock, KnowledgeWrite, ProposalRepo};
use letopis_core::proposal::{NewProposal, ProposalKind};
use letopis_testkit::{Hook, HookedStore, fixtures};
use letopis_web::auth::totp::{code_at, step_of};
use letopis_web::fmt;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use support::{
    App, FAILED_ERROR, PASSWORD, app, app_with_store, body_text, code_now, cookie_form,
    empty_status, form_body, login, login_request, seed, send, session_cookie_value, view,
};

/// An empty request of `method` for `uri`, no headers.
fn request(method: Method, uri: &str) -> Request {
    Request::builder()
        .method(method)
        .uri(uri)
        .body(Body::empty())
        .unwrap()
}

/// The status page body for a session.
async fn page(app: &App, token: &str) -> String {
    body_text(send(&app.router, cookie_form(token, Method::GET, "/", "")).await).await
}

/// Flip the session's "show sensitive" switch on through `POST /session/sensitive`.
async fn sensitive_on(app: &App, token: &str, csrf: &str) {
    let response = send(
        &app.router,
        cookie_form(
            token,
            Method::POST,
            "/session/sensitive",
            &form_body(&[("csrf", csrf), ("on", "1"), ("next", "/")]),
        ),
    )
    .await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
}

/// File one item of `kind` titled `title`, due on `due`, with `due_time` when
/// given, at `sensitivity`; its id.
async fn file_item(
    app: &App,
    kind: ItemKind,
    title: &str,
    due: &str,
    due_time: Option<&str>,
    sensitivity: Sensitivity,
) -> letopis_core::ids::ItemId {
    let mut draft = ItemDraft::new(kind, title);
    draft.due = Some(due.parse().expect("the date parses"));
    draft.due_time = due_time.map(|t| t.parse().expect("the time parses"));
    draft.sensitivity = sensitivity;
    let mut set = ChangeSet::new(RunKind::Filing, None);
    set.ops = vec![ChangeOp::Create {
        draft,
        reason: "test fixture".into(),
    }];
    app.store
        .apply(set, app.clock.now())
        .await
        .expect("the set applies")
        .created(0)
        .expect("the op created an item")
}

/// File one task titled `title`, due on `due`, at `sensitivity`; its id.
async fn file_task(
    app: &App,
    title: &str,
    due: &str,
    sensitivity: Sensitivity,
) -> letopis_core::ids::ItemId {
    file_item(app, ItemKind::Task, title, due, None, sensitivity).await
}

/// One open proposal of `kind` waiting in the inbox.
async fn proposal(app: &App, kind: ProposalKind) {
    app.store
        .add_proposal(
            NewProposal {
                kind,
                summary: "a suggestion for the inbox".into(),
                evidence: Vec::new(),
                change: ChangeSet::new(RunKind::Tidy, None),
                sensitivity: Sensitivity::Normal,
                source_run: None,
            },
            app.clock.now(),
        )
        .await
        .expect("the proposal is added");
}

/// One plugin whose program changed since its approval.
fn changed_plugin() -> PluginView {
    PluginView {
        name: "finance".into(),
        version: Some("1.0".into()),
        enabled: true,
        approval: PluginApprovalState::Changed,
        secrets: Vec::new(),
        network: Vec::new(),
        jobs: Vec::new(),
        problem: None,
    }
}

/// The markup of one section: from its heading to its closing `</section>` —
/// the menu's links stand outside, so an assertion on a section holds only
/// inside it.
fn section<'a>(text: &'a str, heading: &str) -> &'a str {
    let (_, rest) = text
        .split_once(&format!("<h2>{heading}</h2>"))
        .unwrap_or_else(|| panic!("the page has the {heading} section"));
    rest.split_once("</section>")
        .map_or(rest, |(section, _)| section)
}

/// The markup of the Needs-you section.
fn needs_you_section(text: &str) -> &str {
    section(text, "Needs you")
}

/// 1. `GET /status` redirects to `/` (the stable bookmark URL).
#[tokio::test]
async fn status_redirects_to_root() {
    let app = app().await;
    let (token, _csrf) = login(&app).await;
    let response = send(&app.router, cookie_form(&token, Method::GET, "/status", "")).await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    assert_eq!(response.headers()[header::LOCATION], "/");
}

/// 2. `GET /` without a session is the login redirect: the page is protected.
#[tokio::test]
async fn root_needs_a_session() {
    let app = app().await;
    let response = send(&app.router, request(Method::GET, "/")).await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    let location = response.headers()[header::LOCATION].to_str().unwrap();
    assert!(location.starts_with("/login"), "{location}");
}

/// 3. Every provider shows in the /ai page's words: answering and trusted, not
///    answering and never sensitive with its detail, the name linking to /ai.
#[tokio::test]
async fn the_page_shows_every_provider_with_state_and_trust() {
    let app = app().await;
    app.admin.set_status(Ok(view()));
    let (token, _csrf) = login(&app).await;
    let text = page(&app, &token).await;
    assert!(text.contains(">AI services</h3>"), "{text}");
    // The column reads "Service": the rows are
    // the services, not the models.
    assert!(text.contains("data-label=\"Service\""), "{text}");
    assert!(text.contains("<a href=\"/ai\">codex</a>"), "{text}");
    assert!(text.contains("Answering"), "{text}");
    assert!(text.contains("May see sensitive items."), "{text}");
    assert!(text.contains("<a href=\"/ai\">litellm</a>"), "{text}");
    assert!(
        text.contains("Not answering: out of quota until 14:00"),
        "{text}"
    );
    assert!(text.contains("Never gets sensitive items."), "{text}");
}

/// 4. The counts as the small list — the passive line only when there are
///    passive records.
#[tokio::test]
async fn the_page_shows_counts_and_the_passive_line_only_when_there_are_records() {
    let app = app().await;
    app.admin.set_status(Ok(view()));
    let (token, _csrf) = login(&app).await;
    let text = page(&app, &token).await;
    assert!(
        text.contains(
            "<td role=\"cell\" data-label=\"What\" class=\"list-title\">Messages saved in the last 24 hours</td>"
        ),
        "{text}"
    );
    assert!(
        text.contains(
            "<td role=\"cell\" data-label=\"How many\" class=\"list-num list-bare\">3</td>"
        ),
        "{text}"
    );
    assert!(
        text.contains(
            "<td role=\"cell\" data-label=\"What\" class=\"list-title\">Things kept</td>"
        ),
        "{text}"
    );
    assert!(
        text.contains(
            "<td role=\"cell\" data-label=\"How many\" class=\"list-num list-bare\">12</td>"
        ),
        "{text}"
    );
    assert!(
        text.contains(
            "<td role=\"cell\" data-label=\"What\" class=\"list-title\">Entries from your computers</td>"
        ),
        "{text}"
    );
    assert!(
        text.contains(
            "<td role=\"cell\" data-label=\"How many\" class=\"list-num list-bare\">7</td>"
        ),
        "{text}"
    );
    assert!(
        text.contains(
            "<td role=\"cell\" data-label=\"Last collected\" class=\"list-date\">2026-12-08 11:30</td>"
        ),
        "{text}"
    );
    let mut view = view();
    view.passive = None;
    app.admin.set_status(Ok(view));
    let text = page(&app, &token).await;
    assert!(!text.contains("Entries from your computers"), "{text}");
}

/// 5. The spend list with both optional parts, and without them when they are
///    zero.
#[tokio::test]
async fn the_page_shows_spend_with_optional_unpriced_and_failed_parts() {
    let app = app().await;
    app.admin.set_status(Ok(view()));
    let (token, _csrf) = login(&app).await;
    let text = page(&app, &token).await;
    assert!(
        text.contains(
            "<td role=\"cell\" data-label=\"What\" class=\"list-title\">Cloud spend this month</td>"
        ),
        "{text}"
    );
    assert!(
        text.contains(
            "<td role=\"cell\" data-label=\"How much\" class=\"list-num list-bare\">$1.23</td>"
        ),
        "{text}"
    );
    assert!(
        text.contains(
            "<td role=\"cell\" data-label=\"What\" class=\"list-title\">Unpriced calls</td>"
        ),
        "{text}"
    );
    assert!(
        text.contains(
            "<td role=\"cell\" data-label=\"How much\" class=\"list-num list-bare\">2</td>"
        ),
        "{text}"
    );
    assert!(
        text.contains(
            "<td role=\"cell\" data-label=\"What\" class=\"list-title\">Failed attempts</td>"
        ),
        "{text}"
    );
    assert!(
        text.contains(
            "<td role=\"cell\" data-label=\"How much\" class=\"list-num list-bare\">1</td>"
        ),
        "{text}"
    );
    let mut view = view();
    view.spend = CallSpend {
        micro_usd: 1_000_000,
        unpriced: 0,
        failed_unpriced: 0,
    };
    app.admin.set_status(Ok(view));
    let text = page(&app, &token).await;
    assert!(
        text.contains(
            "<td role=\"cell\" data-label=\"How much\" class=\"list-num list-bare\">$1.00</td>"
        ),
        "{text}"
    );
    assert!(!text.contains("Unpriced"), "{text}");
    assert!(!text.contains("Failed attempts"), "{text}");
}

/// 6. Nothing queued, running or failed in the window: the line `Jobs: idle`
///    and no queue table.
#[tokio::test]
async fn an_idle_queue_says_jobs_idle() {
    let app = app().await;
    let mut view = view();
    view.jobs = JobsOverview {
        counts: Vec::new(),
        failed: Vec::new(),
    };
    app.admin.set_status(Ok(view));
    let (token, _csrf) = login(&app).await;
    let text = page(&app, &token).await;
    assert!(text.contains("Jobs: idle"), "{text}");
    assert!(!text.contains("Queued"), "{text}");
}

/// 7. A busy queue with the switch ON: the counts table and the failed rows with
///    the tries, the local time and the cut error.
#[tokio::test]
async fn a_busy_queue_shows_the_table_and_the_failed_rows() {
    let app = app().await;
    app.admin.set_status(Ok(view()));
    let (token, csrf) = login(&app).await;
    sensitive_on(&app, &token, &csrf).await;
    let text = page(&app, &token).await;
    assert!(
        text.contains("<th role=\"columnheader\" scope=\"col\" class=\"list-num\">Queued</th>"),
        "{text}"
    );
    assert!(
        text.contains(
            "<th role=\"columnheader\" scope=\"col\" class=\"list-num\">Done (24 h)</th>"
        ),
        "{text}"
    );
    assert!(text.contains("Processing a message"), "{text}");
    assert!(
        text.contains("Computing embeddings failed 2026-12-08 11:45"),
        "{text}"
    );
    assert!(text.contains("after 3/5 tries"), "{text}");
    assert!(text.contains(&fmt::cut(FAILED_ERROR, 200)), "{text}");
}

/// 8. With the switch OFF (the default session): the failed rows carry kind and
///    local time only — no error text, no tries.
#[tokio::test]
async fn failed_jobs_hide_the_error_while_show_sensitive_is_off() {
    let app = app().await;
    app.admin.set_status(Ok(view()));
    let (token, _csrf) = login(&app).await;
    let text = page(&app, &token).await;
    assert!(
        text.contains("Computing embeddings failed 2026-12-08 11:45"),
        "{text}"
    );
    assert!(!text.contains("rate limit"), "{text}");
    assert!(!text.contains(" tries"), "{text}");
}

/// 9. With the switch ON through `POST /session/sensitive`: the error appears,
///    cut to 200 characters.
#[tokio::test]
async fn failed_jobs_show_the_escaped_error_while_show_sensitive_is_on() {
    let app = app().await;
    app.admin.set_status(Ok(view()));
    let (token, csrf) = login(&app).await;
    sensitive_on(&app, &token, &csrf).await;
    let text = page(&app, &token).await;
    assert!(text.contains(&fmt::cut(FAILED_ERROR, 200)), "{text}");
    assert!(!text.contains(FAILED_ERROR), "{text}");
}

/// 10. The switch is per session: a second session, left off, stays hidden.
#[tokio::test]
async fn the_toggle_is_per_session_for_failed_errors() {
    let app = app().await;
    app.admin.set_status(Ok(view()));
    let (token_a, csrf_a) = login(&app).await;
    sensitive_on(&app, &token_a, &csrf_a).await;
    // The second login: the code of the next step (the first one is claimed).
    let code = code_at(seed().bytes(), step_of(app.clock.now().as_second()) + 1);
    let login_b = send(&app.router, login_request(PASSWORD, &code, "/")).await;
    let token_b = session_cookie_value(&login_b).expect("the login set a cookie");
    let text_a = page(&app, &token_a).await;
    let text_b = page(&app, &token_b).await;
    assert!(text_a.contains(&fmt::cut(FAILED_ERROR, 200)), "{text_a}");
    assert!(!text_b.contains("rate limit"), "{text_b}");
    // Both see the failed row itself: kind and time only.
    assert!(
        text_a.contains("Computing embeddings failed 2026-12-08 11:45"),
        "{text_a}"
    );
    assert!(
        text_b.contains("Computing embeddings failed 2026-12-08 11:45"),
        "{text_b}"
    );
}

/// 11. Each run links to its log page, the kind reads in plain words and the
///     undone mark shows.
#[tokio::test]
async fn recent_runs_link_to_their_log_page_and_mark_undone() {
    let app = app().await;
    let view = view();
    let filing = view.recent_runs[0].run;
    let word_fix = view.recent_runs[1].run;
    app.admin.set_status(Ok(view));
    let (token, _csrf) = login(&app).await;
    let text = page(&app, &token).await;
    assert!(text.contains(&format!("/log/{filing}")), "{text}");
    assert!(text.contains(&format!("/log/{word_fix}")), "{text}");
    assert!(text.contains(">Filed a message</a>"), "{text}");
    assert!(text.contains(">Fixed a word</a>"), "{text}");
    assert!(
        text.contains("<time datetime=\"2026-12-08T11:00\">today 11:00</time>"),
        "{text}"
    );
    assert!(text.contains("undone"), "{text}");
}

/// 12. The notes list every line the status sources added.
#[tokio::test]
async fn notes_are_listed() {
    let app = app().await;
    app.admin.set_status(Ok(view()));
    let (token, _csrf) = login(&app).await;
    let text = page(&app, &token).await;
    assert!(text.contains("trust: 1 provider trusted"), "{text}");
    assert!(text.contains("plugins: finance ok"), "{text}");
}

/// 13. one failing read does not take the page — the failed admin
///     status shows "Could not read this." where it is used, Today still renders
///     from the store, and the cause never reaches the page.
#[tokio::test]
async fn one_failed_read_does_not_take_the_page() {
    let app = app().await;
    file_task(&app, "Call Ivan", "2026-12-08", Sensitivity::Normal).await;
    app.admin.set_status(Err(AdminError(
        "the store is down: connection refused".to_string(),
    )));
    // The landing page carries the failure, so the CSRF-reading `login` helper
    // cannot serve here: log in directly and take the cookie.
    let login = send(
        &app.router,
        login_request(PASSWORD, &code_now(&app.clock), "/"),
    )
    .await;
    let token = session_cookie_value(&login).expect("the login set a cookie");
    let response = send(&app.router, cookie_form(&token, Method::GET, "/", "")).await;
    assert_eq!(response.status(), StatusCode::OK);
    let text = body_text(response).await;
    assert!(text.contains("Could not read this."), "{text}");
    // Today is the agenda read, which succeeded: the due task stands.
    assert!(text.contains("Call Ivan"), "{text}");
    assert!(!text.contains("Nothing needs you."), "{text}");
    assert!(!text.contains("connection refused"), "{text}");
}

/// 14. The nav marks the status page as the active entry.
#[tokio::test]
async fn the_nav_marks_status_as_active() {
    let app = app().await;
    let (token, _csrf) = login(&app).await;
    let text = page(&app, &token).await;
    assert!(text.contains("href=\"/\" aria-current=\"page\""), "{text}");
}

/// 15. A failed job's error with markup is escaped: with the switch ON it shows,
///     but as text — never as markup.
#[tokio::test]
async fn a_failed_job_error_with_markup_is_escaped() {
    let app = app().await;
    let mut view = view();
    view.jobs.failed[0].error = "<img src=x onerror=alert(1)>".to_string();
    app.admin.set_status(Ok(view));
    let (token, csrf) = login(&app).await;
    sensitive_on(&app, &token, &csrf).await;
    let text = page(&app, &token).await;
    assert!(text.contains("&lt;img"), "{text}");
    assert!(!text.contains("<img"), "{text}");
    assert!(text.contains("onerror=alert(1)"), "{text}");
}

/// 16. Job kinds are free text from plugins and are escaped: in the counts
///     table and in the failed row.
#[tokio::test]
async fn job_kinds_are_escaped() {
    let app = app().await;
    let mut view = view();
    view.jobs.counts[0].kind = JobKind("<b>tidy</b>".to_string());
    view.jobs.failed[0].kind = JobKind("<script>x</script>".to_string());
    app.admin.set_status(Ok(view));
    let (token, csrf) = login(&app).await;
    sensitive_on(&app, &token, &csrf).await;
    let text = page(&app, &token).await;
    assert!(text.contains("&lt;b&gt;tidy&lt;/b&gt;"), "{text}");
    assert!(text.contains("&lt;script&gt;x&lt;/script&gt;"), "{text}");
    assert!(!text.contains("<b>"), "{text}");
    assert!(!text.contains("<script>x</script>"), "{text}");
}

/// 17. Provider names and details are escaped.
#[tokio::test]
async fn provider_detail_and_names_are_escaped() {
    let app = app().await;
    let mut view = view();
    view.providers[1].name = "<i>litellm</i>".to_string();
    view.providers[1].detail = Some("<b>down</b>".to_string());
    app.admin.set_status(Ok(view));
    let (token, _csrf) = login(&app).await;
    let text = page(&app, &token).await;
    assert!(text.contains("&lt;i&gt;litellm&lt;/i&gt;"), "{text}");
    assert!(text.contains("&lt;b&gt;down&lt;/b&gt;"), "{text}");
    assert!(!text.contains("<i>"), "{text}");
    assert!(!text.contains("<b>"), "{text}");
}

/// 18. The notes are escaped, and the passive client's name stays off the
/// page: the small list carries the count and the date only.
#[tokio::test]
async fn notes_are_escaped_and_the_passive_client_stays_off_the_page() {
    let app = app().await;
    let mut view = view();
    view.notes = vec!["<em>trust</em>".to_string(), "<u>plugins</u>".to_string()];
    view.passive
        .as_mut()
        .expect("the view has a passive")
        .client = "<q>collect</q>".to_string();
    app.admin.set_status(Ok(view));
    let (token, _csrf) = login(&app).await;
    let text = page(&app, &token).await;
    assert!(text.contains("&lt;em&gt;trust&lt;/em&gt;"), "{text}");
    assert!(text.contains("&lt;u&gt;plugins&lt;/u&gt;"), "{text}");
    assert!(!text.contains("<em>"), "{text}");
    assert!(!text.contains("<q>"), "{text}");
    assert!(!text.contains("&lt;q&gt;"), "{text}");
}

/// 19. The page carries no inline script and no inline style: the one script
///     tag is the deferred asset with a `src`, and no `style=` attribute exists.
#[tokio::test]
async fn the_page_has_no_inline_script_or_style() {
    let app = app().await;
    let (token, _csrf) = login(&app).await;
    let text = page(&app, &token).await;
    assert!(!text.contains("style="), "{text}");
    assert_eq!(text.matches("<script").count(), 1, "{text}");
    assert!(text.contains("<script src=\"/static/app.js\""), "{text}");
}

/// 20. the served script asks nothing through the browser — no
///     `data-confirm`, no `confirm(`. The script only marks the pressed button.
#[tokio::test]
async fn app_js_asks_nothing_through_the_browser() {
    let app = app().await;
    let response = send(&app.router, request(Method::GET, "/static/app.js")).await;
    assert_eq!(response.status(), StatusCode::OK);
    let js = body_text(response).await;
    assert!(!js.contains("data-confirm"), "{js}");
    assert!(!js.contains("confirm("), "{js}");
}

/// 21. A failed row with a zero failed count still counts as busy and shows:
///     the section follows the rows, not only the counts.
#[tokio::test]
async fn a_failed_row_with_a_zero_failed_count_still_shows() {
    let app = app().await;
    let mut view = empty_status();
    view.jobs = JobsOverview {
        counts: vec![JobCount {
            kind: JobKind::process_capture(),
            queued: 0,
            running: 0,
            done: 0,
            failed: 0,
        }],
        failed: vec![FailedJob {
            id: JobId::new(),
            kind: JobKind::embed(),
            error: FAILED_ERROR.to_string(),
            attempts: 3,
            max_attempts: 5,
            at: fixtures::ts("2026-12-08T09:45:00Z"),
        }],
    };
    app.admin.set_status(Ok(view));
    let (token, _csrf) = login(&app).await;
    let text = page(&app, &token).await;
    assert!(
        text.contains("Computing embeddings failed 2026-12-08 11:45"),
        "{text}"
    );
    assert!(!text.contains("Jobs: idle"), "{text}");
}

/// 22. A busy queue with no failed rows has no empty list: the failed `<ul>`
///     renders only when there are failed rows.
#[tokio::test]
async fn a_busy_queue_with_no_failed_rows_has_no_empty_list() {
    let app = app().await;
    let mut view = view();
    view.jobs = JobsOverview {
        counts: vec![JobCount {
            kind: JobKind::process_capture(),
            queued: 1,
            running: 0,
            done: 0,
            failed: 0,
        }],
        failed: Vec::new(),
    };
    view.notes = Vec::new(); // no other section renders a list
    // every model up, so the "Needs you" list stays empty and the only
    // lists on the page would be the jobs ones — this proves there is none.
    view.providers[1].up = true;
    app.admin.set_status(Ok(view));
    let (token, _csrf) = login(&app).await;
    let text = page(&app, &token).await;
    assert!(
        text.contains("<th role=\"columnheader\" scope=\"col\" class=\"list-num\">Queued</th>"),
        "{text}"
    );
    assert!(!text.contains("<ul>"), "{text}");
}

/// 23. A queue with only finished jobs is idle (the old
///     rule the table kept when it moved): the line `Jobs: idle` and no table.
#[tokio::test]
async fn a_done_only_overview_says_jobs_idle() {
    let app = app().await;
    let mut view = view();
    view.jobs = JobsOverview {
        counts: vec![JobCount {
            kind: JobKind::tidy(),
            queued: 0,
            running: 0,
            done: 2,
            failed: 0,
        }],
        failed: Vec::new(),
    };
    app.admin.set_status(Ok(view));
    let (token, _csrf) = login(&app).await;
    let text = page(&app, &token).await;
    assert!(text.contains("Jobs: idle"), "{text}");
    assert!(!text.contains("Queued"), "{text}");
}

/// 24. "Needs you" lists only what needs you — each cause alone,
///     with its one link, then none at all.
#[tokio::test]
async fn needs_you_lists_only_what_needs_you() {
    // The inbox alone.
    {
        let app = app().await;
        proposal(&app, ProposalKind::Link).await;
        let (token, _csrf) = login(&app).await;
        let text = page(&app, &token).await;
        assert!(text.contains("1 thing waits in the inbox"), "{text}");
        assert!(
            needs_you_section(&text).contains("<a href=\"/inbox\">Open the inbox</a>"),
            "{text}"
        );
        for gone in [
            "never processed",
            "failed in the last 24 hours",
            "is not answering",
            "budget is over",
            "changed since approval",
            "Nothing needs you.",
        ] {
            assert!(!text.contains(gone), "{text}");
        }
    }

    // The messages never processed alone —: the row links to its page.
    {
        let app = app().await;
        let mut view = empty_status();
        view.unprocessed = 2;
        app.admin.set_status(Ok(view));
        let (token, _csrf) = login(&app).await;
        let text = page(&app, &token).await;
        assert!(
            text.contains("2 saved messages were never processed"),
            "{text}"
        );
        assert!(
            needs_you_section(&text).contains("<a href=\"/captures/unprocessed\">See them</a>"),
            "{text}"
        );
        for gone in [
            "waits in the inbox",
            "failed in the last 24 hours",
            "is not answering",
            "budget is over",
            "changed since approval",
        ] {
            assert!(!text.contains(gone), "{text}");
        }
    }

    // The failed jobs alone.
    {
        let app = app().await;
        let mut view = empty_status();
        view.jobs.failed = vec![FailedJob {
            id: JobId::new(),
            kind: JobKind::embed(),
            error: FAILED_ERROR.to_string(),
            attempts: 1,
            max_attempts: 3,
            at: fixtures::ts("2026-12-08T09:45:00Z"),
        }];
        app.admin.set_status(Ok(view));
        let (token, _csrf) = login(&app).await;
        let text = page(&app, &token).await;
        assert!(text.contains("1 job failed in the last 24 hours"), "{text}");
        assert!(
            needs_you_section(&text).contains("<a href=\"/#jobs\">See the jobs</a>"),
            "{text}"
        );
        assert!(text.contains("<details class=\"system\" open>"), "{text}");
        assert!(text.contains("<section id=\"jobs\">"), "{text}");
        for gone in [
            "waits in the inbox",
            "never processed",
            "is not answering",
            "budget is over",
            "changed since approval",
        ] {
            assert!(!text.contains(gone), "{text}");
        }
    }

    // A model down alone.
    {
        let app = app().await;
        let mut view = empty_status();
        view.providers = vec![ProviderStatus {
            name: "litellm".into(),
            up: false,
            trusted: false,
            detail: None,
        }];
        app.admin.set_status(Ok(view));
        let (token, _csrf) = login(&app).await;
        let text = page(&app, &token).await;
        assert!(text.contains("1 AI service is not answering"), "{text}");
        assert!(
            needs_you_section(&text).contains("<a href=\"/ai\">See AI services</a>"),
            "{text}"
        );
        for gone in [
            "waits in the inbox",
            "never processed",
            "failed in the last 24 hours",
            "budget is over",
            "changed since approval",
        ] {
            assert!(!text.contains(gone), "{text}");
        }
    }

    // Two models down: the plural.
    {
        let app = app().await;
        let mut view = empty_status();
        view.providers = vec![
            ProviderStatus {
                name: "litellm".into(),
                up: false,
                trusted: false,
                detail: None,
            },
            ProviderStatus {
                name: "ollama".into(),
                up: false,
                trusted: true,
                detail: None,
            },
        ];
        app.admin.set_status(Ok(view));
        let (token, _csrf) = login(&app).await;
        let text = page(&app, &token).await;
        assert!(text.contains("2 AI services are not answering"), "{text}");
        assert!(!text.contains("1 AI service is not answering"), "{text}");
    }

    // The spend over the budget alone.
    {
        let app = app().await;
        let mut view = empty_status();
        view.spend = CallSpend {
            micro_usd: 1_234_567,
            unpriced: 0,
            failed_unpriced: 0,
        };
        app.admin.set_status(Ok(view));
        app.admin.set_monthly_budget(Ok(1.0));
        let (token, _csrf) = login(&app).await;
        let text = page(&app, &token).await;
        assert!(
            text.contains("$1.23 spent this month, over the $1.00 budget"),
            "{text}"
        );
        assert!(
            needs_you_section(&text).contains("<a href=\"/usage\">See usage</a>"),
            "{text}"
        );
        for gone in [
            "waits in the inbox",
            "never processed",
            "failed in the last 24 hours",
            "is not answering",
            "changed since approval",
        ] {
            assert!(!text.contains(gone), "{text}");
        }
    }

    // A plugin whose program changed alone.
    {
        let app = app().await;
        app.admin.set_plugins(Ok(vec![changed_plugin()]));
        let (token, _csrf) = login(&app).await;
        let text = page(&app, &token).await;
        assert!(text.contains("1 plugin changed since approval"), "{text}");
        assert!(
            needs_you_section(&text).contains("<a href=\"/plugins\">Review plugins</a>"),
            "{text}"
        );
        for gone in [
            "waits in the inbox",
            "never processed",
            "failed in the last 24 hours",
            "is not answering",
            "budget is over",
        ] {
            assert!(!text.contains(gone), "{text}");
        }
    }

    // None at all.
    {
        let app = app().await;
        let (token, _csrf) = login(&app).await;
        let text = page(&app, &token).await;
        assert!(text.contains("Nothing needs you."), "{text}");
        for gone in [
            "waits in the inbox",
            "never processed",
            "failed in the last 24 hours",
            "is not answering",
            "budget is over",
            "changed since approval",
            "Could not read this.",
        ] {
            assert!(!text.contains(gone), "{text}");
        }
    }
}

/// 25. Today shows the entries dated today in the user's zone
///     and the overdue ones — the clock reads 23:30 UTC on the 8th, which is
///     already the 9th in Sofia — at most 8 in the list, the rest under a
///     "Show all" `<details>`.
#[tokio::test]
async fn today_shows_due_and_overdue_in_the_owners_zone() {
    let app = app().await;
    app.clock.set(fixtures::ts("2026-12-08T23:30:00Z"));
    // Sofia: the 9th, 01:30. UTC: the 8th. The zone decides, not UTC.
    for index in 0..10 {
        file_task(
            &app,
            &format!("Today task {index}"),
            "2026-12-09",
            Sensitivity::Normal,
        )
        .await;
    }
    file_task(&app, "Overdue task", "2026-12-08", Sensitivity::Normal).await;
    file_task(&app, "Tomorrow task", "2026-12-10", Sensitivity::Normal).await;
    let (token, _csrf) = login(&app).await;
    let text = page(&app, &token).await;
    let (before, after) = text
        .split_once("<summary>Show all</summary>")
        .expect("the extra entries sit in a Show all details");
    for index in 0..8 {
        assert!(before.contains(&format!("Today task {index}")), "{before}");
    }
    assert!(!before.contains("Today task 8"), "{before}");
    assert!(!before.contains("Today task 9"), "{before}");
    // The rest of today and the overdue task stand under "Show all".
    for title in ["Today task 8", "Today task 9", "Overdue task"] {
        assert!(after.contains(title), "{after}");
    }
    assert!(
        after.contains("2026-12-08"),
        "the overdue due date: {after}"
    );
    // Tomorrow is out of the one-day window's today.
    assert!(!text.contains("Tomorrow task"), "{text}");
}

/// Today says when — a timed event shows its time, an
/// untimed intention shows nothing, an overdue task reads "overdue since" its
/// date in the bad span; the timed ones stand first by time, then the untimed,
/// then the overdue. Two timed entries whose titles sort the
/// other way prove the order is by time, not by title.
#[tokio::test]
async fn today_says_the_time_and_the_overdue_date() {
    let app = app().await;
    file_item(
        &app,
        ItemKind::Event,
        "Meeting event",
        "2026-12-08",
        Some("16:30"),
        Sensitivity::Normal,
    )
    .await;
    // A second timed entry whose title sorts the other way: "Alpha" precedes
    // "Meeting event" by title, so only a sort by time keeps the 16:30 one first.
    file_item(
        &app,
        ItemKind::Event,
        "Alpha",
        "2026-12-08",
        Some("18:00"),
        Sensitivity::Normal,
    )
    .await;
    file_item(
        &app,
        ItemKind::Intention,
        "Learn Bulgarian",
        "2026-12-08",
        None,
        Sensitivity::Normal,
    )
    .await;
    file_task(&app, "Late task", "2026-12-05", Sensitivity::Normal).await;
    let (token, _csrf) = login(&app).await;
    let text = page(&app, &token).await;
    // The timed event shows its time; the intention shows nothing in "When".
    assert!(text.contains("16:30"), "{text}");
    // The overdue task reads "overdue since" its date, in the bad span.
    assert!(
        text.contains("overdue since <time datetime=\"2026-12-05\">2026-12-05</time>"),
        "{text}"
    );
    assert!(
        text.contains("<span class=\"is-bad\">overdue since"),
        "{text}"
    );
    // Both timed entries show their times.
    assert!(text.contains("18:00"), "{text}");
    // The order: the timed ones first by time (16:30 before 18:00, not by title),
    // then the untimed, then the overdue.
    let meeting = text
        .find("Meeting event")
        .expect("the 16:30 event is there");
    let alpha = text.find("Alpha").expect("the 18:00 event is there");
    let intention = text
        .find("Learn Bulgarian")
        .expect("the intention is there");
    let late = text.find("Late task").expect("the overdue task is there");
    assert!(meeting < alpha, "{text}");
    assert!(alpha < intention, "{text}");
    assert!(intention < late, "{text}");
}

/// 26. With the switch off, sensitive
///     items leave Today with no trace — no row, no count, no "and 2 hidden";
///     with it on, they stand. Also for an overdue one — the
///     read's caps must never let hidden entries push a visible one out.
#[tokio::test]
async fn hidden_items_leave_no_trace_in_today() {
    let app = app().await;
    file_task(&app, "Secret task", "2026-12-08", Sensitivity::Sensitive).await;
    file_task(&app, "Secret overdue", "2026-12-05", Sensitivity::Sensitive).await;
    file_task(&app, "Open task", "2026-12-08", Sensitivity::Normal).await;
    let (token, csrf) = login(&app).await;
    let text = page(&app, &token).await;
    assert!(text.contains("Open task"), "{text}");
    assert!(!text.contains("Secret task"), "{text}");
    assert!(!text.contains("Secret overdue"), "{text}");
    // No "and 1 hidden" line and no row for them: one item link on the page.
    assert!(!text.contains("and 1 hidden"), "{text}");
    assert_eq!(text.matches("href=\"/items/").count(), 1, "{text}");
    sensitive_on(&app, &token, &csrf).await;
    let text = page(&app, &token).await;
    assert!(text.contains("Secret task"), "{text}");
    assert!(text.contains("Secret overdue"), "{text}");
    assert_eq!(text.matches("href=\"/items/").count(), 3, "{text}");
}

/// the agenda read cuts to 10 overdue and 30 upcoming
/// before the page could filter — with the switch as the read's `trusted` flag,
/// ten sensitive overdue tasks never push a visible one out of the cut.
#[tokio::test]
async fn hidden_entries_never_push_a_visible_one_out_of_the_cut() {
    let app = app().await;
    for index in 0..10 {
        file_task(
            &app,
            &format!("Secret task {index}"),
            "2026-12-01",
            Sensitivity::Sensitive,
        )
        .await;
    }
    file_task(&app, "Left task", "2026-12-07", Sensitivity::Normal).await;
    let (token, _csrf) = login(&app).await;
    let text = page(&app, &token).await;
    assert!(text.contains("Left task"), "{text}");
    assert!(!text.contains("Secret task"), "{text}");
    assert!(!text.contains("Nothing is due today."), "{text}");
}

/// c: the page uses the inbox count the session middleware
/// already read — a request with `Accept: text/html` reads the ledger exactly
/// once — and reads it itself only when the middleware left `None`.
#[tokio::test]
async fn the_inbox_count_is_read_only_when_the_middleware_left_none() {
    let app = app().await;
    for kind in [
        ProposalKind::Link,
        ProposalKind::Contradiction,
        ProposalKind::Stale,
    ] {
        proposal(&app, kind).await;
    }
    let reads = Arc::new(AtomicUsize::new(0));
    let counter = reads.clone();
    let store = Arc::new(HookedStore::new(app.store.clone(), move |name| {
        if name == "open_proposals" {
            counter.fetch_add(1, Ordering::SeqCst);
        }
        Hook::Pass
    }));
    let hooked = app_with_store(&app, store);
    let (token, _csrf) = login(&hooked).await;
    // The login's own GET carries no Accept: the page reads the count itself.
    reads.store(0, Ordering::SeqCst);
    let mut request = cookie_form(&token, Method::GET, "/", "");
    request
        .headers_mut()
        .insert(header::ACCEPT, HeaderValue::from_static("text/html"));
    let text = body_text(send(&hooked.router, request).await).await;
    assert!(text.contains("3 things wait in the inbox"), "{text}");
    assert_eq!(
        reads.load(Ordering::SeqCst),
        1,
        "the middleware's count, read once; the page does not read again"
    );
}

/// 27. the System `<details>` opens by itself when something in
///     it is wrong — a model down, a failed job, the spend over the budget —
///     and stays closed when nothing is: a queued or running job is normal.
///     The failed status read stands open with its one line.
///     The `<details>` carries `class="system"` and the summary
///     takes the h2 look, so the open attribute reads `<details class="system" open>`.
#[tokio::test]
async fn system_opens_by_itself_when_something_is_wrong() {
    // A model down opens it.
    {
        let app = app().await;
        let mut view = empty_status();
        view.providers = vec![ProviderStatus {
            name: "litellm".into(),
            up: false,
            trusted: false,
            detail: None,
        }];
        app.admin.set_status(Ok(view));
        let (token, _csrf) = login(&app).await;
        let text = page(&app, &token).await;
        assert!(text.contains("<details class=\"system\" open>"), "{text}");
        assert!(text.contains("<h2>System</h2>"), "{text}");
    }
    // A queued and running job is normal: closed.
    {
        let app = app().await;
        let mut view = empty_status();
        view.jobs = JobsOverview {
            counts: vec![JobCount {
                kind: JobKind::process_capture(),
                queued: 2,
                running: 1,
                done: 0,
                failed: 0,
            }],
            failed: Vec::new(),
        };
        app.admin.set_status(Ok(view));
        let (token, _csrf) = login(&app).await;
        let text = page(&app, &token).await;
        assert!(text.contains("<details class=\"system\">"), "{text}");
        assert!(!text.contains("<details class=\"system\" open"), "{text}");
        assert!(text.contains("<h2>System</h2>"), "{text}");
    }
    // A failed job alone opens it.
    {
        let app = app().await;
        let mut view = empty_status();
        view.jobs.failed = vec![FailedJob {
            id: JobId::new(),
            kind: JobKind::embed(),
            error: FAILED_ERROR.to_string(),
            attempts: 1,
            max_attempts: 3,
            at: fixtures::ts("2026-12-08T09:45:00Z"),
        }];
        app.admin.set_status(Ok(view));
        let (token, _csrf) = login(&app).await;
        let text = page(&app, &token).await;
        assert!(text.contains("<details class=\"system\" open>"), "{text}");
    }
    // The spend over the budget alone opens it.
    {
        let app = app().await;
        let mut view = empty_status();
        view.spend = CallSpend {
            micro_usd: 1_234_567,
            unpriced: 0,
            failed_unpriced: 0,
        };
        app.admin.set_status(Ok(view));
        app.admin.set_monthly_budget(Ok(1.0));
        let (token, _csrf) = login(&app).await;
        let text = page(&app, &token).await;
        assert!(text.contains("<details class=\"system\" open>"), "{text}");
    }
    // Nothing clean: closed.
    {
        let app = app().await;
        let (token, _csrf) = login(&app).await;
        let text = page(&app, &token).await;
        assert!(text.contains("<details class=\"system\">"), "{text}");
        assert!(!text.contains("<details class=\"system\" open"), "{text}");
        assert!(text.contains("<h2>System</h2>"), "{text}");
    }
    // The failed status read stands open with its line inside.
    {
        let app = app().await;
        app.admin.set_status(Err(AdminError("down".to_string())));
        let (token, _csrf) = login(&app).await;
        let text = page(&app, &token).await;
        assert!(text.contains("<details class=\"system\" open>"), "{text}");
        assert!(text.contains("Could not read this."), "{text}");
    }
}

/// a failed read stands as its row inside the Needs-you
/// section — no "Nothing needs you.", the rest of the page stands. The plugins
/// and the budget read fail through the fake; the inbox and the agenda read
/// fail through the hooked store, each alone.
#[tokio::test]
async fn a_failed_read_stands_in_its_place_and_the_page_stands() {
    // The plugins read alone.
    {
        let app = app().await;
        app.admin.set_fail(&["plugins"]);
        let (token, _csrf) = login(&app).await;
        let text = page(&app, &token).await;
        assert!(
            needs_you_section(&text).contains("Could not read this."),
            "{text}"
        );
        assert!(!text.contains("Nothing needs you."), "{text}");
        assert!(text.contains("<h2>Today</h2>"), "{text}");
        assert!(text.contains("<h2>Last changes</h2>"), "{text}");
    }
    // The budget read alone.
    {
        let app = app().await;
        app.admin.set_fail(&["monthly_budget_usd"]);
        let (token, _csrf) = login(&app).await;
        let text = page(&app, &token).await;
        assert!(
            needs_you_section(&text).contains("Could not read this."),
            "{text}"
        );
        assert!(!text.contains("Nothing needs you."), "{text}");
        assert!(text.contains("<h2>Today</h2>"), "{text}");
        assert!(text.contains("<h2>Last changes</h2>"), "{text}");
    }
    // The inbox count alone: the ledger reads fail.
    {
        let app = app().await;
        let store = Arc::new(HookedStore::new(app.store.clone(), |name| {
            if matches!(name, "open_proposals" | "asks_since") {
                Hook::Fail(StoreError::Backend("down in this test".into()))
            } else {
                Hook::Pass
            }
        }));
        let hooked = app_with_store(&app, store);
        let (token, _csrf) = login(&hooked).await;
        let text = page(&hooked, &token).await;
        assert!(
            needs_you_section(&text).contains("Could not read this."),
            "{text}"
        );
        assert!(!text.contains("Nothing needs you."), "{text}");
        assert!(text.contains("<h2>Today</h2>"), "{text}");
    }
    // The agenda read alone: the items read fails. Today stands as its line;
    // with the other reads clean, "Nothing needs you." is right.
    {
        let app = app().await;
        let store = Arc::new(HookedStore::new(app.store.clone(), |name| {
            if name == "list_items" {
                Hook::Fail(StoreError::Backend("down in this test".into()))
            } else {
                Hook::Pass
            }
        }));
        let hooked = app_with_store(&app, store);
        let (token, _csrf) = login(&hooked).await;
        let text = page(&hooked, &token).await;
        assert!(
            section(&text, "Today").contains("Could not read this."),
            "{text}"
        );
        assert!(
            needs_you_section(&text).contains("Nothing needs you."),
            "{text}"
        );
        assert!(text.contains("<h2>Last changes</h2>"), "{text}");
    }
}
