//! The inbox page: `GET /inbox` — the two sections, filled from
//! [`proposals::inbox`] and [`review::open_asks`]. Every entry is a card: the `h3` carries the question or the proposal's summary,
//! under it the question or the muted kind-and-date line, then the changes, the
//! items and the engine's buttons as press forms. The titles and the lines are
//! the model's and the items' text, escaped by maud.
//!
//! Hiding (a sensitive entry with the session's toggle off
//! is one card — the fixed kind words, the date and the button that turns the
//! switch on and comes back here; a project or person title that is not shown
//! is the [`HIDDEN`] marker.

use axum::extract::Extension;
use axum::extract::State;
use axum::response::Response;
use jiff::Timestamp;
use jiff::tz::TimeZone;
use letopis_core::attention::AskSurface;
use letopis_core::change::{ChangeOp, ItemPatch};
use letopis_core::ids::ItemId;
use letopis_core::item::{Item, Sensitivity};
use letopis_core::proposal::ProposalState;
use letopis_engine::proposals::{EvidenceItem, InboxProposal};
use letopis_engine::review::OpenAsk;
use maud::{Markup, html};
use std::collections::BTreeMap;

use crate::fmt;
use crate::labels;
use crate::pages::sens::{self, HIDDEN};
use crate::session_mw::Current;
use crate::state::WebState;

use super::buttons;

/// The fixed words a hidden card carries: the proposal's and
/// the question's — nothing of the entry itself.
const SENSITIVE_PROPOSAL: &str = "A sensitive proposal";
const SENSITIVE_QUESTION: &str = "A sensitive question";

/// `GET /inbox`: the open proposals and the open review questions. A store or
/// port failure is the plain 500 ([`crate::pages::internal_error`]).
pub async fn inbox_page(
    State(state): State<WebState>,
    Extension(current): Extension<Current>,
) -> Response {
    super::render(&state, &current, None, axum::http::StatusCode::OK).await
}

/// The "Proposals" section: one card per open proposal, newest first. The empty
/// part shows nothing — the page's one sentence stands
/// only when both parts are empty. `old_titles` holds the rename targets'
/// current titles, read once by the caller.
pub(crate) fn proposals_section(
    rows: &[InboxProposal],
    current: &Current,
    tz: &TimeZone,
    now: Timestamp,
    old_titles: &BTreeMap<ItemId, String>,
) -> Markup {
    html! {
        section {
            @for row in rows {
                (proposal_row(row, current, tz, now, old_titles))
            }
        }
    }
}

/// One proposal card: the `h3` summary, the muted kind-and-date
/// line (the "Asked again" tag for a deferred one that came back), the change
/// list, the evidence as links and the buttons — or, sensitive and not shown,
/// the hidden card.
fn proposal_row(
    row: &InboxProposal,
    current: &Current,
    tz: &TimeZone,
    now: Timestamp,
    old_titles: &BTreeMap<ItemId, String>,
) -> Markup {
    let kind = labels::proposal(row.proposal.kind);
    if row.sensitive && !sens::shown(current, Sensitivity::Sensitive) {
        return hidden_card(
            SENSITIVE_PROPOSAL,
            row.proposal.created_at,
            now,
            tz,
            current,
        );
    }
    html! {
        div class="inbox-card" {
            h3 { (row.proposal.summary) }
            p class="muted" {
                (kind)
                " · " (fmt::date_cell(row.proposal.created_at, now, tz))
                @if row.proposal.state == ProposalState::Deferred {
                    " " span class="tag" { "Asked again" }
                }
            }
            @if !row.lines.is_empty() {
                ul {
                    @for (at, line) in row.lines.iter().enumerate() {
                        (change_line(row, at, line, old_titles))
                    }
                }
            }
            @if !row.evidence.is_empty() {
                (evidence_line(&row.evidence))
            }
            (buttons(&row.buttons, current.view.csrf_token.as_str(), true))
        }
    }
}

/// The items a proposal is about: a muted "About:" with
/// the links separated by commas, or a list when there are more than three —
/// the links never run into each other.
fn evidence_line(evidence: &[EvidenceItem]) -> Markup {
    if evidence.len() > 3 {
        return html! {
            p class="muted" { "About:" }
            ul {
                @for item in evidence {
                    li { (evidence_link(item)) }
                }
            }
        };
    }
    html! {
        p class="muted" {
            "About: "
            @for (at, item) in evidence.iter().enumerate() {
                @if at > 0 {
                    ", "
                }
                (evidence_link(item))
            }
        }
    }
}

