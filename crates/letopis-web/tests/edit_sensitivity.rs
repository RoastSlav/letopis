//! The sensitivity change tests: the step-up the level change sits
//! behind, the two directions, the 400 and 409 answers, the note on the page,
//! the 403 for a hidden sensitive item and the saved page's redirect. The
//! toggle and the step-up are the ones the shared support makes over HTTP.

// Test code fails loudly on broken preconditions (same reason as the api tests' allow).
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "test code fails loudly on broken preconditions; R6's ban is for library code"
)]

mod support;

use axum::http::Method;
use axum::http::StatusCode;
use axum::http::header::LOCATION;
use axum::response::Response;
use jiff::{SignedDuration, Timestamp};
use letopis_core::change::{ChangeOp, ChangeSet, ItemDraft, ItemPatch, RunKind, UndoTarget};
use letopis_core::ids::{ItemId, RunId};
use letopis_core::item::{ItemKind, Sensitivity};
use letopis_core::ports::{ChangeLogRead, ItemRead, KnowledgeWrite};
use letopis_testkit::{Hook, HookedStore, fixtures};
use letopis_web::undo::UndoId;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use support::{App, app, app_with_store, body_text, cookie_form, form_body, login, send};

/// The page at `uri` for a session.
async fn page(app: &App, token: &str, uri: &str) -> String {
    body_text(send(&app.router, cookie_form(token, Method::GET, uri, "")).await).await
}

/// The value of the hidden (or any) input named `name`.
fn hidden(page: &str, name: &str) -> Option<String> {
    let rest = page.split_once(&format!("name=\"{name}\" value=\""))?.1;
    Some(rest.split_once('"')?.0.to_string())
}

/// File one item from `draft` at `at`; its id.
async fn filed(app: &App, draft: ItemDraft, at: Timestamp) -> ItemId {
    let mut set = ChangeSet::new(RunKind::Filing, None);
    set.ops = vec![ChangeOp::Create {
        draft,
        reason: "test".into(),
    }];
    app.store
        .apply(set, at)
        .await
        .expect("the set applies")
        .created(0)
        .expect("the op created an item")
}

/// A note draft titled `title`; the sensitivity is the caller's to set.
fn draft(title: &str) -> ItemDraft {
    ItemDraft::new(ItemKind::Note, title)
}

/// Move `id` to `level` through a user run at `at`; the item's new `updated_at`.
async fn resensitized(app: &App, id: ItemId, level: Sensitivity, at: Timestamp) -> Timestamp {
    let mut set = ChangeSet::new(RunKind::User, None);
    set.ops = vec![ChangeOp::Update {
        id,
        patch: ItemPatch {
            sensitivity: Some(level),
            ..Default::default()
        },
        reason: "test".into(),
    }];
    app.store.apply(set, at).await.expect("the patch applies");
    app.store.item(id).await.unwrap().unwrap().updated_at
}

/// The number of runs in the store.
async fn run_count(app: &App) -> usize {
    app.store.recent_runs(None, 1000).await.unwrap().len()
}

/// The number of user runs in the store.
async fn user_run_count(app: &App) -> usize {
    app.store
        .recent_runs(None, 1000)
        .await
        .unwrap()
        .iter()
        .filter(|run| run.kind == RunKind::User)
        .count()
}

/// Turn the session's "show sensitive" switch on.
async fn turn_sensitive_on(app: &App, token: &str, csrf: &str) {
    let response = send(
        &app.router,
        cookie_form(
            token,
            Method::POST,
            "/session/sensitive",
            &form_body(&[("csrf", csrf), ("on", "1"), ("next", "/items")]),
        ),
    )
    .await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
}

/// Move the clock past the five minutes the login's step-up stays fresh, so
/// the next sensitive POST has to step up again.
fn past_the_step_up(app: &App) {
    app.clock.advance(SignedDuration::from_secs(6 * 60));
}

/// `POST /items/{id}/sensitivity` with `level` and `base`.
async fn post_sensitivity(
    app: &App,
    token: &str,
    csrf: &str,
    id: ItemId,
    level: &str,
    base: &str,
) -> Response {
    send(
        &app.router,
        cookie_form(
            token,
            Method::POST,
            &format!("/items/{id}/sensitivity"),
            &form_body(&[("level", level), ("base", base), ("csrf", csrf)]),
        ),
    )
    .await
}

