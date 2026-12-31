//! The "I stopped asking about" line: when the review's silence run about a
//! subject reaches three unanswered asks, the review stops asking for thirty days and
//! the next morning says so once, with no buttons. The stop is announced through a
//! per-stop `kv` mark, keyed by the subject and the stop's start — the state, never
//! re-derived from time — so a skipped morning does not lose the line and a later one
//! does not repeat it.

use super::kv;
use crate::deps::Deps;
use crate::error::EngineError;
use crate::review::silence::{self, SILENCE_SCAN_DAYS};
use jiff::SignedDuration;
use jiff::civil::Date;
use letopis_core::attention::Ask;
use letopis_core::ids::ItemId;
use letopis_core::item::Sensitivity;
use std::collections::BTreeMap;

/// Longest one line may be: short chat status lines are capped at 200 characters (R13).
const LINE_CAP: usize = 200;
/// The `kv` key prefix of the announced stops:
/// `morning:stopped:<item_id>:<start date>` — written when the morning message actually
/// went out. The marker is the state: a stop is listed once, never re-derived from time.
pub(crate) const ANNOUNCED_PREFIX: &str = "morning:stopped:";
/// How many newest announced keys are kept; older ones are deleted.
const RETAINED_ANNOUNCED: usize = 50;

/// One subject the review stopped asking about, for the morning's line.
#[derive(Debug, Clone, PartialEq)]
pub(super) struct Stopped {
    /// The item the review stopped asking about.
    pub item: ItemId,
    /// The stop's start day: the third unanswered ask, in the user's time zone.
    pub start: Date,
    /// The item's title, as the line names it.
    pub title: String,
    /// Whether the item is sensitive — the push never carries its title.
    pub private: bool,
}

/// The running stops that have no announced mark, sorted by title. The stop itself
/// comes from [`silence::stop_in`] — the same model the review's picking uses, so the
/// two cannot disagree — and a stop is skipped when its item is no longer live. A `kv`
/// read that fails logs and lists the stop anyway: a duplicate line beats a missed one.
///
/// # Errors
///
/// [`EngineError::Store`] with any store failure while reading the ledger.
pub(super) async fn collect(deps: &Deps) -> Result<Vec<Stopped>, EngineError> {
    let now = deps.clock.now();
    let since = now
        .saturating_sub(SignedDuration::from_hours(
            24 * i64::from(SILENCE_SCAN_DAYS),
        ))
        .unwrap_or(now);
    // The ledger rows per subject; the silence model reads each subject's run.
    let mut by_item: BTreeMap<ItemId, Vec<Ask>> = BTreeMap::new();
    for ask in deps.store.asks_since(since).await? {
        if let Some(item) = ask.subject_item {
            by_item.entry(item).or_default().push(ask);
        }
    }
    let mut out = Vec::new();
    for (id, asks) in by_item {
        let Some(stop) = silence::stop_in(&asks, now) else {
            continue;
        };
        let Some(item) = deps.store.item(id).await? else {
            continue;
        };
        // A closed item needs no "still want it?" answer: the stop has nothing to ask.
        if !item.status.is_live() {
            continue;
        }
        let start = stop.start.to_zoned_datetime(deps.clock.time_zone()).date();
        let key = announced_key(id, start);
        match deps.store.kv_get(&key).await {
            Ok(Some(_)) => continue, // An earlier morning listed this stop.
            Ok(None) => {}
            Err(e) => tracing::warn!(
                error = %e, key,
                "could not check the announced stops; listing anyway"
            ),
        }
        out.push(Stopped {
            item: id,
            start,
            title: item.title,
            private: item.sensitivity == Sensitivity::Sensitive,
        });
    }
    out.sort_by(|a, b| a.title.cmp(&b.title).then_with(|| a.item.cmp(&b.item)));
    Ok(out)
}

/// The `kv` key that records `item`'s stop starting on `start` as announced:
/// `morning:stopped:<item_id>:<start date>`.
fn announced_key(item: ItemId, start: Date) -> String {
    format!("{ANNOUNCED_PREFIX}{item}:{start}")
}

/// Records the stops the morning message showed as announced, so the same stop is
/// never listed twice. The pairs are the ones the message showed — not a fresh
/// collection — so a stop that begins after the message went out is still listed the
/// next morning. Failures log, never fatal: a failed mark costs at most a duplicate
/// line tomorrow. Then the oldest announced keys are pruned.
pub(super) async fn mark_announced(deps: &Deps, shown: &[(ItemId, Date)]) {
    for (item, start) in shown {
        let key = announced_key(*item, *start);
        let value = serde_json::Value::String(start.to_string());
        if let Err(e) = deps.store.kv_set(&key, &value).await {
            tracing::warn!(error = %e, key, "could not record an announced stop");
        }
    }
    kv::prune_dated_keys(
        deps,
        ANNOUNCED_PREFIX,
        RETAINED_ANNOUNCED,
        "could not list the announced stops",
        "could not delete an old announced stop",
    )
    .await;
}

/// The morning's line and the stops it actually names.
#[derive(Debug, Clone, PartialEq)]
pub(super) struct StoppedLine {
    /// The line's text: whole titles only, its ending kept.
    pub text: String,
    /// The stops the line names, in the line's order — the only ones the send marks.
    pub shown: Vec<(ItemId, Date)>,
}

/// The morning's line: "I stopped asking about: X, Y — say if you still want
/// them", naming as many whole titles as fit in [`LINE_CAP`] and ending "and N more —
/// say if you still want them" when some do not. `None` when not even one whole title
/// fits; the stops stay unmarked and a later morning tries again.
pub(super) fn line(stops: &[Stopped]) -> Option<StoppedLine> {
    let prefix = "I stopped asking about: ";
    // The most titles first: the first count that fits is the line with the most of
    // them, and its "and N more" names exactly the ones left out.
    for count in (1..=stops.len()).rev() {
        let more = stops.len() - count;
        let ending = if more == 0 {
            " — say if you still want them".to_string()
        } else {
            format!(" and {more} more — say if you still want them")
        };
        let titles: Vec<&str> = stops[..count]
            .iter()
            .map(|stopped| stopped.title.as_str())
            .collect();
        let text = format!("{prefix}{}{ending}", titles.join(", "));
        if text.chars().count() <= LINE_CAP {
            return Some(StoppedLine {
                text,
                shown: stops[..count]
                    .iter()
                    .map(|stopped| (stopped.item, stopped.start))
                    .collect(),
            });
        }
    }
    None
}
