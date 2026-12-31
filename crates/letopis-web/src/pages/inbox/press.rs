//! The press route: `POST /inbox/press` — one generic
//! route, like the Discord handler: every card button posts its encoded
//! [`ButtonAction`], the route decodes it and dispatches exactly as the Discord
//! handler does — `Proposal` → [`proposals::decide`], `Card` →
//! [`review::act_on_message`], `Undo` → [`Undoer::apply`], `AddGolden` or an
//! undecodable value → 400.
//!
//! A successful press is a `303` to `/inbox` with the message in the flash
//! cookie — fixed words only ([`labels`]), never the reply's text, which holds
//! item titles and a cookie outlives the switch — and, where the press made a
//! run, the run's undo (`run:<uuid>`) beside it, so a reload never posts again.
//! The one case that renders the panel (200) is a reply with buttons of its own
//! — a follow-up question — as the first message on the page. Undo never uses
//! the [`Undoer`]'s text (it names item titles that may be
//! sensitive): the flash shows the fixed counts and the engine's fixed refusal
//! sentence, and an undo of a whole run — a bulk undo — needs the fresh
//! step-up like the log's, answering the step-up redirect and changing nothing
//! without it. A sensitive target is 403 with the session's toggle off and
//! changes nothing. The press logs the action kind and ids only — never titles
//! or summaries.

use axum::extract::Extension;
use axum::extract::Form;
use axum::extract::State;
use axum::extract::rejection::FormRejection;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use letopis_core::change::UndoTarget;
use letopis_core::chat::{Button, ButtonAction, CardAction};
use letopis_core::ids::{ItemId, ProposalId};
use letopis_core::item::Sensitivity;
use letopis_core::proposal::ProposalDecision;
use serde::Deserialize;

use letopis_engine::error::EngineError;
use letopis_engine::proposals::{self, DecisionOutcome};
use letopis_engine::review;
use letopis_engine::undo::{UndoOutcome, Undoer};

use crate::csrf;
use crate::errors;
use crate::flash::{self, FlashKind};
use crate::fmt;
use crate::labels;
use crate::login::form_or_400;
use crate::message::Kind;
use crate::pages::internal_error;
use crate::pages::sens;
use crate::session_mw::Current;
use crate::state::WebState;
use crate::stepup::{stepped_up, stepup_redirect};
use crate::undo::UndoId;

use super::Panel;

/// The fixed refusal for a sensitive target with the toggle off.
const SENSITIVE_REFUSED: &str =
    "That entry is sensitive; turn the session's \"Sensitive\" toggle on to review it.";

/// The press form body: the CSRF token and the encoded button.
#[derive(Deserialize)]
pub(super) struct PressForm {
    /// The submitted CSRF token; missing or different is a 403 from
    /// [`csrf::check`], not a 400 from the form.
    csrf: Option<String>,
    /// The pressed button's [`ButtonAction::encode`].
    button: String,
}

/// `POST /inbox/press`: the CSRF check, then the decode, then the dispatch. A
/// successful press is `303` to `/inbox` with its fixed message in the flash;
/// an undecodable button and an `AddGolden` are `400`, a sensitive target with
/// the toggle off is `403`, an [`EngineError::Invalid`] is `422` with its text
/// in the panel and anything else is the plain 500.
pub async fn press(
    State(state): State<WebState>,
    Extension(current): Extension<Current>,
    form: Result<Form<PressForm>, FormRejection>,
) -> Response {
    let form = match form_or_400(form) {
        Ok(form) => form,
        Err(response) => return response,
    };
    if let Err(response) = csrf::check(&current, form.csrf.as_deref().unwrap_or("")) {
        return response;
    }
    let Some(action) = ButtonAction::decode(&form.button) else {
        return errors::Refusal::new("Bad button.").into_response();
    };
    match action {
        ButtonAction::Proposal {
            id,
            action: decision,
        } => {
            tracing::info!(kind = "proposal", id = %id, "inbox press");
            proposal_press(&state, &current, id, decision).await
        }
        ButtonAction::Card { item, action } => {
            tracing::info!(kind = "card", id = %item, "inbox press");
            card_press(&state, &current, item, action).await
        }
        ButtonAction::Undo(UndoTarget::Run(run)) => {
            tracing::info!(kind = "undo", id = %run, "inbox press");
            undo_press(&state, &current, UndoTarget::Run(run)).await
        }
        ButtonAction::Undo(UndoTarget::Filing(run)) => {
            tracing::info!(kind = "undo", id = %run, "inbox press");
            undo_press(&state, &current, UndoTarget::Filing(run)).await
        }
        ButtonAction::Undo(UndoTarget::Change(change)) => {
            tracing::info!(kind = "undo", id = %change, "inbox press");
            undo_press(&state, &current, UndoTarget::Change(change)).await
        }
        ButtonAction::AddGolden { .. } => {
            errors::Refusal::new("That button is not for the inbox.").into_response()
        }
        ButtonAction::LowerSensitivity { .. } => {
            errors::Refusal::new("That button is not for the inbox.").into_response()
        }
    }
}

