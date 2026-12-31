//! Assembling what the tidy pass shows the model (rule R12): the items updated in the
//! last 24 hours, the up-to-5 closest stored items for each of them (deduped, cut to
//! [`MAX_ITEMS`]), the topic list with counts, and the strictest sensitivity of
//! everything shown — the shown items and the projects their titles ride in. The model
//! refers to items only by their numbers.

use crate::deps::Deps;
use crate::error::EngineError;
use jiff::{SignedDuration, Timestamp};
use letopis_core::collection::Collection;
use letopis_core::ids::ItemId;
use letopis_core::item::{Item, ItemStatus, Sensitivity, Topic};
use letopis_core::ports::{ItemQuery, SearchQuery};
use std::collections::BTreeMap;

/// Items updated within this window are tidied (the last 24 hours).
const WINDOW: SignedDuration = SignedDuration::from_hours(24);
/// The most items shown to the model in one call; past that, the newest stay.
pub const MAX_ITEMS: usize = 60;
/// The most similar stored items searched for per recent item.
const SIMILAR_LIMIT: u32 = 5;
/// The most topic rows shown.
const MAX_TOPIC_ROWS: usize = 150;
/// The most collection rows shown (collection actions are capped at 5 a night).
const MAX_COLLECTION_ROWS: usize = 50;

/// One collection the tidy pass shows: its row plus how many items are in it.
#[derive(Debug, Clone, PartialEq)]
pub struct ShownCollection {
    /// The collection.
    pub collection: Collection,
    /// How many items are in it.
    pub members: u32,
}

impl ShownCollection {
    /// The prompt row: `Home lab (3 members)`.
    pub fn row(&self) -> String {
        let members = if self.members == 1 {
            "1 member".to_string()
        } else {
            format!("{} members", self.members)
        };
        format!("{} ({members})", self.collection.name)
    }
}

/// What the tidy pass assembles for one night: everything the prompt carries.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct TidyContext {
    /// The shown items, in display order: number `n` is position `n - 1` (rule R12).
    pub items: Vec<Item>,
    /// The titles of the projects the shown items point to, by id.
    pub project_titles: BTreeMap<ItemId, String>,
    /// The topic rows as "topic (count)", most used first.
    pub topics: Vec<String>,
    /// The collections shown to the model, most members first.
    pub collections: Vec<ShownCollection>,
    /// The strictest sensitivity of every shown item and of the projects their titles
    /// ride in: the request goes out at this level, never above it.
    pub sensitivity: Sensitivity,
}

/// Assembles the context for one tidy pass at `now`: the items updated in the last 24
/// hours, their closest stored items, the topic list and the strictest sensitivity.
/// When nothing changed in the window, `items` is empty and the caller skips the model.
///
/// # Errors
///
/// [`EngineError::Store`] with any store failure while reading.
pub async fn assemble(deps: &Deps, now: Timestamp) -> Result<TidyContext, EngineError> {
    let since = now.saturating_sub(WINDOW).unwrap_or(now);
    let mut recent = deps
        .store
        .list_items(&ItemQuery {
            updated_since: Some(since),
            ..ItemQuery::default()
        })
        .await?;
    if recent.is_empty() {
        return Ok(TidyContext::default());
    }
    // Only the newest MAX_ITEMS recent items can end up shown; the rest are skipped.
    if recent.len() > MAX_ITEMS {
        let skipped = recent.len() - MAX_ITEMS;
        tracing::info!(skipped, "tidy: recent items beyond the cap were skipped");
        recent.truncate(MAX_ITEMS);
    }
    // The similar-item searches run per item, at that item's own sensitivity: a
    // Sensitive item's text never reaches the embeddings endpoint, the rest
    // still get their query vector.
    let (items, skipped) = collect(deps, &recent).await?;
    // One read of the projects the shown items point to: their titles ride in the
    // prompt, and their sensitivity folds into the request's level (the way
    // knowledge does) — a Sensitive project's title must not reach a Normal request.
    let projects = crate::context::numbered::projects_of(deps, &items).await?;
    let project_titles: BTreeMap<ItemId, String> = projects
        .iter()
        .map(|project| (project.id, project.title.clone()))
        .collect();
    let sensitivity =
        crate::context::sensitivity_of(&items).stricter(crate::context::sensitivity_of(&projects));
    // The topic list follows the request's sensitivity: a topic used only on
    // Sensitive items must not reach a cloud model.
    let topics = topic_rows(deps, sensitivity).await?;
    // The same rule for collections: one whose members are all Sensitive stays out of a
    // Normal request (its name may carry private text).
    let collections = collection_rows(deps, sensitivity).await?;
    if skipped > 0 {
        tracing::info!(skipped, "tidy: shown items beyond the cap were skipped");
    }
    Ok(TidyContext {
        items,
        project_titles,
        topics,
        collections,
        sensitivity,
    })
}

