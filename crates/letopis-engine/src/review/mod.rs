//! The evening review: at `schedule.evening_review`, send a few
//! self-contained cards about this week, each with Done / Not now / Not doing it buttons,
//! and act on the answers. The review asks only for real reasons: items the user's own words touched two to seven days ago and still open, items
//! that are due soon or overdue, promised items and items whose wait was met. Focus is only
//! what the user said (filing and check runs; the night's tidy adds none), and a card is
//! never about a sibling — nothing is asked because its project, topic or person was
//! touched, and there is no older-item slot: dormant items come back when the user
//! mentions them. Fewer than three worth asking means a quiet evening — nothing goes out.
//!
//! The picking and the ranking are pure of chat; [`send`](job) delivers the cards and
//! [`act`] applies an answer through the change log (RunKind `User`), so every answer is
//! logged and undoable.
//!
//! The review reads and writes the attention ledger like every surface that asks:
//! a card that goes out is an ask on the record, a button press is its answer, and the
//! picking keeps off what was asked recently — an unanswered ask in the last
//! [`UNANSWERED_BLOCK_DAYS`] days, or a "Not now" in the last [`NOT_NOW_BLOCK_DAYS`] —
//! unless the item became overdue, due soon or its wait was met since. A silence run of
//! [`silence::SILENCE_ASK_COUNT`] unanswered Review asks stops the review about that
//! subject for [`silence::SILENCE_STOP_DAYS`] days — silence is an answer, and
//! the next morning says so once. Items created on the review's local day are not
//! candidates, and the evening's budget is what is left of the day's asking budget after
//! the other surfaces.

mod act;
mod answers;
mod cards;
mod job;
mod message;
mod open_asks;
mod past_events;
pub(crate) mod silence;

pub use act::{act, act_on_message};
pub use job::EveningReview;
pub use message::{ReviewMessage, render_message};
pub(crate) use open_asks::listable_asks;
pub use open_asks::{OPEN_ASK_LIMIT, OpenAsk, open_asks};

use crate::attention;
use crate::deps::Deps;
use crate::error::EngineError;
use crate::focus::{FocusSignal, FocusSource, Ranked, Reason, rank, waiting_met};
use jiff::civil::Date;
use jiff::{SignedDuration, Timestamp};
use letopis_core::attention::AskSurface;
use letopis_core::change::ChangeOp;
use letopis_core::chat::{Button, CardAction};
use letopis_core::ids::ItemId;
use letopis_core::item::{Item, ItemKind, Strength};
use letopis_core::ports::ItemQuery;
use std::collections::BTreeMap;

/// The most cards one evening review sends (at most 3–5 follow-ups).
pub const MAX_CARDS: usize = 5;
/// Fewer cards than this means a quiet evening: nothing goes out.
pub const MIN_CARDS: usize = 3;
/// Past-event cards may take at most this much of the evening,
/// so a backlog still leaves room for review cards.
pub(crate) const MAX_EVENT_CARDS: usize = 3;
/// How many days of change log the waiting-met record reads (this week first).
const FOCUS_DAYS: u32 = 7;
/// A follow-up needs the user's touch at least this many days ago: what was said
/// today or yesterday is still fresh in the user's mind, and the morning and the day's
/// own receipts already spoke of it.
pub(crate) const FOLLOW_UP_MIN_DAYS: i32 = 2;
/// A follow-up needs the user's touch at most this many days ago: older than a
/// week, the user's words no longer say "now".
pub(crate) const FOLLOW_UP_MAX_DAYS: i32 = 7;
/// After this many consecutive skips the gentle fade asks "someday or drop?".
pub(crate) const FADE_AFTER_SKIPS: u32 = 4;
/// An item older than this (by creation) counts as "old" for the background rule.
pub(crate) const OLD_AFTER_DAYS: i64 = 14;
/// An unanswered ask keeps the item out of the review for this many days: the
/// owner was asked recently and has not answered — asking again tonight is the nag the
/// ledger exists to stop.
pub(crate) const UNANSWERED_BLOCK_DAYS: u32 = 3;
/// A "Not now" answer keeps the item out of the review for this many days.
pub(crate) const NOT_NOW_BLOCK_DAYS: u32 = 7;
/// At most this many cards from the same project per evening.
pub(crate) const MAX_PROJECT_CARDS: usize = 2;
/// The reason prefix every evening review answer carries: the answers go through the
/// change log as user runs, but they are not fresh touches — [`FocusSignal::recent`] reads
/// only filing and check runs and also skips these rows by this prefix.
pub const REVIEW_ANSWER_REASON: &str = "review answer: ";

