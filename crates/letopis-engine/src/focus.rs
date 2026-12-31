//! Focus: one ranking for the morning message, the evening review and answers. An
//! item's priority comes mostly from how closely it relates to what the user said in the
//! last few days (only filing and check runs, which carry the user's captures —
//! the night's tidy, pages, proposal accepts and dream rewrites are not the user's words),
//! plus real reasons (due, promised, a met "waiting on"). No timers, no "days since saved".

use crate::deps::Deps;
use crate::error::EngineError;
use crate::review::REVIEW_ANSWER_REASON;
use jiff::civil::Date;
use jiff::{SignedDuration, Timestamp};
use letopis_core::change::{ChangeOp, ChangeRecord, RunKind};
use letopis_core::ids::ItemId;
use letopis_core::item::{Item, Strength, Topic};
use std::collections::{BTreeMap, BTreeSet};

/// How many days of change log [`FocusSignal::recent`] reads when the caller has no opinion.
pub const DEFAULT_DAYS: u32 = 7;
/// The reason prefix a "waiting met" record carries: an update that clears the
/// condition — a met wait is no longer waiting — and
/// remembers in the change log that the waiting-on condition was met. The quick pass
/// and the closing paths ([`crate::waits`]) write it; the focus step reads it back.
pub const WAITING_MET_REASON: &str = "waiting met: ";
/// The most recent runs [`FocusSignal::recent`] scans, newest first. A personal system does
/// not file more than a few captures a day; past this many runs the oldest focus in the
/// window may be missed, which only lowers scores slightly.
const MAX_RUNS: u32 = 500;
/// The focus weight's half-life, in days: a touch loses half its weight every two days.
const HALF_LIFE_DAYS: f64 = 2.0;
/// Seconds in a day, for turning an age into days.
const SECONDS_PER_DAY: f64 = 86_400.0;

/// What the user touched in the last days, with decayed weight: per item, per topic,
/// per project and per person — each with the day it was last touched, so a
/// reason can say what and when. Built from the change log ([`FocusSignal::recent`]);
/// scoring it is pure ([`FocusSignal::score`]).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct FocusSignal {
    items: BTreeMap<ItemId, Touch>,
    topics: BTreeMap<Topic, Touch>,
    projects: BTreeMap<ItemId, Touch>,
    people: BTreeMap<ItemId, Touch>,
}

/// One focus source: the weight it carries and the day it was last touched.
#[derive(Debug, Clone, Default, PartialEq)]
struct Touch {
    weight: f64,
    last: Option<Date>,
}

impl Touch {
    /// Adds one touch's weight and keeps the newest day.
    fn add(&mut self, weight: f64, day: Date) {
        self.weight += weight;
        self.last = Some(self.last.map_or(day, |last| last.max(day)));
    }
}

