//! The recent conversation and the resumable Bayun question. The
//! parent's `assemble_with_hits` calls [`recent_turns`]; the rest is private here.

use crate::deps::Deps;
use crate::error::EngineError;
use jiff::{SignedDuration, Timestamp};
use letopis_core::capture::Capture;
use letopis_core::item::Sensitivity;
use letopis_core::turn::{Speaker, Turn};

/// Most recent turns shown.
pub(crate) const MAX_TURNS: u32 = 12;
/// The recent conversation window, in hours.
pub(crate) const RECENT_WINDOW_HOURS: i64 = 2;
/// How long after Bayun's question a message may still resume it, in minutes:
/// a question is only "just asked" within this window; after it the
/// model's own `both` is trusted, so an unrelated capture never re-runs a stale one.
const RESUME_WINDOW_MINUTES: i64 = 30;

/// The recent turns of the capture's channel, oldest first, as "user: …" / "bayun: …",
/// the strictest sensitivity among them (the request that shows them goes out at that level),
/// plus the question Bayun asked last **only when it can still be resumed**: the most
/// recent turn is one of Bayun's ending in a question, it is
/// within [`RESUME_WINDOW_MINUTES`], and no capture but this one has arrived since that
/// turn. Otherwise `None` — the conversation has moved on, and the model's own `both`
/// is trusted rather than a stale question re-run.
pub(super) async fn recent_turns(
    deps: &Deps,
    capture: &Capture,
    now: Timestamp,
) -> Result<(Vec<String>, Option<String>, Sensitivity), EngineError> {
    let turns = recent_turn_rows(deps, capture, now).await?;
    let sensitivity = sensitivity_of_turns(&turns);
    let lines: Vec<String> = turns.iter().map(turn_line).collect();
    let mut last_bayun_question = None;
    if let Some(turn) = turns.last()
        && turn.speaker == Speaker::Bayun
        && turn.text.trim().ends_with('?')
        && resumable(deps, capture, turn, now).await?
    {
        last_bayun_question = Some(last_question(turn.text.trim()));
    }
    Ok((lines, last_bayun_question, sensitivity))
}

/// The strictest sensitivity of a set of turns: `Sensitive` when any one is, else `Normal`.
/// No turn is dropped for being sensitive; the request that shows them is raised instead.
#[must_use]
pub(crate) fn sensitivity_of_turns(turns: &[Turn]) -> Sensitivity {
    turns.iter().fold(Sensitivity::Normal, |acc, turn| {
        acc.stricter(turn.sensitivity)
    })
}

/// The recent turns of the capture's channel: the last [`RECENT_WINDOW_HOURS`]
/// hours, at most [`MAX_TURNS`], oldest first — the raw rows both prompt builders read.
pub(crate) async fn recent_turn_rows(
    deps: &Deps,
    capture: &Capture,
    now: Timestamp,
) -> Result<Vec<Turn>, EngineError> {
    let channel = capture.input.channel.as_deref().unwrap_or("cli");
    let since = now
        .saturating_sub(SignedDuration::from_secs(RECENT_WINDOW_HOURS * 3600))
        .unwrap_or(now);
    Ok(deps.store.recent_turns(channel, since, MAX_TURNS).await?)
}

/// Whether Bayun's question turn can still be resumed: the question is
/// "just asked" within [`RESUME_WINDOW_MINUTES`], and no capture but the one being
/// processed has arrived since that turn — anything else in between means the question
/// was already answered or dropped, and an unrelated capture must not re-run it.
async fn resumable(
    deps: &Deps,
    capture: &Capture,
    turn: &Turn,
    now: Timestamp,
) -> Result<bool, EngineError> {
    let cutoff = now
        .saturating_sub(SignedDuration::from_mins(RESUME_WINDOW_MINUTES))
        .unwrap_or(now);
    if turn.at < cutoff {
        return Ok(false);
    }
    // No other capture arrived since the turn: this capture is the first message after
    // the question. Two is enough to tell "just this one" from "something else too".
    let arrivals = deps.store.captures_saved_since(turn.at, 2).await?;
    Ok(!arrivals.iter().any(|seen| seen.id != capture.id))
}

/// The last sentence of `text`: a resumed question is the question Bayun
/// asked, not the whole turn ("I found the GPU. Want me to add it?" → "Want me to add
/// it?"). A sentence ends at `.`, `!` or `?` followed by whitespace or the end.
fn last_question(text: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    let mut start = 0;
    for (i, &c) in chars.iter().enumerate() {
        if matches!(c, '.' | '!' | '?') {
            let mut next = i + 1;
            while next < chars.len() && chars[next].is_whitespace() {
                next += 1;
            }
            if next < chars.len() {
                start = next;
            }
        }
    }
    chars[start..].iter().collect()
}

/// One turn as a prompt line.
pub(crate) fn turn_line(turn: &Turn) -> String {
    let who = match turn.speaker {
        Speaker::User => "user",
        Speaker::Bayun => "bayun",
        Speaker::Assistant => "assistant",
    };
    format!("{who}: {}", turn.text)
}
