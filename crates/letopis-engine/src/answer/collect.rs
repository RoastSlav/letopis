//! The ids the answer context collects: the current capture's filed items first (always
//! shown), then the people and projects the question names and their items, then the
//! search hits — a hit that is itself a project or a person bringing its items right
//! after it — then the dates that come back, then one hop from the top hits.

use crate::deps::Deps;
use crate::error::EngineError;
use jiff::civil::Date;
use letopis_core::capture::Capture;
use letopis_core::ids::ItemId;
use letopis_core::item::{Item, ItemKind, ItemStatus, Sensitivity};
use letopis_core::ports::{ItemQuery, SearchQuery};
use std::collections::{BTreeMap, HashSet};

use super::render::names;
use super::upcoming;

/// Most related items to search for: the search is generous, the token budget decides
/// how many are shown.
const SEARCH_LIMIT: u32 = 50;
/// Most items of one named person or project.
const NAMED_LIMIT: u32 = 20;
/// Most people scanned for names in the question.
const MAX_PEOPLE: u32 = 60;
/// Most projects scanned for names in the question.
const MAX_PROJECTS: u32 = 40;
/// Most items the current capture filed: they are always shown, so the
/// list is bounded only to keep the read honest.
const CURRENT_CAPTURE_LIMIT: u32 = 20;
/// The most hits whose links are followed, one hop: each hit costs a
/// links query, so the expansion stays bounded.
const HOP_LINKS: usize = 10;
/// Most live Things the context carries: the user's inventory is a personal
/// shelf, not a warehouse, and the bound keeps the read honest and the budget for the
/// question's own items.
const MAX_THINGS: u32 = 30;
/// Most recently closed items the context carries: the user
/// closed them days ago and the question has no words for them — "is the oil change
/// done?" after a close minutes earlier — so they ride in, newest first.
const MAX_RECENTLY_CLOSED: usize = 20;
/// How recently an item counts as recently closed: its last change at most this
/// long ago.
const RECENTLY_CLOSED_WINDOW_HOURS: i64 = 14 * 24;

/// The ids being collected while assembling, with the sensitivity they raise.
/// Shared with [`super::upcoming`], which adds the dates that come back.
pub(super) struct Collected {
    /// The item ids to show, in order, without repeats.
    pub(super) ids: Vec<ItemId>,
    /// The ids already added.
    seen: HashSet<ItemId>,
    /// The ids found for the question — the search hits, the hop from them, the items
    /// of the people and projects the question names, and the items this message filed: their pictures ride whatever the captures behind them
    /// carry. Ids that only ride in the context — waiting, Things, upcoming dates,
    /// recently closed — are not in here; an id pushed both ways counts as found.
    pub(super) found: HashSet<ItemId>,
    /// The strictest sensitivity of everything shown so far.
    sensitivity: Sensitivity,
    /// How many of the leading ids are always shown (the items the current capture
    /// filed): the budget fill never cuts into them.
    pub(super) always: usize,
}

impl Collected {
    /// Collecting from `base` (the capture's own sensitivity).
    pub(super) fn new(base: Sensitivity) -> Self {
        Self {
            ids: Vec::new(),
            seen: HashSet::new(),
            found: HashSet::new(),
            sensitivity: base,
            always: 0,
        }
    }

    /// Raises the sensitivity to the strictest of `s` and `what`.
    pub(super) fn raise(&mut self, what: Sensitivity) {
        self.sensitivity = self.sensitivity.stricter(what);
    }

    /// Adds an id when it is not there yet.
    pub(super) fn push(&mut self, id: ItemId) {
        if self.seen.insert(id) {
            self.ids.push(id);
        }
    }

    /// Adds an id found for the question: it rides, and its pictures raise whatever
    /// their captures carry. An id pushed both ways stays found.
    pub(super) fn push_found(&mut self, id: ItemId) {
        self.found.insert(id);
        self.push(id);
    }
}