/// One change line: an `Update` op whose patch sets only the
/// title shows the new title first and the muted "was: <old>" under it, the old
/// read from `old_titles` — never parsed from the engine's line. Every other op
/// keeps the engine's line.
fn change_line(
    row: &InboxProposal,
    at: usize,
    line: &str,
    old_titles: &BTreeMap<ItemId, String>,
) -> Markup {
    if let Some(ChangeOp::Update { id, patch, .. }) = row.proposal.change.ops.get(at)
        && title_only(patch)
        && let Some(new) = &patch.title
        && let Some(old) = old_titles.get(id)
    {
        return html! {
            li {
                (new)
                span class="muted inbox-was" { "was: " (old) }
            }
        };
    }
    html! {
        li { (line) }
    }
}

/// Whether `patch` changes only the title: the patch equals a
/// default patch carrying the same title — every other field left alone. A
/// structural check on the patch — the rendered lines are never parsed.
pub(crate) fn title_only(patch: &ItemPatch) -> bool {
    patch.title.is_some()
        && *patch
            == ItemPatch {
                title: patch.title.clone(),
                ..ItemPatch::default()
            }
}

/// One evidence item as a link to its page: the title, the title with `(removed)`
/// for a closed item, `(unknown item)` when the store no longer knows the id.
fn evidence_link(item: &EvidenceItem) -> Markup {
    let title = match &item.title {
        Some(title) if item.removed => format!("{title} (removed)"),
        Some(title) => title.clone(),
        None => "(unknown item)".to_string(),
    };
    html! {
        a href=(format!("/items/{}", item.id)) { (title) }
    }
}

/// The "Questions" section: one card per open ask, newest first. The empty part
/// shows nothing.
pub(crate) fn questions_section(
    asks: &[OpenAsk],
    current: &Current,
    tz: &TimeZone,
    now: Timestamp,
) -> Markup {
    html! {
        section {
            @for ask in asks {
                (question_row(ask, current, tz, now))
            }
        }
    }
}

/// One question card: the item title as the `h3` link (`Ask` has
/// no text of its own), the question in the text colour, the muted line —
/// asked, due, project and person — and the buttons; an `Event` row also links
/// "Edit the date" to the item's editor. Sensitive and not shown: the hidden
/// card.
fn question_row(ask: &OpenAsk, current: &Current, tz: &TimeZone, now: Timestamp) -> Markup {
    let question = labels::ask(ask.ask.surface);
    if !sens::shown(current, ask.item.sensitivity) {
        return hidden_card(SENSITIVE_QUESTION, ask.ask.asked_at, now, tz, current);
    }
    html! {
        div class="inbox-card" {
            h3 { (linked_title(&ask.item, current)) }
            p { (question) }
            p class="muted" {
                "asked " (fmt::date_cell(ask.ask.asked_at, now, tz))
                @if let Some(due) = due_text(&ask.item) {
                    " · due " (due)
                }
                @if let Some(project) = &ask.project {
                    " · Project: " (linked_title(project, current))
                }
                @if let Some(person) = &ask.person {
                    " · For: " (linked_title(person, current))
                }
            }
            @if ask.ask.surface == AskSurface::Event {
                p {
                    a href=(format!("/items/{}/edit", ask.item.id)) { "Edit the date" }
                }
            }
            (buttons(&ask.buttons, current.view.csrf_token.as_str(), true))
        }
    }
}

/// The one card a sensitive entry shows with the session's toggle off: the `h3` fixed kind words, the date in the muted
/// line and the button that turns the switch on and comes back to `/inbox` —
/// no summary, no title, no line, no decision button.
fn hidden_card(
    words: &str,
    at: Timestamp,
    now: Timestamp,
    tz: &TimeZone,
    current: &Current,
) -> Markup {
    html! {
        div class="inbox-card" {
            h3 { (words) }
            p class="muted" { (fmt::date_cell(at, now, tz)) }
            form method="post" action="/session/sensitive" class="inbox-reveal" {
                input type="hidden" name="csrf" value=(current.view.csrf_token.as_str());
                input type="hidden" name="on" value="1";
                input type="hidden" name="next" value="/inbox";
                button type="submit" class="btn btn-secondary" { "Show sensitive things" }
            }
        }
    }
}

/// One linked item's title: the title when the session shows its sensitivity,
/// the [`HIDDEN`] marker when it does not. The link stays either way — the id
/// is not content (the item page's rule).
fn linked_title(item: &Item, current: &Current) -> Markup {
    let title = if sens::shown(current, item.sensitivity) {
        html! { (item.title) }
    } else {
        html! { (HIDDEN) }
    };
    html! {
        a href=(format!("/items/{}", item.id)) { (title) }
    }
}

/// The item's due date as `YYYY-MM-DD`, with the time of day when it has one.
fn due_text(item: &Item) -> Option<String> {
    let date = item.due?;
    let mut text = date.strftime("%Y-%m-%d").to_string();
    if let Some(time) = item.due_time {
        text.push(' ');
        text.push_str(&time.strftime("%H:%M").to_string());
    }
    Some(text)
}