/// The proposal branch: the sensitivity answer first (403 with the toggle off,
/// nothing changed), then [`proposals::decide`] — the same call the Discord
/// handler makes. The flash shows the outcome's fixed label, never the card
/// text, and the run the accept made rides as the undo part.
async fn proposal_press(
    state: &WebState,
    current: &Current,
    id: ProposalId,
    decision: ProposalDecision,
) -> Response {
    let sensitive = match proposals::proposal_is_sensitive(&state.deps, id).await {
        Ok(sensitive) => sensitive,
        Err(error) => return engine_error(state, current, error).await,
    };
    if sensitive && !sens::shown(current, Sensitivity::Sensitive) {
        return (StatusCode::FORBIDDEN, SENSITIVE_REFUSED).into_response();
    }
    match proposals::decide(&state.deps, id, decision).await {
        Ok(reply) => {
            // the kind comes from the outcome's enum —
            // accepted stays a status (it carries the Undo); rejected,
            // deferred, out of date and already decided are notes that
            // nothing changed, never successes.
            let kind = match reply.outcome {
                DecisionOutcome::Accepted => FlashKind::Ok,
                DecisionOutcome::Rejected
                | DecisionOutcome::Later
                | DecisionOutcome::OutOfDate
                | DecisionOutcome::AlreadyDecided => FlashKind::Note,
            };
            // a: an accept with no run — a note-only
            // proposal — changed nothing, and the fixed sentence says so.
            let undo = undo_of(&reply.buttons);
            let text = match reply.outcome {
                DecisionOutcome::Accepted if undo.is_none() => labels::accepted_no_change(),
                _ => labels::decision(reply.outcome),
            };
            flash::redirect_undo("/inbox", kind, text, undo).into_response()
        }
        Err(error) => engine_error(state, current, error).await,
    }
}

/// The undo a reply offers: its Undo button's run, as the
/// cookie's typed undo — the form posts to `/log/{run}/undo`, never back here.
/// A `Filing` target gives `None`: the engine's replies
/// carry a plain run, and a filing target would undo half of what the button
/// meant — only the filing, without its follow-ups.
fn undo_of(buttons: &[Button]) -> Option<UndoId> {
    buttons.iter().find_map(|button| match button.action {
        ButtonAction::Undo(UndoTarget::Run(run)) => Some(UndoId::Run(run)),
        _ => None,
    })
}

/// The card branch: the item's sensitivity first (403 with the toggle off), then
/// [`review::act_on_message`] — the same call the Discord handler makes. An item
/// already closed still goes through — the ask closes — and
/// flashes the fixed sentence that nothing changed. A reply
/// with buttons of its own — a follow-up question — renders the panel (200) as
/// the first message on the page; every other reply is the `303`
/// with the fixed sentence for the action, and its Undo button's run rides as
/// the undo part. With the toggle off the panel shows only the first line of
/// the reply: a waits-met line can name other items.
async fn card_press(
    state: &WebState,
    current: &Current,
    item: ItemId,
    action: CardAction,
) -> Response {
    let found = match state.deps.store.item(item).await {
        Ok(found) => found,
        Err(error) => return internal_error("inbox press", &error),
    };
    let Some(found) = found else {
        return engine_error(
            state,
            current,
            EngineError::Invalid(format!("no item {item}")),
        )
        .await;
    };
    if !sens::shown(current, found.sensitivity) {
        return (StatusCode::FORBIDDEN, SENSITIVE_REFUSED).into_response();
    }
    // the handler has read the item — when it is not
    // live, the press still goes through (`act_on_message` closes its ask) and
    // the flash says what did not happen, fixed; the reply's text never rides
    // the cookie.
    if !found.status.is_live() {
        match review::act_on_message(&state.deps, item, action, None).await {
            Ok(_) => {}
            Err(error) => return engine_error(state, current, error).await,
        }
        return flash::redirect("/inbox", FlashKind::Note, labels::taken_care_of()).into_response();
    }
    match review::act_on_message(&state.deps, item, action, None).await {
        Ok(reply) => {
            // only a reply with a Card button — a follow-up
            // question — renders the panel; the rest redirect with the fixed
            // sentence for the action, never the reply's text.
            if reply
                .buttons
                .iter()
                .any(|button| matches!(button.action, ButtonAction::Card { .. }))
            {
                let text = if sens::shown(current, Sensitivity::Sensitive) {
                    reply.text
                } else {
                    first_line(&reply.text)
                };
                return super::render(
                    state,
                    current,
                    Some(Panel {
                        kind: Kind::Note,
                        text,
                        buttons: reply.buttons,
                    }),
                    StatusCode::OK,
                )
                .await;
            }
            let kind = if undo_of(&reply.buttons).is_some() {
                FlashKind::Ok
            } else {
                FlashKind::Note
            };
            flash::redirect_undo(
                "/inbox",
                kind,
                labels::card(action),
                undo_of(&reply.buttons),
            )
            .into_response()
        }
        Err(error) => engine_error(state, current, error).await,
    }
}