/// The run id of a save's flash cookie: a level change's undo
/// is the run's, `run:<run>`, parsed the way the item page reads it.
fn run_of(response: &Response) -> RunId {
    let flash = flash_cookie(response);
    let undo = flash.split_once('!').map_or("", |(_, undo)| undo);
    match UndoId::parse(undo).expect("the flash carries the undo") {
        UndoId::Run(run) => run,
        other => panic!("a level change's undo is the run's: {other:?}"),
    }
}

/// The flash cookie's value of a redirect response.
fn flash_cookie(response: &Response) -> String {
    response
        .headers()
        .get_all(axum::http::header::SET_COOKIE)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .find_map(|value| value.strip_prefix("__Host-letopis_flash="))
        .expect("the redirect carries the flash cookie")
        .split(';')
        .next()
        .expect("a value")
        .to_string()
}

/// 1. Without a fresh step-up the POST is a `303` to `/stepup?next=<the edit
///    page>` and changes nothing: the level stays, no run is written.
#[tokio::test]
async fn without_a_fresh_step_up_it_redirects_to_stepup_and_changes_nothing() {
    let app = app().await;
    let id = filed(
        &app,
        draft("Private plan"),
        fixtures::ts("2026-12-20T10:00:00Z"),
    )
    .await;
    let (token, csrf) = login(&app).await;
    past_the_step_up(&app);
    let stored = app.store.item(id).await.unwrap().unwrap();
    let before = run_count(&app).await;
    let response = post_sensitivity(
        &app,
        &token,
        &csrf,
        id,
        "sensitive",
        &stored.updated_at.to_string(),
    )
    .await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    assert_eq!(
        response.headers()[LOCATION],
        format!("/stepup?next=%2Fitems%2F{id}%2Fedit")
    );
    let stored = app.store.item(id).await.unwrap().unwrap();
    assert_eq!(stored.sensitivity, Sensitivity::Normal);
    assert_eq!(run_count(&app).await, before, "nothing was written");
}

/// 2. With a fresh step-up the level lowers as one undoable user run: the item
///    becomes normal, provenance is untouched, and undoing the run through the
///    store restores `Sensitive`.
#[tokio::test]
async fn with_a_fresh_step_up_it_lowers_sensitivity_as_one_undoable_run() {
    let app = app().await;
    let mut secret = draft("Secret plan");
    secret.sensitivity = Sensitivity::Sensitive;
    let id = filed(&app, secret, fixtures::ts("2026-12-20T10:00:00Z")).await;
    let (token, csrf) = login(&app).await;
    turn_sensitive_on(&app, &token, &csrf).await;
    let stored = app.store.item(id).await.unwrap().unwrap();
    let provenance = stored.provenance;
    let before = user_run_count(&app).await;
    let response = post_sensitivity(
        &app,
        &token,
        &csrf,
        id,
        "normal",
        &stored.updated_at.to_string(),
    )
    .await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    let run = run_of(&response);
    let stored = app.store.item(id).await.unwrap().unwrap();
    assert_eq!(stored.sensitivity, Sensitivity::Normal);
    assert_eq!(
        stored.provenance, provenance,
        "a sensitivity edit keeps provenance"
    );
    assert_eq!(user_run_count(&app).await, before + 1, "one new user run");
    app.store
        .undo(UndoTarget::Run(run), fixtures::ts("2026-12-20T12:00:00Z"))
        .await
        .expect("the undo applies");
    let stored = app.store.item(id).await.unwrap().unwrap();
    assert_eq!(
        stored.sensitivity,
        Sensitivity::Sensitive,
        "the undo restores it"
    );
}

/// 3. Raising works the same way: a normal item becomes sensitive as one user
///    run, with its provenance untouched.
#[tokio::test]
async fn raising_works_too() {
    let app = app().await;
    let id = filed(
        &app,
        draft("Public plan"),
        fixtures::ts("2026-12-20T10:00:00Z"),
    )
    .await;
    let (token, csrf) = login(&app).await;
    let stored = app.store.item(id).await.unwrap().unwrap();
    let provenance = stored.provenance;
    let before = user_run_count(&app).await;
    let response = post_sensitivity(
        &app,
        &token,
        &csrf,
        id,
        "sensitive",
        &stored.updated_at.to_string(),
    )
    .await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    let stored = app.store.item(id).await.unwrap().unwrap();
    assert_eq!(stored.sensitivity, Sensitivity::Sensitive);
    assert_eq!(stored.provenance, provenance);
    assert_eq!(user_run_count(&app).await, before + 1);
}

