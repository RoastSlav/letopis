//! Topic-match nudges: when a capture or question touches a **dormant**
//! item (imports start dormant) or an **older** open item (not updated for
//! [`OLD_AFTER_DAYS`] days), Bayun mentions it once — one line at the end of the receipt
//! (or of the answer, when there is no receipt), with Wake and Background buttons.
//!
//! No model call: matching reuses what the capture already has — the filing's links (the
//! items its new items point at, and any `Link` ops), the search hits the quick pass
//! carried in its summary (the "similar items" it was shown; the nudge never searches or
//! embeds again), and topic overlap with the new items.
//!
//! Only a receipt or an answer carries a nudge — a capture with neither (chitchat, no
//! answerer, no channel) is not nudged, and the lookup is skipped so `mark_nudged` never
//! uses up an item silently. The carrier stamps the pick with [`stamp`]
//! (`ReviewRepo::mark_nudged`, `letopis_core::ports`) **before** the line goes out: an
//! unrecorded nudge never goes out, and a stamp that fails drops it. Each item is nudged
//! once ever — an older one again only after another [`OLD_AFTER_DAYS`] idle days with
//! `nudged_at` older than that window.
//!
//! The receipt goes to Discord, which is allowed for Sensitive titles (same as receipts
//! today); nudges never go to ntfy.

use crate::deps::Deps;
use crate::error::EngineError;
use jiff::{SignedDuration, Timestamp};
use letopis_core::change::{AppliedRun, ChangeOp, ItemRef};
use letopis_core::chat::{Button, ButtonAction, CardAction};
use letopis_core::ids::ItemId;
use letopis_core::item::{Item, Topic};
use letopis_core::ports::{ItemQuery, SearchHit};
use letopis_core::review::ReviewState;

/// An item counts as "older" when it has not been updated for this many days.
pub const OLD_AFTER_DAYS: i64 = 60;
/// A nudge line is cut to this many characters (a short chat status line, R13).
pub const LINE_CAP: usize = 200;
/// Most items the topic lookup loads in its one query.
const TOPIC_LIMIT: u32 = 50;

/// One nudge: the item Bayun mentions, with everything the receipt line needs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Nudge {
    /// The item.
    pub item: ItemId,
    /// Its title, exactly as stored.
    pub title: String,
    /// The year it was created, in the user's time zone — the "from 2023" of the line.
    pub year: i32,
}

/// The nudge line, cut char-safely to [`LINE_CAP`]:
/// `↪ Related, from 2023: "Car service at Ivan's" — still relevant?`
#[must_use]
pub fn nudge_line(nudge: &Nudge) -> String {
    let head = format!("↪ Related, from {}: ", nudge.year);
    let tail = " — still relevant?";
    // The title gets what is left after the fixed parts and the two quotes.
    let budget = LINE_CAP.saturating_sub(head.chars().count() + tail.chars().count() + 2);
    let title: String = nudge.title.chars().take(budget).collect();
    format!("{head}\"{title}\"{tail}")
}

/// The two buttons under a nudge line: Wake and Background.
#[must_use]
pub fn nudge_buttons(nudge: &Nudge) -> Vec<Button> {
    vec![
        Button {
            label: "Wake".to_string(),
            action: ButtonAction::Card {
                item: nudge.item,
                action: CardAction::Wake,
            },
        },
        Button {
            label: "Background".to_string(),
            action: ButtonAction::Card {
                item: nudge.item,
                action: CardAction::Background,
            },
        },
    ]
}

/// Whether the item may be nudged at `now`: live (open, not closed or removed), not in the
/// background, dormant or idle for [`OLD_AFTER_DAYS`] days or more, and past the once-ever
/// rule — an item is nudged once; a woken item is no longer dormant, so it cannot be
/// nudged as dormant again, and an older one again only after another [`OLD_AFTER_DAYS`]
/// idle days with `nudged_at` older than that window.
fn nudgable(item: &Item, state: &ReviewState, now: Timestamp) -> bool {
    if !item.status.is_live() || state.background {
        return false;
    }
    let idle = now - item.updated_at >= SignedDuration::from_hours(24 * OLD_AFTER_DAYS);
    if !item.dormant && !idle {
        return false;
    }
    match state.nudged_at {
        None => true,
        Some(at) => {
            !item.dormant && idle && now - at >= SignedDuration::from_hours(24 * OLD_AFTER_DAYS)
        }
    }
}