/// The ids to show: the items the current capture filed first (always shown), then the
/// items of every person or project the question names and their items (a named person
/// is part of the answer even on a tight budget), then the search hits for the question,
/// then the dates that come back (soonest first, after the hits, and never stricter than
/// the question itself), then the search hits for the question — a project or a person
/// among the top [`HOP_LINKS`] bringing its items right after it, live ones only — then
/// the dates that come back (soonest first, after the hits, and never stricter than
/// the question itself), then one hop from the top hits — the people and projects of each
/// and the items linked to it, live ones only. Also raises the sensitivity over
/// everything added. The query vector is made only at the sensitivity collected so far: `Sensitive` searches by words. The hits go through the recall pipeline:
/// reranked and boosted when a reranker is configured, in the search order otherwise.
///
/// # Errors
///
/// [`EngineError::Store`] with any store failure while reading.
pub(super) async fn collect_ids(
    deps: &Deps,
    capture: &Capture,
    question: &str,
    today: Date,
    collected: &mut Collected,
) -> Result<(), EngineError> {
    // The items this capture filed come first and are never cut by the budget fill:
    // when a message both files and asks ("bought an rtx 4070 12gb, is it good?"),
    // the answer must see what it just filed. They count as found for the question
    // (fix): the message itself brought them, so their pictures come
    // along whatever the captures behind them carry.
    let filed = deps
        .store
        .list_items(&ItemQuery {
            capture: Some(capture.id),
            limit: CURRENT_CAPTURE_LIMIT,
            ..ItemQuery::default()
        })
        .await?;
    for item in &filed {
        collected.raise(item.sensitivity);
        collected.push_found(item.id);
    }
    collected.always = collected.ids.len();

    // The people and projects the question names, and their items — before the hits,
    // so a named person's item survives a small budget.
    let people = deps
        .store
        .list_items(&ItemQuery {
            kinds: vec![ItemKind::Person],
            limit: MAX_PEOPLE,
            ..ItemQuery::default()
        })
        .await?;
    let projects = deps
        .store
        .list_items(&ItemQuery {
            kinds: vec![ItemKind::Project],
            limit: MAX_PROJECTS,
            ..ItemQuery::default()
        })
        .await?;
    for person in people
        .into_iter()
        .filter(|person| names(&person.title, question))
    {
        let query = ItemQuery {
            person: Some(person.id),
            limit: NAMED_LIMIT,
            ..ItemQuery::default()
        };
        add_named(deps, &person, query, collected).await?;
    }
    for project in projects
        .into_iter()
        .filter(|project| names(&project.title, question))
    {
        let query = ItemQuery {
            project: Some(project.id),
            limit: NAMED_LIMIT,
            ..ItemQuery::default()
        };
        add_named(deps, &project, query, collected).await?;
    }

    // The first context search runs unfiltered: time windows are the
    // model's to ask for — a question about a period makes it call `look_up` with
    // since/until (structured dates), which filters there. No words are read from the
    // question here.
    // The query vector when an embedder is configured and the text may leave.
    let embedding = crate::embed::query_vector(deps, question, collected.sensitivity).await;
    let hits = crate::recall::search(
        deps,
        &SearchQuery {
            text: question.to_string(),
            embedding,
            limit: SEARCH_LIMIT,
            ..SearchQuery::default()
        },
        collected.sensitivity,
    )
    .await?;
    // A project or a person among the top hits brings its items, the way a named
    // one does: the kind alone decides, no word matching. They go in at the
    // hit's own place in the order — the budget fills in this order and stops at the
    // first item that does not fit, so members pushed after every hit would usually
    // be cut, and before the dates and Things they would crowd out. "What hobby stuff
    // do I have?" hits the project "Hobbies" and must see the list under it.
    let hop: Vec<ItemId> = hits.iter().take(HOP_LINKS).map(|hit| hit.item).collect();
    let hop_items = deps.store.items_by_id(&hop).await?;
    let by_id: BTreeMap<ItemId, &Item> = hop_items.iter().map(|item| (item.id, item)).collect();
    for hit in &hits {
        collected.push_found(hit.item);
        let Some(item) = by_id.get(&hit.item) else {
            continue;
        };
        let query = match item.kind {
            ItemKind::Project => ItemQuery {
                project: Some(item.id),
                limit: NAMED_LIMIT,
                ..ItemQuery::default()
            },
            ItemKind::Person => ItemQuery {
                person: Some(item.id),
                limit: NAMED_LIMIT,
                ..ItemQuery::default()
            },
            _ => continue,
        };
        add_named(deps, item, query, collected).await?;
    }

    // The dates that come back, soonest first and after the hits, never
    // stricter than the question itself.
    upcoming::push_upcoming(deps, today, capture.input.sensitivity, collected).await?;

    // The open intentions and tasks that wait on a condition: "what is waiting
    // on money?" must see them whatever the question's words — the condition rides
    // their own line (`waits on:`), never a word match in code. After the dates,
    // before the Things.
    push_waiting(deps, capture.input.sensitivity, collected).await?;

    // The live Things: the user's inventory rides in every answer context —
    // "what GPU do I have?" is answered from what is stored, marked as owned, never by
    // matching question words. After the hits and the dates that come back: a
    // question's own results rank ahead of the inventory when the budget is tight, and
    // the inventory never crowds the dates out. A Thing stricter than the question
    // stays out, like the dates.
    push_things(deps, capture.input.sensitivity, collected).await?;

    // The recently closed items: closed in the last 14 days, after
    // the Things — the rendered line shows the status, so a close minutes ago is
    // answerable ("is the oil change done?"). Same rule as the Things: one stricter
    // than the question stays out, and nothing here raises the sensitivity.
    push_recently_closed(deps, capture.input.sensitivity, collected).await?;

    // One hop from the top hits: the people and projects of each hit, and the items
    // linked to it in either direction. Closed and superseded items stay
    // out: the hop must not bring back what the live filter excluded.
    let mut related: Vec<ItemId> = Vec::new();
    for item in hop_items {
        related.extend(item.person);
        related.extend(item.project);
    }
    // One batched read of the hits' links, then the hits in order: `related`
    // follows the hits, each hit's links taken from the result in the order
    // `links` would have given them. Every live hop item counts as found for the
    // question, seen or not (fix): an item the context already has
    // from elsewhere is found by the hop too, and its pictures come along.
    let hop_links = deps.store.links_of(&hop).await?;
    for hit in &hop {
        for link in &hop_links {
            if link.from == *hit || link.to == *hit {
                related.push(link.from);
                related.push(link.to);
            }
        }
    }
    related.dedup();
    for item in deps.store.items_by_id(&related).await? {
        if !item.status.is_live() {
            continue;
        }
        collected.raise(item.sensitivity);
        collected.push_found(item.id);
    }
    Ok(())
}