/// 4. A level that is not one of the two is 400 — before the step-up check, so
///    a stale session is no reason to answer anything else — and nothing is
///    written.
#[tokio::test]
async fn a_level_that_is_not_one_of_the_two_is_400() {
    let app = app().await;
    let id = filed(
        &app,
        draft("Level stays"),
        fixtures::ts("2026-12-20T10:00:00Z"),
    )
    .await;
    let (token, csrf) = login(&app).await;
    past_the_step_up(&app);
    let stored = app.store.item(id).await.unwrap().unwrap();
    let before = run_count(&app).await;
    let response = post_sensitivity(
        &app,
        &token,
        &csrf,
        id,
        "top secret",
        &stored.updated_at.to_string(),
    )
    .await;
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    let stored = app.store.item(id).await.unwrap().unwrap();
    assert_eq!(stored.sensitivity, Sensitivity::Normal);
    assert_eq!(run_count(&app).await, before, "nothing was written");
}

/// 5. A stale base is 409 here too: the notice, the fresh stored values in the
///    form and the stored `updated_at` as its base, and no run.
#[tokio::test]
async fn a_stale_base_is_409_here_too() {
    let app = app().await;
    let id = filed(
        &app,
        draft("Original title"),
        fixtures::ts("2026-12-20T10:00:00Z"),
    )
    .await;
    let (token, csrf) = login(&app).await;
    let opened = page(&app, &token, &format!("/items/{id}/edit")).await;
    let old_base = opened
        .split_once("name=\"base\" value=\"")
        .expect("the base")
        .1
        .split_once('"')
        .expect("the base value")
        .0
        .to_string();
    let stored_at = resensitized(
        &app,
        id,
        Sensitivity::Sensitive,
        fixtures::ts("2026-12-20T11:00:00Z"),
    )
    .await;
    turn_sensitive_on(&app, &token, &csrf).await;
    let before = run_count(&app).await;
    let response = post_sensitivity(&app, &token, &csrf, id, "normal", &old_base).await;
    assert_eq!(response.status(), StatusCode::CONFLICT);
    let text = body_text(response).await;
    assert!(
        text.contains("This item changed after you opened it. Nothing was changed."),
        "{text}"
    );
    assert!(
        text.contains("<option value=\"sensitive\" selected>"),
        "{text}"
    );
    assert!(
        text.contains(&format!("name=\"base\" value=\"{stored_at}\"")),
        "{text}"
    );
    assert_eq!(run_count(&app).await, before, "nothing was written");
}

/// 6. The note about the copies already exported is on the edit page, under
///    the two levels of the select.
#[tokio::test]
async fn the_note_about_exported_copies_is_on_the_page() {
    let app = app().await;
    let id = filed(
        &app,
        draft("Level form"),
        fixtures::ts("2026-12-20T10:00:00Z"),
    )
    .await;
    let (token, _csrf) = login(&app).await;
    let text = page(&app, &token, &format!("/items/{id}/edit")).await;
    assert!(
        text.contains(
            "Raising sensitivity does not recall copies already embedded or exported to the vault. A fresh authenticator code is needed."
        ),
        "{text}"
    );
    assert!(
        text.contains("<option value=\"normal\" selected>"),
        "{text}"
    );
    assert!(text.contains("<option value=\"sensitive\">"), "{text}");
    assert!(text.contains("Change sensitivity"), "{text}");
}

/// 7. A sensitive item with the toggle off is 403 here too: the edit routes'
///    sentence, none of the item's text, and no write.
#[tokio::test]
async fn a_sensitive_item_with_the_toggle_off_is_403_here_too() {
    let app = app().await;
    let mut secret = draft("Secret plan");
    secret.sensitivity = Sensitivity::Sensitive;
    let id = filed(&app, secret, fixtures::ts("2026-12-20T10:00:00Z")).await;
    let (token, csrf) = login(&app).await;
    let stored = app.store.item(id).await.unwrap().unwrap();
    let before = run_count(&app).await;
    let response = post_sensitivity(
        &app,
        &token,
        &csrf,
        id,
        "normal",
        &stored.updated_at.to_string(),
    )
    .await;
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    let text = body_text(response).await;
    assert!(text.contains("This item is sensitive."), "{text}");
    assert!(!text.contains("Secret plan"), "{text}");
    assert_eq!(run_count(&app).await, before, "nothing was written");
    let stored = app.store.item(id).await.unwrap().unwrap();
    assert_eq!(stored.sensitivity, Sensitivity::Sensitive);
}

