//! The silence model: a subject the user keeps ignoring is left alone.
//!
//! A **silence run** is the unbroken run of unanswered `Review`-surface asks about one
//! subject since the last thing that resets it. Answers reset it — any ask about the
//! subject on any surface, stamped answered — and so does the end of an earlier stop.
//! When the run reaches [`SILENCE_ASK_COUNT`] asks, the review stops asking about the
//! subject for [`SILENCE_STOP_DAYS`] days, measured from the third ask. A stop runs its
//! full length whatever else is answered inside it, but answering the third ask itself
//! clears the run and lifts the stop — pressing "Not now" on that card turns the ask
//! into an answer. Once a stop ends, its asks no longer count and counting starts again
//! after the end.
//!
//! A run's asks also age out relative to the ask that would complete it, never relative
//! to today: an ask counts only while it is within [`SILENCE_STOP_DAYS`] of the run's
//! newest ask. The model is one function, [`stop_in`], over the ledger's asks: the
//! review's picking and the morning's "I stopped asking about" line both call it, so the
//! two can never disagree about what a stop is.

use jiff::{SignedDuration, Timestamp};
use letopis_core::attention::{Ask, AskSurface};
use std::collections::VecDeque;

/// How many unanswered Review asks in one run start a stop.
pub(crate) const SILENCE_ASK_COUNT: usize = 3;
/// How long a stop lasts, from the third ask of its run.
pub(crate) const SILENCE_STOP_DAYS: u32 = 30;
/// How far back the model reads the ledger. The run's age limit is relative to the ask
/// that completes it, not to today: an ask counts only while it is within
/// [`SILENCE_STOP_DAYS`] of that ask. A running stop's third ask is less than
/// [`SILENCE_STOP_DAYS`] old, and every ask of its run is within [`SILENCE_STOP_DAYS`] of
/// that third ask — so the whole run is less than twice that old. A scan of this many
/// days therefore always sees the run of a running stop: a stop cannot vanish from the
/// scan while it still runs, however its asks are spaced.
pub(crate) const SILENCE_SCAN_DAYS: u32 = 2 * SILENCE_STOP_DAYS;

/// One stop of the review about a subject.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct SilenceStop {
    /// The third unanswered Review ask — when the stop starts.
    pub start: Timestamp,
    /// When the stop ends: [`SILENCE_STOP_DAYS`] after [`start`](Self::start).
    pub until: Timestamp,
}

/// One ledger event replayed by [`stop_in`], on a timestamp.
#[derive(Debug, Clone, Copy)]
enum Event {
    /// An unanswered Review ask went out.
    Ask,
    /// An ask about the subject was answered, on any surface; `ask_at` is the ask it
    /// answered.
    Answer {
        /// When the ask that got the answer went out.
        ask_at: Timestamp,
    },
}

/// The stop running at `now` for one subject's asks, if any.
///
/// The rows are the subject's asks, oldest first — the shape
/// [`crate::attention::recently_asked`] and the store's `asks_since` give. Only
/// unanswered Review asks count toward a run, and an answer of any ask about the
/// subject, on any surface, resets it. The events are replayed in time order, not just
/// the asks: an ask answered later never counts after its answer. The stop starts at the
/// third ask of a run; the first Review ask after the stop ends begins a new run.
/// Answering the third ask itself lifts the stop; answers to other asks inside it do
/// not.
pub(crate) fn stop_in(asks: &[Ask], now: Timestamp) -> Option<SilenceStop> {
    let mut events: Vec<(Timestamp, Event)> = Vec::with_capacity(asks.len());
    for ask in asks {
        if let Some(answered_at) = ask.answered_at {
            events.push((
                answered_at,
                Event::Answer {
                    ask_at: ask.asked_at,
                },
            ));
        } else if ask.surface == AskSurface::Review {
            events.push((ask.asked_at, Event::Ask));
        }
    }
    // An answer sorts before an ask on the same instant: an ask made at the very
    // moment the subject was answered starts the run after it.
    events.sort_by_key(|(at, event)| (*at, u8::from(matches!(*event, Event::Ask))));
    // The run's asks, oldest first. It never grows past the third: that ask starts the
    // stop and later asks are ignored until the stop ends.
    let mut run: VecDeque<Timestamp> = VecDeque::with_capacity(SILENCE_ASK_COUNT);
    let mut stop: Option<SilenceStop> = None;
    for (at, event) in events {
        if at > now {
            break;
        }
        match event {
            Event::Answer { ask_at } => {
                run.clear();
                // The third ask itself answered: the run the stop came from is gone.
                if stop.is_some_and(|active| active.start == ask_at) {
                    stop = None;
                }
            }
            Event::Ask => {
                if let Some(active) = stop {
                    if at < active.until {
                        continue; // Inside the stop: nothing counts.
                    }
                    // The earlier stop ended: counting starts again after it.
                    stop = None;
                    run.clear();
                }
                // An ask counts in a run only while it is within the stop's length of
                // the ask that completes it; older asks fall out of the run.
                if let Ok(cutoff) = at.checked_sub(SignedDuration::from_hours(
                    24 * i64::from(SILENCE_STOP_DAYS),
                )) {
                    while run.front().is_some_and(|oldest| *oldest < cutoff) {
                        run.pop_front();
                    }
                }
                run.push_back(at);
                if run.len() == SILENCE_ASK_COUNT {
                    let until = stop_until(at)?;
                    stop = Some(SilenceStop { start: at, until });
                }
            }
        }
    }
    stop.filter(|stop| now < stop.until)
}

/// When a stop that starts at `start` ends: [`SILENCE_STOP_DAYS`] later; `None` only
/// when the calendar cannot hold the answer.
fn stop_until(start: Timestamp) -> Option<Timestamp> {
    start
        .checked_add(SignedDuration::from_hours(
            24 * i64::from(SILENCE_STOP_DAYS),
        ))
        .ok()
}