/// How good a candidate is: the search score first — a candidate the search did not return
/// ranks below any it did — then the most shared topics with the filing's new items, then
/// the id so the pick is deterministic. (No `Eq`: a score is an `f32`.)
#[derive(PartialEq)]
struct Rank {
    /// The item's best search score, `None` when the search did not return it.
    score: Option<f32>,
    /// How many topics it shares with the filing's new items.
    shared: usize,
    /// The item, as the last tie-break.
    item: ItemId,
}

impl Rank {
    /// Whether this rank beats `other`.
    fn better_than(&self, other: &Rank) -> bool {
        match (self.score, other.score) {
            (Some(a), Some(b)) => a > b || (a == b && self.tail_better(other)),
            (Some(_), None) => true,
            (None, _) => self.tail_better(other) && other.score.is_none(),
        }
    }

    /// The tie-break below the score: more shared topics, then the larger id.
    fn tail_better(&self, other: &Rank) -> bool {
        self.shared > other.shared || (self.shared == other.shared && self.item > other.item)
    }
}

/// Finds the one item worth nudging about this capture, or `None`.
///
/// Candidates are the items the filing's run links (its new items' person and project
/// refs, and any `Link` op), the search hits the quick pass carried in its summary (the
/// filing never searches again — and never embeds — for a nudge), and the
/// items sharing a topic with the filing's new items. Each must be live, not in the
/// background, dormant or idle for [`OLD_AFTER_DAYS`] days or more, and past the once-ever
/// rule (see [`nudgable`]). The pick is the highest search score, then the most shared
/// topics. Picking one writes nothing: the caller stamps it with [`stamp`] when the
/// message that carries it goes out, so `mark_nudged` never uses up an item silently
/// and an unrecorded nudge never goes out.
///
/// # Errors
///
/// [`EngineError::Store`] when a store read fails.
pub async fn find(
    deps: &Deps,
    run: Option<&AppliedRun>,
    hits: &[SearchHit],
) -> Result<Option<Nudge>, EngineError> {
    let now = deps.clock.now();
    let tz = deps.clock.time_zone();
    // What the filing itself touched: its links point at candidates, its new items bring
    // topics and are excluded themselves (a new or just-updated item is never dormant or
    // older).
    let mut candidates: Vec<ItemId> = Vec::new();
    let mut new_topics: Vec<Topic> = Vec::new();
    let mut touched: Vec<ItemId> = Vec::new();
    if let Some(run) = run {
        for record in deps.store.run_changes(run.run).await? {
            match &record.op {
                ChangeOp::Create { draft, .. } => {
                    // The change row's item is the created one.
                    if let Some(id) = record.item {
                        touched.push(id);
                    }
                    new_topics.extend(draft.topics.iter().cloned());
                    for r in [&draft.person, &draft.project].into_iter().flatten() {
                        candidate_for(r, run, &mut candidates, &mut touched);
                    }
                }
                ChangeOp::Update { id, .. } => touched.push(*id),
                ChangeOp::Remove { id, .. } => touched.push(*id),
                ChangeOp::Link { from, to, .. } => {
                    candidate_for(from, run, &mut candidates, &mut touched);
                    candidate_for(to, run, &mut candidates, &mut touched);
                }
                _ => {}
            }
        }
    }

    // The search hits the quick pass already made (carried in its summary): the nudge
    // never searches or embeds again.
    candidates.extend(hits.iter().map(|hit| hit.item));

    // The items sharing a topic with the filing's new items: one query across all the
    // topics, bounded and live only — the nudge never loads more than [`TOPIC_LIMIT`]
    // items here, however many topics the filing brought. The filter keeps
    // the limit from filling with the freshest items, which no nudge may take anyway:
    // only dormant or stale ones are candidates.
    if !new_topics.is_empty() {
        let stale_before = now - SignedDuration::from_hours(24 * OLD_AFTER_DAYS);
        let items = deps
            .store
            .list_items(&ItemQuery {
                topics: new_topics.clone(),
                stale_or_dormant_before: Some(stale_before),
                limit: TOPIC_LIMIT,
                ..ItemQuery::default()
            })
            .await?;
        candidates.extend(items.into_iter().map(|item| item.id));
    }

    let mut seen = std::collections::BTreeSet::new();
    candidates.retain(|id| !touched.contains(id) && seen.insert(*id));
    if candidates.is_empty() {
        return Ok(None);
    }
    let items = deps.store.items_by_id(&candidates).await?;
    let states = deps.store.review_states(&candidates).await?;

    let mut best: Option<(Rank, Item)> = None;
    for item in items {
        let state = states
            .iter()
            .find(|state| state.item == item.id)
            .copied()
            .unwrap_or_else(|| ReviewState::new(item.id));
        if !nudgable(&item, &state, now) {
            continue;
        }
        let shared = item
            .topics
            .iter()
            .filter(|topic| new_topics.contains(topic))
            .count();
        let rank = Rank {
            score: hits
                .iter()
                .find(|hit| hit.item == item.id)
                .map(|hit| hit.score),
            shared,
            item: item.id,
        };
        if best
            .as_ref()
            .is_none_or(|(best_rank, _)| rank.better_than(best_rank))
        {
            best = Some((rank, item));
        }
    }
    let Some((_, item)) = best else {
        return Ok(None);
    };
    Ok(Some(Nudge {
        item: item.id,
        title: item.title.clone(),
        year: i32::from(item.created_at.to_zoned_datetime(tz).year()),
    }))
}