/// The recent items plus their closest stored items, deduped, newest first, cut to
/// [`MAX_ITEMS`]; returns the items and how many were cut. The search text is the
/// item's title and body; the query vector is made only when the text may leave, at
/// that item's own level — one Sensitive item never turns the vectors off for
/// the others.
async fn collect(deps: &Deps, recent: &[Item]) -> Result<(Vec<Item>, usize), EngineError> {
    let mut ids: Vec<ItemId> = recent.iter().map(|item| item.id).collect();
    let mut seen: std::collections::BTreeSet<ItemId> = ids.iter().copied().collect();
    for item in recent {
        let text = crate::context::numbered::search_text(item);
        // The query vector only when an embedder is configured and this item's own
        // text may leave; `None` means "search by words only".
        let embedding = crate::embed::query_vector(deps, &text, item.sensitivity).await;
        let hits = deps
            .store
            .search_items(&SearchQuery {
                text,
                embedding,
                limit: SIMILAR_LIMIT,
                ..SearchQuery::default()
            })
            .await?;
        for hit in hits {
            if seen.insert(hit.item) {
                ids.push(hit.item);
            }
        }
    }
    let mut items: Vec<Item> = deps
        .store
        .items_by_id(&ids)
        .await?
        .into_iter()
        .filter(|item| item.status != ItemStatus::Removed)
        .collect();
    items.sort_by(|a, b| {
        b.updated_at
            .cmp(&a.updated_at)
            .then_with(|| b.id.cmp(&a.id))
    });
    let skipped = items.len().saturating_sub(MAX_ITEMS);
    items.truncate(MAX_ITEMS);
    Ok((items, skipped))
}

/// The topic rows for the prompt, at most [`MAX_TOPIC_ROWS`]: every topic when the
/// request is `Sensitive` (its text never leaves local processing), but when the request
/// is `Normal`, only topics used on live `Normal` items — a topic used only on
/// `Sensitive` items must not reach a cloud model. The filter is one
/// [`topics_visible`](letopis_core::ports::ItemRead::topics_visible) read of the topic
/// names, never a read of every item: the counts and the order stay the ones `topics()`
/// gave, as before.
async fn topic_rows(deps: &Deps, sensitivity: Sensitivity) -> Result<Vec<String>, EngineError> {
    let all = deps.store.topics().await?;
    let rows = if sensitivity == Sensitivity::Normal {
        let visible: std::collections::BTreeSet<Topic> = deps
            .store
            .topics_visible(false)
            .await?
            .into_iter()
            .map(|(topic, _)| topic)
            .collect();
        all.into_iter()
            .filter(|(topic, _)| visible.contains(topic))
            .collect()
    } else {
        all
    };
    Ok(rows
        .into_iter()
        .take(MAX_TOPIC_ROWS)
        .map(|(topic, count)| format!("{topic} ({count})"))
        .collect())
}

/// The collection rows for the prompt, at most [`MAX_COLLECTION_ROWS`], most members
/// first. Filtered on the collection's sticky sensitivity: a
/// `Sensitive` collection never appears in a `Normal` request — its name may carry
/// private text — while a `Sensitive` request sees every collection. The counts come
/// live-member-only from the store, and a collection with no live member is left out.
async fn collection_rows(
    deps: &Deps,
    sensitivity: Sensitivity,
) -> Result<Vec<ShownCollection>, EngineError> {
    let listed = deps.store.collections().await?;
    let mut out = Vec::new();
    for (collection, members) in listed {
        if sensitivity == Sensitivity::Normal && collection.sensitivity != Sensitivity::Normal {
            continue;
        }
        // An emptied collection stays out: listing it would invite refilling it.
        if members == 0 {
            continue;
        }
        out.push(ShownCollection {
            collection,
            members,
        });
        if out.len() >= MAX_COLLECTION_ROWS {
            break;
        }
    }
    Ok(out)
}