impl FocusSignal {
    /// From the change log of the last `days` days (usually [`DEFAULT_DAYS`]): every item a
    /// run created or updated adds weight to itself, its topics, its project and its person —
    /// but only runs of kind `Filing` or `Check` count, since those carry the
    /// capture the user sent. Every other kind (tidy, page, answer, word fix, user, undo,
    /// import) adds nothing, and neither do runs that were undone or rows that were undone. Evening review answers (reasons carrying
    /// [`REVIEW_ANSWER_REASON`]) add nothing either — an item the user just answered stays
    /// faded. Weight decays by age: `0.5^(age_days / 2)` (half-life two
    /// days). The newest [`MAX_RUNS`] runs are scanned; older ones are ignored.
    ///
    /// # Errors
    ///
    /// [`EngineError::Store`] with any store failure while reading the change log.
    pub async fn recent(deps: &Deps, now: Timestamp, days: u32) -> Result<Self, EngineError> {
        let since = now
            .saturating_sub(SignedDuration::from_hours(24 * i64::from(days)))
            .unwrap_or(now);
        let zone = deps.clock.time_zone();
        // Per touched item: the weight and the newest time it was touched.
        let mut touched: BTreeMap<ItemId, (f64, Timestamp)> = BTreeMap::new();
        let runs = deps.store.recent_runs(None, MAX_RUNS).await?;
        for run in &runs {
            if run.at < since {
                // Newest first: everything after this is older than the window.
                break;
            }
            if run.undone || !matches!(run.kind, RunKind::Filing | RunKind::Check) {
                continue;
            }
            for change in deps.store.run_changes(run.run).await? {
                let Some(id) = touched_id(&change) else {
                    continue;
                };
                if change.undone_at.is_some() {
                    continue;
                }
                if let ChangeOp::Update { reason, .. } = &change.op
                    && reason.starts_with(REVIEW_ANSWER_REASON)
                {
                    // A review answer is not a fresh touch: the item stays faded.
                    continue;
                }
                let age_days = (now - change.at).as_secs_f64().max(0.0) / SECONDS_PER_DAY;
                let entry = touched.entry(id).or_insert((0.0, change.at));
                entry.0 += 0.5f64.powf(age_days / HALF_LIFE_DAYS);
                if change.at > entry.1 {
                    entry.1 = change.at;
                }
            }
        }
        let ids: Vec<ItemId> = touched.keys().copied().collect();
        let items = deps.store.items_by_id(&ids).await?;
        let mut signal = Self::default();
        for item in &items {
            let Some(&(weight, last)) = touched.get(&item.id) else {
                continue;
            };
            let day = last.to_zoned_datetime(zone.clone()).date();
            signal.items.entry(item.id).or_default().add(weight, day);
            for topic in &item.topics {
                signal
                    .topics
                    .entry(topic.clone())
                    .or_default()
                    .add(weight, day);
            }
            if let Some(project) = item.project {
                signal.projects.entry(project).or_default().add(weight, day);
            }
            if let Some(person) = item.person {
                signal.people.entry(person).or_default().add(weight, day);
            }
        }
        Ok(signal)
    }

    /// How closely `item` relates to the recent focus, from 0 up: its own weight, plus the
    /// weight of its topics, its project and its person.
    #[must_use]
    pub fn score(&self, item: &Item) -> f64 {
        let mut score = self.items.get(&item.id).map_or(0.0, |touch| touch.weight);
        for topic in &item.topics {
            score += self.topics.get(topic).map_or(0.0, |touch| touch.weight);
        }
        if let Some(project) = item.project {
            score += self
                .projects
                .get(&project)
                .map_or(0.0, |touch| touch.weight);
        }
        if let Some(person) = item.person {
            score += self.people.get(&person).map_or(0.0, |touch| touch.weight);
        }
        score
    }

    /// The day the item **itself** was last touched by the user's words: its own
    /// entry, not its project's, its topics' or its person's. `None` when it was not
    /// touched inside the window [`FocusSignal::recent`] read.
    #[must_use]
    pub fn item_touched(&self, id: ItemId) -> Option<Date> {
        self.items.get(&id).and_then(|touch| touch.last)
    }

    /// The strongest focus source touching `item`: the largest weight among the
    /// item itself, its project, its person and its topics, and the day that source was
    /// last touched. Ties go to the item, then the project, then the person, then the
    /// topics in their order, so the reason is stable. `None` when no weight touches the
    /// item.
    #[must_use]
    pub fn strongest(&self, item: &Item) -> Option<(FocusSource, Date)> {
        let mut best: Option<(FocusSource, Date, f64)> = None;
        let mut offer = |source: FocusSource, touch: &Touch| {
            if touch.weight <= 0.0 {
                return;
            }
            let Some(day) = touch.last else {
                return;
            };
            if best
                .as_ref()
                .is_none_or(|(_, _, weight)| touch.weight > *weight)
            {
                best = Some((source, day, touch.weight));
            }
        };
        if let Some(touch) = self.items.get(&item.id) {
            offer(FocusSource::Item, touch);
        }
        if let Some(project) = item.project
            && let Some(touch) = self.projects.get(&project)
        {
            offer(FocusSource::Project, touch);
        }
        if let Some(person) = item.person
            && let Some(touch) = self.people.get(&person)
        {
            offer(FocusSource::Person, touch);
        }
        for topic in &item.topics {
            if let Some(touch) = self.topics.get(topic) {
                offer(FocusSource::Topic(topic.clone()), touch);
            }
        }
        best.map(|(source, day, _)| (source, day))
    }
}

