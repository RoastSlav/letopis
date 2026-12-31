//! The change log list tests: the run list over a memory store with
//! real runs applied through the store — newest first, the kind filter, the
//! limit rules, the undone mark and the nav. The run page's tests follow in
//! the same file's item-3 section.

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
use axum::http::header::LOCATION;
use axum::http::{Method, StatusCode};
use jiff::{SignedDuration, Timestamp};
use letopis_core::capture::{CaptureKind, CaptureSource, NewCapture};
use letopis_core::change::{
    ChangeOp, ChangeSet, CollectionRef, ItemDraft, ItemPatch, ItemRef, Relation, RunKind,
    UndoTarget,
};
use letopis_core::error::StoreError;
use letopis_core::ids::{CaptureId, ChangeId, ItemId, RunId};
use letopis_core::item::{ItemKind, ItemStatus, Sensitivity};
use letopis_core::pages::{BuiltIn, PageBlock, PageScope, PageSection};
use letopis_core::ports::{CaptureRepo, ChangeLogRead, Clock, ItemRead, KnowledgeWrite, PageRead};
use letopis_core::repeat::{Repeat, RepeatRule};
use letopis_testkit::{Hook, HookedStore, fixtures};
use letopis_web::auth::totp::{code_at, step_of};
use support::{
    App, PASSWORD, app, app_with_store, body_text, cookie_form, csrf_of, form_body, login,
    login_request, seed, send, session_cookie_value,
};

/// The page at `uri` for a session.
async fn page(app: &App, token: &str, uri: &str) -> String {
    body_text(send(&app.router, cookie_form(token, Method::GET, uri, "")).await).await
}

/// A run of `kind` at `at` with `ops`, applied through the store; its run id.
async fn run(app: &App, kind: RunKind, at: Timestamp, ops: Vec<ChangeOp>) -> RunId {
    let mut set = ChangeSet::new(kind, None);
    set.ops = ops;
    app.store.apply(set, at).await.expect("the set applies").run
}

/// The same, but also the item each operation touched, per op index.
async fn applied(
    app: &App,
    kind: RunKind,
    at: Timestamp,
    ops: Vec<ChangeOp>,
) -> (RunId, Vec<Option<ItemId>>) {
    let mut set = ChangeSet::new(kind, None);
    set.ops = ops;
    let applied = app.store.apply(set, at).await.expect("the set applies");
    (
        applied.run,
        applied.changes.iter().map(|change| change.item).collect(),
    )
}

/// The change-log row ids of `run`, in order — the ids the undo routes take.
async fn change_ids(app: &App, run: RunId) -> Vec<ChangeId> {
    app.store
        .run_changes(run)
        .await
        .expect("the rows read")
        .into_iter()
        .map(|record| record.id)
        .collect()
}

/// A `Create` op for a sensitive item with `title` and `reason`.
fn sensitive_create(title: &str, reason: &str) -> ChangeOp {
    let mut draft = ItemDraft::new(ItemKind::Note, title);
    draft.sensitivity = Sensitivity::Sensitive;
    ChangeOp::Create {
        draft,
        reason: reason.into(),
    }
}

/// A `Create` op for a `kind` item titled `title`, marked sensitive.
fn sensitive_titled(kind: ItemKind, title: &str) -> ChangeOp {
    let mut draft = ItemDraft::new(kind, title);
    draft.sensitivity = Sensitivity::Sensitive;
    ChangeOp::Create {
        draft,
        reason: "test".into(),
    }
}

/// Turn the session's "show sensitive" on: `303` back.
async fn turn_sensitive_on(app: &App, token: &str, csrf: &str) {
    let response = send(
        &app.router,
        cookie_form(
            token,
            Method::POST,
            "/session/sensitive",
            &form_body(&[("csrf", csrf), ("on", "1"), ("next", "/log")]),
        ),
    )
    .await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
}

/// A Normal capture saved at `at` with `text`; its id ("From: " tests).
async fn save_capture(app: &App, at: Timestamp, text: &str) -> CaptureId {
    app.store
        .save_capture(
            NewCapture {
                source: CaptureSource::Cli,
                kind: CaptureKind::Text,
                raw_text: text.into(),
                files: Vec::new(),
                said_at: at,
                channel: None,
                imported_from: None,
                sensitivity: Sensitivity::Normal,
            },
            at,
        )
        .await
        .expect("the capture saves")
        .id
}

/// A `Sensitive` capture: the same as [`save_capture`] with the
/// level raised.
async fn save_sensitive_capture(app: &App, at: Timestamp, text: &str) -> CaptureId {
    app.store
        .save_capture(
            NewCapture {
                source: CaptureSource::Cli,
                kind: CaptureKind::Text,
                raw_text: text.into(),
                files: Vec::new(),
                said_at: at,
                channel: None,
                imported_from: None,
                sensitivity: Sensitivity::Sensitive,
            },
            at,
        )
        .await
        .expect("the capture saves")
        .id
}

/// A run of `kind` at `at` with `ops`, attributed to `capture`; its run id
/// (the run's capture the heading's "From: " line reads).
async fn run_with_capture(
    app: &App,
    kind: RunKind,
    at: Timestamp,
    ops: Vec<ChangeOp>,
    capture: CaptureId,
) -> RunId {
    let mut set = ChangeSet::new(kind, Some(capture));
    set.ops = ops;
    app.store.apply(set, at).await.expect("the set applies").run
}

/// The last 8 hex characters of an id — the short id the run page shows.
fn short_of(id: impl std::fmt::Display) -> String {
    id.to_string().chars().skip(28).collect()
}

/// The count of run-row links (`href="/log/<uuid>"`) on a list page.
fn run_links(text: &str) -> usize {
    text.matches("href=\"/log/").count()
}

/// The run page's field-lines block (3): the `<ul>`'s inner text,
/// between its open and close.
fn field_lines_block(text: &str) -> String {
    let open = "<ul class=\"field-lines\">";
    let start = text.find(open).expect("the field lines stand") + open.len();
    let end = start + text[start..].find("</ul>").expect("the field lines close");
    text[start..end].to_string()
}

/// The run page for an update of a task due 2026-12-08 10:00 with `patch`
/// the Due line's four cases all read from here.
async fn due_line_text(app: &App, patch: ItemPatch) -> String {
    let mut draft = ItemDraft::new(ItemKind::Task, "Pay rent");
    draft.due = Some("2026-12-08".parse().expect("a date"));
    draft.due_time = Some("10:00".parse().expect("a time"));
    let (_first, items) = applied(
        app,
        RunKind::Filing,
        fixtures::ts("2026-12-08T08:00:00Z"),
        vec![ChangeOp::Create {
            draft,
            reason: "test".into(),
        }],
    )
    .await;
    let item = items[0].expect("the create made the task");
    let (run, _) = applied(
        app,
        RunKind::User,
        fixtures::ts("2026-12-08T09:00:00Z"),
        vec![ChangeOp::Update {
            id: item,
            patch,
            reason: "moved".into(),
        }],
    )
    .await;
    let (token, _csrf) = login(app).await;
    page(app, &token, &format!("/log/{run}")).await
}

/// 5: the Due line carries both dates with their own times —
/// the old date with the old time, the new date with the patch's time.
#[tokio::test]
async fn the_due_line_carries_both_dates_and_their_times() {
    let app = app().await;
    let text = due_line_text(
        &app,
        ItemPatch {
            due: Some(Some("2026-12-11".parse().expect("a date"))),
            due_time: Some(Some("14:30".parse().expect("a time"))),
            ..Default::default()
        },
    )
    .await;
    assert!(
        text.contains("Due: 2026-12-08 10:00 → 2026-12-11 14:30"),
        "{text}"
    );
}

/// 5: a time-only change keeps the old date on both sides.
#[tokio::test]
async fn a_time_only_change_keeps_the_date_on_both_sides() {
    let app = app().await;
    let text = due_line_text(
        &app,
        ItemPatch {
            due_time: Some(Some("11:00".parse().expect("a time"))),
            ..Default::default()
        },
    )
    .await;
    assert!(
        text.contains("Due: 2026-12-08 10:00 → 2026-12-08 11:00"),
        "{text}"
    );
}

/// 5: a cleared date clears the time too — the new side reads
/// the real missing side.
#[tokio::test]
async fn a_cleared_date_clears_the_time_too() {
    let app = app().await;
    let text = due_line_text(
        &app,
        ItemPatch {
            due: Some(None),
            ..Default::default()
        },
    )
    .await;
    assert!(text.contains("Due: 2026-12-08 10:00 → —"), "{text}");
}

/// 5: a cleared time leaves the date standing.
#[tokio::test]
async fn a_cleared_time_leaves_the_date() {
    let app = app().await;
    let text = due_line_text(
        &app,
        ItemPatch {
            due_time: Some(None),
            ..Default::default()
        },
    )
    .await;
    assert!(
        text.contains("Due: 2026-12-08 10:00 → 2026-12-08"),
        "{text}"
    );
}

/// 4: the page's question is filtered by the page's own level —
/// a Normal page raised to Sensitive with a new question reads "a page" with
/// the switch off and the question with it on, on the old CreatePage run.
#[tokio::test]
async fn a_raised_page_reads_a_page_until_the_switch() {
    let app = app().await;
    let (create_run, _) = applied(
        &app,
        RunKind::Page,
        fixtures::ts("2026-12-08T08:00:00Z"),
        vec![ChangeOp::CreatePage {
            question: "Old question?".into(),
            scope: PageScope::Me,
            built_in: Some(BuiltIn::Me),
            sensitivity: Sensitivity::Normal,
            reason: "built in".into(),
        }],
    )
    .await;
    let page_id = app
        .store
        .list_pages(false)
        .await
        .expect("the pages read")
        .first()
        .expect("the create made one")
        .id;
    let (_raise_run, _) = applied(
        &app,
        RunKind::Page,
        fixtures::ts("2026-12-08T09:00:00Z"),
        vec![ChangeOp::UpdatePage {
            id: page_id,
            question: Some("New question?".into()),
            sections: vec![],
            sensitivity: Sensitivity::Sensitive,
            archived: false,
            refreshed_at: None,
            reason: "raised".into(),
        }],
    )
    .await;
    let (token, csrf) = login(&app).await;
    let text = page(&app, &token, &format!("/log/{create_run}")).await;
    // 1: the page is sensitive now, so the row hides like a
    // sensitive item's — over the WHOLE html: no question stands anywhere.
    assert!(text.contains(">A sensitive change<"), "{text}");
    assert!(text.contains("Some changes are sensitive."), "{text}");
    assert!(!text.contains("Old question?"), "{text}");
    assert!(!text.contains("New question?"), "{text}");
    turn_sensitive_on(&app, &token, &csrf).await;
    let shown = page(&app, &token, &format!("/log/{create_run}")).await;
    // With the switch on the row reads, and the question stands.
    assert!(shown.contains("Page created · New question?"), "{shown}");
    assert!(shown.contains("built in"), "{shown}");
}

/// 1: a page raised to Sensitive with a new question hides its
/// old rows over the WHOLE html — neither question, the section text nor the
/// reason stands with the switch off, and all read with it on. a Normal
/// `UpdatePage` run between the create and the raise, with section text and a
/// capture — the page's current level hides its row and the "From: " line
/// alike, and both read with the switch on.
#[tokio::test]
async fn a_sensitive_page_hides_its_old_rows_whole() {
    let app = app().await;
    // A Normal note for the section to cite: a block must cite an item, and
    // the citation keeps the page's level from this note alone — the op
    // raises it.
    let (_note_run, notes) = applied(
        &app,
        RunKind::User,
        fixtures::ts("2026-12-08T07:30:00Z"),
        vec![fixtures::create(ItemKind::Note, "Plain note", &[])],
    )
    .await;
    let plain_note = notes[0].expect("the create made a note");
    let (create_run, _) = applied(
        &app,
        RunKind::Page,
        fixtures::ts("2026-12-08T08:00:00Z"),
        vec![ChangeOp::CreatePage {
            question: "First question?".into(),
            scope: PageScope::Me,
            built_in: Some(BuiltIn::Me),
            sensitivity: Sensitivity::Normal,
            reason: "built in".into(),
        }],
    )
    .await;
    let page_id = app
        .store
        .list_pages(false)
        .await
        .expect("the pages read")
        .first()
        .expect("the create made one")
        .id;
    // a Normal UpdatePage run with section text and a capture, before
    // the raise: the page is sensitive now, so this run's own Normal level
    // hides nothing of its own — the page's current level does.
    let capture = save_capture(&app, fixtures::ts("2026-12-08T08:15:00Z"), "buy milk").await;
    let middle_run = run_with_capture(
        &app,
        RunKind::Page,
        fixtures::ts("2026-12-08T08:30:00Z"),
        vec![ChangeOp::UpdatePage {
            id: page_id,
            question: None,
            sections: vec![PageSection {
                name: "Words".into(),
                blocks: vec![PageBlock::new("the middle words", vec![plain_note])],
            }],
            sensitivity: Sensitivity::Normal,
            archived: false,
            refreshed_at: None,
            reason: "middle edit".into(),
        }],
        capture,
    )
    .await;
    let (update_run, _) = applied(
        &app,
        RunKind::Page,
        fixtures::ts("2026-12-08T09:00:00Z"),
        vec![ChangeOp::UpdatePage {
            id: page_id,
            question: Some("Second question?".into()),
            sections: vec![PageSection {
                name: "Words".into(),
                blocks: vec![PageBlock::new("the section words", vec![plain_note])],
            }],
            sensitivity: Sensitivity::Sensitive,
            archived: false,
            refreshed_at: None,
            reason: "raised".into(),
        }],
    )
    .await;
    let (token, csrf) = login(&app).await;
    // The old CreatePage run, switch off: nothing of the page stands.
    let text = page(&app, &token, &format!("/log/{create_run}")).await;
    assert!(text.contains(">A sensitive change<"), "{text}");
    assert!(!text.contains("First question?"), "{text}");
    assert!(!text.contains("Second question?"), "{text}");
    assert!(!text.contains("the section words"), "{text}");
    assert!(!text.contains("built in"), "{text}");
    // The old UpdatePage run, switch off: same.
    let text = page(&app, &token, &format!("/log/{update_run}")).await;
    assert!(text.contains(">A sensitive change<"), "{text}");
    assert!(!text.contains("Second question?"), "{text}");
    assert!(!text.contains("the section words"), "{text}");
    assert!(!text.contains("raised"), "{text}");
    // the middle Normal run, switch off: the page's current level hides
    // its row and the capture's "From: " line alike.
    let text = page(&app, &token, &format!("/log/{middle_run}")).await;
    assert!(!text.contains("the middle words"), "{text}");
    assert!(!text.contains("From: "), "{text}");
    assert!(!text.contains("buy milk"), "{text}");
    // With the switch on, the runs read: the questions, the section text and
    // the reasons stand.
    turn_sensitive_on(&app, &token, &csrf).await;
    let shown = page(&app, &token, &format!("/log/{create_run}")).await;
    assert!(shown.contains("First question?"), "{shown}");
    assert!(shown.contains("Page created · Second question?"), "{shown}");
    assert!(shown.contains("built in"), "{shown}");
    let shown = page(&app, &token, &format!("/log/{update_run}")).await;
    assert!(shown.contains("Second question?"), "{shown}");
    assert!(shown.contains("the section words"), "{shown}");
    assert!(shown.contains("raised"), "{shown}");
    // the middle run reads with the switch on: its section text and the
    // capture's "From: " line stand.
    let shown = page(&app, &token, &format!("/log/{middle_run}")).await;
    assert!(shown.contains("the middle words"), "{shown}");
    assert!(shown.contains("From: buy milk"), "{shown}");
}

/// 2: an unchanged due date reads as unchanged when the patch
/// holds only the date — the absent time key is no change — so the sentence
/// reads "Changed" and no Due line stands.
#[tokio::test]
async fn an_unchanged_due_date_reads_unchanged_when_the_time_key_is_absent() {
    let app = app().await;
    let text = due_line_text(
        &app,
        ItemPatch {
            due: Some(Some("2026-12-08".parse().expect("a date"))),
            ..Default::default()
        },
    )
    .await;
    assert!(!text.contains("field-lines"), "{text}");
    assert!(text.contains("Changed · <a href=\"/items/"), "{text}");
}

/// 2: an unchanged due time reads as unchanged when the patch
/// holds only the time — the absent date key is no change.
#[tokio::test]
async fn an_unchanged_due_time_reads_unchanged_when_the_date_key_is_absent() {
    let app = app().await;
    let text = due_line_text(
        &app,
        ItemPatch {
            due_time: Some(Some("10:00".parse().expect("a time"))),
            ..Default::default()
        },
    )
    .await;
    assert!(!text.contains("field-lines"), "{text}");
    assert!(text.contains("Changed · <a href=\"/items/"), "{text}");
}

/// 3: the same body has its test — no "Details changed" line,
/// the sentence reads "Changed".
#[tokio::test]
async fn the_same_body_reads_changed_without_a_line() {
    let app = app().await;
    let mut draft = ItemDraft::new(ItemKind::Note, "Widget");
    draft.body = "the same body".into();
    let (_first, items) = applied(
        &app,
        RunKind::User,
        fixtures::ts("2026-12-08T08:00:00Z"),
        vec![ChangeOp::Create {
            draft,
            reason: "test".into(),
        }],
    )
    .await;
    let item = items[0].expect("the create made an item");
    let (change_run, _) = applied(
        &app,
        RunKind::User,
        fixtures::ts("2026-12-08T09:00:00Z"),
        vec![ChangeOp::Update {
            id: item,
            patch: ItemPatch {
                body: Some("the same body".into()),
                ..Default::default()
            },
            reason: "untouched".into(),
        }],
    )
    .await;
    let (token, _csrf) = login(&app).await;
    let text = page(&app, &token, &format!("/log/{change_run}")).await;
    assert!(!text.contains("Details changed"), "{text}");
    assert!(text.contains("Changed · <a href=\"/items/"), "{text}");
}

/// 3 a: a changed project and a changed person, all Normal, read
/// their titles — the missing side reads the real [`NONE_TEXT`].
#[tokio::test]
async fn a_changed_project_and_person_read_their_titles() {
    let app = app().await;
    let (_refs_run, refs) = applied(
        &app,
        RunKind::User,
        fixtures::ts("2026-12-08T08:00:00Z"),
        vec![
            fixtures::create(ItemKind::Project, "Old name", &[]),
            fixtures::create(ItemKind::Project, "New name", &[]),
            fixtures::create(ItemKind::Person, "Name", &[]),
        ],
    )
    .await;
    let old_project = refs[0].expect("the old project");
    let new_project = refs[1].expect("the new project");
    let person = refs[2].expect("the person");
    let mut draft = ItemDraft::new(ItemKind::Note, "Widget");
    draft.project = Some(ItemRef::Existing(old_project));
    let (_target_run, target) = applied(
        &app,
        RunKind::User,
        fixtures::ts("2026-12-08T08:30:00Z"),
        vec![ChangeOp::Create {
            draft,
            reason: "test".into(),
        }],
    )
    .await;
    let target = target[0].expect("the create made the item");
    let (change_run, _) = applied(
        &app,
        RunKind::User,
        fixtures::ts("2026-12-08T09:00:00Z"),
        vec![ChangeOp::Update {
            id: target,
            patch: ItemPatch {
                project: Some(Some(ItemRef::Existing(new_project))),
                person: Some(Some(ItemRef::Existing(person))),
                ..Default::default()
            },
            reason: "moved".into(),
        }],
    )
    .await;
    let (token, _csrf) = login(&app).await;
    let text = page(&app, &token, &format!("/log/{change_run}")).await;
    assert!(text.contains("Project: Old name → New name"), "{text}");
    assert!(text.contains("Person: — → Name"), "{text}");
}

/// 3 b: an update of five visible fields shows exactly three
/// lines — the first three in the patch's order — and the fourth field's
/// value stands nowhere outside Raw details.
#[tokio::test]
async fn five_fields_show_three_lines_in_the_patch_order() {
    let app = app().await;
    let (_first, items) = applied(
        &app,
        RunKind::User,
        fixtures::ts("2026-12-08T08:00:00Z"),
        vec![fixtures::create(ItemKind::Note, "Widget", &[])],
    )
    .await;
    let item = items[0].expect("the create made an item");
    let (change_run, _) = applied(
        &app,
        RunKind::User,
        fixtures::ts("2026-12-08T09:00:00Z"),
        vec![ChangeOp::Update {
            id: item,
            patch: ItemPatch {
                title: Some("Gadget".into()),
                body: Some("new body".into()),
                url: Some(Some("https://example.com".into())),
                price: Some(Some("42.50".into())),
                status: Some(ItemStatus::Done),
                ..Default::default()
            },
            reason: "tidied".into(),
        }],
    )
    .await;
    let (token, _csrf) = login(&app).await;
    let text = page(&app, &token, &format!("/log/{change_run}")).await;
    let block = field_lines_block(&text);
    assert_eq!(block.matches("<li>").count(), 3, "{block}");
    let title = block.find("Title:").expect("the title line stands");
    let details = block
        .find("Details changed")
        .expect("the details line stands");
    let link = block.find("Link:").expect("the link line stands");
    assert!(title < details && details < link, "{block}");
    // The fourth field's value: nowhere outside the Raw details.
    let visible: &str = text.split("<details").next().expect("the details stand");
    assert!(!visible.contains("42.50"), "{visible}");
}

