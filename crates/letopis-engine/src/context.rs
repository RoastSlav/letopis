//! Assembling what the quick pass shows the model (rule R12): the message, the recent
//! conversation, the numbered items and the known names, topics and rules. The model
//! refers to items only by the numbers in the numbered list; code maps them back.

mod arrival;
mod me;
pub(crate) mod numbered;
mod steps;
pub(crate) mod turns;
mod waiting;

pub(crate) use arrival::arrival;
use numbered::numbered_items;
pub(crate) use waiting::waiting_attr;
use waiting::{number_waiting, waiting_items, waiting_values};

use crate::deps::Deps;
use crate::error::EngineError;
use jiff::{ZonedDateTime, tz::TimeZone};
use letopis_core::capture::Capture;
use letopis_core::ids::ItemId;
use letopis_core::item::{Item, ItemKind, Sensitivity};
use letopis_core::ports::{ItemQuery, SearchHit, SearchQuery};
use std::collections::BTreeMap;

/// Most related items to search for.
const SEARCH_LIMIT: u32 = 15;
/// Most people shown.
pub const MAX_PEOPLE: u32 = 60;
/// Most projects shown.
pub const MAX_PROJECTS: u32 = 40;
/// Most topics shown.
const MAX_TOPICS: usize = 40;
/// Most vocabulary entries shown.
const MAX_VOCABULARY: usize = 60;

/// One item in the numbered list, as the model sees it (rule R12): the model refers to
/// it by its number (its position in the list, from 1), and code maps that back to the
/// id. The kind and title are carried as data, so nothing is ever re-parsed from the
/// rendered line.
#[derive(Debug, Clone, PartialEq)]
pub struct NumberedItem {
    /// Its id.
    pub id: ItemId,
    /// What it is.
    pub kind: ItemKind,
    /// Its title, exactly as stored.
    pub title: String,
    /// The line shown to the model, number included.
    pub line: String,
}

/// One item that waits on a condition, as the model sees it (rule R12): numbered in
/// the WAITING ON section, with the id, number, title, condition and dormant flag kept as
/// data next to the line, so nothing is re-parsed from the text.
#[derive(Debug, Clone, PartialEq)]
pub struct NumberedWaiting {
    /// Its id.
    pub id: ItemId,
    /// Its number: the item's own number when it is in the numbered list, the next free
    /// one after the last item number otherwise — one item, one number (rule R12). The
    /// WAITING ON line shows it, and a "met" reply names it.
    pub number: usize,
    /// Its title, exactly as stored.
    pub title: String,
    /// The condition it waits on, exactly as stored.
    pub waiting_on: String,
    /// Whether it is dormant; a "met" record sets the flag to itself, so the pass needs
    /// to know it (the store refuses an empty patch).
    pub dormant: bool,
    /// The line shown to the model, number included.
    pub line: String,
}

/// What the quick pass assembles for one capture: everything the prompt carries.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct FilingContext {
    /// Now in the user's zone, like "Wednesday 2026-12-09 10:00 (Europe/Sofia)".
    pub now_local: String,
    /// How the message arrived, like "a voice message on Discord".
    pub arrival: String,
    /// The text the model should read (transcript, typed text, image descriptions).
    pub message: String,
    /// The recent conversation of the same channel, "user: …" / "bayun: …", oldest first.
    pub recent: Vec<String>,
    /// The numbered items, numbered from 1 by their position.
    pub items: Vec<NumberedItem>,
    /// The items waiting on a condition, numbered after the items.
    pub waiting: Vec<NumberedWaiting>,
    /// Titles of known people, most recently updated first, each with its aliases:
    /// "Ivan (also: my brother, Ваньо)".
    pub people: Vec<String>,
    /// Known projects with the first line of their body, most recently updated first.
    pub projects: Vec<String>,
    /// Known topics as "topic (count)", most used first.
    pub topics: Vec<String>,
    /// Vocabulary as "kubernetis → Kubernetes", oldest first.
    pub vocabulary: Vec<String>,
    /// The active preference texts, oldest first.
    pub preferences: Vec<String>,
    /// The waiting conditions already in use, "money (3)", most used first: the model
    /// reuses one instead of writing "cash" for "money", so the scopes
    /// cluster. From data, never a list in code.
    pub waiting_values: Vec<String>,
    /// What the me page holds, block by block, cut to the excerpt cap: context
    /// for resolving "my brother", "my car" — never a trigger, just what is known.
    pub me_excerpt: Vec<String>,
    /// The question Bayun asked last, when the most recent turn is one of Bayun's
    /// ending in a question and it is still within the resume window: resumable context
    /// the model may see — whether the message answers it is the model's call, never
    /// forced here.
    pub last_bayun_question: Option<String>,
    /// Per-mention matches, "«mention» → [n] Title (kind, status) · …".
    pub mention_lines: Vec<String>,
    /// The strictest sensitivity of the capture and every shown item that carries one: the request goes to the model at this level, never above it.
    pub sensitivity: Sensitivity,
}

