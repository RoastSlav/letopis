//! The run page's heading and its two forms: the label with the first
//! shown item's title, the time, the "From: " line, and the inbox's reveal
//! form for the page's sensitive line. No id of the capture or the run stands
//! in the visible text.

use jiff::{Timestamp, tz::TimeZone};
use letopis_core::change::RunKind;
use letopis_core::ids::RunId;
use maud::{Markup, html};

use crate::fmt;
use crate::labels;
use crate::session_mw::Current;

/// The message characters the "From: " line shows.
pub(super) const MESSAGE_CHARS: usize = 120;

/// The heading: the run's label with the first changed item's
/// title when it may be shown, then the time as one `<time>` and — when `from`
/// is Some — " · From: " with the message's first characters, linked to
/// nothing. The undo-all form (`undo`) stands on the heading's
/// row at its right from 40rem up and below the words on a phone
/// (`.run-head` in the sheet).
pub(super) fn heading(
    kind: RunKind,
    title: Option<&str>,
    at: Timestamp,
    now: Timestamp,
    tz: &TimeZone,
    from: Option<&str>,
    undo: Option<&Markup>,
) -> Markup {
    html! {
        div class="run-head" {
            div {
                h1 {
                    (labels::run(kind))
                    @if let Some(title) = title {
                        " · " (title)
                    }
                }
                p {
                    (fmt::date_cell(at, now, tz))
                    @if let Some(message) = from {
                        " · From: " (message)
                    }
                }
            }
            @if let Some(undo) = undo {
                (undo)
            }
        }
    }
}

/// The sensitive line above the list: "Some changes are sensitive."
/// with the inbox's reveal button — the form turns the session's switch on and
/// comes back to the run; no switch button stands here.
pub(super) fn reveal(current: &Current, run: RunId) -> Markup {
    html! {
        form method="post" action="/session/sensitive" class="run-reveal" {
            input type="hidden" name="csrf" value=(current.view.csrf_token.as_str());
            input type="hidden" name="on" value="1";
            input type="hidden" name="next" value=(format!("/log/{run}"));
            p class="muted" { "Some changes are sensitive." }
            button type="submit" class="btn btn-secondary" { "Show sensitive things" }
        }
    }
}