/// The undo branch: [`Undoer::apply`] — the structure, never the
/// [`Undoer`]'s text, which names item titles that may be sensitive.
/// a `Run` the handler turns into a `Filing` when it is a filing run with a
/// capture — the receipt's Undo button takes the capture's follow-up runs with it;
/// the log pages and `/undo` never come here with a Run they mean literally. A whole
/// run is a bulk undo: without a fresh step-up it is the step-up redirect and nothing
/// changes. The flash shows the fixed counts, the follow-up sentence when a filing
/// undo took follow-up runs with it, and, for a refused undo, the engine's sentence
/// naming the run to undo first (the `303` to `/inbox`).
async fn undo_press(state: &WebState, current: &Current, target: UndoTarget) -> Response {
    // a failed kind lookup is answered as any store error — never a silent
    // `Run` that would undo only the filing and spend the buttons.
    let target = match Undoer::new(state.deps.clone()).owner_target(target).await {
        Ok(target) => target,
        Err(error) => return internal_error("inbox press", &error),
    };
    let run = match target {
        UndoTarget::Run(run) | UndoTarget::Filing(run) => Some(run),
        UndoTarget::Change(_) => None,
    };
    if run.is_some() && !stepped_up(current, state.deps.clock.now()) {
        return stepup_redirect("/inbox");
    }
    // the flash's kind comes from the outcome's enum,
    // never from its text — an undo that happened, a note that nothing
    // happened, a warning that newer work stands.
    let (kind, text) = match Undoer::new(state.deps.clone()).apply(target).await {
        Ok(UndoOutcome::Undone(records, count)) => (
            FlashKind::Ok,
            format!(
                "{}{}{}",
                fmt::plural(
                    records.len() as u64,
                    "1 change undone.",
                    &format!("{} changes undone.", records.len())
                ),
                letopis_engine::undo::lowered(count),
                if matches!(target, UndoTarget::Filing(_))
                    && letopis_engine::undo::took_followups(&records)
                {
                    letopis_engine::undo::FOLLOWUP_UNDONE
                } else {
                    ""
                }
            ),
        ),
        Ok(UndoOutcome::AlreadyUndone) => (FlashKind::Note, "That was already undone.".to_string()),
        // the same sentence the log page flashes — one place, the
        // engine's; the store's detail (which may name ids) is never shown.
        Ok(UndoOutcome::Changed(later)) => (
            FlashKind::Warn,
            letopis_engine::undo::refusal(later.as_ref(), &state.deps.clock.time_zone()),
        ),
        Err(error) => return internal_error("inbox press", &error),
    };
    flash::redirect("/inbox", kind, &text).into_response()
}

/// The text up to the first `\n` — the panel's one line with the toggle off.
fn first_line(text: &str) -> String {
    match text.split_once('\n') {
        Some((head, _)) => head.to_string(),
        None => text.to_string(),
    }
}

/// The error answer: [`EngineError::Invalid`] is `422` with its text in the
/// panel — an unknown id, an action that does not fit its item; anything else is
/// the plain 500. The cause goes to the server log only, never to the page.
async fn engine_error(state: &WebState, current: &Current, error: EngineError) -> Response {
    match error {
        EngineError::Invalid(text) => {
            super::render(
                state,
                current,
                Some(Panel {
                    kind: Kind::Error,
                    text,
                    buttons: Vec::new(),
                }),
                StatusCode::UNPROCESSABLE_ENTITY,
            )
            .await
        }
        other => internal_error("inbox press", &other),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use letopis_core::ids::RunId;

    /// The undo a reply offers: its Undo button's run
    /// gives the typed undo; a `Filing` target gives `None` — the engine's
    /// replies carry a plain run, and a filing target would undo half.
    #[test]
    fn undo_of_gives_the_runs_and_no_filing() {
        let button = |action| Button {
            label: "Undo".to_string(),
            action,
        };
        let run = RunId::new();
        assert_eq!(
            undo_of(&[button(ButtonAction::Undo(UndoTarget::Run(run)))]),
            Some(UndoId::Run(run))
        );
        assert_eq!(
            undo_of(&[button(ButtonAction::Undo(UndoTarget::Filing(RunId::new())))]),
            None
        );
        assert_eq!(undo_of(&[]), None);
    }
}