impl FilingContext {
    /// The values that fill the prompt template, with "(none)" for empty sections.
    pub fn prompt_values(&self) -> Vec<(&'static str, String)> {
        vec![
            ("now_local", self.now_local.clone()),
            ("arrival", self.arrival.clone()),
            ("message", self.message.clone()),
            ("recent", crate::prompt::section(&self.recent)),
            ("items", crate::prompt::section(&self.item_lines())),
            ("mentions", crate::prompt::section(&self.mention_lines)),
            ("waiting", crate::prompt::section(&self.waiting_lines())),
            ("people", crate::prompt::section(&self.people)),
            ("projects", crate::prompt::section(&self.projects)),
            ("topics", crate::prompt::section(&self.topics)),
            ("vocabulary", crate::prompt::section(&self.vocabulary)),
            ("preferences", crate::prompt::section(&self.preferences)),
            (
                "waiting_values",
                crate::prompt::section(&self.waiting_values),
            ),
            ("me", crate::prompt::section(&self.me_excerpt)),
        ]
    }

    /// The numbered lines as shown, numbers included (the model needs them).
    fn item_lines(&self) -> Vec<String> {
        self.items.iter().map(|item| item.line.clone()).collect()
    }

    /// The waiting lines as shown, numbers included (the model needs them).
    fn waiting_lines(&self) -> Vec<String> {
        self.waiting.iter().map(|item| item.line.clone()).collect()
    }
}

/// Assembles the context for filing `capture`: reads the message, the recent turns, the
/// numbered items and the known names, topics, vocabulary and preferences.
///
/// # Errors
///
/// [`EngineError::Store`] with any store failure while reading.
pub async fn assemble(deps: &Deps, capture: &Capture) -> Result<FilingContext, EngineError> {
    let message = capture.text_for_model();
    let hits = search_hits(deps, &message, capture.input.sensitivity).await?;
    assemble_with_hits(deps, capture, &hits, &[]).await
}

/// The search hits for `message` at `sensitivity`: the search the numbered items come
/// from. One search per capture, made before the context is assembled, so a later step
/// (the nudge) can reuse the hits without a second search — or a second embedding
/// request — for the same text. The hits go through the recall pipeline:
/// reranked and boosted when a reranker is configured, in the search
/// order otherwise.
///
/// # Errors
///
/// [`EngineError::Store`] with any store failure while reading.
pub async fn search_hits(
    deps: &Deps,
    message: &str,
    sensitivity: Sensitivity,
) -> Result<Vec<SearchHit>, EngineError> {
    // The query vector is made only when an embedder is configured and the text may
    // leave: `Sensitive` searches by words alone.
    let embedding = crate::embed::query_vector(deps, message, sensitivity).await;
    let hits = crate::recall::search(
        deps,
        &SearchQuery {
            text: message.to_string(),
            embedding,
            limit: SEARCH_LIMIT,
            ..SearchQuery::default()
        },
        sensitivity,
    )
    .await?;
    Ok(hits)
}