/// The item a change-log row gives focus weight to: the one a `Create` or `Update` touched.
/// Every other operation (a link, a removal, a topic rename) gives none.
fn touched_id(change: &ChangeRecord) -> Option<ItemId> {
    match change.op {
        ChangeOp::Create { .. } | ChangeOp::Update { .. } => change.item,
        _ => None,
    }
}

/// The items whose waiting-on condition was recorded met within the last `days` days: the change-log rows whose reason starts with [`WAITING_MET_REASON`], newest
/// first. Undone changes add nothing, and neither do undo or import runs — the same rules
/// as [`FocusSignal::recent`]. The result feeds [`rank`]'s `waiting_met`.
///
/// # Errors
///
/// [`EngineError::Store`] with any store failure while reading the change log.
pub async fn waiting_met(
    deps: &Deps,
    now: Timestamp,
    days: u32,
) -> Result<Vec<ItemId>, EngineError> {
    let since = now
        .saturating_sub(SignedDuration::from_hours(24 * i64::from(days)))
        .unwrap_or(now);
    let mut met: Vec<ItemId> = Vec::new();
    let runs = deps.store.recent_runs(None, MAX_RUNS).await?;
    for run in &runs {
        if run.at < since {
            // Newest first: everything after this is older than the window.
            break;
        }
        if run.undone || matches!(run.kind, RunKind::Undo | RunKind::Import) {
            continue;
        }
        for change in deps.store.run_changes(run.run).await? {
            let ChangeOp::Update { reason, .. } = &change.op else {
                continue;
            };
            if !reason.starts_with(WAITING_MET_REASON) || change.undone_at.is_some() {
                continue;
            }
            if let Some(id) = change.item
                && !met.contains(&id)
            {
                met.push(id);
            }
        }
    }
    Ok(met)
}

/// Bonus for an item past its due date.
const BONUS_OVERDUE: f64 = 3.0;
/// Bonus for an item due today.
const BONUS_DUE_TODAY: f64 = 2.5;
/// Bonus for an item due within the next [`DUE_SOON_DAYS`] days.
const BONUS_DUE_SOON: f64 = 1.0;
/// How many days ahead still count as "due soon". Shared with the evening
/// review's revival rule: an item that became due soon since the ask
/// comes back.
pub const DUE_SOON_DAYS: i64 = 3;
/// Bonus for an intention promised to someone.
const BONUS_PROMISED: f64 = 1.0;
/// Base score for a planned intention.
const BASE_PLANNED: f64 = 0.3;
/// Bonus for a met waiting-on condition.
const BONUS_WAITING_MET: f64 = 2.0;

/// Where a focus weight came from: the item itself, its project, its
/// person, or one of its topics — an honest reason names it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FocusSource {
    /// The item itself was touched.
    Item,
    /// Its project was touched.
    Project,
    /// Its person was touched.
    Person,
    /// One of its topics was touched.
    Topic(Topic),
}

/// Why an item ranks, in the words a card or the morning line can say.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Reason {
    /// Due today.
    DueToday,
    /// Past its due date by this many days.
    Overdue {
        /// Days past the due date.
        days: u32,
    },
    /// Due within the next [`DUE_SOON_DAYS`] days, in this many days.
    DueSoon {
        /// Days until the due date.
        days: u32,
    },
    /// Promised to someone.
    Promised,
    /// The condition it waited on has been met.
    WaitingMet,
    /// Related to what the user talked about recently: the
    /// strongest source — the item itself, its project, its person or a topic —
    /// and the day that source was last touched.
    Focus {
        /// The strongest source.
        source: FocusSource,
        /// The day that source was last touched.
        day: Date,
    },
    /// An older dormant item that recent focus relates to.
    OlderWithLink,
}