/// 3 c: a changed body reads "Details changed" — neither the old
/// nor the new text stands outside Raw details.
#[tokio::test]
async fn a_changed_body_reads_details_changed_without_the_text() {
    let app = app().await;
    let mut draft = ItemDraft::new(ItemKind::Note, "Widget");
    draft.body = "old body text".into();
    let (_first, items) = applied(
        &app,
        RunKind::User,
        fixtures::ts("2026-12-08T08:00:00Z"),
        vec![ChangeOp::Create {
            draft,
            reason: "test".into(),
        }],
    )
    .await;
    let item = items[0].expect("the create made an item");
    let (change_run, _) = applied(
        &app,
        RunKind::User,
        fixtures::ts("2026-12-08T09:00:00Z"),
        vec![ChangeOp::Update {
            id: item,
            patch: ItemPatch {
                body: Some("new body text".into()),
                ..Default::default()
            },
            reason: "reworded".into(),
        }],
    )
    .await;
    let (token, _csrf) = login(&app).await;
    let text = page(&app, &token, &format!("/log/{change_run}")).await;
    assert!(text.contains("Details changed"), "{text}");
    let visible: &str = text.split("<details").next().expect("the details stand");
    assert!(!visible.contains("old body text"), "{visible}");
    assert!(!visible.contains("new body text"), "{visible}");
}

/// 3 d: a new title of 100 letters reads cut at 80 — the 80th
/// letter with "…" in the line, and no 81st.
#[tokio::test]
async fn a_hundred_letter_title_is_cut_at_eighty() {
    let app = app().await;
    let (_first, items) = applied(
        &app,
        RunKind::User,
        fixtures::ts("2026-12-08T08:00:00Z"),
        vec![fixtures::create(ItemKind::Note, "Widget", &[])],
    )
    .await;
    let item = items[0].expect("the create made an item");
    let long = format!("{}y{}", "x".repeat(80), "x".repeat(19));
    let (change_run, _) = applied(
        &app,
        RunKind::User,
        fixtures::ts("2026-12-08T09:00:00Z"),
        vec![ChangeOp::Update {
            id: item,
            patch: ItemPatch {
                title: Some(long),
                ..Default::default()
            },
            reason: "longer".into(),
        }],
    )
    .await;
    let (token, _csrf) = login(&app).await;
    let text = page(&app, &token, &format!("/log/{change_run}")).await;
    let block = field_lines_block(&text);
    assert!(block.contains(&format!("{}…", "x".repeat(80))), "{block}");
    assert!(!block.contains("y"), "{block}");
    assert!(!block.contains(&"x".repeat(81)), "{block}");
}

/// Step up over HTTP through the shared helper: the code of the next 30-second
/// step, the rotated cookie, then the new session's CSRF token from the next
/// page. Returns the fresh pair — the old one is dead.
async fn step_up(app: &App, token: &str, csrf: &str) -> (String, String) {
    app.clock.advance(SignedDuration::from_secs(30));
    let code = code_at(seed().bytes(), step_of(app.clock.now().as_second()));
    let response = send(
        &app.router,
        cookie_form(
            token,
            Method::POST,
            "/stepup",
            &form_body(&[("csrf", csrf), ("code", &code), ("next", "/")]),
        ),
    )
    .await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    let fresh = session_cookie_value(&response).expect("the step-up rotated the cookie");
    let page = body_text(send(&app.router, cookie_form(&fresh, Method::GET, "/", "")).await).await;
    let csrf = csrf_of(&page).expect("the page carries the csrf token");
    (fresh, csrf)
}

/// 1. The list shows the runs newest first, the kind in plain words, the
///    change count and the run links; nothing is undone, so no state marks.
#[tokio::test]
async fn the_log_lists_runs_newest_first_with_kind_count_and_state() {
    let app = app().await;
    let oldest = run(
        &app,
        RunKind::Filing,
        fixtures::ts("2026-12-08T08:00:00Z"),
        vec![fixtures::create(ItemKind::Note, "Old", &["home-lab"])],
    )
    .await;
    let middle = run(
        &app,
        RunKind::Tidy,
        fixtures::ts("2026-12-08T09:00:00Z"),
        vec![
            fixtures::create(ItemKind::Note, "One", &["home-lab"]),
            fixtures::create(ItemKind::Note, "Two", &["home-lab"]),
        ],
    )
    .await;
    let newest = run(
        &app,
        RunKind::WordFix,
        fixtures::ts("2026-12-08T10:00:00Z"),
        vec![fixtures::create(ItemKind::Note, "New", &["home-lab"])],
    )
    .await;
    let (token, _csrf) = login(&app).await;
    let text = page(&app, &token, "/log").await;
    // Newest first: today 12:00 before today 11:00 before today 10:00 (the
    // test clock runs on the 8th in Sofia). the rows hold the
    // time only — the day rides in the heading above.
    let pos = |needle: &str| {
        text.find(needle)
            .unwrap_or_else(|| panic!("{needle} is on the page"))
    };
    assert!(
        pos("<time datetime=\"2026-12-08T12:00\">12:00</time>")
            < pos("<time datetime=\"2026-12-08T11:00\">11:00</time>"),
        "{text}"
    );
    assert!(
        pos("<time datetime=\"2026-12-08T11:00\">11:00</time>")
            < pos("<time datetime=\"2026-12-08T10:00\">10:00</time>"),
        "{text}"
    );
    assert!(text.contains("<h2>Today</h2>"), "{text}");
    // The kind in plain words, the change count, the links to the run pages;
    // every cell carries its column's label.
    assert!(text.contains(">Fixed a word</a>"), "{text}");
    assert!(text.contains(">Tidied up</a>"), "{text}");
    assert!(text.contains(">Filed a message</a>"), "{text}");
    assert!(text.contains("data-label=\"Changes\""), "{text}");
    assert!(text.contains(">2</td>"), "{text}");
    assert!(text.contains(&format!("/log/{newest}")), "{text}");
    assert!(text.contains(&format!("/log/{middle}")), "{text}");
    assert!(text.contains(&format!("/log/{oldest}")), "{text}");
    assert!(!text.contains("undone"), "{text}");
}

/// an empty log shows its sentence and no table; one run shows
/// the list and not the sentence.
#[tokio::test]
async fn an_empty_log_shows_its_sentence_and_one_run_shows_the_list() {
    let app = app().await;
    let (token, _csrf) = login(&app).await;
    let text = page(&app, &token, "/log").await;
    assert!(
        text.contains("<p class=\"empty\">Nothing has changed yet."),
        "{text}"
    );
    assert!(
        text.contains("Every change Letopis makes will be listed here, with an undo."),
        "{text}"
    );
    assert!(!text.contains("<table"), "{text}");
    run(
        &app,
        RunKind::Filing,
        fixtures::ts("2026-12-08T08:00:00Z"),
        vec![fixtures::create(ItemKind::Note, "One", &["home-lab"])],
    )
    .await;
    let text = page(&app, &token, "/log").await;
    assert!(text.contains("<table"), "{text}");
    assert!(!text.contains("Nothing has changed yet."), "{text}");
}

/// a kind filter with no runs says "No changes of this kind."
/// with "Show all" — no table.
#[tokio::test]
async fn an_empty_kind_filter_says_so_with_show_all() {
    let app = app().await;
    run(
        &app,
        RunKind::Filing,
        fixtures::ts("2026-12-08T08:00:00Z"),
        vec![fixtures::create(ItemKind::Note, "One", &["home-lab"])],
    )
    .await;
    let (token, _csrf) = login(&app).await;
    let text = page(&app, &token, "/log?kind=tidy").await;
    assert!(
        text.contains("<p class=\"empty\">No changes of this kind."),
        "{text}"
    );
    assert!(text.contains(">Show all</a>"), "{text}");
    assert!(!text.contains("<table"), "{text}");
}

/// 2. The kind filter narrows the list and marks the active kind as the
///    select's selected option (the links became one select).
#[tokio::test]
async fn the_kind_filter_narrows_the_list_and_marks_the_active_filter() {
    let app = app().await;
    let filing = run(
        &app,
        RunKind::Filing,
        fixtures::ts("2026-12-08T08:00:00Z"),
        vec![fixtures::create(ItemKind::Note, "Filed", &["home-lab"])],
    )
    .await;
    let fix = run(
        &app,
        RunKind::WordFix,
        fixtures::ts("2026-12-08T09:00:00Z"),
        vec![fixtures::create(ItemKind::Note, "Fixed", &["home-lab"])],
    )
    .await;
    let (token, _csrf) = login(&app).await;
    let text = page(&app, &token, "/log?kind=word_fix").await;
    assert!(
        text.contains("<option value=\"word_fix\" selected>Fixed a word</option>"),
        "{text}"
    );
    assert!(text.contains(&format!("/log/{fix}")), "{text}");
    assert!(!text.contains(&format!("/log/{filing}")), "{text}");
}

/// 3. A `kind` the model does not know is `400` with the handler's own fixed
///    sentence, never the query value.
#[tokio::test]
async fn an_unknown_kind_is_400() {
    let app = app().await;
    let (token, _csrf) = login(&app).await;
    let response = send(
        &app.router,
        cookie_form(&token, Method::GET, "/log?kind=nope", ""),
    )
    .await;
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    let text = body_text(response).await;
    assert!(text.contains("That did not work"), "{text}");
    assert!(text.contains("Unknown run kind."), "{text}");
    assert!(!text.contains("nope"), "{text}");
}

/// 4. `limit` is clamped to 1–500; `Show more` appears when the list is as
///    long as the limit, doubling it (capped at 500).
#[tokio::test]
async fn limit_is_clamped_and_show_more_appears_when_full() {
    let app = app().await;
    for (index, at) in [
        "2026-12-08T08:00:00Z",
        "2026-12-08T09:00:00Z",
        "2026-12-08T10:00:00Z",
    ]
    .into_iter()
    .enumerate()
    {
        run(
            &app,
            RunKind::Filing,
            fixtures::ts(at),
            vec![fixtures::create(
                ItemKind::Note,
                &format!("Run {index}"),
                &["home-lab"],
            )],
        )
        .await;
    }
    let (token, _csrf) = login(&app).await;
    // limit=2: two rows, and Show more asking for limit=4.
    let text = page(&app, &token, "/log?limit=2").await;
    assert_eq!(run_links(&text), 2, "{text}");
    assert!(text.contains("Show more"), "{text}");
    assert!(text.contains("href=\"/log?limit=4\""), "{text}");
    // limit=0 clamps to 1: one row, Show more at limit=2.
    let text = page(&app, &token, "/log?limit=0").await;
    assert_eq!(run_links(&text), 1, "{text}");
    assert!(text.contains("href=\"/log?limit=2\""), "{text}");
    // limit=99999 clamps to 500: all three rows, no Show more.
    let text = page(&app, &token, "/log?limit=99999").await;
    assert_eq!(run_links(&text), 3, "{text}");
    assert!(!text.contains("Show more"), "{text}");
}

/// 5. An undone run says `Undone` in its State cell (the tag, capital);
///    the others stay empty.
#[tokio::test]
async fn an_undone_run_says_undone() {
    let app = app().await;
    let undone = run(
        &app,
        RunKind::Filing,
        fixtures::ts("2026-12-08T08:00:00Z"),
        vec![fixtures::create(ItemKind::Note, "Undone", &["home-lab"])],
    )
    .await;
    run(
        &app,
        RunKind::Tidy,
        fixtures::ts("2026-12-08T09:00:00Z"),
        vec![fixtures::create(ItemKind::Note, "Kept", &["home-lab"])],
    )
    .await;
    app.store
        .undo(
            UndoTarget::Run(undone),
            fixtures::ts("2026-12-08T11:00:00Z"),
        )
        .await
        .expect("the undo applies");
    let (token, _csrf) = login(&app).await;
    let text = page(&app, &token, "/log").await;
    assert_eq!(text.matches(">Undone</td>").count(), 1, "{text}");
    assert!(text.contains(&format!("/log/{undone}")), "{text}");
}

/// 6. The nav carries the Log link: active on the list, a plain link elsewhere.
#[tokio::test]
async fn the_nav_has_a_log_link() {
    let app = app().await;
    let (token, _csrf) = login(&app).await;
    let text = page(&app, &token, "/log").await;
    assert!(
        text.contains("href=\"/log\" aria-current=\"page\""),
        "{text}"
    );
    let status = page(&app, &token, "/").await;
    assert!(status.contains("href=\"/log\""), "{status}");
    assert!(!status.contains("href=\"/log\" aria-current"), "{status}");
}

/// 7. The run page shows every change of the run: the row number, the change's
///    sentence, the item's title as its link, the muted reason and the raw
///    details; the heading names the kind with the first title and the time.
#[tokio::test]
async fn a_run_shows_every_change_with_op_item_reason_and_details() {
    let app = app().await;
    let (_first, items) = applied(
        &app,
        RunKind::Filing,
        fixtures::ts("2026-12-08T08:00:00Z"),
        vec![fixtures::create(ItemKind::Note, "Widget", &["home-lab"])],
    )
    .await;
    let item = items[0].expect("the create made an item");
    let (second, _) = applied(
        &app,
        RunKind::User,
        fixtures::ts("2026-12-08T09:00:00Z"),
        vec![
            ChangeOp::Update {
                id: item,
                patch: ItemPatch {
                    title: Some("Gadget".into()),
                    ..Default::default()
                },
                reason: "renamed".into(),
            },
            ChangeOp::Update {
                id: item,
                patch: ItemPatch {
                    body: Some("a note".into()),
                    ..Default::default()
                },
                reason: "reworded".into(),
            },
        ],
    )
    .await;
    let (token, _csrf) = login(&app).await;
    let text = page(&app, &token, &format!("/log/{second}")).await;
    // Both rows: the sentences with the title link after " · " (the row's line is the sentence and the link, weight 600), the muted
    // reasons, the closed details.
    assert!(text.contains("Renamed · <a href=\"/items/"), "{text}");
    assert!(
        text.contains("Changed the details · <a href=\"/items/"),
        "{text}"
    );
    assert!(text.contains(">renamed</p>"), "{text}");
    assert!(text.contains(">reworded</p>"), "{text}");
    assert_eq!(
        text.matches("<details class=\"run-raw\">").count(),
        2,
        "{text}"
    );
    // The current title is the link to the item's page (no short id
    // any more).
    assert!(
        text.contains(&format!("<a href=\"/items/{item}\">Gadget</a>")),
        "{text}"
    );
    // The heading: the kind's label with the first title (following
    // rule) and the first change's time.
    assert!(text.contains("<h1>Changed by you · Gadget</h1>"), "{text}");
    assert!(
        text.contains("<time datetime=\"2026-12-08T11:00\">today 11:00</time>"),
        "{text}"
    );
}

/// the run page's heading is the kind's label, never the
/// database name (with the first title when it may be shown).
#[tokio::test]
async fn the_run_page_heading_is_the_kind_label() {
    let app = app().await;
    let tidy = run(
        &app,
        RunKind::Tidy,
        fixtures::ts("2026-12-08T09:00:00Z"),
        vec![fixtures::create(ItemKind::Note, "One", &[])],
    )
    .await;
    let (token, _csrf) = login(&app).await;
    let text = page(&app, &token, &format!("/log/{tidy}")).await;
    assert!(text.contains("<h1>Tidied up · One</h1>"), "{text}");
    assert!(!text.contains(">tidy<"), "{text}");
}

/// 8. The details show the before-image of an update: the item as it was
///    before the change, next to the patch the change carries.
#[tokio::test]
async fn details_show_the_before_image_for_an_update() {
    let app = app().await;
    let (_first, items) = applied(
        &app,
        RunKind::Filing,
        fixtures::ts("2026-12-08T08:00:00Z"),
        vec![fixtures::create(ItemKind::Note, "Widget", &["home-lab"])],
    )
    .await;
    let item = items[0].expect("the create made an item");
    let (second, _) = applied(
        &app,
        RunKind::User,
        fixtures::ts("2026-12-08T09:00:00Z"),
        vec![ChangeOp::Update {
            id: item,
            patch: ItemPatch {
                title: Some("Gadget".into()),
                ..Default::default()
            },
            reason: "renamed".into(),
        }],
    )
    .await;
    let (token, _csrf) = login(&app).await;
    let text = page(&app, &token, &format!("/log/{second}")).await;
    assert!(text.contains("title: Widget"), "{text}");
    assert!(text.contains("patch.title: Gadget"), "{text}");
    assert!(text.contains("<details class=\"run-raw\">"), "{text}");
}

/// 9. A `run` that is not a uuid, or one with no changes, is the plain 404.
#[tokio::test]
async fn an_unknown_or_malformed_run_is_404() {
    let app = app().await;
    let (token, _csrf) = login(&app).await;
    let unknown = RunId::new();
    let response = send(
        &app.router,
        cookie_form(&token, Method::GET, &format!("/log/{unknown}"), ""),
    )
    .await;
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    let response = send(
        &app.router,
        cookie_form(&token, Method::GET, "/log/not-a-uuid", ""),
    )
    .await;
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    let text = body_text(response).await;
    assert!(text.contains("Page not found"), "{text}");
}

/// 10. A collection change reads the collection's name and a page change
///     reads the page's question — no hex outside Raw details.
#[tokio::test]
async fn a_page_or_collection_change_reads_its_name_and_question() {
    let app = app().await;
    let (collection_run, _) = applied(
        &app,
        RunKind::Tidy,
        fixtures::ts("2026-12-08T08:00:00Z"),
        vec![ChangeOp::CreateCollection {
            name: "Home lab".into(),
            sensitivity: Sensitivity::Normal,
            reason: "they belong together".into(),
        }],
    )
    .await;
    let collection = app
        .store
        .collections()
        .await
        .expect("the collections read")
        .first()
        .expect("the create made one")
        .0
        .id;
    let (page_run, _) = applied(
        &app,
        RunKind::Page,
        fixtures::ts("2026-12-08T09:00:00Z"),
        vec![ChangeOp::CreatePage {
            question: "Who am I?".into(),
            scope: PageScope::Me,
            built_in: Some(BuiltIn::Me),
            sensitivity: Sensitivity::Normal,
            reason: "built in".into(),
        }],
    )
    .await;
    let page_id = app
        .store
        .list_pages(false)
        .await
        .expect("the pages read")
        .first()
        .expect("the create made one")
        .id;
    let (token, _csrf) = login(&app).await;
    let collection_text = page(&app, &token, &format!("/log/{collection_run}")).await;
    // The row's line carries the name after " · " — not just the raw details.
    assert!(
        collection_text.contains("Collection created · Home lab"),
        "{collection_text}"
    );
    assert!(
        !collection_text.contains(&format!("collection {}", short_of(collection))),
        "{collection_text}"
    );
    let page_text = page(&app, &token, &format!("/log/{page_run}")).await;
    assert!(
        page_text.contains("Page created · Who am I?"),
        "{page_text}"
    );
    assert!(
        !page_text.contains(&format!("page {}", short_of(page_id))),
        "{page_text}"
    );
}

/// 12. A collection row follows the collection's **current** level: the rows
///     were written while the collection was `Normal`, a `Sensitive` member raises it,
///     and both rows' reason and details hide with the toggle off and show with it on.
#[tokio::test]
async fn a_collection_row_follows_the_collections_current_level() {
    let app = app().await;
    let (_, plain) = applied(
        &app,
        RunKind::Filing,
        fixtures::ts("2026-12-08T08:00:00Z"),
        vec![fixtures::create(ItemKind::Note, "Widget", &[])],
    )
    .await;
    let item = plain[0].expect("the filing made an item");
    let (_, secret) = applied(
        &app,
        RunKind::Filing,
        fixtures::ts("2026-12-08T08:30:00Z"),
        vec![sensitive_create("Blood pressure", "private")],
    )
    .await;
    let private = secret[0].expect("the filing made an item");
    let (collection_run, _) = applied(
        &app,
        RunKind::Tidy,
        fixtures::ts("2026-12-08T09:00:00Z"),
        vec![
            ChangeOp::CreateCollection {
                name: "Home lab".into(),
                sensitivity: Sensitivity::Normal,
                reason: "they belong together".into(),
            },
            ChangeOp::AddToCollection {
                collection: CollectionRef::New(0),
                item: ItemRef::Existing(item),
                sensitivity: Sensitivity::Normal,
                reason: "in it".into(),
            },
        ],
    )
    .await;
    let held = app
        .store
        .collections()
        .await
        .expect("the collections read")
        .first()
        .expect("one collection")
        .0
        .id;
    // A sensitive member raises the collection: the rows above were written while it
    // was `Normal`.
    applied(
        &app,
        RunKind::Tidy,
        fixtures::ts("2026-12-08T09:30:00Z"),
        vec![ChangeOp::AddToCollection {
            collection: CollectionRef::Existing(held),
            item: ItemRef::Existing(private),
            sensitivity: Sensitivity::Normal,
            reason: "also in it".into(),
        }],
    )
    .await;
    let (token, csrf) = login(&app).await;
    let text = page(&app, &token, &format!("/log/{collection_run}")).await;
    assert!(!text.contains("they belong together"), "{text}");
    assert!(!text.contains("in it"), "{text}");
    assert!(text.contains("[sensitive — hidden]"), "{text}");
    turn_sensitive_on(&app, &token, &csrf).await;
    let shown = page(&app, &token, &format!("/log/{collection_run}")).await;
    assert!(shown.contains("they belong together"), "{shown}");
    assert!(shown.contains("in it"), "{shown}");
    assert!(!shown.contains("[sensitive — hidden]"), "{shown}");
}

