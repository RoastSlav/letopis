//! The inbox: `GET /inbox` — the open proposals and the open review
//! questions with their decision buttons — and `POST /inbox/press`, the one press
//! route every card button posts to. The buttons and their labels come from the
//! engine ([`letopis_engine::proposals::decision_buttons`],
//! [`letopis_engine::review`]); the web crate writes no label of its own. The state
//! lives in the store, so a card decided on Discord says "already decided" here and
//! the other way round.
//!
//! Split: [`view`] renders the page, [`press`] dispatches a button. A
//! successful press redirects to the page with its fixed message in the flash; [`render`] answers the one case that keeps the panel — a
//! follow-up question — and the refusals.

mod press;
mod view;

use axum::Router;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use letopis_core::change::ChangeOp;
use letopis_core::chat::Button;
use letopis_core::ids::ItemId;
use letopis_engine::proposals::InboxProposal;
use maud::{Markup, html};
use std::collections::BTreeMap;

use crate::layout::{self, Ctx, Nav};
use crate::list;
use crate::message::{Kind, Message};
use crate::pages::internal_error;
use crate::session_mw::Current;
use crate::state::WebState;

/// The inbox's routes: the page and the one press route. They live in `protected`
/// like every route that touches the user's data.
pub fn routes() -> Router<WebState> {
    Router::new()
        .route("/inbox", get(view::inbox_page))
        .route("/inbox/press", post(press::press))
}

/// What a press ended in that renders the page instead of redirecting: the panel's kind, its text and the buttons the reply carries — a
/// follow-up question, the one case that needs the panel. A refused press
/// (422) renders it the same way.
pub(crate) struct Panel {
    /// The message kind: a result is a status, a refused press an alert.
    pub kind: Kind,
    /// The status lines: the outcome's label, the card reply, the fixed undo text.
    pub text: String,
    /// The reply's buttons, rendered as press forms.
    pub buttons: Vec<Button>,
}

/// The inbox page for `current`: the two sections from the engine's reads, with
/// `panel` on top when a press rendered one. `status` is the answer's code —
/// `200` for the follow-up question's panel and the page itself, `422` for an
/// [`EngineError::Invalid`], `500` for anything else. a
/// successful press redirects instead, so the panel stands only where the
/// question needs answering here.
///
/// [`EngineError::Invalid`]: letopis_engine::error::EngineError::Invalid
pub(crate) async fn render(
    state: &WebState,
    current: &Current,
    panel: Option<Panel>,
    status: StatusCode,
) -> Response {
    let proposals = match letopis_engine::proposals::inbox(&state.deps).await {
        Ok(proposals) => proposals,
        Err(error) => return internal_error("inbox", &error),
    };
    let asks = match letopis_engine::review::open_asks(&state.deps).await {
        Ok(asks) => asks,
        Err(error) => return internal_error("inbox", &error),
    };
    let tz = state.deps.clock.time_zone();
    let now = state.deps.clock.now();
    let csrf = current.view.csrf_token.as_str();
    let mut ctx = Ctx::from_current(current, now, "/inbox");
    // the menu's count is the lengths of the two lists just read —
    // the same numbers the page shows below, GET and POST alike.
    ctx.waiting = Some((proposals.len() + asks.len()) as u32);
    // the rename targets' current titles, one batched read —
    // the card's "was:" line reads the old title from the store, never from
    // the engine's line.
    let old_titles = match old_titles(state, &proposals).await {
        Ok(old) => old,
        Err(response) => return response,
    };
    let panel_message = panel.as_ref().map(|panel| {
        let message = Message::new(panel.kind, html! { (panel.text) });
        match panel_action(panel, csrf) {
            Some(action) => message.with_action(action),
            None => message,
        }
    });
    // both parts empty — only the one sentence; one part
    // empty — a part without cards renders nothing at all, the other keeps its
    // cards under a visually hidden heading so the page never jumps from `h1`
    // to `h3`; both parts — both headings.
    let both_empty = proposals.is_empty() && asks.is_empty();
    let both = !proposals.is_empty() && !asks.is_empty();
    let body = html! {
        h1 { "Inbox" }
        @if let Some(message) = &panel_message {
            (message.render())
        }
        @if both_empty {
            (list::empty("Nothing waits for you.", "", None))
        } @else {
            @if !proposals.is_empty() {
                (heading("Proposals", both))
                (view::proposals_section(&proposals, current, &tz, now, &old_titles))
            }
            @if !asks.is_empty() {
                (heading("Questions", both))
                (view::questions_section(&asks, current, &tz, now))
            }
        }
    };
    (status, layout::page(&ctx, "Inbox", Some(Nav::Inbox), body)).into_response()
}

/// The section heading: plain when both parts have
/// something; when one part is empty the heading stays, visually hidden — the
/// page never jumps from `h1` to `h3`.
fn heading(words: &str, both: bool) -> Markup {
    if both {
        html! {
            h2 { (words) }
        }
    } else {
        html! {
            h2 class="visually-hidden" { (words) }
        }
    }
}

/// The current titles of the rename targets: every title-only
/// `Update` op's item across the proposals, in one batched read — an id the
/// store no longer knows simply has no entry, and its card keeps the engine's
/// line. The read failure is the plain 500.
async fn old_titles(
    state: &WebState,
    proposals: &[InboxProposal],
) -> Result<BTreeMap<ItemId, String>, Response> {
    let mut ids: Vec<ItemId> = Vec::new();
    for row in proposals {
        for op in &row.proposal.change.ops {
            if let ChangeOp::Update { id, patch, .. } = op
                && view::title_only(patch)
            {
                ids.push(*id);
            }
        }
    }
    if ids.is_empty() {
        return Ok(BTreeMap::new());
    }
    ids.sort_unstable();
    ids.dedup();
    match state.deps.store.items_by_id(&ids).await {
        Ok(items) => Ok(items
            .into_iter()
            .map(|item| (item.id, item.title))
            .collect()),
        Err(error) => Err(internal_error("inbox", &error)),
    }
}

/// The panel's action: the reply's buttons — `None` when it carries none: an empty action box is not rendered.
fn panel_action(panel: &Panel, csrf: &str) -> Option<Markup> {
    if panel.buttons.is_empty() {
        return None;
    }
    Some(buttons(&panel.buttons, csrf, false))
}

/// One button as a press form: the hidden CSRF and the encoded action, the
/// engine's label as the submit. Every button of a card is its own form, in one
/// row under the entry (new controls fit the form).
/// In a card the first button is the primary one — the engine lists the wanted
/// answer first; in the press result panel every button is secondary.
pub(crate) fn buttons(buttons: &[Button], csrf: &str, card: bool) -> Markup {
    html! {
        div class="inbox-buttons" {
            @for (index, button) in buttons.iter().enumerate() {
                form method="post" action="/inbox/press" {
                    input type="hidden" name="csrf" value=(csrf);
                    input type="hidden" name="button" value=(button.action.encode());
                    @if card && index == 0 {
                        button type="submit" class="btn btn-primary" { (button.label) }
                    } @else {
                        button type="submit" class="btn btn-secondary" { (button.label) }
                    }
                }
            }
        }
    }
}
