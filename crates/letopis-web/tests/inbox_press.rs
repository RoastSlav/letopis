//! The press route tests: `POST /inbox/press` over a memory
//! store — the proposal and card branches with the same results as a Discord
//! press, the undo branch with its step-up rule and fixed text, the sensitivity
//! 403s, the 400s, the CSRF 403 and the panel's escaping.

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
use axum::http::header::{COOKIE, LOCATION, SET_COOKIE};
use axum::response::Response;
use jiff::{SignedDuration, Timestamp};
use letopis_core::attention::AskSurface;
use letopis_core::capture::{CaptureKind, CaptureSource, NewCapture};
use letopis_core::change::{
    ChangeOp, ChangeSet, ItemDraft, ItemPatch, ItemRef, Relation, RunKind, UndoTarget,
};
use letopis_core::error::StoreError;
use letopis_core::ids::{CaptureId, ItemId, RunId};
use letopis_core::item::{ItemKind, ItemStatus, Sensitivity, Strength};
use letopis_core::ports::{
    CaptureRepo, ChangeLogRead, Clock, ItemRead, KnowledgeWrite, ProposalRepo,
};
use letopis_core::proposal::{NewProposal, ProposalDecision, ProposalKind, ProposalState};
use letopis_testkit::{Hook, HookedStore};
use letopis_web::auth::totp::{code_at, step_of};
use std::str::FromStr;
use std::sync::Arc;
use support::{
    App, app, app_with_store, body_text, cookie_form, csrf_of, form_body, login, send,
    session_cookie_value,
};

/// One press of `button` with the session's CSRF token.
async fn press(app: &App, token: &str, csrf: &str, button: &str) -> Response {
    send(
        &app.router,
        cookie_form(
            token,
            Method::POST,
            "/inbox/press",
            &form_body(&[("csrf", csrf), ("button", button)]),
        ),
    )
    .await
}

/// File one item of `kind` titled `title` at `at`; its id.
async fn file(app: &App, kind: ItemKind, title: &str, at: Timestamp) -> ItemId {
    create_draft(app, ItemDraft::new(kind, title), at).await
}

/// File one item from `draft` at `at`; its id.
async fn create_draft(app: &App, draft: ItemDraft, at: Timestamp) -> ItemId {
    let set = ChangeSet {
        run: RunKind::Filing,
        capture: None,
        ops: vec![ChangeOp::Create {
            draft,
            reason: "test fixture".into(),
        }],
        role: None,
        model: None,
    };
    app.store
        .apply(set, at)
        .await
        .expect("the set applies")
        .created(0)
        .expect("the op created an item")
}

/// File one sensitive note titled `title` at `at`; its id.
async fn file_sensitive(app: &App, title: &str, at: Timestamp) -> ItemId {
    let mut draft = ItemDraft::new(ItemKind::Note, title);
    draft.sensitivity = Sensitivity::Sensitive;
    create_draft(app, draft, at).await
}

/// One proposal of `kind` over `evidence` with `change` at `sensitivity`, made at
/// `at`; its id.
async fn proposal(
    app: &App,
    kind: ProposalKind,
    summary: &str,
    evidence: Vec<ItemId>,
    change: ChangeSet,
    sensitivity: Sensitivity,
    at: Timestamp,
) -> letopis_core::ids::ProposalId {
    app.store
        .add_proposal(
            NewProposal {
                kind,
                summary: summary.into(),
                evidence,
                change,
                sensitivity,
                source_run: None,
            },
            at,
        )
        .await
        .expect("the proposal is added")
        .id
}

/// An empty change set — a note-only proposal.
fn no_change() -> ChangeSet {
    ChangeSet::new(RunKind::Tidy, None)
}

/// Mark `id` with `status` at `at` through a user run; its run.
async fn set_status(app: &App, id: ItemId, status: ItemStatus, at: Timestamp) -> RunId {
    let set = ChangeSet {
        run: RunKind::User,
        capture: None,
        ops: vec![ChangeOp::Update {
            id,
            patch: ItemPatch {
                status: Some(status),
                ..ItemPatch::default()
            },
            reason: "test fixture".into(),
        }],
        role: None,
        model: None,
    };
    app.store
        .apply(set, at)
        .await
        .expect("the patch applies")
        .run
}

/// Link `from` to `to` with `relation` as a user run.
async fn link(app: &App, from: ItemId, to: ItemId, relation: Relation, at: Timestamp) {
    let set = ChangeSet {
        run: RunKind::User,
        capture: None,
        ops: vec![ChangeOp::Link {
            from: ItemRef::Existing(from),
            to: ItemRef::Existing(to),
            relation,
            reason: "test fixture".into(),
        }],
        role: None,
        model: None,
    };
    app.store.apply(set, at).await.expect("the link applies");
}

/// Record one ask for `item` on `surface` at the clock's time.
async fn ask(app: &App, surface: AskSurface, item: ItemId) {
    letopis_engine::attention::record_ask(&app.state.deps, surface, Some(item), None, None)
        .await
        .expect("the ask is recorded");
}