/// Assembles the context from search hits already made (see [`search_hits`]): the quick
/// pass searches once and carries the hits, so nothing searches twice for one capture.
/// `resolved_mentions` are the per-mention matches to show in the MENTIONS block and to
/// include in the numbered list.
///
/// # Errors
///
/// [`EngineError::Store`] with any store failure while reading.
pub async fn assemble_with_hits(
    deps: &Deps,
    capture: &Capture,
    hits: &[SearchHit],
    resolved_mentions: &[crate::mentions::ResolvedMention],
) -> Result<FilingContext, EngineError> {
    let now = deps.clock.now();
    let tz = deps.clock.time_zone();
    let zoned = now.to_zoned_datetime(tz.clone());
    let now_local = now_line(&zoned, &tz);

    let message = capture.text_for_model();
    let (recent, last_bayun_question, turns_sensitivity) =
        turns::recent_turns(deps, capture, now).await?;
    let mention_item_ids: Vec<ItemId> = resolved_mentions
        .iter()
        .flat_map(|m| m.items.iter().map(|i| i.id))
        .collect();
    let (shown, items) = numbered_items(deps, hits, &mention_item_ids).await?;
    let mention_lines = mention_block(resolved_mentions, &items);
    // the wants waiting on a condition. An item already in the numbered list
    // keeps that number; the others continue after the last item number, without
    // gaps — one item, one number (rule R12).
    let waiting_store = waiting_items(deps).await?;
    let waiting = number_waiting(&items, &waiting_store);
    let people_items = deps
        .store
        .list_items(&ItemQuery {
            kinds: vec![ItemKind::Person],
            limit: MAX_PEOPLE,
            ..ItemQuery::default()
        })
        .await?;
    let project_items = deps
        .store
        .list_items(&ItemQuery {
            kinds: vec![ItemKind::Project],
            limit: MAX_PROJECTS,
            ..ItemQuery::default()
        })
        .await?;
    // The request may only go out at the strictest sensitivity of the capture and every
    // shown item that carries one.
    let mut sensitivity = capture.input.sensitivity.stricter(turns_sensitivity);
    for item in shown
        .iter()
        .chain(waiting_store.iter())
        .chain(people_items.iter())
        .chain(project_items.iter())
    {
        sensitivity = sensitivity.stricter(item.sensitivity);
    }
    let people = steps::people_lines(&people_items);
    let projects = steps::project_lines(&project_items);
    let topics = deps
        .store
        .topics()
        .await?
        .into_iter()
        .take(MAX_TOPICS)
        .map(|(topic, count)| format!("{topic} ({count})"))
        .collect();
    let vocabulary = deps
        .store
        .vocabulary()
        .await?
        .into_iter()
        .take(MAX_VOCABULARY)
        .map(|entry| format!("{} → {}", entry.heard, entry.right))
        .collect();
    let preferences = deps
        .store
        .active_preferences()
        .await?
        .into_iter()
        .map(|pref| pref.text)
        .collect();
    // The waiting conditions already in use, most used first
    // — from the store's grouped query, so the counts cover every live item.
    let waiting_values = waiting_values(deps).await?;
    // The me page's excerpt, so "my brother" and "my car" resolve;
    // its sensitivity rides along, so a Sensitive me page keeps the request local.
    let (me_excerpt, me_sensitivity) = me::me_excerpt(deps).await?;
    let sensitivity = sensitivity.stricter(me_sensitivity);

    Ok(FilingContext {
        now_local,
        arrival: arrival(capture),
        message,
        recent,
        items,
        waiting,
        people,
        projects,
        topics,
        vocabulary,
        preferences,
        waiting_values,
        me_excerpt,
        last_bayun_question,
        mention_lines,
        sensitivity,
    })
}

/// The MENTIONS block lines: each mention and the numbered items it resolved to.
fn mention_block(
    resolved: &[crate::mentions::ResolvedMention],
    items: &[NumberedItem],
) -> Vec<String> {
    if resolved.is_empty() {
        return Vec::new();
    }
    let number_of: BTreeMap<ItemId, usize> = items
        .iter()
        .enumerate()
        .map(|(i, item)| (item.id, i + 1))
        .collect();
    resolved
        .iter()
        .map(|m| {
            let parts: Vec<String> = m
                .items
                .iter()
                .filter_map(|item| {
                    let n = number_of.get(&item.id)?;
                    Some(format!(
                        "[{n}] {} ({}, {})",
                        item.title,
                        item.kind,
                        item.status.as_str()
                    ))
                })
                .collect();
            if parts.is_empty() {
                format!("«{}» → (no match)", m.text)
            } else {
                format!("«{}» → {}", m.text, parts.join(" · "))
            }
        })
        .collect()
}

/// The strictest sensitivity of a set of items: `Sensitive` wins over `Normal`,
/// and `Normal` for none. Every request that shows these items goes out at this level.
#[must_use]
pub(crate) fn sensitivity_of(items: &[Item]) -> Sensitivity {
    items.iter().fold(Sensitivity::Normal, |acc, item| {
        acc.stricter(item.sensitivity)
    })
}

/// The "now" line of the prompt: the weekday, date and time in the user's zone, with
/// the zone's IANA name.
pub(crate) fn now_line(zoned: &ZonedDateTime, tz: &TimeZone) -> String {
    format!(
        "{} ({})",
        zoned.strftime("%A %Y-%m-%d %H:%M"),
        tz.iana_name().unwrap_or("UTC")
    )
}