/// One card of the evening review: the item it is about, the message text (a
/// self-contained line plus a line of why), and the answer buttons.
#[derive(Debug, Clone, PartialEq)]
pub struct Card {
    /// The item the card is about.
    pub item: ItemId,
    /// The message text: the self-contained line, then the why line, joined by a newline.
    pub text: String,
    /// The card's entry in the one evening message: the bold title and what
    /// kind of thing it is, without a number.
    pub heading: String,
    /// The one line of why, as the entry's small line.
    pub why: String,
    /// The answer buttons.
    pub buttons: Vec<Button>,
    /// The attention-ledger surface this card belongs to.
    pub surface: AskSurface,
}

/// The answer to a card button: the text to reply with, and any buttons the reply
/// carries (the gentle fade's two choices, the drop confirmation).
#[derive(Debug, Clone, PartialEq)]
pub struct CardReply {
    /// The reply text (a short chat status line, capped at 200 characters, R13).
    pub text: String,
    /// Buttons the reply carries; empty for a plain acknowledgement.
    pub buttons: Vec<Button>,
}

impl CardReply {
    /// A plain reply with no buttons.
    pub(crate) fn text(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            buttons: Vec::new(),
        }
    }
}

/// The cards worth asking about tonight, in review order: follow-ups on the
/// owner's own words two to seven days ago first, then promised, overdue, due-soon and
/// wait-met items; never a sibling, never a dormant item. At most [`MAX_CARDS`], and at most what the day's
/// asking budget still leaves after the other surfaces' asks ([`attention::review_room`]).
/// Snoozed, backgrounded and due-today items never appear; neither do items created on the
/// review's local day, nor items the ledger shows were asked recently and not answered
/// out of the ordinary ([`blocked`]). Past open events whose day has passed get one event
/// card, asked once and counted in the same budget. The minimum-card threshold
/// is applied by [`send`](job), not here, so a caller can see what was worth asking.
///
/// # Errors
///
/// [`EngineError::Store`] with any store failure while reading.
pub async fn pick(deps: &Deps, now: Timestamp) -> Result<Vec<Card>, EngineError> {
    let today = now.to_zoned_datetime(deps.clock.time_zone()).date();
    let room = attention::review_room(deps).await?;
    if room == 0 {
        return Ok(Vec::new());
    }
    let mut out: Vec<Card> = Vec::new();

    // Past events: one card each, asked once. At most MAX_EVENT_CARDS,
    // so a backlog still leaves room for review cards.
    for card in past_events::cards(deps, today)
        .await?
        .into_iter()
        .take(room.min(MAX_EVENT_CARDS))
    {
        out.push(card);
    }
    let room_left = room.saturating_sub(out.len());
    if room_left == 0 {
        return Ok(out);
    }

    // wants whose waiting-on condition was met this week rank up — and are the
    // only waiting items the review may ask about at all.
    let waiting = waiting_met(deps, now, FOCUS_DAYS).await?;
    let candidates = candidates(deps, now, today, &waiting).await?;
    if candidates.is_empty() {
        return Ok(out);
    }
    // One day past the follow-up window, so a touch at the window's edge on an earlier
    // clock time is still read; `select` filters by calendar day.
    let focus = FocusSignal::recent(deps, now, FOLLOW_UP_MAX_DAYS.unsigned_abs() + 1).await?;
    let ranked = rank(candidates, &focus, today, &waiting);
    let mut chosen = select(ranked, &focus, today);
    chosen.truncate(room_left);
    let titles = referenced_titles(deps, &chosen).await?;
    out.extend(
        chosen
            .iter()
            .map(|ranked| cards::card(ranked, &titles, today)),
    );
    Ok(out)
}