/// 8. a saved sensitivity change goes straight back to the item
///    with "Saved." and the run's undo — never the change's own route, whose
///    undo needs no fresh code and would lower a level without one.
#[tokio::test]
async fn a_saved_sensitivity_change_returns_to_the_item_with_a_run_undo() {
    let app = app().await;
    let id = filed(
        &app,
        draft("Moved level"),
        fixtures::ts("2026-12-20T10:00:00Z"),
    )
    .await;
    let (token, csrf) = login(&app).await;
    let stored = app.store.item(id).await.unwrap().unwrap();
    let response = post_sensitivity(
        &app,
        &token,
        &csrf,
        id,
        "sensitive",
        &stored.updated_at.to_string(),
    )
    .await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    let run = run_of(&response);
    assert_eq!(response.headers()[LOCATION], format!("/items/{id}"));
    let flash = flash_cookie(&response);
    assert!(flash.starts_with("o.Saved.!run:"), "{flash}");
    assert!(flash.contains(&format!("run:{run}")), "{flash}");
    assert!(!flash.contains("change:"), "{flash}");
}

/// Undoing a level change needs a fresh code — the flash's
/// Undo posts the run's undo route, which asks for the step-up; with a stale
/// one the level stays where it is.
#[tokio::test]
async fn undoing_a_level_change_needs_a_fresh_code() {
    let app = app().await;
    let mut secret = draft("Secret plan");
    secret.sensitivity = Sensitivity::Sensitive;
    let id = filed(&app, secret, fixtures::ts("2026-12-20T10:00:00Z")).await;
    let (token, csrf) = login(&app).await;
    turn_sensitive_on(&app, &token, &csrf).await;
    let stored = app.store.item(id).await.unwrap().unwrap();
    let response = post_sensitivity(
        &app,
        &token,
        &csrf,
        id,
        "normal",
        &stored.updated_at.to_string(),
    )
    .await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    let run = run_of(&response);
    past_the_step_up(&app);
    let undo = send(
        &app.router,
        cookie_form(
            &token,
            Method::POST,
            &format!("/log/{run}/undo"),
            &form_body(&[("csrf", &csrf)]),
        ),
    )
    .await;
    assert_eq!(undo.status(), StatusCode::SEE_OTHER);
    assert_eq!(
        undo.headers()[LOCATION],
        format!("/stepup?next=%2Flog%2F{run}")
    );
    let stored = app.store.item(id).await.unwrap().unwrap();
    assert_eq!(
        stored.sensitivity,
        Sensitivity::Normal,
        "the save stands; the refused undo changed nothing"
    );
}

/// a sensitivity change that conflicts on an item that
/// became sensitive meanwhile answers 409 with the hidden page — the engine's
/// `item` read (the second one) is gated, so the item turns sensitive while
/// the POST is in flight; the answer carries no item text.
#[tokio::test]
async fn a_sensitivity_conflict_on_a_sensitive_item_answers_409_with_the_hidden_page() {
    let app = app().await;
    let id = filed(
        &app,
        draft("Secret plan"),
        fixtures::ts("2026-12-20T10:00:00Z"),
    )
    .await;
    let (token, csrf) = login(&app).await;
    let opened = page(&app, &token, &format!("/items/{id}/edit")).await;
    let old_base = hidden(&opened, "base").expect("the form carries the base");
    let store = app.store.clone();
    let reads = Arc::new(AtomicUsize::new(0));
    let (tx, rx) = tokio::sync::oneshot::channel::<()>();
    let gate = Arc::new(Mutex::new(Some(rx)));
    let reads_hook = Arc::clone(&reads);
    let gate_hook = Arc::clone(&gate);
    let hooked = Arc::new(HookedStore::new(store.clone(), move |name| {
        if name == "item"
            && reads_hook.fetch_add(1, Ordering::SeqCst) == 1
            && let Some(rx) = gate_hook.lock().unwrap().take()
        {
            return Hook::Run(Box::pin(async move {
                let _ = rx.await;
            }));
        }
        Hook::Pass
    }));
    let app = app_with_store(&app, hooked);
    let router = app.router.clone();
    let handle = tokio::spawn(async move {
        send(
            &router,
            cookie_form(
                &token,
                Method::POST,
                &format!("/items/{id}/sensitivity"),
                &form_body(&[("level", "sensitive"), ("base", &old_base), ("csrf", &csrf)]),
            ),
        )
        .await
    });
    // Wait until the POST is at the engine's read, then mark the item
    // sensitive with a fresh updated_at.
    while reads.load(Ordering::SeqCst) < 2 {
        tokio::task::yield_now().await;
    }
    let mut set = ChangeSet::new(RunKind::User, None);
    set.ops = vec![ChangeOp::Update {
        id,
        patch: ItemPatch {
            sensitivity: Some(Sensitivity::Sensitive),
            ..Default::default()
        },
        reason: "marked".into(),
    }];
    store
        .apply(set, fixtures::ts("2026-12-20T11:00:00Z"))
        .await
        .expect("the mark applies");
    tx.send(()).expect("the gate opens");
    let response = handle.await.expect("the request answers");
    assert_eq!(response.status(), StatusCode::CONFLICT);
    let text = body_text(response).await;
    assert!(text.contains("This item is sensitive"), "{text}");
    assert!(!text.contains("Secret plan"), "{text}");
    assert!(
        !text.contains(&format!("action=\"/items/{id}/sensitivity\"")),
        "{text}"
    );
}