/// Step up over HTTP through the shared helper: the code of the next 30-second
/// step, the rotated cookie, then the new session's CSRF token. Returns the
/// fresh pair — the old one is dead.
async fn step_up(app: &App, token: &str, csrf: &str) -> (String, String) {
    app.clock.advance(SignedDuration::from_secs(30));
    let code = code_at(
        support::seed().bytes(),
        step_of(app.clock.now().as_second()),
    );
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

/// Turn the session's "show sensitive" on: 303 to `/inbox`.
async fn turn_sensitive_on(app: &App, token: &str, csrf: &str) {
    let response = send(
        &app.router,
        cookie_form(
            token,
            Method::POST,
            "/session/sensitive",
            &form_body(&[("csrf", csrf), ("on", "1"), ("next", "/inbox")]),
        ),
    )
    .await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
}

/// The flash cookie's value of a redirect response: between the
/// cookie's name and the first `;`.
fn flash_cookie(response: &Response) -> String {
    for value in response.headers().get_all(SET_COOKIE) {
        let Ok(value) = value.to_str() else {
            continue;
        };
        if let Some(rest) = value.strip_prefix("__Host-letopis_flash=") {
            return rest.split(';').next().expect("a value").to_string();
        }
    }
    panic!("the redirect carries the flash cookie");
}

/// The run the redirect's cookie carries as its undo part:
/// `!run:<uuid>` after the encoded text.
fn undo_run_of(response: &Response) -> String {
    let cookie = flash_cookie(response);
    let rest = cookie
        .split_once("!run:")
        .unwrap_or_else(|| panic!("the cookie carries the run undo: {cookie}"))
        .1;
    rest.split(';').next().expect("the part ends").to_string()
}

/// The page the redirect lands on: `GET /inbox` carrying the
/// session and the flash cookie of `response` — the one-shot flash reads once,
/// so this is the text the user sees after the press.
async fn landed(app: &App, token: &str, response: &Response) -> String {
    let cookie = flash_cookie(response);
    let request = Request::builder()
        .method(Method::GET)
        .uri("/inbox")
        .header(
            COOKIE,
            format!("__Host-letopis_session={token}; __Host-letopis_flash={cookie}"),
        )
        .body(axum::body::Body::from(""))
        .expect("the request builds");
    body_text(send(&app.router, request).await).await
}

/// 1. Accept applies the change: the press is a `303` to
///    `/inbox`, the flash says `accepted`, the cookie carries the run undo and
///    the landed page offers it as a form to `/log/{run}/undo`.
#[tokio::test]
async fn accept_applies_the_change_and_shows_accepted_with_an_undo_button() {
    let app = app().await;
    let (token, csrf) = login(&app).await;
    let now = app.clock.now();
    let task = file(&app, ItemKind::Task, "Pay rent", now).await;
    let mut change = no_change();
    change.ops.push(ChangeOp::Update {
        id: task,
        patch: ItemPatch {
            title: Some("Pay rent now".into()),
            ..ItemPatch::default()
        },
        reason: "the dream found it".into(),
    });
    let id = proposal(
        &app,
        ProposalKind::Link,
        "rent",
        vec![task],
        change,
        Sensitivity::Normal,
        now,
    )
    .await;

    let response = press(&app, &token, &csrf, &format!("p:{id}:accept")).await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    assert_eq!(response.headers()[LOCATION], "/inbox");
    let cookie = flash_cookie(&response);
    assert!(cookie.starts_with("o."), "{cookie}");
    let undo_run = undo_run_of(&response);
    let text = landed(&app, &token, &response).await;
    assert!(text.contains("Accepted. The change is made."), "{text}");
    assert!(
        text.contains(&format!("action=\"/log/{undo_run}/undo\"")),
        "the undo form posts to the run: {text}"
    );
    let item = app
        .store
        .item(task)
        .await
        .expect("the item reads")
        .expect("the item is kept");
    assert_eq!(item.title, "Pay rent now");
}

/// 2. Reject and Not now work and leave the list: the decided proposal is gone
///    from the re-rendered page and the store holds its state.
#[tokio::test]
async fn reject_and_not_now_work_and_leave_the_list() {
    let app = app().await;
    let (token, csrf) = login(&app).await;
    let now = app.clock.now();
    let note = file(&app, ItemKind::Note, "evidence", now).await;
    let first = proposal(
        &app,
        ProposalKind::Link,
        "idea one",
        vec![note],
        no_change(),
        Sensitivity::Normal,
        now,
    )
    .await;
    app.clock.advance(SignedDuration::from_mins(1));
    let note = file(&app, ItemKind::Note, "other evidence", now).await;
    let second = proposal(
        &app,
        ProposalKind::Link,
        "idea two",
        vec![note],
        no_change(),
        Sensitivity::Normal,
        now,
    )
    .await;

    let response = press(&app, &token, &csrf, &format!("p:{first}:reject")).await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    let text = landed(&app, &token, &response).await;
    assert!(text.contains("Rejected. Nothing was changed."), "{text}");
    assert!(
        !text.contains("idea one"),
        "the rejected one left the list: {text}"
    );
    assert_eq!(
        app.store
            .get_proposal(first)
            .await
            .expect("reads")
            .expect("kept")
            .state,
        ProposalState::Rejected
    );

    let response = press(&app, &token, &csrf, &format!("p:{second}:notnow")).await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    let text = landed(&app, &token, &response).await;
    assert!(text.contains("Not now. You will be asked again."), "{text}");
    assert!(
        !text.contains("idea two"),
        "the deferred one left the list: {text}"
    );
    assert_eq!(
        app.store
            .get_proposal(second)
            .await
            .expect("reads")
            .expect("kept")
            .state,
        ProposalState::Deferred
    );
}

/// 3. A proposal decided on Discord says `This was already decided.` here
///    (a note, not a warning) — a `303`, not an error,
///    and nothing changes; a card whose item was closed on Discord says the
///    fixed sentence that nothing changed, also a `303`.
#[tokio::test]
async fn a_proposal_decided_on_discord_says_already_decided() {
    let app = app().await;
    let (token, csrf) = login(&app).await;
    let now = app.clock.now();
    let note = file(&app, ItemKind::Note, "evidence", now).await;
    let id = proposal(
        &app,
        ProposalKind::Link,
        "idea",
        vec![note],
        no_change(),
        Sensitivity::Normal,
        now,
    )
    .await;
    letopis_engine::proposals::decide(&app.state.deps, id, ProposalDecision::Reject)
        .await
        .expect("the Discord press decides");

    let response = press(&app, &token, &csrf, &format!("p:{id}:accept")).await;
    assert_eq!(
        response.status(),
        StatusCode::SEE_OTHER,
        "a second press is a result, not an error"
    );
    assert!(
        flash_cookie(&response).starts_with("n."),
        "the note marker: {}",
        flash_cookie(&response)
    );
    let text = landed(&app, &token, &response).await;
    assert!(text.contains("This was already decided."), "{text}");
    assert_eq!(
        app.store
            .get_proposal(id)
            .await
            .expect("reads")
            .expect("kept")
            .state,
        ProposalState::Rejected,
        "nothing changed"
    );

    let task = file(&app, ItemKind::Task, "closed task", now).await;
    set_status(&app, task, ItemStatus::Done, now).await;
    let response = press(&app, &token, &csrf, &format!("c:{task}:done")).await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    let text = landed(&app, &token, &response).await;
    assert!(
        text.contains("That was already taken care of; nothing changed."),
        "{text}"
    );
    assert!(!text.contains("Done."), "{text}");
}

/// 4. A stale proposal says `This proposal is out of date; nothing was
///    changed` (a note): an evidence item was removed
///    first, so the change is not applied.
#[tokio::test]
async fn a_stale_proposal_says_out_of_date_and_changes_nothing() {
    let app = app().await;
    let (token, csrf) = login(&app).await;
    let now = app.clock.now();
    let evidence = file(&app, ItemKind::Note, "old evidence", now).await;
    let target = file(&app, ItemKind::Note, "target note", now).await;
    let mut change = no_change();
    change.ops.push(ChangeOp::Update {
        id: target,
        patch: ItemPatch {
            title: Some("renamed".into()),
            ..ItemPatch::default()
        },
        reason: "the dream found it".into(),
    });
    let id = proposal(
        &app,
        ProposalKind::Link,
        "idea",
        vec![evidence],
        change,
        Sensitivity::Normal,
        now,
    )
    .await;
    set_status(&app, evidence, ItemStatus::Removed, now).await;

    let response = press(&app, &token, &csrf, &format!("p:{id}:accept")).await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    let text = landed(&app, &token, &response).await;
    assert!(
        text.contains("This proposal is out of date; nothing was changed."),
        "{text}"
    );
    let kept = app.store.item(target).await.expect("reads").expect("kept");
    assert_eq!(kept.title, "target note", "the change was not applied");
    assert_eq!(
        app.store
            .get_proposal(id)
            .await
            .expect("reads")
            .expect("kept")
            .state,
        ProposalState::Stale
    );
}

/// 5. A review press closes the item and offers undo: the `303`
///    carries the run undo and the fixed sentence for the action; the landed
///    page offers the undo as a form to `/log/{run}/undo`.
#[tokio::test]
async fn a_review_press_closes_the_item_and_offers_undo() {
    let app = app().await;
    let (token, csrf) = login(&app).await;
    let now = app.clock.now();
    let task = file(&app, ItemKind::Task, "Pay rent", now).await;
    ask(&app, AskSurface::Review, task).await;

    let response = press(&app, &token, &csrf, &format!("c:{task}:done")).await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    let undo_run = undo_run_of(&response);
    let text = landed(&app, &token, &response).await;
    assert!(text.contains("Marked as done."), "{text}");
    assert!(
        text.contains(&format!("action=\"/log/{undo_run}/undo\"")),
        "the undo form: {text}"
    );
    let item = app.store.item(task).await.expect("reads").expect("kept");
    assert_eq!(item.status, ItemStatus::Done);
}

/// 6. A card on an item closed elsewhere says what did not happen:
///    the `303` carries the fixed note — a result, not an error,
///    and the engine's sentence never rides the cookie. The press closes the
///    item's open ask.
#[tokio::test]
async fn a_closed_item_card_says_already_taken_care_of() {
    let app = app().await;
    let (token, csrf) = login(&app).await;
    let now = app.clock.now();
    let task = file(&app, ItemKind::Task, "Pay rent", now).await;
    // an open ask of its own, so the press has something
    // to close — the store patch never touches the ledger.
    ask(&app, AskSurface::Review, task).await;
    set_status(&app, task, ItemStatus::Done, now).await;
    assert!(
        letopis_engine::attention::open_ask(&app.state.deps, AskSurface::Review, Some(task), None)
            .await
            .expect("the ledger reads")
            .is_some(),
        "the ask stands open before the press"
    );

    let response = press(&app, &token, &csrf, &format!("c:{task}:done")).await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    assert!(
        flash_cookie(&response).starts_with("n."),
        "the note marker: {}",
        flash_cookie(&response)
    );
    let text = landed(&app, &token, &response).await;
    assert!(
        text.contains("That was already taken care of; nothing changed."),
        "{text}"
    );
    assert!(!text.contains("Done."), "{text}");
    assert!(!text.contains("Pay rent"), "no title in the flash: {text}");
    // the press closed the item's ask, so its row does
    // not stay open on the review message.
    assert!(
        letopis_engine::attention::open_ask(&app.state.deps, AskSurface::Review, Some(task), None)
            .await
            .expect("the ledger reads")
            .is_none(),
        "the press closed the ask"
    );
}

/// 7. Undo through the press route (after a fresh step-up) restores the item,
///    and a second undo says `That was already undone.` (the
///    undo press is a `303` with the fixed count sentence, too).
#[tokio::test]
async fn undo_through_the_press_route_restores_the_item_and_a_second_undo_says_already_undone() {
    let app = app().await;
    let (token, csrf) = login(&app).await;
    let now = app.clock.now();
    let task = file(&app, ItemKind::Task, "Pay rent", now).await;

    let done = press(&app, &token, &csrf, &format!("c:{task}:done")).await;
    let undo = format!("ur:{}", undo_run_of(&done));
    let (fresh, fresh_csrf) = step_up(&app, &token, &csrf).await;

    let response = press(&app, &fresh, &fresh_csrf, &undo).await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    let text = landed(&app, &fresh, &response).await;
    assert!(text.contains("1 change undone."), "{text}");
    let item = app.store.item(task).await.expect("reads").expect("kept");
    assert_eq!(item.status, ItemStatus::Open, "the item is restored");

    let response = press(&app, &fresh, &fresh_csrf, &undo).await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    let text = landed(&app, &fresh, &response).await;
    assert!(text.contains("That was already undone."), "{text}");
}

/// A refused undo through the press route says what to undo first: the
/// undo run of a run whose item changed since — the panel shows the engine's
/// sentence naming the later run, and the item keeps the newer work.
#[tokio::test]
async fn a_refused_redo_through_the_press_route_shows_the_sentence() {
    let app = app().await;
    let (token, csrf) = login(&app).await;
    let now = app.clock.now();
    let task = file(&app, ItemKind::Task, "Pay rent", now).await;
    // Undo the filing run, then set the item's status back to open an hour later.
    let filing = app
        .store
        .recent_runs(Some(RunKind::Filing), 5)
        .await
        .expect("the runs")
        .remove(0)
        .run;
    app.store
        .undo(UndoTarget::Run(filing), now)
        .await
        .expect("the undo");
    let undo_run = app
        .store
        .recent_runs(Some(RunKind::Undo), 5)
        .await
        .expect("the runs")
        .remove(0)
        .run;
    let touched = set_status(
        &app,
        task,
        ItemStatus::Open,
        now + SignedDuration::from_hours(1),
    )
    .await;
    // Press the undo run's button: the redo is refused — the landed page says so.
    let (fresh, fresh_csrf) = step_up(&app, &token, &csrf).await;
    let response = press(&app, &fresh, &fresh_csrf, &format!("ur:{undo_run}")).await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    let text = landed(&app, &fresh, &response).await;
    let short = touched.to_string().chars().skip(28).collect::<String>();
    assert!(
        text.contains(&format!(
            "Not undone: it was changed later (user run {short}, 2026-12-08 13:00). Undo that change first."
        )),
        "{text}"
    );
    assert_eq!(
        app.store
            .item(task)
            .await
            .expect("reads")
            .expect("kept")
            .status,
        ItemStatus::Open,
        "the item keeps the newer work"
    );
}

/// A refused undo of one change through the press route says what to undo first: the same sentence the log page flashes, from the engine's one
/// function — no step-up for a single change, and no title in the panel.
#[tokio::test]
async fn an_inbox_undo_says_what_to_undo_first() {
    let app = app().await;
    let (token, csrf) = login(&app).await;
    let now = app.clock.now();
    let task = file(&app, ItemKind::Task, "Pay rent", now).await;
    let filing = app
        .store
        .recent_runs(Some(RunKind::Filing), 5)
        .await
        .expect("the runs")
        .remove(0)
        .run;
    app.store
        .undo(UndoTarget::Run(filing), now)
        .await
        .expect("the undo");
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
        .find(|row| row.item == Some(task))
        .expect("the undo row")
        .id;
    let touched = set_status(
        &app,
        task,
        ItemStatus::Open,
        now + SignedDuration::from_hours(2),
    )
    .await;
    // Press that one change's button: refused — the landed page names the later run.
    let response = press(&app, &token, &csrf, &format!("uc:{change}")).await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    let text = landed(&app, &token, &response).await;
    let short = touched.to_string().chars().skip(28).collect::<String>();
    assert!(
        text.contains(&format!(
            "Not undone: it was changed later (user run {short}, 2026-12-08 14:00). Undo that change first."
        )),
        "{text}"
    );
    assert!(!text.contains("Pay rent"), "no title in the flash: {text}");
    assert_eq!(
        app.store
            .item(task)
            .await
            .expect("reads")
            .expect("kept")
            .status,
        ItemStatus::Open,
        "the item keeps the newer work"
    );
}

/// The inbox press shows the suffix too: an undo of one change
/// that took the item off the sensitive mark says so in the panel, with the
/// engine's fixed words and no title.
#[tokio::test]
async fn an_inbox_undo_says_when_it_lowered_the_mark() {
    let app = app().await;
    let (token, csrf) = login(&app).await;
    let now = app.clock.now();
    let task = file(&app, ItemKind::Note, "Private note", now).await;
    let raise = ChangeSet {
        run: RunKind::User,
        capture: None,
        ops: vec![ChangeOp::Update {
            id: task,
            patch: ItemPatch {
                sensitivity: Some(Sensitivity::Sensitive),
                ..ItemPatch::default()
            },
            reason: "test fixture".into(),
        }],
        role: None,
        model: None,
    };
    let raised = app
        .store
        .apply(raise, now + SignedDuration::from_hours(1))
        .await
        .expect("the raise applies");
    let rows = app.store.run_changes(raised.run).await.expect("the rows");
    let change = rows
        .iter()
        .find(|row| row.item == Some(task))
        .expect("the raise row")
        .id;
    let response = press(&app, &token, &csrf, &format!("uc:{change}")).await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    let text = landed(&app, &token, &response).await;
    assert!(
        text.contains("1 change undone. No longer marked sensitive: 1 item(s)."),
        "{text}"
    );
    assert!(
        !text.contains("Private note"),
        "no title in the flash: {text}"
    );
    assert_eq!(
        app.store
            .item(task)
            .await
            .expect("reads")
            .expect("kept")
            .sensitivity,
        Sensitivity::Normal,
        "the undo lowered the mark"
    );
}

/// 8. A run undo without a fresh step-up is the step-up redirect and changes
///    nothing: the login's step-up has gone stale past the five minutes.
#[tokio::test]
async fn a_run_undo_without_a_fresh_step_up_redirects_to_stepup_and_changes_nothing() {
    let app = app().await;
    let (token, csrf) = login(&app).await;
    let now = app.clock.now();
    let task = file(&app, ItemKind::Task, "Pay rent", now).await;

    let done = press(&app, &token, &csrf, &format!("c:{task}:done")).await;
    let undo = format!("ur:{}", undo_run_of(&done));
    app.clock.advance(SignedDuration::from_secs(6 * 60));
    let response = press(&app, &token, &csrf, &undo).await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    assert_eq!(
        response.headers()[LOCATION],
        "/stepup?next=%2Finbox",
        "the redirect target"
    );
    let item = app.store.item(task).await.expect("reads").expect("kept");
    assert_eq!(item.status, ItemStatus::Done, "nothing was undone");
}

/// 9. A sensitive target is 403 with the toggle off and changes nothing — the
///    proposal branch and the card branch.
#[tokio::test]
async fn a_sensitive_target_is_403_with_the_toggle_off_and_changes_nothing() {
    let app = app().await;
    let (token, csrf) = login(&app).await;
    let now = app.clock.now();
    let secret = file_sensitive(&app, "secret note", now).await;
    let id = proposal(
        &app,
        ProposalKind::Link,
        "secret idea",
        vec![secret],
        no_change(),
        Sensitivity::Sensitive,
        now,
    )
    .await;

    let response = press(&app, &token, &csrf, &format!("p:{id}:accept")).await;
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    assert_eq!(
        app.store
            .get_proposal(id)
            .await
            .expect("reads")
            .expect("kept")
            .state,
        ProposalState::Open,
        "the proposal is untouched"
    );

    let secret_task = file_sensitive(&app, "secret task", now).await;
    let before = app
        .store
        .item(secret_task)
        .await
        .expect("reads")
        .expect("kept")
        .status;
    let response = press(&app, &token, &csrf, &format!("c:{secret_task}:done")).await;
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    let after = app
        .store
        .item(secret_task)
        .await
        .expect("reads")
        .expect("kept")
        .status;
    assert_eq!(before, after, "the item is untouched");
}

/// A proposal whose Update op targets a
/// sensitive item — the proposal itself and its evidence are Normal — is 403 with
/// the toggle off, the proposal stays open and nothing is written: the press
/// answer agrees with what the page hides.
#[tokio::test]
async fn pressing_a_proposal_whose_op_touches_a_sensitive_item_is_403() {
    let app = app().await;
    let (token, csrf) = login(&app).await;
    let now = app.clock.now();
    let evidence = file(&app, ItemKind::Note, "plain evidence", now).await;
    let secret = file_sensitive(&app, "secret target", now).await;
    let mut change = no_change();
    change.ops.push(ChangeOp::Update {
        id: secret,
        patch: ItemPatch {
            title: Some("secret renamed".into()),
            ..ItemPatch::default()
        },
        reason: "the dream found it".into(),
    });
    let id = proposal(
        &app,
        ProposalKind::Link,
        "idea",
        vec![evidence],
        change,
        Sensitivity::Normal,
        now,
    )
    .await;

    let response = press(&app, &token, &csrf, &format!("p:{id}:accept")).await;
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    assert_eq!(
        app.store
            .get_proposal(id)
            .await
            .expect("reads")
            .expect("kept")
            .state,
        ProposalState::Open,
        "the proposal is untouched"
    );
}

/// 10. A bad button and an AddGolden button are 400.
#[tokio::test]
async fn a_bad_or_golden_button_is_400() {
    let app = app().await;
    let (token, csrf) = login(&app).await;
    let response = press(&app, &token, &csrf, "nonsense").await;
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    let golden = format!("g:{}:{}", CaptureId::new(), RunId::new());
    let response = press(&app, &token, &csrf, &golden).await;
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
}

/// 11. An undo press flashes the fixed count sentence: the
///     `303` to `/inbox` and the landed page's message — the panel's log link
///     is gone, the cookie carries fixed words only.
#[tokio::test]
async fn an_undo_flash_has_the_fixed_count_sentence() {
    let app = app().await;
    let (token, csrf) = login(&app).await;
    let now = app.clock.now();
    let task = file(&app, ItemKind::Task, "Pay rent", now).await;

    let done = press(&app, &token, &csrf, &format!("c:{task}:done")).await;
    let undo = format!("ur:{}", undo_run_of(&done));
    let (fresh, fresh_csrf) = step_up(&app, &token, &csrf).await;

    let response = press(&app, &fresh, &fresh_csrf, &undo).await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    assert_eq!(response.headers()[LOCATION], "/inbox");
    let text = landed(&app, &fresh, &response).await;
    assert!(text.contains("1 change undone."), "{text}");
    assert!(!text.contains("See the change"), "{text}");
}

/// 12. The flash never carries the reply's text: a waits-met
///    line naming a sensitive item never rides the cookie, with the toggle off
///    or on — the flash carries the fixed sentence for the action alone.
#[tokio::test]
async fn a_wait_met_line_naming_a_sensitive_item_is_not_shown_with_the_toggle_off() {
    let app = app().await;
    let (token, csrf) = login(&app).await;
    let now = app.clock.now();
    // A sensitive task waiting on a normal one: closing the normal one meets the
    // wait, and the reply's second line names the sensitive item.
    let mut draft = ItemDraft::new(ItemKind::Task, "waiting task");
    draft.sensitivity = Sensitivity::Sensitive;
    draft.waiting_on = Some("the secret thing".into());
    let waiting = create_draft(&app, draft, now).await;
    let blocker = file(&app, ItemKind::Task, "the blocker", now).await;
    link(&app, waiting, blocker, Relation::WaitsFor, now).await;

    let response = press(&app, &token, &csrf, &format!("c:{blocker}:done")).await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    let text = landed(&app, &token, &response).await;
    assert!(text.contains("Marked as done."), "{text}");
    assert!(
        !text.contains("was waiting on"),
        "the met line never rides the flash: {text}"
    );
    assert!(
        !text.contains("waiting task"),
        "no item title in the flash: {text}"
    );

    // The same pair with the toggle on: the flash stays the fixed sentence.
    let mut draft = ItemDraft::new(ItemKind::Task, "waiting task two");
    draft.sensitivity = Sensitivity::Sensitive;
    draft.waiting_on = Some("the other thing".into());
    let waiting = create_draft(&app, draft, now).await;
    let blocker = file(&app, ItemKind::Task, "the second blocker", now).await;
    link(&app, waiting, blocker, Relation::WaitsFor, now).await;
    turn_sensitive_on(&app, &token, &csrf).await;

    let response = press(&app, &token, &csrf, &format!("c:{blocker}:done")).await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    let text = landed(&app, &token, &response).await;
    assert!(
        !text.contains("was waiting on"),
        "the met line never rides the flash, toggle on too: {text}"
    );
}

/// 13. A press without the CSRF token is 403 and changes nothing.
#[tokio::test]
async fn a_post_without_a_csrf_token_is_403_and_changes_nothing() {
    let app = app().await;
    let (token, _csrf) = login(&app).await;
    let now = app.clock.now();
    let note = file(&app, ItemKind::Note, "evidence", now).await;
    let id = proposal(
        &app,
        ProposalKind::Link,
        "idea",
        vec![note],
        no_change(),
        Sensitivity::Normal,
        now,
    )
    .await;

    let response = send(
        &app.router,
        Request::builder()
            .method(Method::POST)
            .uri("/inbox/press")
            .header(
                axum::http::header::CONTENT_TYPE,
                "application/x-www-form-urlencoded",
            )
            .header(
                axum::http::header::COOKIE,
                format!("__Host-letopis_session={token}"),
            )
            .body(axum::body::Body::from(form_body(&[(
                "button",
                &format!("p:{id}:accept"),
            )])))
            .unwrap(),
    )
    .await;
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    assert_eq!(
        app.store
            .get_proposal(id)
            .await
            .expect("reads")
            .expect("kept")
            .state,
        ProposalState::Open,
        "nothing changed"
    );
}

/// 14. The follow-up question's panel text is escaped: the one
///    case that still renders the engine's text — a reply naming a
///    markup-titled item never carries raw markup.
#[tokio::test]
async fn the_result_panel_text_is_escaped() {
    let app = app().await;
    let (token, csrf) = login(&app).await;
    let now = app.clock.now();
    let mut draft = ItemDraft::new(ItemKind::Intention, "<script>alert(1)</script>");
    draft.strength = Some(Strength::Promised);
    let task = create_draft(&app, draft, now).await;

    let response = press(&app, &token, &csrf, &format!("c:{task}:drop")).await;
    assert_eq!(response.status(), StatusCode::OK);
    let text = body_text(response).await;
    assert!(text.contains("Drop it anyway?"), "{text}");
    assert!(!text.contains("<script>"), "no raw script: {text}");
    assert!(
        text.contains("&lt;script&gt;alert(1)&lt;/script&gt;"),
        "the title escaped: {text}"
    );
}

/// A capture saved at `at`; its id.
async fn save_capture(app: &App, at: Timestamp) -> CaptureId {
    app.store
        .save_capture(
            NewCapture {
                source: CaptureSource::Cli,
                kind: CaptureKind::Text,
                raw_text: "pay rent".into(),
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

/// File the task `title` from `capture` at `at`; its run and its item.
async fn file_from_capture(
    app: &App,
    capture: CaptureId,
    title: &str,
    at: Timestamp,
) -> (RunId, ItemId) {
    let set = ChangeSet {
        run: RunKind::Filing,
        capture: Some(capture),
        ops: vec![ChangeOp::Create {
            draft: ItemDraft::new(ItemKind::Task, title),
            reason: "test fixture".into(),
        }],
        role: None,
        model: None,
    };
    let applied = app.store.apply(set, at).await.expect("the set applies");
    (
        applied.run,
        applied.created(0).expect("the op created an item"),
    )
}

/// 15. The inbox filing undo: after a fresh step-up, the receipt's Undo
///     button (`ur:` of the filing run) is turned into the filing target — the
///     check's fix is reverted with the filing, and the panel says so.
#[tokio::test]
async fn an_inbox_filing_undo_takes_its_follow_ups_after_step_up() {
    let app = app().await;
    let (token, csrf) = login(&app).await;
    let now = app.clock.now();
    let capture = save_capture(&app, now).await;
    let (filing_run, task) = file_from_capture(&app, capture, "Pay rent", now).await;
    // The check edits the filing's item an hour later.
    let check = ChangeSet {
        run: RunKind::Check,
        capture: Some(capture),
        ops: vec![ChangeOp::Update {
            id: task,
            patch: ItemPatch {
                body: Some("said at the desk".into()),
                ..ItemPatch::default()
            },
            reason: "test fixture".into(),
        }],
        role: None,
        model: None,
    };
    app.store
        .apply(check, now + SignedDuration::from_hours(1))
        .await
        .expect("the check applies");
    let (fresh, fresh_csrf) = step_up(&app, &token, &csrf).await;
    let response = press(&app, &fresh, &fresh_csrf, &format!("ur:{filing_run}")).await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    let text = landed(&app, &fresh, &response).await;
    assert!(
        text.contains("2 changes undone. Its follow-up fixes were undone too."),
        "{text}"
    );
    let taken = app.store.item(task).await.expect("reads").expect("kept");
    assert_eq!(
        taken.status,
        ItemStatus::Removed,
        "the filing is taken back"
    );
    assert_eq!(taken.body, "", "the check's fix is reverted with it");
}

/// 16. A filing undo without a fresh step-up is the step-up redirect and changes
///     nothing — the receipt's `ur:` button (turned into the filing
///     target) and the `uf:` code itself both ask for it.
#[tokio::test]
async fn an_inbox_filing_undo_without_a_fresh_step_up_redirects_and_changes_nothing() {
    let app = app().await;
    let (token, csrf) = login(&app).await;
    let now = app.clock.now();
    let capture = save_capture(&app, now).await;
    let (filing_run, task) = file_from_capture(&app, capture, "Pay rent", now).await;
    let check = ChangeSet {
        run: RunKind::Check,
        capture: Some(capture),
        ops: vec![ChangeOp::Update {
            id: task,
            patch: ItemPatch {
                body: Some("said at the desk".into()),
                ..ItemPatch::default()
            },
            reason: "test fixture".into(),
        }],
        role: None,
        model: None,
    };
    app.store
        .apply(check, now + SignedDuration::from_hours(1))
        .await
        .expect("the check applies");
    // The login's step-up has gone stale past the five minutes.
    app.clock.advance(SignedDuration::from_secs(6 * 60));
    for button in [format!("ur:{filing_run}"), format!("uf:{filing_run}")] {
        let response = press(&app, &token, &csrf, &button).await;
        assert_eq!(response.status(), StatusCode::SEE_OTHER, "{button}");
        assert_eq!(
            response.headers()[LOCATION],
            "/stepup?next=%2Finbox",
            "{button}"
        );
    }
    let item = app.store.item(task).await.expect("reads").expect("kept");
    assert_eq!(item.status, ItemStatus::Open, "nothing was undone");
    assert_eq!(item.body, "said at the desk", "the check's fix stays");
}

/// The user's undo does not fall back silently on the web either (fix): a
/// store that cannot read the run's kind answers as any store error and changes
/// nothing — no undo run, the item stays filed.
#[tokio::test]
async fn an_inbox_filing_undo_whose_lookup_fails_answers_the_store_error() {
    let app = app().await;
    let hooked = Arc::new(HookedStore::new(app.store.clone(), |name| {
        if name == "run_changes" {
            Hook::Fail(StoreError::Backend("down in this test".into()))
        } else {
            Hook::Pass
        }
    }));
    let app = app_with_store(&app, hooked);
    let (token, csrf) = login(&app).await;
    let now = app.clock.now();
    let capture = save_capture(&app, now).await;
    let (filing_run, task) = file_from_capture(&app, capture, "Pay rent", now).await;
    let response = press(&app, &token, &csrf, &format!("ur:{filing_run}")).await;
    assert_eq!(
        response.status(),
        StatusCode::INTERNAL_SERVER_ERROR,
        "the store error answers as any store error"
    );
    assert!(
        app.store
            .recent_runs(Some(RunKind::Undo), 5)
            .await
            .expect("the runs")
            .is_empty(),
        "nothing was undone"
    );
    let item = app.store.item(task).await.expect("reads").expect("kept");
    assert_eq!(item.status, ItemStatus::Open, "the item stays filed");
}

/// The `/sensitivity` confirm button is not for the inbox: 400 — the app's error
/// page for a failed form, the accepted code's fixed refusal never reaching the
/// body (the `error_pages` middleware replaces every plain-text 400; only 403s
/// keep their own text) — the item stays sensitive, and a button that does not
/// decode is 400 too.
#[tokio::test]
async fn the_inbox_refuses_the_sensitivity_button() {
    let app = app().await;
    let (token, csrf) = login(&app).await;
    let now = app.clock.now();
    let secret = file_sensitive(&app, "secret note", now).await;
    let response = press(
        &app,
        &token,
        &csrf,
        &format!("s:{secret}:{}", now.as_microsecond()),
    )
    .await;
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    let body = body_text(response).await;
    assert!(
        body.contains("That did not work"),
        "the error page for the refusal: {body}"
    );
    let item = app.store.item(secret).await.expect("reads").expect("kept");
    assert_eq!(
        item.sensitivity,
        Sensitivity::Sensitive,
        "the item is untouched"
    );
    let response = press(&app, &token, &csrf, "not-a-button").await;
    assert_eq!(
        response.status(),
        StatusCode::BAD_REQUEST,
        "a button that does not decode"
    );
}

/// The undo flash's kind follows the outcome's enum, never its text: `Undone` is a status with the hidden
/// "Done:", `AlreadyUndone` a note with no word, `Changed` a warning with the
/// hidden "Warning:" — each a `303` whose cookie the landed page reads.
#[tokio::test]
async fn the_undo_panel_kinds_follow_the_outcome() {
    let app = app().await;
    let (token, csrf) = login(&app).await;
    let now = app.clock.now();
    let task = file(&app, ItemKind::Task, "Pay rent", now).await;

    // `Undone`: the card's own undo button, pressed after the step-up.
    let done = press(&app, &token, &csrf, &format!("c:{task}:done")).await;
    let undo = format!("ur:{}", undo_run_of(&done));
    let (fresh, fresh_csrf) = step_up(&app, &token, &csrf).await;
    let response = press(&app, &fresh, &fresh_csrf, &undo).await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    let text = landed(&app, &fresh, &response).await;
    assert!(
        text.contains("<div class=\"msg msg-ok msg-in\" role=\"status\">"),
        "{text}"
    );
    assert!(
        text.contains("<span class=\"msg-word\">Done:</span>"),
        "{text}"
    );

    // `AlreadyUndone`: the same button again — nothing happened.
    let response = press(&app, &fresh, &fresh_csrf, &undo).await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    let text = landed(&app, &fresh, &response).await;
    assert!(
        text.contains("<div class=\"msg msg-note msg-in\">"),
        "{text}"
    );
    assert!(!text.contains("msg-word"), "{text}");

    // `Changed` (flow): undo another task's filing run through the
    // store, touch the task an hour later, press the undo run's button — the
    // store answers Changed and the engine the fixed refusal. The clock moves
    // first so this undo run is the newest one, and the task's filing run runs
    // strictly newer than the first task's.
    app.clock.advance(SignedDuration::from_secs(60));
    let other = file(&app, ItemKind::Task, "Other task", app.clock.now()).await;
    let other_run = app
        .store
        .recent_runs(Some(RunKind::Filing), 5)
        .await
        .expect("the runs")
        .remove(0)
        .run;
    app.store
        .undo(UndoTarget::Run(other_run), app.clock.now())
        .await
        .expect("the undo");
    let undo_run = app
        .store
        .recent_runs(Some(RunKind::Undo), 5)
        .await
        .expect("the runs")
        .remove(0)
        .run;
    let _ = set_status(
        &app,
        other,
        ItemStatus::Open,
        now + SignedDuration::from_hours(1),
    )
    .await;
    let response = press(&app, &fresh, &fresh_csrf, &format!("ur:{undo_run}")).await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    let text = landed(&app, &fresh, &response).await;
    assert!(
        text.contains("<div class=\"msg msg-warn msg-in\" role=\"alert\">"),
        "{text}"
    );
    assert!(
        text.contains("<span class=\"msg-word\">Warning:</span>"),
        "{text}"
    );
}

/// The proposal flash's kind follows the outcome's enum, never its text: accepted is a status with the
/// hidden "Done:"; rejected, deferred, out of date and already decided are
/// notes with no word and no role — each a `303` the landed page reads.
#[tokio::test]
async fn the_proposal_panel_kinds_follow_the_outcome() {
    let app = app().await;
    let (token, csrf) = login(&app).await;
    let now = app.clock.now();

    // Accepted: a status with the hidden "Done:" — it carries the Undo.
    {
        let evidence = file(&app, ItemKind::Note, "evidence", now).await;
        let id = proposal(
            &app,
            ProposalKind::Link,
            "idea",
            vec![evidence],
            no_change(),
            Sensitivity::Normal,
            now,
        )
        .await;
        let response = press(&app, &token, &csrf, &format!("p:{id}:accept")).await;
        assert_eq!(response.status(), StatusCode::SEE_OTHER);
        let text = landed(&app, &token, &response).await;
        assert!(
            text.contains("<div class=\"msg msg-ok msg-in\" role=\"status\">"),
            "accept: {text}"
        );
        assert!(
            text.contains("<span class=\"msg-word\">Done:</span>"),
            "accept: {text}"
        );
    }

    // Rejected and deferred: notes with no word and no role — a screen reader hears the sentence, never "Done:".
    for decision in ["reject", "notnow"] {
        let evidence = file(&app, ItemKind::Note, "evidence", now).await;
        let id = proposal(
            &app,
            ProposalKind::Link,
            "idea",
            vec![evidence],
            no_change(),
            Sensitivity::Normal,
            now,
        )
        .await;
        let response = press(&app, &token, &csrf, &format!("p:{id}:{decision}")).await;
        assert_eq!(response.status(), StatusCode::SEE_OTHER);
        let text = landed(&app, &token, &response).await;
        assert!(
            text.contains("<div class=\"msg msg-note msg-in\">"),
            "{decision}: {text}"
        );
        assert!(!text.contains("msg-word"), "{decision}: {text}");
    }

    // Out of date: the evidence was removed before the press.
    let evidence = file(&app, ItemKind::Note, "old evidence", now).await;
    let id = proposal(
        &app,
        ProposalKind::Link,
        "idea",
        vec![evidence],
        no_change(),
        Sensitivity::Normal,
        now,
    )
    .await;
    let _ = set_status(&app, evidence, ItemStatus::Removed, now).await;
    let response = press(&app, &token, &csrf, &format!("p:{id}:accept")).await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    let text = landed(&app, &token, &response).await;
    assert!(
        text.contains("<div class=\"msg msg-note msg-in\">"),
        "{text}"
    );
    assert!(!text.contains("msg-word"), "{text}");

    // Already decided: decided on Discord first, pressed here after.
    let evidence = file(&app, ItemKind::Note, "evidence", now).await;
    let id = proposal(
        &app,
        ProposalKind::Link,
        "idea",
        vec![evidence],
        no_change(),
        Sensitivity::Normal,
        now,
    )
    .await;
    letopis_engine::proposals::decide(&app.state.deps, id, ProposalDecision::Reject)
        .await
        .expect("the Discord press decides");
    let response = press(&app, &token, &csrf, &format!("p:{id}:accept")).await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    let text = landed(&app, &token, &response).await;
    assert!(
        text.contains("<div class=\"msg msg-note msg-in\">"),
        "{text}"
    );
    assert!(!text.contains("msg-word"), "{text}");
}

/// The card press's answer follows the reply's buttons: a reply with an Undo button is a status `303`, a
/// reply that asks a question carries a Card button and renders the panel
/// (200) as a note, a reply with no button is a note `303`.
#[tokio::test]
async fn the_card_panel_kinds_follow_the_reply_buttons() {
    let app = app().await;
    let (token, csrf) = login(&app).await;
    let now = app.clock.now();

    // An Undo button: the card's Done on a live task.
    let task = file(&app, ItemKind::Task, "Pay rent", now).await;
    ask(&app, AskSurface::Review, task).await;
    let response = press(&app, &token, &csrf, &format!("c:{task}:done")).await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    let text = landed(&app, &token, &response).await;
    assert!(
        text.contains("<div class=\"msg msg-ok msg-in\" role=\"status\">"),
        "{text}"
    );
    assert!(
        text.contains("<span class=\"msg-word\">Done:</span>"),
        "{text}"
    );

    // A question: dropping a promised intention asks first — a Card button,
    // the one case that renders the panel.
    let mut draft = ItemDraft::new(ItemKind::Intention, "Promise");
    draft.strength = Some(Strength::Promised);
    let promised = create_draft(&app, draft, now).await;
    let response = press(&app, &token, &csrf, &format!("c:{promised}:drop")).await;
    assert_eq!(
        response.status(),
        StatusCode::OK,
        "the follow-up question renders"
    );
    let text = body_text(response).await;
    assert!(text.contains("Drop it anyway?"), "{text}");
    assert!(text.contains("<div class=\"msg msg-note\">"), "{text}");
    assert!(!text.contains("msg-word"), "{text}");

    // No button: the card on an item closed elsewhere. The flash is a note
    // with no word and no role.
    let closed = file(&app, ItemKind::Task, "Closed task", now).await;
    let _ = set_status(&app, closed, ItemStatus::Done, now).await;
    let response = press(&app, &token, &csrf, &format!("c:{closed}:done")).await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    let text = landed(&app, &token, &response).await;
    assert!(
        text.contains("That was already taken care of; nothing changed."),
        "{text}"
    );
    assert!(
        text.contains("<div class=\"msg msg-note msg-in\">"),
        "{text}"
    );
    assert!(!text.contains("msg-word"), "{text}");
}

/// a successful press is a `303` to `/inbox` with the fixed
/// sentence in the flash cookie — never the reply's text — and the landed page
/// carries it as the message, first in `main`.
#[tokio::test]
async fn a_press_redirects_with_its_message() {
    let app = app().await;
    let (token, csrf) = login(&app).await;
    let now = app.clock.now();
    let note = file(&app, ItemKind::Note, "evidence", now).await;
    let id = proposal(
        &app,
        ProposalKind::Link,
        "idea",
        vec![note],
        no_change(),
        Sensitivity::Normal,
        now,
    )
    .await;

    let response = press(&app, &token, &csrf, &format!("p:{id}:accept")).await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    assert_eq!(response.headers()[LOCATION], "/inbox");
    let cookie = flash_cookie(&response);
    assert!(cookie.starts_with("o."), "{cookie}");
    let text = landed(&app, &token, &response).await;
    // a: the proposal names no change, so the sentence
    // says there was nothing to change.
    assert!(
        text.contains("Accepted. There was nothing to change."),
        "{text}"
    );
    assert!(
        text.contains("<div class=\"msg msg-ok msg-in\" role=\"status\">"),
        "{text}"
    );
    assert!(
        !text.contains("idea"),
        "the decided proposal left the list: {text}"
    );
}

/// an accepted proposal offers the undo — the cookie carries
/// `run:<uuid>` and the landed page stands the Undo form on `/log/{run}/undo`.
#[tokio::test]
async fn an_accepted_proposal_offers_undo() {
    let app = app().await;
    let (token, csrf) = login(&app).await;
    let now = app.clock.now();
    let task = file(&app, ItemKind::Task, "Pay rent", now).await;
    let mut change = no_change();
    change.ops.push(ChangeOp::Update {
        id: task,
        patch: ItemPatch {
            status: Some(ItemStatus::Done),
            ..ItemPatch::default()
        },
        reason: "the dream found it".into(),
    });
    let id = proposal(
        &app,
        ProposalKind::Link,
        "rent",
        vec![task],
        change,
        Sensitivity::Normal,
        now,
    )
    .await;

    let response = press(&app, &token, &csrf, &format!("p:{id}:accept")).await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    let cookie = flash_cookie(&response);
    assert!(cookie.contains("!run:"), "{cookie}");
    let undo_run = undo_run_of(&response);
    let text = landed(&app, &token, &response).await;
    assert!(
        text.contains(&format!("action=\"/log/{undo_run}/undo\"")),
        "the undo form posts to the run: {text}"
    );
    assert!(text.contains(">Undo<"), "{text}");
    // a: the accept carried a run, so the sentence says
    // the change is made.
    assert!(text.contains("Accepted. The change is made."), "{text}");
    let item = app.store.item(task).await.expect("reads").expect("kept");
    assert_eq!(item.status, ItemStatus::Done, "the change applied");
    // the run in the undo part really changed that item.
    let run = RunId::from_str(&undo_run).expect("the run reads");
    let rows = app.store.run_changes(run).await.expect("the rows");
    assert!(
        rows.iter().any(|row| row.item == Some(task)),
        "the run changed the item: {rows:?}"
    );
}

/// a follow-up question is the one reply that renders the panel
/// (200) — a note message first on the page, with the question's own buttons.
#[tokio::test]
async fn a_follow_up_question_is_shown_first() {
    let app = app().await;
    let (token, csrf) = login(&app).await;
    let now = app.clock.now();
    let mut draft = ItemDraft::new(ItemKind::Intention, "Promise");
    draft.strength = Some(Strength::Promised);
    let promised = create_draft(&app, draft, now).await;
    ask(&app, AskSurface::Review, promised).await;
    // Another live ask: a card stands beside the panel to prove its place.
    let other = file(&app, ItemKind::Task, "Other task", now).await;
    ask(&app, AskSurface::Review, other).await;

    let response = press(&app, &token, &csrf, &format!("c:{promised}:drop")).await;
    assert_eq!(
        response.status(),
        StatusCode::OK,
        "the follow-up question renders"
    );
    let text = body_text(response).await;
    assert!(text.contains("Drop it anyway?"), "{text}");
    assert!(
        text.contains("<div class=\"msg msg-note\">"),
        "the note message: {text}"
    );
    assert!(
        text.contains(&format!("value=\"c:{promised}:drop-confirmed\"")),
        "the question's button: {text}"
    );
    let msg_at = text.find("msg msg-note").expect("the message");
    let card_at = text.find("inbox-card").expect("a card stands beside it");
    assert!(msg_at < card_at, "the message is shown first: {text}");
}

/// pressing twice answers kindly — the second press is a
/// result (`303`, never an error): `This was already decided.` for the
/// proposal, the fixed note for the card whose item closed in between.
#[tokio::test]
async fn pressing_twice_answers_kindly() {
    let app = app().await;
    let (token, csrf) = login(&app).await;
    let now = app.clock.now();
    let note = file(&app, ItemKind::Note, "evidence", now).await;
    let id = proposal(
        &app,
        ProposalKind::Link,
        "idea",
        vec![note],
        no_change(),
        Sensitivity::Normal,
        now,
    )
    .await;

    let first = press(&app, &token, &csrf, &format!("p:{id}:accept")).await;
    assert_eq!(first.status(), StatusCode::SEE_OTHER);
    assert!(flash_cookie(&first).starts_with("o."));
    let second = press(&app, &token, &csrf, &format!("p:{id}:accept")).await;
    assert_eq!(second.status(), StatusCode::SEE_OTHER);
    assert!(flash_cookie(&second).starts_with("n."));
    let text = landed(&app, &token, &second).await;
    assert!(text.contains("This was already decided."), "{text}");
    assert_eq!(
        app.store
            .get_proposal(id)
            .await
            .expect("reads")
            .expect("kept")
            .state,
        ProposalState::Accepted,
        "the first decision stands"
    );

    // The card pressed twice: done, then done again on the closed item.
    let task = file(&app, ItemKind::Task, "Pay rent", now).await;
    let done = press(&app, &token, &csrf, &format!("c:{task}:done")).await;
    assert_eq!(done.status(), StatusCode::SEE_OTHER);
    assert!(flash_cookie(&done).starts_with("o."));
    let again = press(&app, &token, &csrf, &format!("c:{task}:done")).await;
    assert_eq!(again.status(), StatusCode::SEE_OTHER);
    assert!(flash_cookie(&again).starts_with("n."));
    let text = landed(&app, &token, &again).await;
    assert!(
        text.contains("That was already taken care of; nothing changed."),
        "{text}"
    );
    assert!(!text.contains("msg-word"), "{text}");
}
