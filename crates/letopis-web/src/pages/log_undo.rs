//! The undo POST handlers: `POST /log/{run}/undo` — the whole run,
//! which needs the fresh step-up a bulk undo demands — and
//! `POST /log/change/{id}/undo` — one change of one run. Both go through the
//! engine's [`Undoer::apply`]: the store's undo logs its own `undo` run (rule
//! 8), so the page never writes knowledge around it. Order in both: parse ids,
//! CSRF, step-up (whole run only), existence, undo. The unknown run and change
//! checks come before the call: the stores answer `Conflict` for them, which
//! would read as "already undone".

use std::str::FromStr;

use axum::Router;
use axum::extract::Extension;
use axum::extract::Form;
use axum::extract::Path;
use axum::extract::State;
use axum::extract::rejection::FormRejection;
use axum::http::StatusCode;
use axum::http::header::LOCATION;
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use letopis_core::change::UndoTarget;
use letopis_core::ids::{ChangeId, RunId};
use letopis_engine::undo::{Lowered, UndoOutcome, Undoer};
use serde::Deserialize;

use crate::csrf;
use crate::login::form_or_400;
use crate::pages::internal_error;
use crate::session_mw::Current;
use crate::state::WebState;
use crate::stepup::{stepped_up, stepup_redirect};

/// The undo routes: the whole run and one change. They live in `protected`
/// like every route that touches the user's data.
pub fn routes() -> Router<WebState> {
    Router::new()
        .route("/log/{run}/undo", post(undo_run))
        .route("/log/change/{id}/undo", post(undo_change))
}

/// The whole-run form body: the CSRF token only.
#[derive(Deserialize)]
pub struct RunUndoForm {
    /// The submitted CSRF token; missing or different is a 403 from
    /// [`csrf::check`], not a 400 from the form.
    pub csrf: Option<String>,
}

/// The one-change form body: the CSRF token and the run the row lives in. The
/// run is required — it must parse as a [`RunId`] and hold the row, else 404.
#[derive(Deserialize)]
pub struct ChangeUndoForm {
    /// The submitted CSRF token; missing or different is a 403 from
    /// [`csrf::check`], not a 400 from the form.
    pub csrf: Option<String>,
    /// The run the row lives in, as uuid text. Only used for the existence
    /// check and the redirect back; never echoed.
    pub run: Option<String>,
}

/// `POST /log/{run}/undo`: the CSRF check, then the fresh step-up (a bulk undo),
/// then the run's existence, then the undo. `303` back to `/log/<run>` with
/// `?done=<n>` (how many rows), `?done=already` or `?done=changed`,
/// and with `&run=<uuid>` and `&lowered=<n>` when the undo was refused by a
/// later change that names itself, or took an item off the sensitive mark
/// (digits only, nothing the page echoes).
pub async fn undo_run(
    State(state): State<WebState>,
    Extension(current): Extension<Current>,
    Path(run): Path<String>,
    form: Result<Form<RunUndoForm>, FormRejection>,
) -> Response {
    let run = match RunId::from_str(&run) {
        Ok(run) => run,
        Err(_) => return not_found(),
    };
    let form = match form_or_400(form) {
        Ok(form) => form,
        Err(response) => return response,
    };
    if let Err(response) = csrf::check(&current, form.csrf.as_deref().unwrap_or("")) {
        return response;
    }
    if !stepped_up(&current, state.deps.clock.now()) {
        return stepup_redirect(&format!("/log/{run}"));
    }
    match state.deps.store.run_changes(run).await {
        Ok(records) if records.is_empty() => return not_found(),
        Ok(_) => {}
        Err(error) => return internal_error("log undo", &error),
    }
    match Undoer::new(state.deps.clone())
        .apply(UndoTarget::Run(run))
        .await
    {
        Ok(UndoOutcome::Undone(records, count)) => done(&run, &records.len().to_string(), count),
        Ok(UndoOutcome::AlreadyUndone) => done(&run, "already", Lowered::Count(0)),
        Ok(UndoOutcome::Changed(later)) => changed(&run, later.as_ref()),
        Err(error) => internal_error("log undo", &error),
    }
}

/// `POST /log/change/{id}/undo`: the CSRF check, then the change's existence
/// among the named run's rows, then the undo — no step-up for one change.
/// `303` back to `/log/<run>` with `?done=<n>`, `?done=already` or
/// `?done=changed`, as [`undo_run`].
pub async fn undo_change(
    State(state): State<WebState>,
    Extension(current): Extension<Current>,
    Path(id): Path<String>,
    form: Result<Form<ChangeUndoForm>, FormRejection>,
) -> Response {
    let change = match ChangeId::from_str(&id) {
        Ok(change) => change,
        Err(_) => return not_found(),
    };
    let form = match form_or_400(form) {
        Ok(form) => form,
        Err(response) => return response,
    };
    let run = match RunId::from_str(form.run.as_deref().unwrap_or("")) {
        Ok(run) => run,
        Err(_) => return not_found(),
    };
    if let Err(response) = csrf::check(&current, form.csrf.as_deref().unwrap_or("")) {
        return response;
    }
    match state.deps.store.run_changes(run).await {
        Ok(records) if !records.iter().any(|record| record.id == change) => {
            return not_found();
        }
        Ok(_) => {}
        Err(error) => return internal_error("log undo", &error),
    }
    match Undoer::new(state.deps.clone())
        .apply(UndoTarget::Change(change))
        .await
    {
        Ok(UndoOutcome::Undone(records, count)) => done(&run, &records.len().to_string(), count),
        Ok(UndoOutcome::AlreadyUndone) => done(&run, "already", Lowered::Count(0)),
        Ok(UndoOutcome::Changed(later)) => changed(&run, later.as_ref()),
        Err(error) => internal_error("log undo", &error),
    }
}

/// The plain 404: an id that is not a uuid, a run with no rows, or a change
/// that is not one of the named run's rows.
fn not_found() -> Response {
    (StatusCode::NOT_FOUND, "Not found.").into_response()
}

/// The `303` back to the run page with the `done` result: digits (how many
/// rows were undone), the literal `already`, or the literal `changed`,
/// and `&lowered=` when the undo took an item off the sensitive mark or could
/// not check it — the count as digits, the unknown as exactly
/// that word, never anything of the user's data.
fn done(run: &RunId, result: &str, lowered: Lowered) -> Response {
    let mut target = format!("/log/{run}?done={result}");
    match lowered {
        Lowered::Count(0) => {}
        Lowered::Count(count) => target.push_str(&format!("&lowered={count}")),
        Lowered::Unknown => target.push_str("&lowered=unknown"),
    }
    (StatusCode::SEE_OTHER, [(LOCATION, target)]).into_response()
}

/// The `303` of a refused undo: `?done=changed`, and `&run=<uuid>` when the
/// store named the later change that blocks — the run page links it
/// as "the later change". The id goes in only as a uuid; nothing else of the
/// refusal is echoed.
fn changed(run: &RunId, later: Option<&letopis_core::error::LaterChange>) -> Response {
    let mut target = format!("/log/{run}?done=changed");
    if let Some(later) = later {
        target.push_str(&format!("&run={}", later.run));
    }
    (StatusCode::SEE_OTHER, [(LOCATION, target)]).into_response()
}