/// the sensitivity form's own conflict reply holds only
/// the stored values — the page's forms are marked `data-guard="clean"`, never
/// dirty.
#[tokio::test]
async fn the_sensitivity_reply_holds_only_stored_values() {
    let app = app().await;
    let id = filed(&app, draft("Reply"), fixtures::ts("2026-12-20T10:00:00Z")).await;
    let (token, csrf) = login(&app).await;
    let opened = page(&app, &token, &format!("/items/{id}/edit")).await;
    let old_base = hidden(&opened, "base").expect("the base");
    assert!(opened.contains("data-guard=\"clean\""), "{opened}");
    assert!(!opened.contains("data-guard=\"dirty\""), "{opened}");
    let mut set = ChangeSet::new(RunKind::User, None);
    set.ops = vec![ChangeOp::Update {
        id,
        patch: ItemPatch {
            title: Some("Changed elsewhere".into()),
            ..Default::default()
        },
        reason: "test".into(),
    }];
    app.store
        .apply(set, fixtures::ts("2026-12-20T11:00:00Z"))
        .await
        .expect("the change applies");
    let response = post_sensitivity(&app, &token, &csrf, id, "sensitive", &old_base).await;
    assert_eq!(response.status(), StatusCode::CONFLICT);
    let text = body_text(response).await;
    assert!(text.contains("data-guard=\"clean\""), "{text}");
    assert!(!text.contains("data-guard=\"dirty\""), "{text}");
}

/// 9. posting the stored level with a fresh step-up changes
///    nothing — the `303` goes back to the editor and no run is written.
#[tokio::test]
async fn the_same_level_changes_nothing_and_returns_to_the_editor() {
    let app = app().await;
    let id = filed(
        &app,
        draft("Level stays as it is"),
        fixtures::ts("2026-12-20T10:00:00Z"),
    )
    .await;
    let (token, csrf) = login(&app).await;
    let stored = app.store.item(id).await.unwrap().unwrap();
    let before = run_count(&app).await;
    let response = post_sensitivity(
        &app,
        &token,
        &csrf,
        id,
        "normal",
        &stored.updated_at.to_string(),
    )
    .await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    assert_eq!(response.headers()[LOCATION], format!("/items/{id}/edit"));
    assert_eq!(run_count(&app).await, before, "no new run");
}

/// 10. lowering a sensitive item with a stale step-up answers
///    the step-up redirect and the item stays sensitive — no run is written.
#[tokio::test]
async fn lowering_with_a_stale_step_up_redirects_and_stays_sensitive() {
    let app = app().await;
    let mut secret = draft("Secret plan");
    secret.sensitivity = Sensitivity::Sensitive;
    let id = filed(&app, secret, fixtures::ts("2026-12-20T10:00:00Z")).await;
    let (token, csrf) = login(&app).await;
    turn_sensitive_on(&app, &token, &csrf).await;
    past_the_step_up(&app);
    let stored = app.store.item(id).await.unwrap().unwrap();
    let before = run_count(&app).await;
    let response = post_sensitivity(
        &app,
        &token,
        &csrf,
        id,
        "normal",
        &stored.updated_at.to_string(),
    )
    .await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    assert_eq!(
        response.headers()[LOCATION],
        format!("/stepup?next=%2Fitems%2F{id}%2Fedit")
    );
    let stored = app.store.item(id).await.unwrap().unwrap();
    assert_eq!(stored.sensitivity, Sensitivity::Sensitive);
    assert_eq!(run_count(&app).await, before, "no new run");
}