/// Most waiting items the answer context carries: the open intentions and
/// tasks that wait on a condition, dormant included.
const MAX_WAITING: u32 = 30;

/// The open intentions and tasks that wait on a condition, dormant included, at
/// most [`MAX_WAITING`]: "what is waiting on money?" is answered from what is stored,
/// whatever the question's words — the condition rides the item's line, never a word
/// match in code. One stricter than `base` — the capture's own
/// sensitivity — stays out, the Things' rule, and nothing here raises the
/// sensitivity.
///
/// # Errors
///
/// [`EngineError::Store`] with any store failure while reading.
async fn push_waiting(
    deps: &Deps,
    base: Sensitivity,
    collected: &mut Collected,
) -> Result<(), EngineError> {
    let waiting = deps
        .store
        .list_items(&ItemQuery {
            kinds: vec![ItemKind::Intention, ItemKind::Task],
            has_waiting_on: true,
            limit: MAX_WAITING,
            ..ItemQuery::default()
        })
        .await?;
    for item in waiting {
        // Stricter than the capture itself: out, whatever else is in the context.
        if base.stricter(item.sensitivity) != base {
            continue;
        }
        collected.push(item.id);
    }
    Ok(())
}

/// The live Things the context carries: the user's inventory, newest first,
/// at most [`MAX_THINGS`]. A sold or gone Thing is not the user's to answer with —
/// the default query lists live items only. A Thing stricter than `base` — the
/// question's own sensitivity — stays out (the dates-that-come-back rule): one
/// `Sensitive` Thing must not make every answer `Sensitive`, and nothing here
/// raises the sensitivity.
///
/// # Errors
///
/// [`EngineError::Store`] with any store failure while reading.
async fn push_things(
    deps: &Deps,
    base: Sensitivity,
    collected: &mut Collected,
) -> Result<(), EngineError> {
    let things = deps
        .store
        .list_items(&ItemQuery {
            kinds: vec![ItemKind::Thing],
            limit: MAX_THINGS,
            ..ItemQuery::default()
        })
        .await?;
    for thing in things {
        // Stricter than the question itself: out, whatever else is in the context.
        if base.stricter(thing.sensitivity) != base {
            continue;
        }
        collected.push(thing.id);
    }
    Ok(())
}

/// The recently closed items the context carries: closed — done, achieved, dropped,
/// cancelled, superseded, sold …, not live, not removed — in the last
/// [`RECENTLY_CLOSED_WINDOW_HOURS`] hours, newest first by last change, at most
/// [`MAX_RECENTLY_CLOSED`]. A stricter item than `base` — the question's own
/// sensitivity — stays out, the Things' rule: one `Sensitive` close must not make
/// every answer `Sensitive`, and nothing here raises the sensitivity.
///
/// # Errors
///
/// [`EngineError::Store`] with any store failure while reading.
async fn push_recently_closed(
    deps: &Deps,
    base: Sensitivity,
    collected: &mut Collected,
) -> Result<(), EngineError> {
    let now = deps.clock.now();
    let since = now
        .saturating_sub(jiff::SignedDuration::from_hours(
            RECENTLY_CLOSED_WINDOW_HOURS,
        ))
        .unwrap_or(now);
    let closed = deps
        .store
        .list_items(&ItemQuery {
            include_closed: true,
            updated_since: Some(since),
            ..ItemQuery::default()
        })
        .await?;
    for item in closed
        .into_iter()
        .filter(|item| !item.status.is_live() && item.status != ItemStatus::Removed)
        // Stricter than the question itself: out, like the Things.
        .filter(|item| base.stricter(item.sensitivity) == base)
        .take(MAX_RECENTLY_CLOSED)
    {
        collected.push(item.id);
    }
    Ok(())
}

/// Adds the items of one named person or project and raises the sensitivity over the
/// named item and its items. The question names them, so they are found for the
/// question: their pictures ride whatever the captures behind them carry.
async fn add_named(
    deps: &Deps,
    named: &Item,
    query: ItemQuery,
    collected: &mut Collected,
) -> Result<(), EngineError> {
    collected.raise(named.sensitivity);
    collected.push_found(named.id);
    for item in deps.store.list_items(&query).await? {
        collected.raise(item.sensitivity);
        collected.push_found(item.id);
    }
    Ok(())
}