/// Which of the picked cards the evening review sends: every event card, and the review
/// cards only when there are at least [`MIN_CARDS`] of them — event cards
/// may go out alone, but must not pull one or two review cards out under the minimum.
/// The review job and `letopis preview` both use it, so the two cannot drift.
#[must_use]
pub fn cards_to_send(cards: Vec<Card>) -> Vec<Card> {
    let (mut to_send, review_cards): (Vec<Card>, Vec<Card>) = cards
        .into_iter()
        .partition(|card| card.surface == AskSurface::Event);
    if review_cards.len() >= MIN_CARDS {
        to_send.extend(review_cards);
    }
    to_send
}

/// Open tasks and intentions the review may ask about: not snoozed past `now`, not
/// backgrounded, not due today (the morning message had those), not a someday
/// intention — the user chose "someday", so the review stops asking — and not
/// waiting: an item with a `waiting_on` condition stays out until its condition is
/// met, and a met record clears the condition, so a met item is
/// no longer waiting and comes back; `waiting` carries the items whose condition the
/// change log recorded met. On top of that: not an item created on the
/// review's local day, and not an item the ledger shows asked recently and not
/// answered out of the ordinary ([`blocked`]).
async fn candidates(
    deps: &Deps,
    now: Timestamp,
    today: Date,
    waiting: &[ItemId],
) -> Result<Vec<Item>, EngineError> {
    let items = deps
        .store
        .list_items(&ItemQuery {
            kinds: vec![ItemKind::Task, ItemKind::Intention],
            ..ItemQuery::default()
        })
        .await?;
    let ids: Vec<ItemId> = items.iter().map(|item| item.id).collect();
    let states = deps.store.review_states(&ids).await?;
    let mut out = Vec::new();
    for item in items {
        let state = states.iter().find(|state| state.item == item.id);
        let snoozed =
            state.is_some_and(|state| state.snoozed_until.is_some_and(|until| until > now));
        let backgrounded = state.is_some_and(|state| state.background);
        let due_today = item.due == Some(today);
        let someday = item.strength == Some(Strength::Someday);
        let waits = item
            .waiting_on
            .as_deref()
            .is_some_and(|condition| !condition.trim().is_empty());
        let waiting_unmet = waits && !waiting.contains(&item.id);
        let created_today = item
            .created_at
            .to_zoned_datetime(deps.clock.time_zone())
            .date()
            == today;
        if snoozed || backgrounded || due_today || someday || waiting_unmet || created_today {
            continue;
        }
        if blocked(deps, &item, now, today).await? {
            continue;
        }
        out.push(item);
    }
    Ok(out)
}