/// One ranked item: the item, its score (higher is better) and the reasons it ranks.
#[derive(Debug, Clone, PartialEq)]
pub struct Ranked {
    /// The item.
    pub item: Item,
    /// Focus relatedness plus the real reasons; higher is better.
    pub score: f64,
    /// Why it ranks, most weight first.
    pub reasons: Vec<Reason>,
}

/// Ranks `items` for a surface (the morning message, the evening review, an answer): focus
/// relatedness plus real reasons. Closed items never rank. Dormant items rank only
/// when focus relates to them, and then say so ([`Reason::OlderWithLink`]); an awake
/// imported item is a normal item. `waiting_met` carries the items whose
/// `waiting_on` condition has been met — read from the change log with [`waiting_met`].
/// Ties break by `updated_at` desc, then id, so the order is stable.
#[must_use]
pub fn rank(
    items: Vec<Item>,
    focus: &FocusSignal,
    today: Date,
    waiting_met: &[ItemId],
) -> Vec<Ranked> {
    let waiting: BTreeSet<ItemId> = waiting_met.iter().copied().collect();
    let soon_until = today
        .checked_add(SignedDuration::from_hours(24 * DUE_SOON_DAYS))
        .unwrap_or(today);
    let mut ranked: Vec<Ranked> = Vec::with_capacity(items.len());
    for item in items {
        if !item.status.is_live() {
            continue;
        }
        let related = focus.score(&item);
        // Only dormant items are held back: a woken imported item is a normal
        // item, so nothing but a dormant one is dropped here.
        let older = item.dormant;
        if older && related <= 0.0 {
            // Dormant items come back only with a stated link.
            continue;
        }
        let mut score = related;
        let mut reasons: Vec<Reason> = Vec::new();
        if let Some(due) = item.due {
            // A past event is not overdue: it gets one review card asking
            // what happened, not a daily "overdue" nag.
            let past_event = item.kind == letopis_core::item::ItemKind::Event && due < today;
            if due < today {
                if !past_event {
                    score += BONUS_OVERDUE;
                    reasons.push(Reason::Overdue {
                        days: days_between(due, today),
                    });
                }
            } else if due == today {
                score += BONUS_DUE_TODAY;
                reasons.push(Reason::DueToday);
            } else if due <= soon_until {
                score += BONUS_DUE_SOON;
                reasons.push(Reason::DueSoon {
                    days: days_between(today, due),
                });
            }
        }
        match item.strength {
            Some(Strength::Promised) => {
                score += BONUS_PROMISED;
                reasons.push(Reason::Promised);
            }
            Some(Strength::Planned) => score += BASE_PLANNED,
            // Someday and "no strength" add nothing here.
            Some(Strength::Someday) | None => {}
        }
        if waiting.contains(&item.id) {
            score += BONUS_WAITING_MET;
            reasons.push(Reason::WaitingMet);
        }
        if older {
            reasons.push(Reason::OlderWithLink);
        } else if let Some((source, day)) = focus.strongest(&item) {
            reasons.push(Reason::Focus { source, day });
        }
        ranked.push(Ranked {
            item,
            score,
            reasons,
        });
    }
    ranked.sort_by(|a, b| {
        b.score
            .total_cmp(&a.score)
            .then_with(|| b.item.updated_at.cmp(&a.item.updated_at))
            .then_with(|| a.item.id.cmp(&b.item.id))
    });
    ranked
}

/// Whole days from `from` to `to` (`to` at or after `from`), capped at 0.
fn days_between(from: Date, to: Date) -> u32 {
    u32::try_from((to - from).get_days()).unwrap_or(0)
}