/// Records that the nudge is going out: `mark_nudged` before the line reaches the user,
/// so the same item is never nudged twice and an unrecorded nudge never goes out.
/// `false` when the write fails — the caller then drops the nudge rather than show it.
pub async fn stamp(deps: &Deps, nudge: &Nudge, now: Timestamp) -> bool {
    match deps.store.mark_nudged(nudge.item, now).await {
        Ok(()) => true,
        Err(e) => {
            tracing::warn!(item = %nudge.item, error = %e, "could not record the nudge; dropping it");
            false
        }
    }
}

/// One ref of a create or a link: an existing item is a candidate, a new one is touched.
fn candidate_for(
    r: &ItemRef,
    run: &AppliedRun,
    candidates: &mut Vec<ItemId>,
    touched: &mut Vec<ItemId>,
) {
    match r {
        ItemRef::Existing(id) => candidates.push(*id),
        ItemRef::New(op_index) => {
            if let Some(id) = run.created(*op_index) {
                touched.push(id);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use letopis_core::item::{ItemKind, ItemStatus, Origin, Provenance};
    use letopis_testkit::fixtures;

    /// A live item, updated `updated_ago` hours before `now`, dormant when `dormant`.
    fn item(
        now: Timestamp,
        updated_ago_hours: i64,
        dormant: bool,
        status: ItemStatus,
        topics: Vec<Topic>,
    ) -> Item {
        Item {
            id: ItemId::new(),
            kind: ItemKind::Task,
            title: "Car service at Ivan's".to_string(),
            body: String::new(),
            url: None,
            price: None,
            status,
            strength: None,
            due: None,
            due_time: None,
            acquired: None,
            warranty_until: None,
            repeat: None,
            waiting_on: None,
            aliases: Vec::new(),
            project: None,
            person: None,
            topics,
            provenance: Provenance::Extracted,
            origin: Origin::Imported,
            dormant,
            dormant_since: None,
            sensitivity: letopis_core::item::Sensitivity::Normal,
            captures: Vec::new(),
            created_at: now - SignedDuration::from_hours(24 * 365),
            updated_at: now - SignedDuration::from_hours(updated_ago_hours),
        }
    }

    fn hours(n: i64) -> SignedDuration {
        SignedDuration::from_hours(n)
    }

    #[test]
    fn a_dormant_live_item_is_nudgable() {
        let now = fixtures::ts("2026-12-08T10:00:00Z");
        let item = item(now, 24 * 300, true, ItemStatus::Open, Vec::new());
        let state = ReviewState::new(item.id);
        assert!(nudgable(&item, &state, now));
    }

    #[test]
    fn an_awake_item_is_nudgable_only_when_old() {
        let now = fixtures::ts("2026-12-08T10:00:00Z");
        let state = ReviewState::new(ItemId::new());
        let fresh = item(now, 24 * 59, false, ItemStatus::Open, Vec::new());
        assert!(
            !nudgable(&fresh, &state, now),
            "59 days idle is not old enough"
        );
        let old = item(now, 24 * 60, false, ItemStatus::Open, Vec::new());
        assert!(nudgable(&old, &state, now), "60 days idle is old enough");
    }

    #[test]
    fn closed_and_background_items_are_never_nudged() {
        let now = fixtures::ts("2026-12-08T10:00:00Z");
        for status in [
            ItemStatus::Done,
            ItemStatus::Dropped,
            ItemStatus::Removed,
            ItemStatus::Achieved,
        ] {
            let item = item(now, 24 * 300, true, status, Vec::new());
            let state = ReviewState::new(item.id);
            assert!(!nudgable(&item, &state, now), "{status:?} is closed");
        }
        let item = item(now, 24 * 300, true, ItemStatus::Open, Vec::new());
        let mut state = ReviewState::new(item.id);
        state.background = true;
        assert!(
            !nudgable(&item, &state, now),
            "background items are left alone"
        );
    }

    #[test]
    fn the_once_ever_rule() {
        let now = fixtures::ts("2026-12-08T10:00:00Z");
        // A dormant item, nudged: never again (it stays dormant until woken).
        let dormant = item(now, 24 * 300, true, ItemStatus::Open, Vec::new());
        let mut state = ReviewState::new(dormant.id);
        state.nudged_at = Some(now - hours(24 * 90));
        assert!(
            !nudgable(&dormant, &state, now),
            "a nudged dormant item is done"
        );
        // An older item, nudged 90 days ago and still idle: nudged again.
        let old = item(now, 24 * 90, false, ItemStatus::Open, Vec::new());
        let mut state = ReviewState::new(old.id);
        state.nudged_at = Some(now - hours(24 * 90));
        assert!(nudgable(&old, &state, now));
        // The same item nudged 5 days ago: not yet.
        state.nudged_at = Some(now - hours(24 * 5));
        assert!(!nudgable(&old, &state, now), "too soon for a second nudge");
    }

    #[test]
    fn the_line_has_the_year_and_the_title() {
        let nudge = Nudge {
            item: ItemId::new(),
            title: "Car service at Ivan's".to_string(),
            year: 2023,
        };
        assert_eq!(
            nudge_line(&nudge),
            "↪ Related, from 2023: \"Car service at Ivan's\" — still relevant?"
        );
    }

    #[test]
    fn the_line_is_cut_char_safely_to_the_cap() {
        let nudge = Nudge {
            item: ItemId::new(),
            title: "я".repeat(500),
            year: 2023,
        };
        let line = nudge_line(&nudge);
        assert_eq!(line.chars().count(), LINE_CAP, "{line}");
        assert!(line.starts_with("↪ Related, from 2023: \""));
        assert!(line.ends_with("\" — still relevant?"));
    }

    #[test]
    fn the_rank_is_score_first_then_shared_topics() {
        let id = ItemId::new();
        let scored = Rank {
            score: Some(3.0),
            shared: 0,
            item: id,
        };
        let shared = Rank {
            score: None,
            shared: 3,
            item: id,
        };
        assert!(
            scored.better_than(&shared),
            "a search hit beats a topic-only pick"
        );
        assert!(!shared.better_than(&scored));
        let weaker = Rank {
            score: Some(2.0),
            shared: 3,
            item: id,
        };
        assert!(scored.better_than(&weaker), "the higher score wins");
        let tied = Rank {
            score: Some(3.0),
            shared: 1,
            item: id,
        };
        let stronger = Rank {
            score: Some(3.0),
            shared: 2,
            item: id,
        };
        assert!(stronger.better_than(&tied), "then the most shared topics");
    }
}