/// Whether the ledger keeps the item out of tonight's review: silence
/// first — a run of [`silence::SILENCE_ASK_COUNT`] unanswered Review asks stops the
/// review for [`silence::SILENCE_STOP_DAYS`] days, absolutely — then asked
/// and unanswered within [`UNANSWERED_BLOCK_DAYS`], or answered "Not now" within
/// [`NOT_NOW_BLOCK_DAYS`] — unless it became overdue, due soon or its wait was met
/// since that ask ([`revived`]).
async fn blocked(
    deps: &Deps,
    item: &Item,
    now: Timestamp,
    today: Date,
) -> Result<bool, EngineError> {
    // Silence is an answer: three unanswered asks stop the review for
    // thirty days, whatever the item became since.
    if silence_stopped(deps, item.id, now).await? {
        return Ok(true);
    }
    let asks = attention::recently_asked(deps, Some(item.id), None, NOT_NOW_BLOCK_DAYS).await?;
    for ask in asks {
        // The window starts at the ask, or at the press for an answered one.
        let (from, blocked_answer) = match (ask.answered_at, ask.answer.as_deref()) {
            (Some(answered), Some(answer)) => (answered, Some(answer)),
            (None, _) => (ask.asked_at, None),
            // An ask stamped answered without an answer name: neither rule fits it.
            _ => continue,
        };
        let window = if blocked_answer.is_none() {
            UNANSWERED_BLOCK_DAYS
        } else {
            NOT_NOW_BLOCK_DAYS
        };
        let window_start = now
            .saturating_sub(SignedDuration::from_hours(24 * i64::from(window)))
            .unwrap_or(now);
        if from < window_start {
            continue; // Outside the window: the ask is old news.
        }
        // Only an unanswered ask or a "Not now" blocks; any other answer moved on.
        if blocked_answer.is_some() && blocked_answer != Some(CardAction::NotNow.as_str()) {
            continue;
        }
        if !revived(deps, item, from, today).await? {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Whether the review has stopped asking about `item`: the shared silence
/// model finds a running stop in the ledger's unanswered Review asks for it. The stop
/// is absolute against what the item became — only answering the third ask itself
/// lifts it — and the next morning says so once ([`crate::morning`]).
async fn silence_stopped(deps: &Deps, item: ItemId, now: Timestamp) -> Result<bool, EngineError> {
    let asks =
        attention::recently_asked(deps, Some(item), None, silence::SILENCE_SCAN_DAYS).await?;
    Ok(silence::stop_in(&asks, now).is_some())
}

/// Whether something new happened to the item since `from`: it became
/// overdue or due soon — its due state is stronger today than on `from`'s day — or
/// the change log recorded its wait met after `from`.
async fn revived(
    deps: &Deps,
    item: &Item,
    since: Timestamp,
    today: Date,
) -> Result<bool, EngineError> {
    let since_day = since.to_zoned_datetime(deps.clock.time_zone()).date();
    if due_rank(item.due, today) > due_rank(item.due, since_day) {
        return Ok(true);
    }
    waiting_met_since(deps, item.id, since).await
}

/// How strong the item's due state is on `day`: overdue (2), due today or soon (1),
/// nothing (0) — focus.rs's windows, for the revival rule only.
fn due_rank(due: Option<Date>, day: Date) -> u8 {
    match due {
        None => 0,
        Some(due) if due < day => 2,
        Some(due) if due == day => 1,
        Some(due) => {
            let soon = day
                .checked_add(SignedDuration::from_hours(24 * crate::focus::DUE_SOON_DAYS))
                .unwrap_or(day);
            if due <= soon { 1 } else { 0 }
        }
    }
}

/// Whether the change log recorded the item's wait met at or after `since`: an
/// update whose reason carries [`crate::focus::WAITING_MET_REASON`], not undone.
async fn waiting_met_since(
    deps: &Deps,
    item: ItemId,
    since: Timestamp,
) -> Result<bool, EngineError> {
    for change in deps.store.item_history(item).await? {
        if change.undone_at.is_some() {
            continue;
        }
        if let ChangeOp::Update { reason, .. } = &change.op
            && reason.starts_with(crate::focus::WAITING_MET_REASON)
            && change.at >= since
        {
            return Ok(true);
        }
    }
    Ok(false)
}

/// The selection order: only real reasons ask.
///
/// Pass 1 takes follow-ups: items the user's own words touched between
/// [`FOLLOW_UP_MIN_DAYS`] and [`FOLLOW_UP_MAX_DAYS`] days ago (the item's own entry —
/// never a sibling in its project, topic or person), newest touch first. Pass 2 takes the
/// items with a reason of their own: promised, overdue, due soon or a met wait, in rank
/// order. Dormant items never come in — they return when the user mentions them, through
/// filing. Truncated to [`MAX_CARDS`]; at most [`MAX_PROJECT_CARDS`] cards from the same
/// project per evening. A chosen follow-up's reasons are rewritten to say what the
/// owner did: its own touch.
fn select(ranked: Vec<Ranked>, focus: &FocusSignal, today: Date) -> Vec<Ranked> {
    let mut chosen: Vec<Ranked> = Vec::new();
    let mut per_project: BTreeMap<ItemId, usize> = BTreeMap::new();
    // Follow-ups: the item's own touch, newest first (stable on rank order for ties).
    let mut follow_ups: Vec<(Date, &Ranked)> = ranked
        .iter()
        .filter(|ranked| !ranked.item.dormant)
        .filter_map(|ranked| {
            let day = focus.item_touched(ranked.item.id)?;
            let days_ago = (today - day).get_days();
            (FOLLOW_UP_MIN_DAYS..=FOLLOW_UP_MAX_DAYS)
                .contains(&days_ago)
                .then_some((day, ranked))
        })
        .collect();
    follow_ups.sort_by_key(|(day, _)| std::cmp::Reverse(*day));
    for (day, ranked) in follow_ups {
        if chosen.len() == MAX_CARDS {
            break;
        }
        if project_full(&ranked.item, &per_project) {
            continue;
        }
        let mut picked = ranked.clone();
        picked
            .reasons
            .retain(|reason| !matches!(reason, Reason::Focus { .. }));
        picked.reasons.push(Reason::Focus {
            source: FocusSource::Item,
            day,
        });
        take(&mut chosen, &picked, &mut per_project);
    }
    // Items with a reason of their own, touched or not.
    for ranked in &ranked {
        if chosen.len() == MAX_CARDS {
            break;
        }
        if ranked.item.dormant || chosen.iter().any(|pick| pick.item.id == ranked.item.id) {
            continue;
        }
        let real_reason = ranked.reasons.iter().any(|reason| {
            matches!(
                reason,
                Reason::Promised
                    | Reason::Overdue { .. }
                    | Reason::DueSoon { .. }
                    | Reason::WaitingMet
            )
        });
        if !real_reason || project_full(&ranked.item, &per_project) {
            continue;
        }
        let mut picked = ranked.clone();
        // A project, topic or person touch is not a reason the card may give.
        picked
            .reasons
            .retain(|reason| !matches!(reason, Reason::Focus { .. }));
        take(&mut chosen, &picked, &mut per_project);
    }
    chosen
}

/// Whether the item's project already has its [`MAX_PROJECT_CARDS`] cards.
/// An item without a project is never full.
fn project_full(item: &Item, per_project: &BTreeMap<ItemId, usize>) -> bool {
    item.project
        .is_some_and(|project| per_project.get(&project).copied().unwrap_or(0) >= MAX_PROJECT_CARDS)
}

/// Takes the card and counts its project.
fn take(chosen: &mut Vec<Ranked>, ranked: &Ranked, per_project: &mut BTreeMap<ItemId, usize>) {
    if let Some(project) = ranked.item.project {
        *per_project.entry(project).or_default() += 1;
    }
    chosen.push(ranked.clone());
}

/// The titles of the projects and persons the chosen cards point at, so a card can be
/// self-contained without a store read per line.
async fn referenced_titles(
    deps: &Deps,
    chosen: &[Ranked],
) -> Result<BTreeMap<ItemId, String>, EngineError> {
    let mut ids: Vec<ItemId> = Vec::new();
    for ranked in chosen {
        ids.extend(ranked.item.project);
        ids.extend(ranked.item.person);
    }
    let mut titles = BTreeMap::new();
    for item in deps.store.items_by_id(&ids).await? {
        titles.insert(item.id, item.title);
    }
    Ok(titles)
}