/// 13. A collection that is gone hides its rows for good: the create is
///     undone, so the collection is deleted, and the row's reason and details hide
///     with the toggle off and with it on — the name is nowhere to read from.
#[tokio::test]
async fn a_row_of_a_gone_collection_hides_for_good() {
    let app = app().await;
    let (_, plain) = applied(
        &app,
        RunKind::Filing,
        fixtures::ts("2026-12-08T08:00:00Z"),
        vec![fixtures::create(ItemKind::Note, "Widget", &[])],
    )
    .await;
    let item = plain[0].expect("the filing made an item");
    let (collection_run, _) = applied(
        &app,
        RunKind::Tidy,
        fixtures::ts("2026-12-08T09:00:00Z"),
        vec![
            ChangeOp::CreateCollection {
                name: "Home lab".into(),
                sensitivity: Sensitivity::Normal,
                reason: "they belong together".into(),
            },
            ChangeOp::AddToCollection {
                collection: CollectionRef::New(0),
                item: ItemRef::Existing(item),
                sensitivity: Sensitivity::Normal,
                reason: "in it".into(),
            },
        ],
    )
    .await;
    app.store
        .undo(
            UndoTarget::Run(collection_run),
            fixtures::ts("2026-12-08T10:00:00Z"),
        )
        .await
        .expect("the undo applies");
    let (token, csrf) = login(&app).await;
    let text = page(&app, &token, &format!("/log/{collection_run}")).await;
    assert!(!text.contains("they belong together"), "{text}");
    assert!(!text.contains("in it"), "{text}");
    // the sensitive line and its button stand only with the
    // switch off — the gone collection counts as hidden, so the line is there.
    assert!(text.contains("Some changes are sensitive."), "{text}");
    assert!(text.contains("Show sensitive things"), "{text}");
    turn_sensitive_on(&app, &token, &csrf).await;
    let shown = page(&app, &token, &format!("/log/{collection_run}")).await;
    assert!(!shown.contains("they belong together"), "{shown}");
    assert!(!shown.contains("in it"), "{shown}");
    // With the switch on the line and its button are gone.
    assert!(!shown.contains("Some changes are sensitive."), "{shown}");
    assert!(!shown.contains("Show sensitive things"), "{shown}");
}

/// 11. Every text field on the run page is escaped: the item title, the
///     reason and the before-image values never appear as markup.
#[tokio::test]
async fn every_text_field_is_escaped() {
    let app = app().await;
    let (_first, items) = applied(
        &app,
        RunKind::Filing,
        fixtures::ts("2026-12-08T08:00:00Z"),
        vec![fixtures::create(ItemKind::Note, "<b>x</b>", &["home-lab"])],
    )
    .await;
    let item = items[0].expect("the create made an item");
    let (second, _) = applied(
        &app,
        RunKind::User,
        fixtures::ts("2026-12-08T09:00:00Z"),
        vec![ChangeOp::Update {
            id: item,
            patch: ItemPatch {
                body: Some("<img src=x onerror=alert(1)>".into()),
                ..Default::default()
            },
            reason: "<script>alert(1)</script>".into(),
        }],
    )
    .await;
    let (token, _csrf) = login(&app).await;
    let text = page(&app, &token, &format!("/log/{second}")).await;
    assert!(text.contains("&lt;b&gt;x&lt;/b&gt;"), "{text}");
    assert!(!text.contains("<b>x</b>"), "{text}");
    assert!(
        text.contains("&lt;script&gt;alert(1)&lt;/script&gt;"),
        "{text}"
    );
    assert!(!text.contains("<script>alert(1)</script>"), "{text}");
    assert!(
        text.contains("&lt;img src=x onerror=alert(1)&gt;"),
        "{text}"
    );
    assert!(!text.contains("<img src=x"), "{text}");
}

/// 12. A sensitive item's row is hidden by default: the marker stands in for
///     About, Why and the details, the title and reason are absent and the
///     item's short id is withheld; the op name stays.
#[tokio::test]
async fn a_sensitive_item_is_hidden_by_default() {
    let app = app().await;
    let (secret, items) = applied(
        &app,
        RunKind::Filing,
        fixtures::ts("2026-12-08T08:00:00Z"),
        vec![sensitive_create("secret title", "secret reason")],
    )
    .await;
    let item = items[0].expect("the create made an item");
    let (token, _csrf) = login(&app).await;
    let text = page(&app, &token, &format!("/log/{secret}")).await;
    assert!(text.contains("[sensitive — hidden]"), "{text}");
    assert!(!text.contains("secret title"), "{text}");
    assert!(!text.contains("secret reason"), "{text}");
    assert!(!text.contains(&short_of(item)), "{text}");
    // the hidden row reads "A sensitive change", not the op's word.
    assert!(text.contains(">A sensitive change<"), "{text}");
}

/// 13. A sensitive before-image hides the row even when the item is normal
///     now (the user lowered it later).
#[tokio::test]
async fn a_sensitive_before_image_is_hidden_even_when_the_item_is_normal_now() {
    let app = app().await;
    let (_first, items) = applied(
        &app,
        RunKind::Filing,
        fixtures::ts("2026-12-08T08:00:00Z"),
        vec![sensitive_create("secret title", "secret reason")],
    )
    .await;
    let item = items[0].expect("the create made an item");
    let (second, _) = applied(
        &app,
        RunKind::User,
        fixtures::ts("2026-12-08T09:00:00Z"),
        vec![ChangeOp::Update {
            id: item,
            patch: ItemPatch {
                sensitivity: Some(Sensitivity::Normal),
                ..Default::default()
            },
            reason: "lowered".into(),
        }],
    )
    .await;
    let (token, _csrf) = login(&app).await;
    let text = page(&app, &token, &format!("/log/{second}")).await;
    assert!(text.contains("[sensitive — hidden]"), "{text}");
    assert!(!text.contains("secret title"), "{text}");
    assert!(!text.contains("secret reason"), "{text}");
}

/// 14. A sensitive value in the op JSON hides the row even without an item:
///     a sensitive collection create shows the marker, not its name or reason.
#[tokio::test]
async fn a_sensitive_value_in_the_op_json_hides_the_row() {
    let app = app().await;
    let (secret, _) = applied(
        &app,
        RunKind::Tidy,
        fixtures::ts("2026-12-08T08:00:00Z"),
        vec![ChangeOp::CreateCollection {
            name: "private things".into(),
            sensitivity: Sensitivity::Sensitive,
            reason: "they belong together".into(),
        }],
    )
    .await;
    let (token, _csrf) = login(&app).await;
    let text = page(&app, &token, &format!("/log/{secret}")).await;
    assert!(text.contains("[sensitive — hidden]"), "{text}");
    assert!(!text.contains("private things"), "{text}");
    assert!(!text.contains("they belong together"), "{text}");
    // the hidden row reads "A sensitive change", not the op's word.
    assert!(text.contains(">A sensitive change<"), "{text}");
}

/// 15. The session's "show sensitive" switch reveals the row for that session
///     only: a second session, left off, stays hidden.
#[tokio::test]
async fn show_sensitive_reveals_it_for_that_session_only() {
    let app = app().await;
    let (secret, _items) = applied(
        &app,
        RunKind::Filing,
        fixtures::ts("2026-12-08T08:00:00Z"),
        vec![sensitive_create("secret title", "secret reason")],
    )
    .await;
    let (token_a, csrf_a) = login(&app).await;
    let flip = send(
        &app.router,
        cookie_form(
            &token_a,
            Method::POST,
            "/session/sensitive",
            &form_body(&[("csrf", &csrf_a), ("on", "1"), ("next", "/log")]),
        ),
    )
    .await;
    assert_eq!(flip.status(), StatusCode::SEE_OTHER);
    let text_a = page(&app, &token_a, &format!("/log/{secret}")).await;
    assert!(text_a.contains("secret title"), "{text_a}");
    assert!(text_a.contains("secret reason"), "{text_a}");
    assert!(!text_a.contains("[sensitive — hidden]"), "{text_a}");
    // The second login: the code of the next step (the first one is claimed).
    let code = code_at(seed().bytes(), step_of(app.clock.now().as_second()) + 1);
    let login_b = send(&app.router, login_request(PASSWORD, &code, "/")).await;
    let token_b = session_cookie_value(&login_b).expect("the login set a cookie");
    let text_b = page(&app, &token_b, &format!("/log/{secret}")).await;
    assert!(text_b.contains("[sensitive — hidden]"), "{text_b}");
    assert!(!text_b.contains("secret title"), "{text_b}");
}

/// 16. The kind filter sits in its own `form.filters` row (the select
///    and its button, the stylesheet's gap keeping them apart —
///    so the links do not render glued together); the active kind is the
///    select's selected option.
#[tokio::test]
async fn the_kind_filter_row_has_a_gap_class() {
    let app = app().await;
    run(
        &app,
        RunKind::Filing,
        fixtures::ts("2026-12-08T08:00:00Z"),
        vec![fixtures::create(ItemKind::Note, "Filed", &["home-lab"])],
    )
    .await;
    let (token, _csrf) = login(&app).await;
    let text = page(&app, &token, "/log?kind=filing").await;
    assert!(
        text.contains("<form method=\"get\" action=\"/log\" class=\"filters\">"),
        "{text}"
    );
    assert!(
        text.contains("<option value=\"filing\" selected>Filed a message</option>"),
        "{text}"
    );
    assert!(
        text.contains(">Filter</button>"),
        "the filter's button reads Filter: {text}"
    );
}

/// runs stand under their day's heading — "Today", "Yesterday", else
/// the weekday and the date — newest day first, and the row holds the time
/// only: the day rides in the heading.
#[tokio::test]
async fn runs_are_grouped_by_the_owners_day() {
    let app = app().await;
    run(
        &app,
        RunKind::Filing,
        fixtures::ts("2026-12-05T10:00:00Z"),
        vec![fixtures::create(ItemKind::Note, "Old day", &["home-lab"])],
    )
    .await;
    run(
        &app,
        RunKind::Tidy,
        fixtures::ts("2026-12-07T10:00:00Z"),
        vec![fixtures::create(ItemKind::Note, "Past day", &["home-lab"])],
    )
    .await;
    run(
        &app,
        RunKind::WordFix,
        fixtures::ts("2026-12-08T10:00:00Z"),
        vec![fixtures::create(ItemKind::Note, "Today", &["home-lab"])],
    )
    .await;
    let (token, _csrf) = login(&app).await;
    let text = page(&app, &token, "/log").await;
    // The clock's today is the 8th in Sofia; the 5th is a Saturday.
    let pos = |needle: &str| {
        text.find(needle)
            .unwrap_or_else(|| panic!("{needle} is on the page"))
    };
    assert!(pos(">Today</h2>") < pos(">Yesterday</h2>"), "{text}");
    assert!(
        pos(">Yesterday</h2>") < pos(">Sat 2026-12-05</h2>"),
        "{text}"
    );
    assert_eq!(text.matches("<h2>").count(), 3, "{text}");
    // The rows hold the time only: the day rides in the heading above.
    assert!(
        text.contains("<time datetime=\"2026-12-08T12:00\">12:00</time>"),
        "{text}"
    );
    assert!(
        text.contains("<time datetime=\"2026-12-07T12:00\">12:00</time>"),
        "{text}"
    );
    assert!(
        text.contains("<time datetime=\"2026-12-05T12:00\">12:00</time>"),
        "{text}"
    );
}

/// the day is the user's, not UTC's — a run at 22:30 UTC
/// on the 7th stands under Today in Sofia (00:30 on the 8th) — and two runs of
/// one day stand under one heading, the newest row first.
#[tokio::test]
async fn the_day_is_the_owners_and_two_runs_share_one_heading() {
    let app = app().await;
    run(
        &app,
        RunKind::Filing,
        fixtures::ts("2026-12-07T22:30:00Z"),
        vec![fixtures::create(
            ItemKind::Note,
            "Late night",
            &["home-lab"],
        )],
    )
    .await;
    run(
        &app,
        RunKind::Tidy,
        fixtures::ts("2026-12-08T01:00:00Z"),
        vec![fixtures::create(
            ItemKind::Note,
            "Early morning",
            &["home-lab"],
        )],
    )
    .await;
    let (token, _csrf) = login(&app).await;
    let text = page(&app, &token, "/log").await;
    // One heading for the two runs, and it reads Today.
    assert_eq!(text.matches("<h2>").count(), 1, "{text}");
    assert!(text.contains(">Today</h2>"), "{text}");
    let pos = |needle: &str| {
        text.find(needle)
            .unwrap_or_else(|| panic!("{needle} is on the page"))
    };
    // The heading stands above both rows; the newer run's row comes first.
    assert!(pos(">Today</h2>") < pos("2026-12-08T03:00"), "{text}");
    assert!(pos("2026-12-08T03:00") < pos("2026-12-08T00:30"), "{text}");
    assert!(
        text.contains("<time datetime=\"2026-12-08T00:30\">00:30</time>"),
        "the 22:30 UTC run stands at Sofia's 00:30: {text}"
    );
}

/// a row names the first changed item's title after the kind's label —
/// and no "and N more": the count of changes is in the row already, and the
/// second item is not named.
#[tokio::test]
async fn a_run_names_its_first_item() {
    let app = app().await;
    run(
        &app,
        RunKind::Filing,
        fixtures::ts("2026-12-08T09:00:00Z"),
        vec![
            fixtures::create(ItemKind::Note, "Buy oat milk", &["home-lab"]),
            fixtures::create(ItemKind::Note, "Buy bread", &["home-lab"]),
        ],
    )
    .await;
    let (token, _csrf) = login(&app).await;
    let text = page(&app, &token, "/log").await;
    assert!(
        text.contains(">Filed a message</a> · Buy oat milk"),
        "{text}"
    );
    assert!(!text.contains("Buy bread"), "{text}");
    assert!(!text.contains("and 1 more"), "{text}");
}

/// a: the row's title is cut at 80 characters — a title of
/// 100 letters shows its 80th letter with the "…" and no letter past it.
#[tokio::test]
async fn a_row_title_is_cut_at_eighty_characters() {
    let app = app().await;
    let title = format!("{}{}", "x".repeat(80), "TAIL".repeat(5));
    run(
        &app,
        RunKind::Filing,
        fixtures::ts("2026-12-08T09:00:00Z"),
        vec![fixtures::create(ItemKind::Note, &title, &["home-lab"])],
    )
    .await;
    let (token, _csrf) = login(&app).await;
    let text = page(&app, &token, "/log").await;
    assert!(
        text.contains(&format!("{}…", "x".repeat(80))),
        "the 80th letter stands with the ellipsis: {text}"
    );
    assert!(
        !text.contains("TAIL"),
        "the 81st letter does not stand: {text}"
    );
}

/// b: the row shows the item's present title — an item
/// created as "Old name" and renamed in a later run shows the new name on the
/// create run's row, and the old name stands nowhere on the list.
#[tokio::test]
async fn a_renamed_items_older_row_shows_the_present_title() {
    let app = app().await;
    let (_first, items) = applied(
        &app,
        RunKind::Filing,
        fixtures::ts("2026-12-08T08:00:00Z"),
        vec![fixtures::create(ItemKind::Note, "Old name", &["home-lab"])],
    )
    .await;
    let item = items[0].expect("the filing made an item");
    let rename = ChangeSet {
        run: RunKind::User,
        capture: None,
        ops: vec![ChangeOp::Update {
            id: item,
            patch: ItemPatch {
                title: Some("New name".to_string()),
                ..ItemPatch::default()
            },
            reason: "test fixture".to_string(),
        }],
        role: None,
        model: None,
    };
    app.store
        .apply(rename, fixtures::ts("2026-12-08T09:00:00Z"))
        .await
        .expect("the rename applies");
    let (token, _csrf) = login(&app).await;
    let text = page(&app, &token, "/log").await;
    // Both rows stand: the create run's and the rename run's, each naming the
    // item's present title.
    assert_eq!(text.matches("New name").count(), 2, "{text}");
    assert!(!text.contains("Old name"), "{text}");
}

/// a run whose first changed item may not be shown leaves no trace —
/// no title, not even the marker — and the next row is not tried: the label
/// stands alone. With the switch on the first item's title stands: the rule
/// is the session's, not the row's.
#[tokio::test]
async fn a_hidden_item_leaves_no_trace_in_the_log_list() {
    let app = app().await;
    run(
        &app,
        RunKind::Filing,
        fixtures::ts("2026-12-08T09:00:00Z"),
        vec![
            sensitive_create("secret title", "secret reason"),
            fixtures::create(ItemKind::Note, "plain second", &["home-lab"]),
        ],
    )
    .await;
    let (token, csrf) = login(&app).await;
    let text = page(&app, &token, "/log").await;
    assert!(!text.contains("secret title"), "{text}");
    assert!(!text.contains("plain second"), "{text}");
    assert!(!text.contains("[sensitive — hidden]"), "{text}");
    assert!(text.contains(">Filed a message</a>"), "{text}");
    turn_sensitive_on(&app, &token, &csrf).await;
    let shown = page(&app, &token, "/log").await;
    assert!(
        shown.contains(">Filed a message</a> · secret title"),
        "{shown}"
    );
}

/// a: the item's current level decides — created normal,
/// made sensitive by a later run: the earlier run's row shows no title, and
/// no marker either.
#[tokio::test]
async fn a_later_sensitive_mark_hides_an_earlier_runs_title() {
    let app = app().await;
    let (_first, items) = applied(
        &app,
        RunKind::Filing,
        fixtures::ts("2026-12-08T08:00:00Z"),
        vec![fixtures::create(
            ItemKind::Note,
            "Buy oat milk",
            &["home-lab"],
        )],
    )
    .await;
    let item = items[0].expect("the filing made an item");
    let raise = ChangeSet {
        run: RunKind::User,
        capture: None,
        ops: vec![ChangeOp::Update {
            id: item,
            patch: ItemPatch {
                sensitivity: Some(Sensitivity::Sensitive),
                ..ItemPatch::default()
            },
            reason: "test fixture".to_string(),
        }],
        role: None,
        model: None,
    };
    app.store
        .apply(raise, fixtures::ts("2026-12-08T09:00:00Z"))
        .await
        .expect("the raise applies");
    let (token, _csrf) = login(&app).await;
    let text = page(&app, &token, "/log").await;
    assert!(!text.contains("Buy oat milk"), "{text}");
    assert!(!text.contains("[sensitive — hidden]"), "{text}");
    assert!(text.contains(">Filed a message</a>"), "{text}");
}

/// b: the op's mark decides — the item is normal now, but
/// the create op carries the sensitive mark: the row shows no title.
#[tokio::test]
async fn a_marked_op_hides_its_title_when_the_item_is_normal_now() {
    let app = app().await;
    let (_first, items) = applied(
        &app,
        RunKind::Filing,
        fixtures::ts("2026-12-08T08:00:00Z"),
        vec![sensitive_create("secret title", "secret reason")],
    )
    .await;
    let item = items[0].expect("the create made an item");
    let lower = ChangeSet {
        run: RunKind::User,
        capture: None,
        ops: vec![ChangeOp::Update {
            id: item,
            patch: ItemPatch {
                sensitivity: Some(Sensitivity::Normal),
                ..ItemPatch::default()
            },
            reason: "test fixture".to_string(),
        }],
        role: None,
        model: None,
    };
    app.store
        .apply(lower, fixtures::ts("2026-12-08T09:00:00Z"))
        .await
        .expect("the lowering applies");
    let (token, _csrf) = login(&app).await;
    let text = page(&app, &token, "/log").await;
    assert!(!text.contains("secret title"), "{text}");
    assert!(!text.contains("[sensitive — hidden]"), "{text}");
    assert!(text.contains(">Changed by you</a>"), "{text}");
}

