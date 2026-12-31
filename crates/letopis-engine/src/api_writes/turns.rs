//! Conversation turns from an assistant app: each exchange is stored under its
//! session's channel `api:{client}:{session}` (the channel an API capture carries), once per
//! `(client, session, key)`. Nothing is filed here.

use jiff::{SignedDuration, Timestamp};
use letopis_core::ids::TurnId;
use letopis_core::turn::{Speaker, Turn};

use super::{MAX_TEXT_CHARS, WriteError, check_key, check_session};
use crate::deps::Deps;
use crate::error::EngineError;

/// The most turns one request may carry.
pub const MAX_TURNS: usize = 20;

/// Blocks an assistant plugin injects into its own prompts; they are not what anyone said.
const FENCES: [(&str, &str); 2] = [
    ("<letopis-context>", "</letopis-context>"),
    ("<letopis-profile>", "</letopis-profile>"),
];

/// One turn sent by an assistant app.
#[derive(Debug, Clone)]
pub struct ApiTurn {
    /// The sender's own key for this turn (the same key twice stores one turn).
    pub key: String,
    /// [`Speaker::User`] for the user, [`Speaker::Assistant`] for the app.
    pub speaker: Speaker,
    /// What was said.
    pub text: String,
    /// When it was said, when the sender knows.
    pub at: Option<Timestamp>,
}

/// What a request did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TurnsOutcome {
    /// Turns saved.
    pub stored: usize,
    /// Turns whose key was already stored.
    pub duplicates: usize,
    /// Turns that were empty once the fences came out.
    pub skipped: usize,
    /// How many of the request's turns were the user's, new or already stored.
    pub owner_turns: usize,
}

/// Removes every closed `open … close` block, the tags included. An opening tag with no
/// closing tag after it stays as it is.
fn strip_block(text: &str, open: &str, close: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find(open) {
        let Some(len) = rest[start + open.len()..].find(close) else {
            break;
        };
        out.push_str(&rest[..start]);
        rest = &rest[start + open.len() + len + close.len()..];
    }
    out.push_str(rest);
    out
}

/// The text to store: fences removed, trimmed, cut to [`MAX_TEXT_CHARS`] characters.
fn clean(text: &str) -> String {
    let mut text = text.to_string();
    for (open, close) in FENCES {
        text = strip_block(&text, open, close);
    }
    text.trim().chars().take(MAX_TEXT_CHARS).collect()
}

/// Stores the turns of one session, in the order sent.
///
/// A turn with no `at`, or one later than now, is stored as now; those turns are spaced a
/// microsecond apart (the last one at now) so they keep their order when read back.
///
/// # Errors
///
/// [`WriteError::Invalid`] for a bad session, a count outside `1..=`[`MAX_TURNS`] or a bad key;
/// [`WriteError::Engine`] when the store fails.
pub async fn store_turns(
    deps: &Deps,
    client: &str,
    session: &str,
    turns: Vec<ApiTurn>,
) -> Result<TurnsOutcome, WriteError> {
    check_session(session)?;
    if turns.is_empty() || turns.len() > MAX_TURNS {
        return Err(WriteError::Invalid(format!(
            "turns must hold 1 to {MAX_TURNS} turns"
        )));
    }
    for turn in &turns {
        check_key(&turn.key)?;
    }
    let now = deps.clock.now();
    let channel = format!("api:{client}:{session}");
    let count = turns.len();
    let mut outcome = TurnsOutcome {
        stored: 0,
        duplicates: 0,
        skipped: 0,
        owner_turns: 0,
    };
    for (i, turn) in turns.into_iter().enumerate() {
        let text = clean(&turn.text);
        if text.is_empty() {
            outcome.skipped += 1;
            continue;
        }
        let behind = SignedDuration::from_micros(i64::try_from(count - 1 - i).unwrap_or(0));
        let at = turn
            .at
            .filter(|at| *at <= now)
            .unwrap_or_else(|| now.checked_sub(behind).unwrap_or(now));
        let row = Turn {
            id: TurnId::derived(client, session, &turn.key),
            channel: channel.clone(),
            speaker: turn.speaker,
            text,
            capture: None,
            sensitivity: Default::default(),
            at,
        };
        if row.speaker == Speaker::User {
            outcome.owner_turns += 1;
        }
        if deps
            .store
            .add_turn_once(&row)
            .await
            .map_err(EngineError::from)?
        {
            outcome.stored += 1;
        } else {
            outcome.duplicates += 1;
        }
    }
    Ok(outcome)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every closed block goes, both kinds; an unclosed tag stays.
    #[test]
    fn fences_come_out_everywhere() {
        let text = "a <letopis-context>x</letopis-context> b <letopis-profile>y</letopis-profile>\
                    <letopis-context>z</letopis-context> c <letopis-context>open";
        assert_eq!(clean(text), "a  b  c <letopis-context>open");
        assert_eq!(clean("<letopis-context>only</letopis-context>"), "");
    }
}