/// the old `?kind=` addresses keep working — the select reads the same
/// names — and the list narrows to that kind.
#[tokio::test]
async fn old_filter_addresses_still_work() {
    let app = app().await;
    let filing = run(
        &app,
        RunKind::Filing,
        fixtures::ts("2026-12-08T08:00:00Z"),
        vec![fixtures::create(ItemKind::Note, "Filed", &["home-lab"])],
    )
    .await;
    let tidy = run(
        &app,
        RunKind::Tidy,
        fixtures::ts("2026-12-08T09:00:00Z"),
        vec![fixtures::create(ItemKind::Note, "Tidied", &["home-lab"])],
    )
    .await;
    let (token, _csrf) = login(&app).await;
    let text = page(&app, &token, "/log?kind=tidy").await;
    assert!(
        text.contains("<option value=\"tidy\" selected>Tidied up</option>"),
        "{text}"
    );
    assert!(text.contains(&format!("/log/{tidy}")), "{text}");
    assert!(!text.contains(&format!("/log/{filing}")), "{text}");
}

/// an empty `?kind=` is absent — every kind lists, 200, never the 400
/// of an unknown kind, and the select's first option stands.
#[tokio::test]
async fn an_empty_kind_means_every_kind() {
    let app = app().await;
    let filing = run(
        &app,
        RunKind::Filing,
        fixtures::ts("2026-12-08T08:00:00Z"),
        vec![fixtures::create(ItemKind::Note, "Filed", &["home-lab"])],
    )
    .await;
    let tidy = run(
        &app,
        RunKind::Tidy,
        fixtures::ts("2026-12-08T09:00:00Z"),
        vec![fixtures::create(ItemKind::Note, "Tidied", &["home-lab"])],
    )
    .await;
    let (token, _csrf) = login(&app).await;
    let response = send(
        &app.router,
        cookie_form(&token, Method::GET, "/log?kind=", ""),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    let text = body_text(response).await;
    assert!(text.contains(&format!("/log/{filing}")), "{text}");
    assert!(text.contains(&format!("/log/{tidy}")), "{text}");
    assert!(
        text.contains("<option value=\"\" selected>Everything</option>"),
        "{text}"
    );
}

/// 17. A create's details list only the fields the create set
///     the title and topics appear, the null and empty fields of the
///     draft — `acquired`, `body` — do not; `false` stays, it carries meaning.
#[tokio::test]
async fn a_create_lists_only_the_fields_it_set() {
    let app = app().await;
    let (first, _items) = applied(
        &app,
        RunKind::Filing,
        fixtures::ts("2026-12-08T08:00:00Z"),
        vec![fixtures::create(ItemKind::Note, "Widget", &["home-lab"])],
    )
    .await;
    let (token, _csrf) = login(&app).await;
    let text = page(&app, &token, &format!("/log/{first}")).await;
    assert!(text.contains("draft.title: Widget"), "{text}");
    assert!(text.contains("draft.topics[0]: home-lab"), "{text}");
    assert!(text.contains("draft.dormant: false"), "{text}");
    assert!(!text.contains("draft.acquired"), "{text}");
    assert!(!text.contains("draft.body"), "{text}");
}

/// 18. No `Show more` link when the limit is already the maximum
///     the link would point at the very same page.
#[tokio::test]
async fn no_show_more_when_the_limit_is_already_the_maximum() {
    let app = app().await;
    for index in 0..500 {
        run(
            &app,
            RunKind::Filing,
            fixtures::ts("2026-12-08T08:00:00Z"),
            vec![fixtures::create(
                ItemKind::Note,
                &format!("Run {index}"),
                &["home-lab"],
            )],
        )
        .await;
    }
    let (token, _csrf) = login(&app).await;
    let text = page(&app, &token, "/log?limit=500").await;
    assert_eq!(run_links(&text), 500, "{text}");
    assert!(!text.contains("Show more"), "{text}");
}

/// 19. Both undo routes sit behind the session middleware: without a cookie
///     they redirect to the login page, and nothing is undone.
#[tokio::test]
async fn undo_routes_need_a_session() {
    let app = app().await;
    let (run, items) = applied(
        &app,
        RunKind::Filing,
        fixtures::ts("2026-12-08T08:00:00Z"),
        vec![fixtures::create(ItemKind::Note, "Widget", &["home-lab"])],
    )
    .await;
    let change = items[0].expect("the create made an item");
    for uri in [
        format!("/log/{run}/undo"),
        format!("/log/change/{change}/undo"),
    ] {
        let request = Request::builder()
            .method(Method::POST)
            .uri(&uri)
            .body(Body::empty())
            .unwrap();
        let response = send(&app.router, request).await;
        assert_eq!(response.status(), StatusCode::SEE_OTHER, "{uri}");
        assert!(
            response.headers()[LOCATION]
                .to_str()
                .unwrap()
                .starts_with("/login"),
            "{uri}"
        );
    }
}

/// 20. Undoing one change of a remove run brings the item back to life, and
///     the undo is itself a run: `/log` lists one of kind `undo`.
#[tokio::test]
async fn undoing_one_change_restores_the_item_and_logs_an_undo_run() {
    let app = app().await;
    let (_first, items) = applied(
        &app,
        RunKind::Filing,
        fixtures::ts("2026-12-08T08:00:00Z"),
        vec![fixtures::create(ItemKind::Note, "Widget", &["home-lab"])],
    )
    .await;
    let item = items[0].expect("the create made an item");
    let (second, _removed) = applied(
        &app,
        RunKind::Tidy,
        fixtures::ts("2026-12-08T09:00:00Z"),
        vec![ChangeOp::Remove {
            id: item,
            reason: "a duplicate".into(),
        }],
    )
    .await;
    let change = change_ids(&app, second)
        .await
        .first()
        .copied()
        .expect("the remove wrote a row");
    let (token, csrf) = login(&app).await;
    let response = send(
        &app.router,
        cookie_form(
            &token,
            Method::POST,
            &format!("/log/change/{change}/undo"),
            &form_body(&[("csrf", &csrf), ("run", &second.to_string())]),
        ),
    )
    .await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    assert_eq!(
        response.headers()[LOCATION],
        format!("/log/{second}?done=1")
    );
    let restored = app
        .store
        .item(item)
        .await
        .expect("the item reads")
        .expect("items are never hard-deleted");
    assert_ne!(restored.status, ItemStatus::Removed, "{}", restored.title);
    let text = page(&app, &token, "/log").await;
    assert!(text.contains(">Undid something</a>"), "{text}");
}

/// The undone row on the run page holds the one `<time>` element:
/// the undone date reads as the user's today.
#[tokio::test]
async fn the_undone_row_on_the_run_page_holds_the_time_element() {
    let app = app().await;
    let (_first, items) = applied(
        &app,
        RunKind::Filing,
        fixtures::ts("2026-12-08T08:00:00Z"),
        vec![fixtures::create(ItemKind::Note, "Widget", &["home-lab"])],
    )
    .await;
    let item = items[0].expect("the create made an item");
    let (second, _removed) = applied(
        &app,
        RunKind::Tidy,
        fixtures::ts("2026-12-08T09:00:00Z"),
        vec![ChangeOp::Remove {
            id: item,
            reason: "a duplicate".into(),
        }],
    )
    .await;
    let change = change_ids(&app, second)
        .await
        .first()
        .copied()
        .expect("the remove wrote a row");
    let (token, csrf) = login(&app).await;
    send(
        &app.router,
        cookie_form(
            &token,
            Method::POST,
            &format!("/log/change/{change}/undo"),
            &form_body(&[("csrf", &csrf), ("run", &second.to_string())]),
        ),
    )
    .await;
    let text = page(&app, &token, &format!("/log/{second}")).await;
    assert!(
        text.contains("Undone <time datetime=\"2026-12-08T12:00\">today 12:00</time>"),
        "{text}"
    );
}

/// 21. A wrong CSRF token is the CSRF 403, and the change stays as it was.
#[tokio::test]
async fn undo_needs_the_csrf_token() {
    let app = app().await;
    let (_first, items) = applied(
        &app,
        RunKind::Filing,
        fixtures::ts("2026-12-08T08:00:00Z"),
        vec![fixtures::create(ItemKind::Note, "Widget", &["home-lab"])],
    )
    .await;
    let item = items[0].expect("the create made an item");
    let (second, _removed) = applied(
        &app,
        RunKind::Tidy,
        fixtures::ts("2026-12-08T09:00:00Z"),
        vec![ChangeOp::Remove {
            id: item,
            reason: "a duplicate".into(),
        }],
    )
    .await;
    let change = change_ids(&app, second)
        .await
        .first()
        .copied()
        .expect("the remove wrote a row");
    let (token, _csrf) = login(&app).await;
    let response = send(
        &app.router,
        cookie_form(
            &token,
            Method::POST,
            &format!("/log/change/{change}/undo"),
            &form_body(&[("csrf", "wrong"), ("run", &second.to_string())]),
        ),
    )
    .await;
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    let kept = app
        .store
        .item(item)
        .await
        .expect("the item reads")
        .expect("items are never hard-deleted");
    assert_eq!(kept.status, ItemStatus::Removed, "{}", kept.title);
}

/// 22. A whole-run undo is a bulk undo: without a fresh step-up it is a 303
///     to the step-up page for `/log/<run>`, and the run changes nothing.
#[tokio::test]
async fn undoing_a_run_without_a_fresh_stepup_redirects_to_stepup_and_changes_nothing() {
    let app = app().await;
    let (run, items) = applied(
        &app,
        RunKind::Filing,
        fixtures::ts("2026-12-08T08:00:00Z"),
        vec![fixtures::create(ItemKind::Note, "Widget", &["home-lab"])],
    )
    .await;
    let item = items[0].expect("the create made an item");
    let (token, csrf) = login(&app).await;
    // The login's step-up goes stale: past the five minutes.
    app.clock.advance(SignedDuration::from_secs(6 * 60));
    let response = send(
        &app.router,
        cookie_form(
            &token,
            Method::POST,
            &format!("/log/{run}/undo"),
            &form_body(&[("csrf", &csrf)]),
        ),
    )
    .await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    assert_eq!(
        response.headers()[LOCATION],
        format!("/stepup?next=%2Flog%2F{run}")
    );
    let kept = app
        .store
        .item(item)
        .await
        .expect("the item reads")
        .expect("items are never hard-deleted");
    assert_ne!(kept.status, ItemStatus::Removed, "{}", kept.title);
    let text = page(&app, &token, &format!("/log/{run}")).await;
    assert!(!text.contains("undone"), "{text}");
}

/// 23. After a step-up through the shared helper, the whole-run undo works
///     within the five minutes: `?done=1`, the item removed, the flash line
///     and the row's state mark on the run page, and the whole-run button gone
///     once every row is undone.
#[tokio::test]
async fn undoing_a_run_after_stepup_works() {
    let app = app().await;
    let (run, items) = applied(
        &app,
        RunKind::Filing,
        fixtures::ts("2026-12-08T08:00:00Z"),
        vec![fixtures::create(ItemKind::Note, "Widget", &["home-lab"])],
    )
    .await;
    let item = items[0].expect("the create made an item");
    let (token, csrf) = login(&app).await;
    let (fresh, fresh_csrf) = step_up(&app, &token, &csrf).await;
    let before = page(&app, &fresh, &format!("/log/{run}")).await;
    // the run's undo acts at once — no browser question; the run
    // can be undone again from the log.
    assert!(!before.contains("data-confirm"), "{before}");
    let response = send(
        &app.router,
        cookie_form(
            &fresh,
            Method::POST,
            &format!("/log/{run}/undo"),
            &form_body(&[("csrf", &fresh_csrf)]),
        ),
    )
    .await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    assert_eq!(response.headers()[LOCATION], format!("/log/{run}?done=1"));
    let removed = app
        .store
        .item(item)
        .await
        .expect("the item reads")
        .expect("items are never hard-deleted");
    assert_eq!(removed.status, ItemStatus::Removed, "{}", removed.title);
    let after = page(&app, &fresh, &format!("/log/{run}?done=1")).await;
    assert!(after.contains("1 change undone."), "{after}");
    // the row's state, not the flash message, reads "Undone" —
    // its time stands in a `<time>`.
    assert!(after.contains("Undone <time"), "{after}");
    // all undone — the whole-run button does not stand.
    assert!(!after.contains("Undo all"), "{after}");
}

/// 24. Undoing the same run a second time answers `?done=already` and the run
///     page shows the fixed sentence.
#[tokio::test]
async fn a_second_undo_says_already_undone() {
    let app = app().await;
    let (run, _items) = applied(
        &app,
        RunKind::Filing,
        fixtures::ts("2026-12-08T08:00:00Z"),
        vec![fixtures::create(ItemKind::Note, "Widget", &["home-lab"])],
    )
    .await;
    let (token, csrf) = login(&app).await;
    let (fresh, fresh_csrf) = step_up(&app, &token, &csrf).await;
    let first = send(
        &app.router,
        cookie_form(
            &fresh,
            Method::POST,
            &format!("/log/{run}/undo"),
            &form_body(&[("csrf", &fresh_csrf)]),
        ),
    )
    .await;
    assert_eq!(first.headers()[LOCATION], format!("/log/{run}?done=1"));
    let second = send(
        &app.router,
        cookie_form(
            &fresh,
            Method::POST,
            &format!("/log/{run}/undo"),
            &form_body(&[("csrf", &fresh_csrf)]),
        ),
    )
    .await;
    assert_eq!(second.status(), StatusCode::SEE_OTHER);
    assert_eq!(
        second.headers()[LOCATION],
        format!("/log/{run}?done=already")
    );
    let text = page(&app, &fresh, &format!("/log/{run}?done=already")).await;
    assert!(text.contains("That was already undone."), "{text}");
}

/// A refused redo: undo a run, change the item with a user update, undo
/// the undo row — the redirect carries `?done=changed` and the run page flashes
/// the fixed sentence; the item keeps the newer work.
#[tokio::test]
async fn the_log_page_flashes_a_refused_redo() {
    let app = app().await;
    let (run, items) = applied(
        &app,
        RunKind::Filing,
        fixtures::ts("2026-12-08T08:00:00Z"),
        vec![fixtures::create(ItemKind::Note, "Widget", &["home-lab"])],
    )
    .await;
    let item = items[0].expect("the create made an item");
    let (token, csrf) = login(&app).await;
    let (fresh, fresh_csrf) = step_up(&app, &token, &csrf).await;
    // Undo the run: the item is removed.
    let first = send(
        &app.router,
        cookie_form(
            &fresh,
            Method::POST,
            &format!("/log/{run}/undo"),
            &form_body(&[("csrf", &fresh_csrf)]),
        ),
    )
    .await;
    assert_eq!(first.headers()[LOCATION], format!("/log/{run}?done=1"));
    // A user update sets the item's status back to open while the undo stands.
    let touch = ChangeSet {
        run: RunKind::User,
        capture: None,
        ops: vec![ChangeOp::Update {
            id: item,
            patch: ItemPatch {
                status: Some(ItemStatus::Open),
                ..ItemPatch::default()
            },
            reason: "test fixture".to_string(),
        }],
        role: None,
        model: None,
    };
    app.store
        .apply(touch, fixtures::ts("2026-12-08T09:00:00Z"))
        .await
        .expect("the update applies");
    // Undo the undo row: refused — the redirect carries `changed` and the run
    // that blocks.
    let undo_run = app
        .store
        .recent_runs(Some(RunKind::Undo), 5)
        .await
        .expect("the runs")
        .remove(0)
        .run;
    let rows = app.store.run_changes(undo_run).await.expect("the rows");
    let change = rows
        .iter()
        .find(|row| row.item == Some(item))
        .expect("the undo row")
        .id;
    let refused = send(
        &app.router,
        cookie_form(
            &fresh,
            Method::POST,
            &format!("/log/change/{change}/undo"),
            &form_body(&[("csrf", &fresh_csrf), ("run", &undo_run.to_string())]),
        ),
    )
    .await;
    assert_eq!(refused.status(), StatusCode::SEE_OTHER);
    let later = app
        .store
        .recent_runs(Some(RunKind::User), 5)
        .await
        .expect("the runs")
        .remove(0)
        .run;
    assert_eq!(
        refused.headers()[LOCATION],
        format!("/log/{undo_run}?done=changed&run={later}")
    );
    let text = page(
        &app,
        &fresh,
        &format!("/log/{undo_run}?done=changed&run={later}"),
    )
    .await;
    assert!(
        text.contains("Not undone: it was changed later. Undo "),
        "{text}"
    );
    assert!(text.contains(" first."), "{text}");
    // The item keeps the newer work.
    assert_eq!(
        app.store
            .item(item)
            .await
            .expect("the item")
            .expect("kept")
            .status,
        ItemStatus::Open
    );
}

/// A whole-run undo of the undo run redirects with `?done=changed`: the
/// item changed since the undo, the redo is refused, and the run page flashes the
/// sentence for `changed`.
#[tokio::test]
async fn a_whole_run_undo_of_a_refused_redo_redirects_with_done_changed() {
    let app = app().await;
    let (run, items) = applied(
        &app,
        RunKind::Filing,
        fixtures::ts("2026-12-08T08:00:00Z"),
        vec![fixtures::create(ItemKind::Note, "Widget", &["home-lab"])],
    )
    .await;
    let item = items[0].expect("the create made an item");
    let (token, csrf) = login(&app).await;
    let (fresh, fresh_csrf) = step_up(&app, &token, &csrf).await;
    let first = send(
        &app.router,
        cookie_form(
            &fresh,
            Method::POST,
            &format!("/log/{run}/undo"),
            &form_body(&[("csrf", &fresh_csrf)]),
        ),
    )
    .await;
    assert_eq!(first.headers()[LOCATION], format!("/log/{run}?done=1"));
    // A user update sets the item's status back to open while the undo stands.
    let touch = ChangeSet {
        run: RunKind::User,
        capture: None,
        ops: vec![ChangeOp::Update {
            id: item,
            patch: ItemPatch {
                status: Some(ItemStatus::Open),
                ..ItemPatch::default()
            },
            reason: "test fixture".to_string(),
        }],
        role: None,
        model: None,
    };
    app.store
        .apply(touch, fixtures::ts("2026-12-08T09:00:00Z"))
        .await
        .expect("the update applies");
    // The undo run's own whole-run undo: refused — `?done=changed` and the run
    // that blocks.
    let undo_run = app
        .store
        .recent_runs(Some(RunKind::Undo), 5)
        .await
        .expect("the runs")
        .remove(0)
        .run;
    let refused = send(
        &app.router,
        cookie_form(
            &fresh,
            Method::POST,
            &format!("/log/{undo_run}/undo"),
            &form_body(&[("csrf", &fresh_csrf)]),
        ),
    )
    .await;
    assert_eq!(refused.status(), StatusCode::SEE_OTHER);
    let later = app
        .store
        .recent_runs(Some(RunKind::User), 5)
        .await
        .expect("the runs")
        .remove(0)
        .run;
    assert_eq!(
        refused.headers()[LOCATION],
        format!("/log/{undo_run}?done=changed&run={later}")
    );
    let text = page(
        &app,
        &fresh,
        &format!("/log/{undo_run}?done=changed&run={later}"),
    )
    .await;
    assert!(
        text.contains("Not undone: it was changed later. Undo "),
        "{text}"
    );
    assert!(text.contains(" first."), "{text}");
}

/// A refused undo's flash links the run to undo first: the run page
/// shows the engine's sentence with "the later change" as a link to that run's
/// log page, and a `run` that is not a uuid falls back to the plain sentence
/// with no link.
#[tokio::test]
async fn the_log_page_links_the_blocking_run() {
    let app = app().await;
    let (run, items) = applied(
        &app,
        RunKind::Filing,
        fixtures::ts("2026-12-08T08:00:00Z"),
        vec![fixtures::create(ItemKind::Note, "Widget", &["home-lab"])],
    )
    .await;
    let item = items[0].expect("the create made an item");
    let (token, csrf) = login(&app).await;
    let (fresh, fresh_csrf) = step_up(&app, &token, &csrf).await;
    let first = send(
        &app.router,
        cookie_form(
            &fresh,
            Method::POST,
            &format!("/log/{run}/undo"),
            &form_body(&[("csrf", &fresh_csrf)]),
        ),
    )
    .await;
    assert_eq!(first.headers()[LOCATION], format!("/log/{run}?done=1"));
    let touch = ChangeSet {
        run: RunKind::User,
        capture: None,
        ops: vec![ChangeOp::Update {
            id: item,
            patch: ItemPatch {
                status: Some(ItemStatus::Open),
                ..ItemPatch::default()
            },
            reason: "test fixture".to_string(),
        }],
        role: None,
        model: None,
    };
    let touched = app
        .store
        .apply(touch, fixtures::ts("2026-12-08T09:00:00Z"))
        .await
        .expect("the update applies");
    let undo_run = app
        .store
        .recent_runs(Some(RunKind::Undo), 5)
        .await
        .expect("the runs")
        .remove(0)
        .run;
    let rows = app.store.run_changes(undo_run).await.expect("the rows");
    let change = rows
        .iter()
        .find(|row| row.item == Some(item))
        .expect("the undo row")
        .id;
    let refused = send(
        &app.router,
        cookie_form(
            &fresh,
            Method::POST,
            &format!("/log/change/{change}/undo"),
            &form_body(&[("csrf", &fresh_csrf), ("run", &undo_run.to_string())]),
        ),
    )
    .await;
    assert_eq!(
        refused.headers()[LOCATION],
        format!("/log/{undo_run}?done=changed&run={}", touched.run)
    );
    let text = page(
        &app,
        &fresh,
        &format!("/log/{undo_run}?done=changed&run={}", touched.run),
    )
    .await;
    assert!(
        text.contains(&format!(
            "<a href=\"/log/{}\">the later change</a>",
            touched.run
        )),
        "the flash links the run: {text}"
    );
    assert!(
        text.contains("Not undone: it was changed later. Undo "),
        "{text}"
    );
    assert!(text.contains(" first."), "{text}");
    // A `run` that is not a uuid: the plain sentence, and no link.
    let plain = page(
        &app,
        &fresh,
        &format!("/log/{undo_run}?done=changed&run=not-a-uuid"),
    )
    .await;
    assert!(
        plain.contains("Not undone: it changed since, and undoing would overwrite newer work."),
        "{plain}"
    );
    assert!(!plain.contains("the later change"), "{plain}");
}

/// An undo that took an item off the sensitive mark: the redirect
/// carries `&lowered=1` and the run page's flash says so — and a `lowered` that
/// is not the word `unknown` or ASCII digits (`x`, `+5`) is ignored.
#[tokio::test]
async fn the_log_page_shows_an_undo_that_lowered_the_mark() {
    let app = app().await;
    let (_run, items) = applied(
        &app,
        RunKind::Filing,
        fixtures::ts("2026-12-08T08:00:00Z"),
        vec![fixtures::create(ItemKind::Note, "Widget", &["home-lab"])],
    )
    .await;
    let item = items[0].expect("the create made an item");
    let raise = ChangeSet {
        run: RunKind::User,
        capture: None,
        ops: vec![ChangeOp::Update {
            id: item,
            patch: ItemPatch {
                sensitivity: Some(Sensitivity::Sensitive),
                ..ItemPatch::default()
            },
            reason: "test fixture".to_string(),
        }],
        role: None,
        model: None,
    };
    let raised = app
        .store
        .apply(raise, fixtures::ts("2026-12-08T09:00:00Z"))
        .await
        .expect("the raise applies");
    let (token, csrf) = login(&app).await;
    let (fresh, fresh_csrf) = step_up(&app, &token, &csrf).await;
    let undone = send(
        &app.router,
        cookie_form(
            &fresh,
            Method::POST,
            &format!("/log/{}/undo", raised.run),
            &form_body(&[("csrf", &fresh_csrf)]),
        ),
    )
    .await;
    assert_eq!(undone.status(), StatusCode::SEE_OTHER);
    assert_eq!(
        undone.headers()[LOCATION],
        format!("/log/{}?done=1&lowered=1", raised.run)
    );
    let text = page(
        &app,
        &fresh,
        &format!("/log/{}?done=1&lowered=1", raised.run),
    )
    .await;
    assert!(
        text.contains("No longer marked sensitive: 1 item(s)."),
        "{text}"
    );
    assert_eq!(
        app.store
            .item(item)
            .await
            .expect("the item")
            .expect("kept")
            .sensitivity,
        Sensitivity::Normal,
        "the undo lowered the mark"
    );
    // A `lowered` that is not a count or the word: ignored, nothing echoed. The
    // `+` goes as `%2B` — a raw one is decoded to a space and would hide a plain
    // `parse()`.
    for value in ["x", "%2B5"] {
        let text = page(
            &app,
            &fresh,
            &format!("/log/{}?done=1&lowered={value}", raised.run),
        )
        .await;
        assert!(
            !text.contains("No longer marked sensitive"),
            "lowered={value} is ignored: {text}"
        );
        assert!(
            !text.contains("Could not check"),
            "lowered={value} is ignored: {text}"
        );
        assert!(text.contains("1 change undone."), "{text}");
    }
    // The word `unknown`: the fixed sentence that the count could not be checked — and nothing of the user's data.
    let text = page(
        &app,
        &fresh,
        &format!("/log/{}?done=1&lowered=unknown", raised.run),
    )
    .await;
    assert!(
        text.contains("Could not check whether an item lost its sensitive mark."),
        "{text}"
    );
    assert!(!text.contains("Widget"), "no title in the flash: {text}");
}

/// An undo whose read afterwards fails still redirects as done: the store's `recent_runs` is down, so the count is unknown and the
/// redirect carries `&lowered=unknown` — the undo went through.
#[tokio::test]
async fn an_undo_whose_read_after_it_fails_redirects_with_unknown() {
    let app = app().await;
    let (run, _items) = applied(
        &app,
        RunKind::Filing,
        fixtures::ts("2026-12-08T08:00:00Z"),
        vec![fixtures::create(ItemKind::Note, "Widget", &["home-lab"])],
    )
    .await;
    let (token, csrf) = login(&app).await;
    let (fresh, fresh_csrf) = step_up(&app, &token, &csrf).await;
    let down = app_with_store(
        &app,
        std::sync::Arc::new(HookedStore::new(app.store.clone(), |name| {
            if name == "recent_runs" {
                Hook::Fail(StoreError::Backend("the runs are down in this test".into()))
            } else {
                Hook::Pass
            }
        })),
    );
    let undone = send(
        &down.router,
        cookie_form(
            &fresh,
            Method::POST,
            &format!("/log/{run}/undo"),
            &form_body(&[("csrf", &fresh_csrf)]),
        ),
    )
    .await;
    assert_eq!(undone.status(), StatusCode::SEE_OTHER);
    assert_eq!(
        undone.headers()[LOCATION],
        format!("/log/{run}?done=1&lowered=unknown")
    );
}

/// 25. The flash text comes from fixed strings: `?done=<script>` shows no
///     flash and echoes nothing; digits show the counted sentence.
#[tokio::test]
async fn the_flash_text_comes_from_fixed_strings() {
    let app = app().await;
    let (run, _items) = applied(
        &app,
        RunKind::Filing,
        fixtures::ts("2026-12-08T08:00:00Z"),
        vec![fixtures::create(ItemKind::Note, "Widget", &["home-lab"])],
    )
    .await;
    let (token, _csrf) = login(&app).await;
    let text = page(&app, &token, &format!("/log/{run}?done=%3Cscript%3E")).await;
    assert!(!text.contains("class=\"flash\""), "{text}");
    assert!(!text.contains("<script>"), "{text}");
    let text = page(&app, &token, &format!("/log/{run}?done=3")).await;
    assert!(text.contains("3 changes undone."), "{text}");
}

/// 26. An unknown change id — or a missing `run` field — is the plain 404,
///     checked before the undo call (the store would answer `Conflict`).
#[tokio::test]
async fn an_unknown_change_is_404() {
    let app = app().await;
    let (run, _items) = applied(
        &app,
        RunKind::Filing,
        fixtures::ts("2026-12-08T08:00:00Z"),
        vec![fixtures::create(ItemKind::Note, "Widget", &["home-lab"])],
    )
    .await;
    let (token, csrf) = login(&app).await;
    let unknown = ChangeId::new();
    let response = send(
        &app.router,
        cookie_form(
            &token,
            Method::POST,
            &format!("/log/change/{unknown}/undo"),
            &form_body(&[("csrf", &csrf), ("run", &run.to_string())]),
        ),
    )
    .await;
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    let text = body_text(response).await;
    assert!(text.contains("Page not found"), "{text}");
    let response = send(
        &app.router,
        cookie_form(
            &token,
            Method::POST,
            &format!("/log/change/{unknown}/undo"),
            &form_body(&[("csrf", &csrf)]),
        ),
    )
    .await;
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
}

/// 27. An unknown run is the plain 404 even with a fresh step-up: the
///     existence check comes after the step-up and before the call.
#[tokio::test]
async fn an_unknown_run_undo_is_404_even_with_step_up() {
    let app = app().await;
    let (token, csrf) = login(&app).await;
    let (fresh, fresh_csrf) = step_up(&app, &token, &csrf).await;
    let unknown = RunId::new();
    let response = send(
        &app.router,
        cookie_form(
            &fresh,
            Method::POST,
            &format!("/log/{unknown}/undo"),
            &form_body(&[("csrf", &fresh_csrf)]),
        ),
    )
    .await;
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    let text = body_text(response).await;
    assert!(text.contains("Page not found"), "{text}");
}

/// 28. A change that is not one of the named run's rows is the plain 404:
///     the row belongs to another run.
#[tokio::test]
async fn a_change_that_is_not_in_the_named_run_is_404() {
    let app = app().await;
    let (first_run, _items) = applied(
        &app,
        RunKind::Filing,
        fixtures::ts("2026-12-08T08:00:00Z"),
        vec![fixtures::create(ItemKind::Note, "Widget", &["home-lab"])],
    )
    .await;
    let change = change_ids(&app, first_run).await[0];
    let (other, _items) = applied(
        &app,
        RunKind::Tidy,
        fixtures::ts("2026-12-08T09:00:00Z"),
        vec![fixtures::create(ItemKind::Note, "Gadget", &["home-lab"])],
    )
    .await;
    let (token, csrf) = login(&app).await;
    let response = send(
        &app.router,
        cookie_form(
            &token,
            Method::POST,
            &format!("/log/change/{change}/undo"),
            &form_body(&[("csrf", &csrf), ("run", &other.to_string())]),
        ),
    )
    .await;
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
}

/// 29. A row hidden by the sensitivity rule still carries its undo button,
///     and the undo works: the sensitive item is removed, the row stays hidden.
#[tokio::test]
async fn a_hidden_row_can_still_be_undone() {
    let app = app().await;
    let (run, items) = applied(
        &app,
        RunKind::Filing,
        fixtures::ts("2026-12-08T08:00:00Z"),
        vec![sensitive_create("secret title", "secret reason")],
    )
    .await;
    let item = items[0].expect("the create made an item");
    let change = app
        .store
        .run_changes(run)
        .await
        .expect("the rows read")
        .first()
        .expect("the run has a row")
        .id;
    let (token, csrf) = login(&app).await;
    let text = page(&app, &token, &format!("/log/{run}")).await;
    assert!(text.contains("[sensitive — hidden]"), "{text}");
    assert!(
        text.contains(&format!("action=\"/log/change/{change}/undo\"")),
        "{text}"
    );
    let response = send(
        &app.router,
        cookie_form(
            &token,
            Method::POST,
            &format!("/log/change/{change}/undo"),
            &form_body(&[("csrf", &csrf), ("run", &run.to_string())]),
        ),
    )
    .await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    assert_eq!(response.headers()[LOCATION], format!("/log/{run}?done=1"));
    let removed = app
        .store
        .item(item)
        .await
        .expect("the item reads")
        .expect("items are never hard-deleted");
    assert_eq!(removed.status, ItemStatus::Removed, "{}", removed.title);
}

/// 30. Undoing one change twice answers `?done=already` — the store's
///     `Conflict`, never a 500 (a store failure cannot be injected into the
///     memory store, so this is the conflict path the handler owns).
#[tokio::test]
async fn a_conflict_is_not_a_500() {
    let app = app().await;
    let (run, _items) = applied(
        &app,
        RunKind::Filing,
        fixtures::ts("2026-12-08T08:00:00Z"),
        vec![fixtures::create(ItemKind::Note, "Widget", &["home-lab"])],
    )
    .await;
    let change = app
        .store
        .run_changes(run)
        .await
        .expect("the rows read")
        .first()
        .expect("the run has a row")
        .id;
    let (token, csrf) = login(&app).await;
    for _ in 0..2 {
        let response = send(
            &app.router,
            cookie_form(
                &token,
                Method::POST,
                &format!("/log/change/{change}/undo"),
                &form_body(&[("csrf", &csrf), ("run", &run.to_string())]),
            ),
        )
        .await;
        assert_eq!(response.status(), StatusCode::SEE_OTHER);
    }
    let last = send(
        &app.router,
        cookie_form(
            &token,
            Method::POST,
            &format!("/log/change/{change}/undo"),
            &form_body(&[("csrf", &csrf), ("run", &run.to_string())]),
        ),
    )
    .await;
    assert_eq!(last.headers()[LOCATION], format!("/log/{run}?done=already"));
}

/// 31. An undone row carries no undo button; the run's other row keeps its,
///     and the whole-run button stands only while two or more rows are left.
#[tokio::test]
async fn an_undone_change_has_no_undo_button() {
    let app = app().await;
    let (run, _items) = applied(
        &app,
        RunKind::Filing,
        fixtures::ts("2026-12-08T08:00:00Z"),
        vec![
            fixtures::create(ItemKind::Note, "One", &["home-lab"]),
            fixtures::create(ItemKind::Note, "Two", &["home-lab"]),
        ],
    )
    .await;
    let changes = change_ids(&app, run).await;
    let (token, csrf) = login(&app).await;
    let before = page(&app, &token, &format!("/log/{run}")).await;
    assert_eq!(before.matches("class=\"row-undo\"").count(), 2, "{before}");
    let response = send(
        &app.router,
        cookie_form(
            &token,
            Method::POST,
            &format!("/log/change/{}/undo", changes[0]),
            &form_body(&[("csrf", &csrf), ("run", &run.to_string())]),
        ),
    )
    .await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    let after = page(&app, &token, &format!("/log/{run}")).await;
    assert_eq!(after.matches("class=\"row-undo\"").count(), 1, "{after}");
    // one change left — the row carries its own undo, the
    // whole-run button does not stand.
    assert!(!after.contains("Undo all"), "{after}");
}

/// 32. The run page links item ids to their pages: an `Update`
///     row's About cell carries `href="/items/<id>"`; a hidden row has no
///     item link.
#[tokio::test]
async fn the_run_page_links_item_ids_to_their_pages() {
    let app = app().await;
    let (_first, items) = applied(
        &app,
        RunKind::Filing,
        fixtures::ts("2026-12-08T08:00:00Z"),
        vec![fixtures::create(ItemKind::Note, "Widget", &["home-lab"])],
    )
    .await;
    let item = items[0].expect("the create made an item");
    let (second, _) = applied(
        &app,
        RunKind::User,
        fixtures::ts("2026-12-08T09:00:00Z"),
        vec![ChangeOp::Update {
            id: item,
            patch: ItemPatch {
                title: Some("Gadget".into()),
                ..Default::default()
            },
            reason: "renamed".into(),
        }],
    )
    .await;
    let (secret, secret_items) = applied(
        &app,
        RunKind::Filing,
        fixtures::ts("2026-12-08T10:00:00Z"),
        vec![sensitive_create("secret title", "secret reason")],
    )
    .await;
    let secret_item = secret_items[0].expect("the create made an item");
    let (token, _csrf) = login(&app).await;
    let text = page(&app, &token, &format!("/log/{second}")).await;
    assert!(text.contains(&format!("href=\"/items/{item}\"")), "{text}");
    let secret_text = page(&app, &token, &format!("/log/{secret}")).await;
    assert!(!secret_text.contains("href=\"/items/"), "{secret_text}");
    assert!(
        !secret_text.contains(&format!("href=\"/items/{secret_item}\"")),
        "{secret_text}"
    );
}

/// a waits_for link's reason is written from the target's title, so a
/// link to a sensitive end hides its reason with the switch off — the run page
/// holds the marker and none of the title — and shows it with the switch on.
/// The two items are created in an earlier run and the link in a run of its
/// own, so only the link row can name the title.
#[tokio::test]
async fn a_link_reason_is_hidden_when_the_other_end_is_sensitive() {
    let app = app().await;
    let (_first, items) = applied(
        &app,
        RunKind::Filing,
        fixtures::ts("2026-12-08T08:00:00Z"),
        vec![
            fixtures::create(ItemKind::Task, "Finish the move", &[]),
            sensitive_titled(ItemKind::Note, "secret mini pc"),
        ],
    )
    .await;
    let task = items[0].expect("the first op made the task");
    let secret = items[1].expect("the second op made the note");
    let (link_run, _) = applied(
        &app,
        RunKind::Filing,
        fixtures::ts("2026-12-08T09:00:00Z"),
        vec![ChangeOp::Link {
            from: ItemRef::Existing(task),
            to: ItemRef::Existing(secret),
            relation: Relation::WaitsFor,
            reason: "Finish the move waits for secret mini pc".into(),
        }],
    )
    .await;
    let (token, csrf) = login(&app).await;
    let text = page(&app, &token, &format!("/log/{link_run}")).await;
    assert!(!text.contains("secret mini pc"), "{text}");
    assert!(text.contains("[sensitive — hidden]"), "{text}");
    // The rest of the row with its visible from item stays.
    assert!(text.contains("Finish the move"), "{text}");
    turn_sensitive_on(&app, &token, &csrf).await;
    let shown = page(&app, &token, &format!("/log/{link_run}")).await;
    assert!(
        shown.contains("Finish the move waits for secret mini pc"),
        "{shown}"
    );
}

/// a link between two normal items shows its reason — the rule is about
/// the ends' levels, not about links as such.
#[tokio::test]
async fn a_link_reason_between_normal_items_shows() {
    let app = app().await;
    let (_first, items) = applied(
        &app,
        RunKind::Filing,
        fixtures::ts("2026-12-08T08:00:00Z"),
        vec![
            fixtures::create(ItemKind::Note, "Gift idea", &[]),
            fixtures::create(ItemKind::Person, "Marta", &[]),
        ],
    )
    .await;
    let note = items[0].expect("the first op made the note");
    let person = items[1].expect("the second op made the person");
    let (link_run, _) = applied(
        &app,
        RunKind::Filing,
        fixtures::ts("2026-12-08T09:00:00Z"),
        vec![ChangeOp::Link {
            from: ItemRef::Existing(note),
            to: ItemRef::Existing(person),
            relation: Relation::About,
            reason: "the gift idea is about Marta".into(),
        }],
    )
    .await;
    let (token, _csrf) = login(&app).await;
    let text = page(&app, &token, &format!("/log/{link_run}")).await;
    assert!(text.contains("the gift idea is about Marta"), "{text}");
    assert!(!text.contains("[sensitive — hidden]"), "{text}");
}

/// the undo run's rows repeat the changed row's op and reason, so the
/// undo run's own page hides the link reason the same way.
#[tokio::test]
async fn the_undo_run_page_hides_a_link_reason_to_a_sensitive_end() {
    let app = app().await;
    let (_first, items) = applied(
        &app,
        RunKind::Filing,
        fixtures::ts("2026-12-08T08:00:00Z"),
        vec![
            fixtures::create(ItemKind::Task, "Finish the move", &[]),
            sensitive_titled(ItemKind::Note, "secret mini pc"),
        ],
    )
    .await;
    let task = items[0].expect("the first op made the task");
    let secret = items[1].expect("the second op made the note");
    let (link_run, _) = applied(
        &app,
        RunKind::Filing,
        fixtures::ts("2026-12-08T09:00:00Z"),
        vec![ChangeOp::Link {
            from: ItemRef::Existing(task),
            to: ItemRef::Existing(secret),
            relation: Relation::WaitsFor,
            reason: "Finish the move waits for secret mini pc".into(),
        }],
    )
    .await;
    let change = change_ids(&app, link_run)
        .await
        .first()
        .copied()
        .expect("the link wrote a row");
    let (token, csrf) = login(&app).await;
    let response = send(
        &app.router,
        cookie_form(
            &token,
            Method::POST,
            &format!("/log/change/{change}/undo"),
            &form_body(&[("csrf", &csrf), ("run", &link_run.to_string())]),
        ),
    )
    .await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    // The undo run is the newest run the log lists.
    let list = page(&app, &token, "/log").await;
    let undo_run = list
        .split_once("href=\"/log/")
        .expect("the log lists runs")
        .1
        .split_once('"')
        .expect("the run link closes")
        .0
        .to_string();
    let text = page(&app, &token, &format!("/log/{undo_run}")).await;
    assert!(!text.contains("secret mini pc"), "{text}");
    assert!(text.contains("[sensitive — hidden]"), "{text}");
}

/// an update moving a normal item to a sensitive project hides its
/// reason — on the run page and in the item's history — with the switch off,
/// and shows it with it on.
#[tokio::test]
async fn an_update_to_a_sensitive_project_hides_its_reason() {
    let app = app().await;
    let (_first, items) = applied(
        &app,
        RunKind::Filing,
        fixtures::ts("2026-12-08T08:00:00Z"),
        vec![
            sensitive_titled(ItemKind::Project, "secret project"),
            fixtures::create(ItemKind::Note, "plain note", &[]),
        ],
    )
    .await;
    let secret_project = items[0].expect("the first op made the project");
    let note = items[1].expect("the second op made the note");
    let (update_run, _) = applied(
        &app,
        RunKind::User,
        fixtures::ts("2026-12-08T09:00:00Z"),
        vec![ChangeOp::Update {
            id: note,
            patch: ItemPatch {
                project: Some(Some(ItemRef::Existing(secret_project))),
                ..Default::default()
            },
            reason: "moved to secret project".into(),
        }],
    )
    .await;
    let (token, csrf) = login(&app).await;
    let text = page(&app, &token, &format!("/log/{update_run}")).await;
    assert!(!text.contains("secret project"), "{text}");
    assert!(text.contains("[sensitive — hidden]"), "{text}");
    let item_page = page(&app, &token, &format!("/items/{note}")).await;
    assert!(
        !item_page.contains("moved to secret project"),
        "{item_page}"
    );
    assert!(item_page.contains("[sensitive — hidden]"), "{item_page}");
    turn_sensitive_on(&app, &token, &csrf).await;
    let shown = page(&app, &token, &format!("/log/{update_run}")).await;
    assert!(shown.contains("moved to secret project"), "{shown}");
    let shown_item = page(&app, &token, &format!("/items/{note}")).await;
    assert!(
        shown_item.contains("moved to secret project"),
        "{shown_item}"
    );
}

/// an update moving a normal item to a sensitive person hides its
/// reason the same way — on the run page and in the item's history.
#[tokio::test]
async fn an_update_to_a_sensitive_person_hides_its_reason() {
    let app = app().await;
    let (_first, items) = applied(
        &app,
        RunKind::Filing,
        fixtures::ts("2026-12-08T08:00:00Z"),
        vec![
            sensitive_titled(ItemKind::Person, "secret person"),
            fixtures::create(ItemKind::Note, "plain note", &[]),
        ],
    )
    .await;
    let secret_person = items[0].expect("the first op made the person");
    let note = items[1].expect("the second op made the note");
    let (update_run, _) = applied(
        &app,
        RunKind::User,
        fixtures::ts("2026-12-08T09:00:00Z"),
        vec![ChangeOp::Update {
            id: note,
            patch: ItemPatch {
                person: Some(Some(ItemRef::Existing(secret_person))),
                ..Default::default()
            },
            reason: "moved to secret person".into(),
        }],
    )
    .await;
    let (token, csrf) = login(&app).await;
    let text = page(&app, &token, &format!("/log/{update_run}")).await;
    assert!(!text.contains("secret person"), "{text}");
    assert!(text.contains("[sensitive — hidden]"), "{text}");
    let item_page = page(&app, &token, &format!("/items/{note}")).await;
    assert!(!item_page.contains("moved to secret person"), "{item_page}");
    assert!(item_page.contains("[sensitive — hidden]"), "{item_page}");
    turn_sensitive_on(&app, &token, &csrf).await;
    let shown = page(&app, &token, &format!("/log/{update_run}")).await;
    assert!(shown.contains("moved to secret person"), "{shown}");
    let shown_item = page(&app, &token, &format!("/items/{note}")).await;
    assert!(
        shown_item.contains("moved to secret person"),
        "{shown_item}"
    );
}

/// an update to a normal project still shows its reason — the rule
/// hides only what the session may not see.
#[tokio::test]
async fn an_update_to_a_normal_project_shows_its_reason() {
    let app = app().await;
    let (_first, items) = applied(
        &app,
        RunKind::Filing,
        fixtures::ts("2026-12-08T08:00:00Z"),
        vec![
            fixtures::create(ItemKind::Project, "home lab", &[]),
            fixtures::create(ItemKind::Note, "plain note", &[]),
        ],
    )
    .await;
    let project = items[0].expect("the first op made the project");
    let note = items[1].expect("the second op made the note");
    let (update_run, _) = applied(
        &app,
        RunKind::User,
        fixtures::ts("2026-12-08T09:00:00Z"),
        vec![ChangeOp::Update {
            id: note,
            patch: ItemPatch {
                project: Some(Some(ItemRef::Existing(project))),
                ..Default::default()
            },
            reason: "moved to home lab".into(),
        }],
    )
    .await;
    let (token, _csrf) = login(&app).await;
    let text = page(&app, &token, &format!("/log/{update_run}")).await;
    assert!(text.contains("moved to home lab"), "{text}");
    assert!(!text.contains("[sensitive — hidden]"), "{text}");
}

/// the before-image's old project or person hides the reason too when
/// the patch moves one of them — moving away from a sensitive project to a
/// normal one hides the reason that names the old one.
#[tokio::test]
async fn an_update_away_from_a_sensitive_project_hides_its_reason() {
    let app = app().await;
    let (_first, items) = applied(
        &app,
        RunKind::Filing,
        fixtures::ts("2026-12-08T08:00:00Z"),
        vec![
            sensitive_titled(ItemKind::Project, "secret project"),
            fixtures::create(ItemKind::Project, "home lab", &[]),
            fixtures::create(ItemKind::Note, "plain note", &[]),
        ],
    )
    .await;
    let secret_project = items[0].expect("the first op made the secret project");
    let normal_project = items[1].expect("the second op made the project");
    let note = items[2].expect("the third op made the note");
    let (_mid, _) = applied(
        &app,
        RunKind::User,
        fixtures::ts("2026-12-08T09:00:00Z"),
        vec![ChangeOp::Update {
            id: note,
            patch: ItemPatch {
                project: Some(Some(ItemRef::Existing(secret_project))),
                ..Default::default()
            },
            reason: "first move".into(),
        }],
    )
    .await;
    let (away_run, _) = applied(
        &app,
        RunKind::User,
        fixtures::ts("2026-12-08T10:00:00Z"),
        vec![ChangeOp::Update {
            id: note,
            patch: ItemPatch {
                project: Some(Some(ItemRef::Existing(normal_project))),
                ..Default::default()
            },
            reason: "moved from secret project".into(),
        }],
    )
    .await;
    let (token, csrf) = login(&app).await;
    let text = page(&app, &token, &format!("/log/{away_run}")).await;
    assert!(!text.contains("moved from secret project"), "{text}");
    assert!(text.contains("[sensitive — hidden]"), "{text}");
    let item_page = page(&app, &token, &format!("/items/{note}")).await;
    assert!(
        !item_page.contains("moved from secret project"),
        "{item_page}"
    );
    turn_sensitive_on(&app, &token, &csrf).await;
    let shown = page(&app, &token, &format!("/log/{away_run}")).await;
    assert!(shown.contains("moved from secret project"), "{shown}");
}

/// a create whose draft points at a sensitive project hides its reason
/// — the draft's project is named by the op, and the reason can name its
/// title. The item page's history hides it the same way.
#[tokio::test]
async fn a_create_pointing_at_a_sensitive_project_hides_its_reason() {
    let app = app().await;
    let (_first, items) = applied(
        &app,
        RunKind::Filing,
        fixtures::ts("2026-12-08T08:00:00Z"),
        vec![sensitive_titled(ItemKind::Project, "secret project")],
    )
    .await;
    let secret_project = items[0].expect("the first op made the project");
    let mut draft = ItemDraft::new(ItemKind::Note, "plain note");
    draft.project = Some(ItemRef::Existing(secret_project));
    let (create_run, created) = applied(
        &app,
        RunKind::Filing,
        fixtures::ts("2026-12-08T09:00:00Z"),
        vec![ChangeOp::Create {
            draft,
            reason: "note for secret project".into(),
        }],
    )
    .await;
    let note = created[0].expect("the create made the note");
    let (token, csrf) = login(&app).await;
    let text = page(&app, &token, &format!("/log/{create_run}")).await;
    assert!(!text.contains("secret project"), "{text}");
    assert!(text.contains("[sensitive — hidden]"), "{text}");
    assert!(text.contains("plain note"), "{text}");
    let item_page = page(&app, &token, &format!("/items/{note}")).await;
    assert!(
        !item_page.contains("note for secret project"),
        "{item_page}"
    );
    turn_sensitive_on(&app, &token, &csrf).await;
    let shown = page(&app, &token, &format!("/log/{create_run}")).await;
    assert!(shown.contains("note for secret project"), "{shown}");
}

/// a SetOwner naming a sensitive person hides its reason — the row has
/// no item of its own, so the user's level is the only check.
#[tokio::test]
async fn a_set_owner_naming_a_sensitive_person_hides_its_reason() {
    let app = app().await;
    let (_first, items) = applied(
        &app,
        RunKind::Filing,
        fixtures::ts("2026-12-08T08:00:00Z"),
        vec![sensitive_titled(ItemKind::Person, "secret person")],
    )
    .await;
    let secret_person = items[0].expect("the first op made the person");
    let (owner_run, _) = applied(
        &app,
        RunKind::Filing,
        fixtures::ts("2026-12-08T09:00:00Z"),
        vec![ChangeOp::SetOwner {
            owner: ItemRef::Existing(secret_person),
            reason: "the owner is secret person".into(),
        }],
    )
    .await;
    let (token, csrf) = login(&app).await;
    let text = page(&app, &token, &format!("/log/{owner_run}")).await;
    assert!(!text.contains("secret person"), "{text}");
    assert!(text.contains("[sensitive — hidden]"), "{text}");
    turn_sensitive_on(&app, &token, &csrf).await;
    let shown = page(&app, &token, &format!("/log/{owner_run}")).await;
    assert!(shown.contains("the owner is secret person"), "{shown}");
}

/// Undo one change of `run` over HTTP: `303` back to the run.
async fn undo(app: &App, token: &str, csrf: &str, change: ChangeId, run: RunId) {
    let response = send(
        &app.router,
        cookie_form(
            token,
            Method::POST,
            &format!("/log/change/{change}/undo"),
            &form_body(&[("csrf", csrf), ("run", &run.to_string())]),
        ),
    )
    .await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
}

/// The run ids a log list links to, newest first.
fn run_hrefs(text: &str) -> Vec<String> {
    let mut ids = Vec::new();
    let mut rest = text;
    while let Some((_head, tail)) = rest.split_once("href=\"/log/") {
        let (id, after) = tail.split_once('"').expect("the run link closes");
        ids.push(id.to_string());
        rest = after;
    }
    ids
}

/// an undo row copies the op, but its image is the item just
/// before the undo — the old sensitive project is nowhere in it — so the undo
/// run's page and the item's history hide the reason with the switch off and
/// show it with it on; an undo of a title-only change keeps its reason.
#[tokio::test]
async fn an_undo_of_a_project_move_hides_its_reason_until_the_switch_is_on() {
    let app = app().await;
    let (_first, items) = applied(
        &app,
        RunKind::Filing,
        fixtures::ts("2026-12-08T08:00:00Z"),
        vec![
            sensitive_titled(ItemKind::Project, "secret project"),
            fixtures::create(ItemKind::Project, "home lab", &[]),
            fixtures::create(ItemKind::Note, "plain note", &[]),
            fixtures::create(ItemKind::Note, "title note", &[]),
        ],
    )
    .await;
    let secret_project = items[0].expect("the first op made the secret project");
    let home = items[1].expect("the second op made the project");
    let note = items[2].expect("the third op made the note");
    let title_note = items[3].expect("the fourth op made the note");
    let (_mid, _) = applied(
        &app,
        RunKind::User,
        fixtures::ts("2026-12-08T09:00:00Z"),
        vec![ChangeOp::Update {
            id: note,
            patch: ItemPatch {
                project: Some(Some(ItemRef::Existing(secret_project))),
                ..Default::default()
            },
            reason: "first move".into(),
        }],
    )
    .await;
    let (away_run, _) = applied(
        &app,
        RunKind::User,
        fixtures::ts("2026-12-08T09:30:00Z"),
        vec![ChangeOp::Update {
            id: note,
            patch: ItemPatch {
                project: Some(Some(ItemRef::Existing(home))),
                ..Default::default()
            },
            reason: "moved from secret project".into(),
        }],
    )
    .await;
    let away_change = change_ids(&app, away_run)
        .await
        .first()
        .copied()
        .expect("the move wrote a row");
    let (token, csrf) = login(&app).await;
    undo(&app, &token, &csrf, away_change, away_run).await;
    app.clock.advance(SignedDuration::from_secs(60));
    let (rename_run, _) = applied(
        &app,
        RunKind::User,
        fixtures::ts("2026-12-08T09:45:00Z"),
        vec![ChangeOp::Update {
            id: title_note,
            patch: ItemPatch {
                title: Some("renamed note".into()),
                ..Default::default()
            },
            reason: "renamed by hand".into(),
        }],
    )
    .await;
    let rename_change = change_ids(&app, rename_run)
        .await
        .first()
        .copied()
        .expect("the rename wrote a row");
    undo(&app, &token, &csrf, rename_change, rename_run).await;
    // The two undo runs are the newest: the title-only one first — its reason
    // stays — and the project-move one second — its reason hides.
    let runs = run_hrefs(&page(&app, &token, "/log").await);
    let title_undo = page(&app, &token, &format!("/log/{}", runs[0])).await;
    assert!(title_undo.contains("renamed by hand"), "{title_undo}");
    assert!(!title_undo.contains("[sensitive — hidden]"), "{title_undo}");
    let move_undo = page(&app, &token, &format!("/log/{}", runs[1])).await;
    assert!(
        !move_undo.contains("moved from secret project"),
        "{move_undo}"
    );
    assert!(move_undo.contains("[sensitive — hidden]"), "{move_undo}");
    let item_page = page(&app, &token, &format!("/items/{note}")).await;
    assert!(
        !item_page.contains("moved from secret project"),
        "{item_page}"
    );
    assert!(item_page.contains("[sensitive — hidden]"), "{item_page}");
    turn_sensitive_on(&app, &token, &csrf).await;
    let shown = page(&app, &token, &format!("/log/{}", runs[1])).await;
    assert!(shown.contains("moved from secret project"), "{shown}");
    let shown_item = page(&app, &token, &format!("/items/{note}")).await;
    assert!(
        shown_item.contains("moved from secret project"),
        "{shown_item}"
    );
}

/// a page of level normal about a sensitive person — the
/// question is built from the person's title — hides the row's details and
/// reason with the switch off, both with it on: the `CreatePage` row and the
/// `UpdatePage` row alike.
#[tokio::test]
async fn a_page_row_hides_its_question_and_reason_about_a_sensitive_person() {
    let app = app().await;
    let (_first, items) = applied(
        &app,
        RunKind::Filing,
        fixtures::ts("2026-12-08T08:00:00Z"),
        vec![sensitive_titled(ItemKind::Person, "secret person")],
    )
    .await;
    let secret_person = items[0].expect("the first op made the person");
    let (create_run, _) = applied(
        &app,
        RunKind::Page,
        fixtures::ts("2026-12-08T09:00:00Z"),
        vec![ChangeOp::CreatePage {
            question: "What does secret person say?".into(),
            scope: PageScope::Person {
                item: secret_person,
            },
            built_in: None,
            sensitivity: Sensitivity::Normal,
            reason: "a page about secret person".into(),
        }],
    )
    .await;
    let page_id = app
        .store
        .list_pages(false)
        .await
        .expect("the pages read")
        .first()
        .expect("the create made one")
        .id;
    let (update_run, _) = applied(
        &app,
        RunKind::Page,
        fixtures::ts("2026-12-08T09:30:00Z"),
        vec![ChangeOp::UpdatePage {
            id: page_id,
            question: Some("What does secret person say?".into()),
            sections: vec![PageSection {
                name: "Words".into(),
                blocks: vec![PageBlock::new(
                    "secret person said the move is on",
                    vec![secret_person],
                )],
            }],
            sensitivity: Sensitivity::Normal,
            archived: false,
            refreshed_at: None,
            reason: "filled in for secret person".into(),
        }],
    )
    .await;
    let (token, csrf) = login(&app).await;
    let create_text = page(&app, &token, &format!("/log/{create_run}")).await;
    assert!(!create_text.contains("secret person"), "{create_text}");
    assert!(
        create_text.contains("[sensitive — hidden]"),
        "{create_text}"
    );
    let update_text = page(&app, &token, &format!("/log/{update_run}")).await;
    assert!(!update_text.contains("secret person"), "{update_text}");
    assert!(
        !update_text.contains("said the move is on"),
        "{update_text}"
    );
    assert!(
        update_text.contains("[sensitive — hidden]"),
        "{update_text}"
    );
    turn_sensitive_on(&app, &token, &csrf).await;
    let create_shown = page(&app, &token, &format!("/log/{create_run}")).await;
    assert!(
        create_shown.contains("What does secret person say?"),
        "{create_shown}"
    );
    assert!(
        create_shown.contains("a page about secret person"),
        "{create_shown}"
    );
    let update_shown = page(&app, &token, &format!("/log/{update_run}")).await;
    assert!(
        update_shown.contains("said the move is on"),
        "{update_shown}"
    );
    assert!(
        update_shown.contains("filled in for secret person"),
        "{update_shown}"
    );
}

/// a page citing one sensitive item in a block — its scope a
/// plain question — hides the row's details and reason with the switch off,
/// both with it on.
#[tokio::test]
async fn a_page_row_hides_when_a_cited_item_is_sensitive() {
    let app = app().await;
    let (_first, items) = applied(
        &app,
        RunKind::Filing,
        fixtures::ts("2026-12-08T08:00:00Z"),
        vec![
            sensitive_titled(ItemKind::Note, "secret note"),
            fixtures::create(ItemKind::Note, "plain note", &[]),
        ],
    )
    .await;
    let secret_note = items[0].expect("the first op made the secret note");
    let plain_note = items[1].expect("the second op made the note");
    let (create_run, _) = applied(
        &app,
        RunKind::Page,
        fixtures::ts("2026-12-08T09:00:00Z"),
        vec![ChangeOp::CreatePage {
            question: "What is true?".into(),
            scope: PageScope::Query {
                text: "what is true".into(),
            },
            built_in: None,
            sensitivity: Sensitivity::Normal,
            reason: "asked in the owner's words".into(),
        }],
    )
    .await;
    let page_id = app
        .store
        .list_pages(false)
        .await
        .expect("the pages read")
        .first()
        .expect("the create made one")
        .id;
    let (update_run, _) = applied(
        &app,
        RunKind::Page,
        fixtures::ts("2026-12-08T09:30:00Z"),
        vec![ChangeOp::UpdatePage {
            id: page_id,
            question: Some("What is true?".into()),
            sections: vec![PageSection {
                name: "Truths".into(),
                blocks: vec![PageBlock::new(
                    "the move is on",
                    vec![secret_note, plain_note],
                )],
            }],
            sensitivity: Sensitivity::Normal,
            archived: false,
            refreshed_at: None,
            reason: "filled in from the notes".into(),
        }],
    )
    .await;
    let (token, csrf) = login(&app).await;
    // 1: the citation raised the page, so the page is sensitive
    // now and BOTH rows hide with the switch off — the create row too.
    let create_text = page(&app, &token, &format!("/log/{create_run}")).await;
    assert!(
        create_text.contains(">A sensitive change<"),
        "{create_text}"
    );
    assert!(!create_text.contains("What is true?"), "{create_text}");
    assert!(
        !create_text.contains("asked in the owner's words"),
        "{create_text}"
    );
    let text = page(&app, &token, &format!("/log/{update_run}")).await;
    assert!(!text.contains("secret note"), "{text}");
    assert!(!text.contains("the move is on"), "{text}");
    assert!(text.contains("[sensitive — hidden]"), "{text}");
    turn_sensitive_on(&app, &token, &csrf).await;
    let shown = page(&app, &token, &format!("/log/{create_run}")).await;
    assert!(shown.contains("What is true?"), "{shown}");
    assert!(shown.contains("asked in the owner's words"), "{shown}");
    let shown = page(&app, &token, &format!("/log/{update_run}")).await;
    assert!(shown.contains("the move is on"), "{shown}");
    assert!(shown.contains("filled in from the notes"), "{shown}");
}

/// a page whose scope and citations are all normal shows as
/// today — the question, the section text and the reason with the switch off.
#[tokio::test]
async fn a_page_row_with_only_normal_items_shows_as_today() {
    let app = app().await;
    let (_first, items) = applied(
        &app,
        RunKind::Filing,
        fixtures::ts("2026-12-08T08:00:00Z"),
        vec![
            fixtures::create(ItemKind::Person, "Marta", &[]),
            fixtures::create(ItemKind::Note, "plain note", &[]),
        ],
    )
    .await;
    let marta = items[0].expect("the first op made the person");
    let plain_note = items[1].expect("the second op made the note");
    let (create_run, _) = applied(
        &app,
        RunKind::Page,
        fixtures::ts("2026-12-08T09:00:00Z"),
        vec![ChangeOp::CreatePage {
            question: "What does Marta say?".into(),
            scope: PageScope::Person { item: marta },
            built_in: None,
            sensitivity: Sensitivity::Normal,
            reason: "a page about Marta".into(),
        }],
    )
    .await;
    let page_id = app
        .store
        .list_pages(false)
        .await
        .expect("the pages read")
        .first()
        .expect("the create made one")
        .id;
    let (update_run, _) = applied(
        &app,
        RunKind::Page,
        fixtures::ts("2026-12-08T09:30:00Z"),
        vec![ChangeOp::UpdatePage {
            id: page_id,
            question: Some("What does Marta say?".into()),
            sections: vec![PageSection {
                name: "Words".into(),
                blocks: vec![PageBlock::new(
                    "Marta said the move is on",
                    vec![marta, plain_note],
                )],
            }],
            sensitivity: Sensitivity::Normal,
            archived: false,
            refreshed_at: None,
            reason: "filled in for Marta".into(),
        }],
    )
    .await;
    let (token, _csrf) = login(&app).await;
    let create_text = page(&app, &token, &format!("/log/{create_run}")).await;
    assert!(
        create_text.contains("What does Marta say?"),
        "{create_text}"
    );
    assert!(create_text.contains("a page about Marta"), "{create_text}");
    assert!(
        !create_text.contains("[sensitive — hidden]"),
        "{create_text}"
    );
    let update_text = page(&app, &token, &format!("/log/{update_run}")).await;
    assert!(
        update_text.contains("Marta said the move is on"),
        "{update_text}"
    );
    assert!(update_text.contains("filled in for Marta"), "{update_text}");
    assert!(
        !update_text.contains("[sensitive — hidden]"),
        "{update_text}"
    );
}

/// the image's person counts too — a move of the project hides
/// the reason while the image holds a sensitive person the session may not
/// see, and shows it with the switch on.
#[tokio::test]
async fn an_update_hides_its_reason_while_the_image_person_is_sensitive() {
    let app = app().await;
    let (_first, items) = applied(
        &app,
        RunKind::Filing,
        fixtures::ts("2026-12-08T08:00:00Z"),
        vec![
            sensitive_titled(ItemKind::Person, "secret person"),
            fixtures::create(ItemKind::Project, "home lab", &[]),
            fixtures::create(ItemKind::Note, "plain note", &[]),
        ],
    )
    .await;
    let secret_person = items[0].expect("the first op made the person");
    let home = items[1].expect("the second op made the project");
    let note = items[2].expect("the third op made the note");
    let (_mid, _) = applied(
        &app,
        RunKind::User,
        fixtures::ts("2026-12-08T09:00:00Z"),
        vec![ChangeOp::Update {
            id: note,
            patch: ItemPatch {
                person: Some(Some(ItemRef::Existing(secret_person))),
                ..Default::default()
            },
            reason: "for secret person".into(),
        }],
    )
    .await;
    let (move_run, _) = applied(
        &app,
        RunKind::User,
        fixtures::ts("2026-12-08T09:30:00Z"),
        vec![ChangeOp::Update {
            id: note,
            patch: ItemPatch {
                project: Some(Some(ItemRef::Existing(home))),
                ..Default::default()
            },
            reason: "moved to home lab".into(),
        }],
    )
    .await;
    let (token, csrf) = login(&app).await;
    let text = page(&app, &token, &format!("/log/{move_run}")).await;
    assert!(!text.contains("moved to home lab"), "{text}");
    assert!(text.contains("[sensitive — hidden]"), "{text}");
    turn_sensitive_on(&app, &token, &csrf).await;
    let shown = page(&app, &token, &format!("/log/{move_run}")).await;
    assert!(shown.contains("moved to home lab"), "{shown}");
}

/// a title-only update of an item that sits in a sensitive
/// project keeps its reason — the image check fires only when the patch moves
/// the project or person.
#[tokio::test]
async fn a_title_only_update_of_an_item_in_a_sensitive_project_keeps_its_reason() {
    let app = app().await;
    let (_first, items) = applied(
        &app,
        RunKind::Filing,
        fixtures::ts("2026-12-08T08:00:00Z"),
        vec![
            sensitive_titled(ItemKind::Project, "secret project"),
            fixtures::create(ItemKind::Note, "plain note", &[]),
        ],
    )
    .await;
    let secret_project = items[0].expect("the first op made the secret project");
    let note = items[1].expect("the second op made the note");
    let (_mid, _) = applied(
        &app,
        RunKind::User,
        fixtures::ts("2026-12-08T09:00:00Z"),
        vec![ChangeOp::Update {
            id: note,
            patch: ItemPatch {
                project: Some(Some(ItemRef::Existing(secret_project))),
                ..Default::default()
            },
            reason: "first move".into(),
        }],
    )
    .await;
    let (rename_run, _) = applied(
        &app,
        RunKind::User,
        fixtures::ts("2026-12-08T09:30:00Z"),
        vec![ChangeOp::Update {
            id: note,
            patch: ItemPatch {
                title: Some("renamed note".into()),
                ..Default::default()
            },
            reason: "renamed by hand".into(),
        }],
    )
    .await;
    let (token, _csrf) = login(&app).await;
    let text = page(&app, &token, &format!("/log/{rename_run}")).await;
    assert!(text.contains("renamed by hand"), "{text}");
    assert!(!text.contains("[sensitive — hidden]"), "{text}");
}

/// the image half of the page rule — a page about a sensitive
/// person, then an update whose question stays and whose blocks cite only a
/// normal item: the old question names the person, so the scope in the image
/// hides the row's details and reason with the switch off, both with it on.
#[tokio::test]
async fn a_page_update_hides_while_its_image_scope_is_sensitive() {
    let app = app().await;
    let (_first, items) = applied(
        &app,
        RunKind::Filing,
        fixtures::ts("2026-12-08T08:00:00Z"),
        vec![
            sensitive_titled(ItemKind::Person, "secret person"),
            fixtures::create(ItemKind::Note, "plain note", &[]),
        ],
    )
    .await;
    let secret_person = items[0].expect("the first op made the person");
    let plain_note = items[1].expect("the second op made the note");
    let (create_run, _) = applied(
        &app,
        RunKind::Page,
        fixtures::ts("2026-12-08T09:00:00Z"),
        vec![ChangeOp::CreatePage {
            question: "What does secret person say?".into(),
            scope: PageScope::Person {
                item: secret_person,
            },
            built_in: None,
            sensitivity: Sensitivity::Normal,
            reason: "a page about secret person".into(),
        }],
    )
    .await;
    let page_id = app
        .store
        .list_pages(false)
        .await
        .expect("the pages read")
        .first()
        .expect("the create made one")
        .id;
    let (update_run, _) = applied(
        &app,
        RunKind::Page,
        fixtures::ts("2026-12-08T09:30:00Z"),
        vec![ChangeOp::UpdatePage {
            id: page_id,
            question: None,
            sections: vec![PageSection {
                name: "Words".into(),
                blocks: vec![PageBlock::new("the move is on", vec![plain_note])],
            }],
            sensitivity: Sensitivity::Normal,
            archived: false,
            refreshed_at: None,
            reason: "filled in from the note".into(),
        }],
    )
    .await;
    let (token, csrf) = login(&app).await;
    let text = page(&app, &token, &format!("/log/{update_run}")).await;
    assert!(!text.contains("secret person"), "{text}");
    assert!(!text.contains("What does secret person say?"), "{text}");
    assert!(!text.contains("the move is on"), "{text}");
    assert!(text.contains("[sensitive — hidden]"), "{text}");
    // The create row named the person in its op too, and hides the same way.
    let create_text = page(&app, &token, &format!("/log/{create_run}")).await;
    assert!(!create_text.contains("secret person"), "{create_text}");
    turn_sensitive_on(&app, &token, &csrf).await;
    let shown = page(&app, &token, &format!("/log/{update_run}")).await;
    assert!(shown.contains("What does secret person say?"), "{shown}");
    assert!(shown.contains("the move is on"), "{shown}");
    assert!(shown.contains("filled in from the note"), "{shown}");
}

/// the image half again from the sections side — a topic page
/// whose earlier block cited a sensitive item, then an update replacing it
/// with a normal citation: the old text lives only in the image, so the image
/// hides the row with the switch off and shows it with it on.
#[tokio::test]
async fn a_page_update_hides_while_its_image_block_cites_a_sensitive_item() {
    let app = app().await;
    let (_first, items) = applied(
        &app,
        RunKind::Filing,
        fixtures::ts("2026-12-08T08:00:00Z"),
        vec![
            sensitive_titled(ItemKind::Note, "secret note"),
            fixtures::create(ItemKind::Note, "plain note", &[]),
        ],
    )
    .await;
    let secret_note = items[0].expect("the first op made the secret note");
    let plain_note = items[1].expect("the second op made the note");
    let (_created, _) = applied(
        &app,
        RunKind::Page,
        fixtures::ts("2026-12-08T09:00:00Z"),
        vec![ChangeOp::CreatePage {
            question: "What is true?".into(),
            scope: PageScope::Topic {
                topic: fixtures::topic("home-lab"),
            },
            built_in: None,
            sensitivity: Sensitivity::Normal,
            reason: "asked in the owner's words".into(),
        }],
    )
    .await;
    let page_id = app
        .store
        .list_pages(false)
        .await
        .expect("the pages read")
        .first()
        .expect("the create made one")
        .id;
    let (_filled, _) = applied(
        &app,
        RunKind::Page,
        fixtures::ts("2026-12-08T09:30:00Z"),
        vec![ChangeOp::UpdatePage {
            id: page_id,
            question: None,
            sections: vec![PageSection {
                name: "Truths".into(),
                blocks: vec![PageBlock::new("secret things", vec![secret_note])],
            }],
            sensitivity: Sensitivity::Normal,
            archived: false,
            refreshed_at: None,
            reason: "filled in from the secret note".into(),
        }],
    )
    .await;
    let (replace_run, _) = applied(
        &app,
        RunKind::Page,
        fixtures::ts("2026-12-08T10:00:00Z"),
        vec![ChangeOp::UpdatePage {
            id: page_id,
            question: None,
            sections: vec![PageSection {
                name: "Truths".into(),
                blocks: vec![PageBlock::new("the move is on", vec![plain_note])],
            }],
            sensitivity: Sensitivity::Normal,
            archived: false,
            refreshed_at: None,
            reason: "replaced from the note".into(),
        }],
    )
    .await;
    let (token, csrf) = login(&app).await;
    let text = page(&app, &token, &format!("/log/{replace_run}")).await;
    assert!(!text.contains("secret things"), "{text}");
    assert!(!text.contains("the move is on"), "{text}");
    assert!(text.contains("[sensitive — hidden]"), "{text}");
    turn_sensitive_on(&app, &token, &csrf).await;
    let shown = page(&app, &token, &format!("/log/{replace_run}")).await;
    assert!(shown.contains("secret things"), "{shown}");
    assert!(shown.contains("the move is on"), "{shown}");
    assert!(shown.contains("replaced from the note"), "{shown}");
}

/// the undo rule covers a move that sets only `person` — the
/// undo row hides its reason with the switch off, run page and history alike,
/// and shows it with the switch on.
#[tokio::test]
async fn an_undo_of_a_person_only_move_hides_its_reason_until_the_switch_is_on() {
    let app = app().await;
    let (_first, items) = applied(
        &app,
        RunKind::Filing,
        fixtures::ts("2026-12-08T08:00:00Z"),
        vec![
            sensitive_titled(ItemKind::Person, "secret person"),
            fixtures::create(ItemKind::Note, "plain note", &[]),
        ],
    )
    .await;
    let secret_person = items[0].expect("the first op made the person");
    let note = items[1].expect("the second op made the note");
    let (_mid, _) = applied(
        &app,
        RunKind::User,
        fixtures::ts("2026-12-08T09:00:00Z"),
        vec![ChangeOp::Update {
            id: note,
            patch: ItemPatch {
                person: Some(Some(ItemRef::Existing(secret_person))),
                ..Default::default()
            },
            reason: "for secret person".into(),
        }],
    )
    .await;
    let (away_run, _) = applied(
        &app,
        RunKind::User,
        fixtures::ts("2026-12-08T09:30:00Z"),
        vec![ChangeOp::Update {
            id: note,
            patch: ItemPatch {
                person: Some(None),
                ..Default::default()
            },
            reason: "moved away from secret person".into(),
        }],
    )
    .await;
    let away_change = change_ids(&app, away_run)
        .await
        .first()
        .copied()
        .expect("the move wrote a row");
    let (token, csrf) = login(&app).await;
    undo(&app, &token, &csrf, away_change, away_run).await;
    let runs = run_hrefs(&page(&app, &token, "/log").await);
    let undo_run = page(&app, &token, &format!("/log/{}", runs[0])).await;
    assert!(
        !undo_run.contains("moved away from secret person"),
        "{undo_run}"
    );
    assert!(undo_run.contains("[sensitive — hidden]"), "{undo_run}");
    let item_page = page(&app, &token, &format!("/items/{note}")).await;
    assert!(
        !item_page.contains("moved away from secret person"),
        "{item_page}"
    );
    assert!(item_page.contains("[sensitive — hidden]"), "{item_page}");
    turn_sensitive_on(&app, &token, &csrf).await;
    let shown = page(&app, &token, &format!("/log/{}", runs[0])).await;
    assert!(shown.contains("moved away from secret person"), "{shown}");
}

/// The flash's kind follows the meaning of `?done=`:
/// the count is a status with the hidden "Done:", `already` is a note with no
/// word and no role, and `changed` — with and without the blocking run — is a
/// warning with the hidden "Warning:".
#[tokio::test]
async fn the_flash_kinds_follow_the_done_value() {
    let app = app().await;
    let (run, _items) = applied(
        &app,
        RunKind::Filing,
        fixtures::ts("2026-12-08T08:00:00Z"),
        vec![fixtures::create(ItemKind::Note, "Widget", &["home-lab"])],
    )
    .await;
    let (token, _csrf) = login(&app).await;
    let count = page(&app, &token, &format!("/log/{run}?done=3")).await;
    assert!(
        count.contains("<div class=\"msg msg-ok\" role=\"status\">"),
        "{count}"
    );
    assert!(
        count.contains("<span class=\"msg-word\">Done:</span>"),
        "{count}"
    );
    let already = page(&app, &token, &format!("/log/{run}?done=already")).await;
    assert!(
        already.contains("<div class=\"msg msg-note\">"),
        "{already}"
    );
    assert!(!already.contains("msg-word"), "{already}");
    let blocking = RunId::new();
    let changed = page(
        &app,
        &token,
        &format!("/log/{run}?done=changed&run={blocking}"),
    )
    .await;
    assert!(
        changed.contains("<div class=\"msg msg-warn\" role=\"alert\">"),
        "{changed}"
    );
    assert!(
        changed.contains("<span class=\"msg-word\">Warning:</span>"),
        "{changed}"
    );
    let plain = page(&app, &token, &format!("/log/{run}?done=changed")).await;
    assert!(
        plain.contains("<div class=\"msg msg-warn\" role=\"alert\">"),
        "{plain}"
    );
    assert!(
        plain.contains("<span class=\"msg-word\">Warning:</span>"),
        "{plain}"
    );
}

/// an update names its changed fields with both values — up to
/// three "Label: old → new" lines from the op and its before image, the labels
/// from [`labels`](letopis_web::labels), the sentence joining them.
#[tokio::test]
async fn an_update_names_its_changed_fields_with_both_values() {
    let app = app().await;
    let mut draft = ItemDraft::new(ItemKind::Task, "Pay rent");
    draft.due = Some("2026-12-08".parse().expect("a date"));
    draft.topics = vec![fixtures::topic("home-lab")];
    let (_first, items) = applied(
        &app,
        RunKind::Filing,
        fixtures::ts("2026-12-08T08:00:00Z"),
        vec![ChangeOp::Create {
            draft,
            reason: "test".into(),
        }],
    )
    .await;
    let item = items[0].expect("the create made the task");
    let (second, _) = applied(
        &app,
        RunKind::User,
        fixtures::ts("2026-12-08T09:00:00Z"),
        vec![ChangeOp::Update {
            id: item,
            patch: ItemPatch {
                due: Some(Some("2026-12-11".parse().expect("a date"))),
                topics: Some(vec![fixtures::topic("car")]),
                ..Default::default()
            },
            reason: "moved".into(),
        }],
    )
    .await;
    let (token, _csrf) = login(&app).await;
    let text = page(&app, &token, &format!("/log/{second}")).await;
    // The two field lines carry both values, in the patch's own order (the label reads "Due").
    assert!(text.contains("Due: 2026-12-08 → 2026-12-11"), "{text}");
    assert!(text.contains("Topics: home-lab → car"), "{text}");
    // The sentence names them too, with the title link after " · ".
    assert!(
        text.contains("Changed the due date and the topics · <a href=\"/items/"),
        "{text}"
    );
}

/// b and d: the Due line carries its time on each side — the new
/// time from the patch, else the old one — and a field set to what it already
/// was reads no line, while the sentence still names the field.
#[tokio::test]
async fn the_due_line_carries_its_time_and_a_same_value_reads_no_line() {
    let app = app().await;
    let mut draft = ItemDraft::new(ItemKind::Task, "Pay rent");
    draft.due = Some("2026-12-08".parse().expect("a date"));
    draft.due_time = Some("10:00".parse().expect("a time"));
    let (_first, items) = applied(
        &app,
        RunKind::Filing,
        fixtures::ts("2026-12-08T08:00:00Z"),
        vec![ChangeOp::Create {
            draft,
            reason: "test".into(),
        }],
    )
    .await;
    let item = items[0].expect("the create made the task");
    let (second, _) = applied(
        &app,
        RunKind::User,
        fixtures::ts("2026-12-08T09:00:00Z"),
        vec![ChangeOp::Update {
            id: item,
            patch: ItemPatch {
                due: Some(Some("2026-12-11".parse().expect("a date"))),
                due_time: Some(Some("14:30".parse().expect("a time"))),
                ..Default::default()
            },
            reason: "moved".into(),
        }],
    )
    .await;
    let (token, _csrf) = login(&app).await;
    let text = page(&app, &token, &format!("/log/{second}")).await;
    // The time from the patch stands on both sides with their dates
    // (the old side keeps the OLD time).
    assert!(
        text.contains("Due: 2026-12-08 10:00 → 2026-12-11 14:30"),
        "{text}"
    );
    // A title set to what it already was: no line, the sentence still reads.
    let (third, _) = applied(
        &app,
        RunKind::User,
        fixtures::ts("2026-12-08T10:00:00Z"),
        vec![ChangeOp::Update {
            id: item,
            patch: ItemPatch {
                title: Some("Pay rent".into()),
                ..Default::default()
            },
            reason: "same".into(),
        }],
    )
    .await;
    let text = page(&app, &token, &format!("/log/{third}")).await;
    // A title set to what it already was: the one answer (6) —
    // no line and no "Renamed", the sentence reads "Changed".
    assert!(!text.contains("Title: Pay rent → Pay rent"), "{text}");
    assert!(text.contains("Changed · <a href=\"/items/"), "{text}");
}

/// 6: the change is decided on the UNCUT values — two links
/// differing only after letter 80 stand a line, though both read cut the same.
#[tokio::test]
async fn links_differing_only_after_the_cut_stand_a_line() {
    let app = app().await;
    let mut draft = ItemDraft::new(ItemKind::Note, "Widget");
    draft.url = Some(format!("{}b", "x".repeat(80)));
    let (_first, items) = applied(
        &app,
        RunKind::User,
        fixtures::ts("2026-12-08T08:00:00Z"),
        vec![ChangeOp::Create {
            draft,
            reason: "test".into(),
        }],
    )
    .await;
    let item = items[0].expect("the create made an item");
    let (change_run, _) = applied(
        &app,
        RunKind::User,
        fixtures::ts("2026-12-08T09:00:00Z"),
        vec![ChangeOp::Update {
            id: item,
            patch: ItemPatch {
                url: Some(Some(format!("{}a", "x".repeat(80)))),
                ..Default::default()
            },
            reason: "changed".into(),
        }],
    )
    .await;
    let (token, _csrf) = login(&app).await;
    let text = page(&app, &token, &format!("/log/{change_run}")).await;
    let block = field_lines_block(&text);
    assert!(
        block.contains(&format!("Link: {}… → {}…", "x".repeat(80), "x".repeat(80))),
        "{block}"
    );
}

/// a: an engine's marks stand in no line and no sentence — a
/// filing's raised sensitivity and a dormant flip read "Changed", the marks
/// live in the raw details — while an owner's own level change reads "Changed
/// who may see it", never the levels themselves.
#[tokio::test]
async fn the_engine_marks_read_changed_and_the_owner_level_reads_who_may_see_it() {
    let app = app().await;
    let (_first, items) = applied(
        &app,
        RunKind::User,
        fixtures::ts("2026-12-08T08:00:00Z"),
        vec![fixtures::create(ItemKind::Note, "Widget", &[])],
    )
    .await;
    let item = items[0].expect("the create made an item");
    let (token, _csrf) = login(&app).await;
    // An engine's dormant flip: "Changed", no line, the mark in Raw details.
    let (dormant, _) = applied(
        &app,
        RunKind::Filing,
        fixtures::ts("2026-12-08T09:00:00Z"),
        vec![ChangeOp::Update {
            id: item,
            patch: ItemPatch {
                dormant: Some(true),
                ..Default::default()
            },
            reason: "filed".into(),
        }],
    )
    .await;
    let text = page(&app, &token, &format!("/log/{dormant}")).await;
    assert!(text.contains("Changed · <a href=\"/items/"), "{text}");
    assert!(!text.contains("Dormant:"), "{text}");
    assert!(text.contains("patch.dormant: true"), "{text}");
    // An engine's raised sensitivity: the filing run's row hides (the item is
    // sensitive now), so the user lowers it back — a User run whose row reads
    // "Changed who may see it" with no values and no line.
    let (raised, _) = applied(
        &app,
        RunKind::Filing,
        fixtures::ts("2026-12-08T09:30:00Z"),
        vec![ChangeOp::Update {
            id: item,
            patch: ItemPatch {
                sensitivity: Some(Sensitivity::Sensitive),
                ..Default::default()
            },
            reason: "filed".into(),
        }],
    )
    .await;
    let text = page(&app, &token, &format!("/log/{raised}")).await;
    assert!(text.contains("A sensitive change"), "{text}");
    let (lowered, _) = applied(
        &app,
        RunKind::User,
        fixtures::ts("2026-12-08T10:00:00Z"),
        vec![ChangeOp::Update {
            id: item,
            patch: ItemPatch {
                sensitivity: Some(Sensitivity::Normal),
                ..Default::default()
            },
            reason: "owner".into(),
        }],
    )
    .await;
    // The before image marks the row sensitive: the switch stands the row's
    // words open, and they read the user's change, never the levels.
    turn_sensitive_on(&app, &token, &_csrf).await;
    let text = page(&app, &token, &format!("/log/{lowered}")).await;
    assert!(
        text.contains("Changed who may see it · <a href=\"/items/"),
        "{text}"
    );
    assert!(!text.contains("Sensitivity:"), "{text}");
    assert!(text.contains("patch.sensitivity: normal"), "{text}");
}

/// c: the recurrence line reads in the words of the item page,
/// never JSON — and the sentence names the field once, "the recurrence".
#[tokio::test]
async fn the_recurrence_line_reads_in_words_never_json() {
    let app = app().await;
    let mut draft = ItemDraft::new(ItemKind::Task, "Pay rent");
    draft.due = Some("2026-12-08".parse().expect("a date"));
    let (_first, items) = applied(
        &app,
        RunKind::User,
        fixtures::ts("2026-12-08T08:00:00Z"),
        vec![ChangeOp::Create {
            draft,
            reason: "test".into(),
        }],
    )
    .await;
    let item = items[0].expect("the create made the task");
    let (second, _) = applied(
        &app,
        RunKind::User,
        fixtures::ts("2026-12-08T09:00:00Z"),
        vec![ChangeOp::Update {
            id: item,
            patch: ItemPatch {
                repeat: Some(Some(Repeat {
                    rule: RepeatRule::Yearly,
                    end: None,
                    lead_days: None,
                })),
                ..Default::default()
            },
            reason: "yearly".into(),
        }],
    )
    .await;
    let (token, _csrf) = login(&app).await;
    let text = page(&app, &token, &format!("/log/{second}")).await;
    assert!(text.contains("Recurrence: — → rule: yearly"), "{text}");
    assert!(!text.contains("Recurrence: {"), "{text}");
    assert!(
        text.contains("Changed the recurrence · <a href=\"/items/"),
        "{text}"
    );
}

/// a hidden change says nothing about itself — with the switch
/// off, an item, a page and a collection row each read "A sensitive change"
/// with no title, no reason, no field lines and no message, and the reveal
/// line stands above the list.
#[tokio::test]
async fn a_hidden_change_says_nothing_about_itself() {
    let app = app().await;
    let capture = save_capture(
        &app,
        fixtures::ts("2026-12-08T07:00:00Z"),
        "buy milk and bread",
    )
    .await;
    let item_run = run_with_capture(
        &app,
        RunKind::Filing,
        fixtures::ts("2026-12-08T08:00:00Z"),
        vec![sensitive_create("secret title", "secret reason")],
        capture,
    )
    .await;
    let (_person_run, secret_items) = applied(
        &app,
        RunKind::Filing,
        fixtures::ts("2026-12-08T08:30:00Z"),
        vec![sensitive_titled(ItemKind::Person, "secret person")],
    )
    .await;
    let secret_person = secret_items[0].expect("the filing made the person");
    let page_run = run_with_capture(
        &app,
        RunKind::Page,
        fixtures::ts("2026-12-08T09:00:00Z"),
        vec![ChangeOp::CreatePage {
            question: "What does secret person say?".into(),
            scope: PageScope::Person {
                item: secret_person,
            },
            built_in: None,
            sensitivity: Sensitivity::Normal,
            reason: "a page about secret person".into(),
        }],
        capture,
    )
    .await;
    let collection_run = run_with_capture(
        &app,
        RunKind::Tidy,
        fixtures::ts("2026-12-08T10:00:00Z"),
        vec![ChangeOp::CreateCollection {
            name: "private things".into(),
            sensitivity: Sensitivity::Sensitive,
            reason: "they belong together".into(),
        }],
        capture,
    )
    .await;
    let (token, _csrf) = login(&app).await;
    let item_text = page(&app, &token, &format!("/log/{item_run}")).await;
    assert!(item_text.contains(">A sensitive change<"), "{item_text}");
    assert!(!item_text.contains("secret title"), "{item_text}");
    assert!(!item_text.contains("secret reason"), "{item_text}");
    assert!(!item_text.contains("buy milk and bread"), "{item_text}");
    assert!(!item_text.contains("From: "), "{item_text}");
    let page_text = page(&app, &token, &format!("/log/{page_run}")).await;
    assert!(page_text.contains(">A sensitive change<"), "{page_text}");
    assert!(!page_text.contains("secret person"), "{page_text}");
    assert!(
        !page_text.contains("What does secret person say?"),
        "{page_text}"
    );
    assert!(
        !page_text.contains("a page about secret person"),
        "{page_text}"
    );
    assert!(!page_text.contains("buy milk and bread"), "{page_text}");
    let collection_text = page(&app, &token, &format!("/log/{collection_run}")).await;
    assert!(
        collection_text.contains(">A sensitive change<"),
        "{collection_text}"
    );
    assert!(
        !collection_text.contains("private things"),
        "{collection_text}"
    );
    assert!(
        !collection_text.contains("they belong together"),
        "{collection_text}"
    );
    assert!(
        !collection_text.contains("buy milk and bread"),
        "{collection_text}"
    );
    // The reveal line stands above the list on all three pages.
    for text in [&item_text, &page_text, &collection_text] {
        assert!(text.contains("Some changes are sensitive."), "{text}");
        assert!(text.contains("Show sensitive things"), "{text}");
    }
}

/// a hidden UPDATE says nothing about itself — a sensitive item
/// and a sensitive before image each read "A sensitive change" with no field
/// line, no old or new value, no field name and no reason.
#[tokio::test]
async fn a_hidden_update_says_nothing_about_itself() {
    let app = app().await;
    // (a) An update of a sensitive item.
    let (_secret_run, secret_items) = applied(
        &app,
        RunKind::Filing,
        fixtures::ts("2026-12-08T08:00:00Z"),
        vec![sensitive_create("secret title", "secret reason")],
    )
    .await;
    let secret = secret_items[0].expect("the filing made the item");
    let (update_run, _) = applied(
        &app,
        RunKind::User,
        fixtures::ts("2026-12-08T09:00:00Z"),
        vec![ChangeOp::Update {
            id: secret,
            patch: ItemPatch {
                title: Some("new title".into()),
                ..Default::default()
            },
            reason: "retitled".into(),
        }],
    )
    .await;
    let (token, _csrf) = login(&app).await;
    let text = page(&app, &token, &format!("/log/{update_run}")).await;
    assert!(text.contains(">A sensitive change<"), "{text}");
    assert!(!text.contains("field-lines"), "{text}");
    assert!(!text.contains("secret title"), "{text}");
    assert!(!text.contains("new title"), "{text}");
    assert!(!text.contains("Title:"), "{text}");
    assert!(!text.contains("retitled"), "{text}");
    // (b) An update whose before image is sensitive: the filing raised it,
    // the user's update lowers it back to Normal, so only the before image
    // hides the row — the item's own level shows.
    let (_plain_run, plain_items) = applied(
        &app,
        RunKind::User,
        fixtures::ts("2026-12-08T08:00:00Z"),
        vec![fixtures::create(ItemKind::Note, "Widget", &[])],
    )
    .await;
    let plain = plain_items[0].expect("the create made an item");
    let (raised, _) = applied(
        &app,
        RunKind::Filing,
        fixtures::ts("2026-12-08T08:30:00Z"),
        vec![ChangeOp::Update {
            id: plain,
            patch: ItemPatch {
                sensitivity: Some(Sensitivity::Sensitive),
                ..Default::default()
            },
            reason: "filed".into(),
        }],
    )
    .await;
    let _ = raised;
    let (owner_update, _) = applied(
        &app,
        RunKind::User,
        fixtures::ts("2026-12-08T09:30:00Z"),
        vec![ChangeOp::Update {
            id: plain,
            patch: ItemPatch {
                title: Some("owner title".into()),
                sensitivity: Some(Sensitivity::Normal),
                ..Default::default()
            },
            reason: "renamed by the owner".into(),
        }],
    )
    .await;
    let text = page(&app, &token, &format!("/log/{owner_update}")).await;
    assert!(text.contains(">A sensitive change<"), "{text}");
    assert!(!text.contains("field-lines"), "{text}");
    assert!(!text.contains("owner title"), "{text}");
    assert!(!text.contains("Widget"), "{text}");
    assert!(!text.contains("Title:"), "{text}");
    assert!(!text.contains("renamed by the owner"), "{text}");
    // The item ends Normal: only the before image hides the row.
    let stored = app
        .store
        .item(plain)
        .await
        .expect("the item reads")
        .expect("the item");
    assert_eq!(stored.sensitivity, Sensitivity::Normal);
}

/// an update naming a sensitive project hides its reason and its
/// lines — no project title, no field name — and the "From: " message goes
/// with it even when the capture is Normal.
#[tokio::test]
async fn an_update_naming_a_sensitive_project_hides_its_lines_and_message() {
    let app = app().await;
    let capture = save_capture(&app, fixtures::ts("2026-12-08T07:00:00Z"), "buy milk").await;
    let (_project_run, project_items) = applied(
        &app,
        RunKind::Filing,
        fixtures::ts("2026-12-08T08:00:00Z"),
        vec![sensitive_titled(ItemKind::Project, "secret project")],
    )
    .await;
    let secret_project = project_items[0].expect("the filing made the project");
    let (_plain_run, plain_items) = applied(
        &app,
        RunKind::User,
        fixtures::ts("2026-12-08T08:30:00Z"),
        vec![fixtures::create(ItemKind::Note, "Widget", &[])],
    )
    .await;
    let plain = plain_items[0].expect("the create made an item");
    let update_run = run_with_capture(
        &app,
        RunKind::User,
        fixtures::ts("2026-12-08T09:00:00Z"),
        vec![ChangeOp::Update {
            id: plain,
            patch: ItemPatch {
                project: Some(Some(ItemRef::Existing(secret_project))),
                ..Default::default()
            },
            reason: "project move".into(),
        }],
        capture,
    )
    .await;
    let (token, _csrf) = login(&app).await;
    let text = page(&app, &token, &format!("/log/{update_run}")).await;
    // The row shows — the item is Normal — but the reason and the lines hide.
    assert!(
        text.contains("Changed the project · <a href=\"/items/"),
        "{text}"
    );
    assert!(!text.contains("Project:"), "{text}");
    assert!(!text.contains("secret project"), "{text}");
    assert!(!text.contains("project move"), "{text}");
    assert!(text.contains("[sensitive — hidden]"), "{text}");
    // The Normal capture's message goes with the hidden reason.
    assert!(!text.contains("From: "), "{text}");
    assert!(!text.contains("buy milk"), "{text}");
}

/// a sensitive capture gives no "From: " with the switch off,
/// and the message reads with it on.
#[tokio::test]
async fn a_sensitive_capture_hides_the_message_until_the_switch() {
    let app = app().await;
    let capture =
        save_sensitive_capture(&app, fixtures::ts("2026-12-08T07:00:00Z"), "buy milk").await;
    let run = run_with_capture(
        &app,
        RunKind::Filing,
        fixtures::ts("2026-12-08T08:00:00Z"),
        vec![fixtures::create(ItemKind::Note, "Widget", &[])],
        capture,
    )
    .await;
    let (token, csrf) = login(&app).await;
    let text = page(&app, &token, &format!("/log/{run}")).await;
    assert!(!text.contains("From: "), "{text}");
    assert!(!text.contains("buy milk"), "{text}");
    turn_sensitive_on(&app, &token, &csrf).await;
    let shown = page(&app, &token, &format!("/log/{run}")).await;
    assert!(shown.contains("From: buy milk"), "{shown}");
}

/// the heading's title reads the row's whole check — a normal
/// item put into a sensitive collection keeps no title in the heading.
#[tokio::test]
async fn the_heading_keeps_no_title_of_a_row_the_collection_hides() {
    let app = app().await;
    let (_plain_run, plain_items) = applied(
        &app,
        RunKind::User,
        fixtures::ts("2026-12-08T08:00:00Z"),
        vec![fixtures::create(ItemKind::Note, "Widget", &[])],
    )
    .await;
    let plain = plain_items[0].expect("the create made an item");
    let (tidy_run, _) = applied(
        &app,
        RunKind::Tidy,
        fixtures::ts("2026-12-08T09:00:00Z"),
        vec![
            ChangeOp::CreateCollection {
                name: "private things".into(),
                sensitivity: Sensitivity::Sensitive,
                reason: "they belong together".into(),
            },
            ChangeOp::AddToCollection {
                collection: CollectionRef::New(0),
                item: ItemRef::Existing(plain),
                sensitivity: Sensitivity::Sensitive,
                reason: "in it".into(),
            },
        ],
    )
    .await;
    let (token, _csrf) = login(&app).await;
    let text = page(&app, &token, &format!("/log/{tidy_run}")).await;
    // The first item row hides — the collection is sensitive: the heading
    // reads only the kind's label, no trace of the item.
    assert!(text.contains("<h1>Tidied up</h1>"), "{text}");
    assert!(!text.contains("Tidied up · Widget"), "{text}");
}

/// "From: " only when the capture may be shown and no row of the run
/// hides by any of the four checks — a Normal capture and a sensitive item row
/// in one run hide the message with the row; the same capture in a run of plain
/// rows shows it, and no capture id stands in the visible text.
#[tokio::test]
async fn the_message_is_hidden_when_a_row_is() {
    let app = app().await;
    let capture = save_capture(
        &app,
        fixtures::ts("2026-12-08T07:00:00Z"),
        "buy milk and bread",
    )
    .await;
    let mixed_run = run_with_capture(
        &app,
        RunKind::Filing,
        fixtures::ts("2026-12-08T08:00:00Z"),
        vec![
            fixtures::create(ItemKind::Note, "Buy oat milk", &["home-lab"]),
            sensitive_create("secret title", "secret reason"),
        ],
        capture,
    )
    .await;
    let plain_run = run_with_capture(
        &app,
        RunKind::Filing,
        fixtures::ts("2026-12-08T09:00:00Z"),
        vec![fixtures::create(
            ItemKind::Note,
            "Buy oat milk",
            &["home-lab"],
        )],
        capture,
    )
    .await;
    let (token, _csrf) = login(&app).await;
    let mixed = page(&app, &token, &format!("/log/{mixed_run}")).await;
    assert!(!mixed.contains("From: "), "{mixed}");
    assert!(!mixed.contains("buy milk and bread"), "{mixed}");
    assert!(mixed.contains("Some changes are sensitive."), "{mixed}");
    let plain = page(&app, &token, &format!("/log/{plain_run}")).await;
    assert!(plain.contains("From: buy milk and bread"), "{plain}");
    assert!(!plain.contains("Some changes are sensitive."), "{plain}");
    assert!(
        !plain.contains(&capture.to_string()),
        "no capture id stands in the page: {plain}"
    );
    assert!(!plain.contains("· capture"), "{plain}");
}

/// a row that undoes something reads "Undid a change" — the undone
/// create's row on the undo run says what it is, not "Created a note"; the
/// item's title stays the link and the row holds no field lines.
#[tokio::test]
async fn an_undone_create_row_says_undid_a_change() {
    let app = app().await;
    let (run, items) = applied(
        &app,
        RunKind::Filing,
        fixtures::ts("2026-12-08T08:00:00Z"),
        vec![fixtures::create(ItemKind::Note, "Widget", &["home-lab"])],
    )
    .await;
    let item = items[0].expect("the create made an item");
    let change = change_ids(&app, run).await[0];
    let (token, csrf) = login(&app).await;
    undo(&app, &token, &csrf, change, run).await;
    let undo_run = app
        .store
        .recent_runs(Some(RunKind::Undo), 5)
        .await
        .expect("the runs")
        .remove(0)
        .run;
    let text = page(&app, &token, &format!("/log/{undo_run}")).await;
    assert!(
        text.contains("Undid a change · <a href=\"/items/"),
        "{text}"
    );
    assert!(!text.contains("Created a note"), "{text}");
    assert!(text.contains(&format!("href=\"/items/{item}\"")), "{text}");
    assert!(!text.contains("field-lines"), "{text}");
}

/// the whole-run undo counts what is left — three rows show
/// "Undo all 3 changes" beside the heading, and after one row is undone the
/// count drops to what stands.
#[tokio::test]
async fn undo_all_counts_what_is_left() {
    let app = app().await;
    let run = run(
        &app,
        RunKind::Filing,
        fixtures::ts("2026-12-08T08:00:00Z"),
        vec![
            fixtures::create(ItemKind::Note, "One", &["home-lab"]),
            fixtures::create(ItemKind::Note, "Two", &["home-lab"]),
            fixtures::create(ItemKind::Note, "Three", &["home-lab"]),
        ],
    )
    .await;
    let changes = change_ids(&app, run).await;
    let (token, csrf) = login(&app).await;
    let before = page(&app, &token, &format!("/log/{run}")).await;
    assert!(before.contains("Undo all 3 changes"), "{before}");
    send(
        &app.router,
        cookie_form(
            &token,
            Method::POST,
            &format!("/log/change/{}/undo", changes[0]),
            &form_body(&[("csrf", &csrf), ("run", &run.to_string())]),
        ),
    )
    .await;
    let after = page(&app, &token, &format!("/log/{run}")).await;
    assert!(after.contains("Undo all 2 changes"), "{after}");
    assert!(!after.contains("Undo all 3 changes"), "{after}");
}

/// one change left has no whole-run undo — the row carries its
/// own; a run of one change never shows the button, two standing rows do.
#[tokio::test]
async fn one_change_has_no_undo_all() {
    let app = app().await;
    let one = run(
        &app,
        RunKind::Filing,
        fixtures::ts("2026-12-08T08:00:00Z"),
        vec![fixtures::create(ItemKind::Note, "One", &["home-lab"])],
    )
    .await;
    let two = run(
        &app,
        RunKind::Filing,
        fixtures::ts("2026-12-08T09:00:00Z"),
        vec![
            fixtures::create(ItemKind::Note, "Two", &["home-lab"]),
            fixtures::create(ItemKind::Note, "Three", &["home-lab"]),
        ],
    )
    .await;
    let (token, _csrf) = login(&app).await;
    let one_text = page(&app, &token, &format!("/log/{one}")).await;
    assert!(!one_text.contains("Undo all"), "{one_text}");
    assert!(one_text.contains(">Undo</button>"), "{one_text}");
    let two_text = page(&app, &token, &format!("/log/{two}")).await;
    assert!(two_text.contains("Undo all 2 changes"), "{two_text}");
}

/// the kind and status field lines read their labels, never the stored
/// word — "Kind: Note → Task" and "Status: Open → Done", and the sentence
/// reads "Changed the kind" and "Marked done".
#[tokio::test]
async fn a_kind_and_status_line_read_their_labels() {
    let app = app().await;
    let (_first, items) = applied(
        &app,
        RunKind::Filing,
        fixtures::ts("2026-12-08T08:00:00Z"),
        vec![fixtures::create(ItemKind::Note, "Widget", &["home-lab"])],
    )
    .await;
    let item = items[0].expect("the create made an item");
    let (second, _) = applied(
        &app,
        RunKind::User,
        fixtures::ts("2026-12-08T09:00:00Z"),
        vec![
            ChangeOp::Update {
                id: item,
                patch: ItemPatch {
                    kind: Some(ItemKind::Task),
                    ..Default::default()
                },
                reason: "refiled".into(),
            },
            ChangeOp::Update {
                id: item,
                patch: ItemPatch {
                    status: Some(ItemStatus::Done),
                    ..Default::default()
                },
                reason: "finished".into(),
            },
        ],
    )
    .await;
    let (token, _csrf) = login(&app).await;
    let text = page(&app, &token, &format!("/log/{second}")).await;
    assert!(text.contains("Kind: Note → Task"), "{text}");
    assert!(
        text.contains("Changed the kind · <a href=\"/items/"),
        "{text}"
    );
    assert!(text.contains("Status: Open → Done"), "{text}");
    assert!(text.contains("Marked done · <a href=\"/items/"), "{text}");
    // The stored words stand in the raw details only, never in the lines.
    assert!(!text.contains(">Kind: note<"), "{text}");
    assert!(!text.contains(">Status: done<"), "{text}");
}
