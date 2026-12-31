//! Assembling what the knowledge dream shows the model (rule R12): the items new or
//! updated in the last 7 days (at most [`MAX_WINDOW`]), plus up to [`SIMILAR_LIMIT`]
//! similar older items for each of them via search (deduped, at most [`MAX_ITEMS`] total),
//! the project titles the shown items point to, and the strictest sensitivity of
//! everything shown. The model refers to items only by their numbers.

use crate::deps::Deps;
use crate::error::EngineError;
use jiff::{SignedDuration, Timestamp};
use letopis_core::ids::ItemId;
use letopis_core::item::{Item, ItemStatus, Sensitivity};
use letopis_core::ports::{ItemQuery, SearchQuery};
use std::collections::{BTreeMap, BTreeSet};

/// The window: items new or updated within this long are shown (the last
/// 7 days).
const WINDOW: SignedDuration = SignedDuration::from_hours(24 * 7);
/// The most window items shown; past that, the newest stay.
const MAX_WINDOW: usize = 40;
/// The most similar stored items searched for per window item.
const SIMILAR_LIMIT: u32 = 3;
/// Extra hits to ask for per search: the window item is its own top hit
/// and window items are already seen, so a limit of [`SIMILAR_LIMIT`] would crowd the real
/// older finds out. We ask for this many more and count only the *new* items towards
/// [`SIMILAR_LIMIT`].
const SEARCH_OVERSAMPLE: u32 = 5;
/// The most items shown in total; past that, the newest stay.
const MAX_ITEMS: usize = 80;

/// What the knowledge dream assembles for one night: everything the prompt carries.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct KnowledgeContext {
    /// The shown items, in display order: number `n` is position `n - 1` (rule R12).
    pub items: Vec<Item>,
    /// The ids of the **window** items — those new or updated in the last [`WINDOW`] — as
    /// opposed to the older items the search found. A proposal must anchor to at least one
    /// of these: two older items found only by search are not tonight's
    /// news.
    pub window: BTreeSet<ItemId>,
    /// The titles of the projects the shown items point to, by id.
    pub project_titles: BTreeMap<ItemId, String>,
    /// The strictest sensitivity of every shown item and of every project whose title is
    /// shown: the request goes out at this level, never above it.
    pub sensitivity: Sensitivity,
}

/// Assembles the context for one knowledge-dream pass at `now`: the items new or updated
/// in the last 7 days, their closest stored items, the project titles and the strictest
/// sensitivity. When nothing changed in the window, `items` is empty and the caller
/// skips the model.
///
/// # Errors
///
/// [`EngineError::Store`] with any store failure while reading.
pub async fn assemble(deps: &Deps, now: Timestamp) -> Result<KnowledgeContext, EngineError> {
    let since = now.saturating_sub(WINDOW).unwrap_or(now);
    let recent = deps
        .store
        .list_items(&ItemQuery {
            updated_since: Some(since),
            limit: u32::try_from(MAX_WINDOW).unwrap_or(u32::MAX),
            ..ItemQuery::default()
        })
        .await?;
    if recent.is_empty() {
        return Ok(KnowledgeContext::default());
    }
    // Each window item's search runs at *its own* sensitivity: one
    // Sensitive item must not turn off vector search for the other 39. A Sensitive item's
    // text never reaches the embeddings endpoint — its search is text-only.
    let items = collect(deps, &recent).await?;
    // The request's sensitivity: every shown item, then the projects whose titles are
    // shown with them (a Sensitive project title must not reach a cloud model).
    let sensitivity = crate::context::sensitivity_of(&items);
    // The projects' titles are shown text, so their strictest level joins the request.
    let projects = crate::context::numbered::projects_of(deps, &items).await?;
    let project_titles: BTreeMap<ItemId, String> = projects
        .iter()
        .map(|project| (project.id, project.title.clone()))
        .collect();
    let projects_sensitivity = crate::context::sensitivity_of(&projects);
    let sensitivity = sensitivity.stricter(projects_sensitivity);
    // The window items, for the "anchor to tonight's news" rule.
    let window: BTreeSet<ItemId> = recent.iter().map(|item| item.id).collect();
    Ok(KnowledgeContext {
        items,
        window,
        project_titles,
        sensitivity,
    })
}

/// The window items plus their closest stored items, deduped, newest first, cut to
/// [`MAX_ITEMS`]. The search text is the item's title and body; the query vector is made
/// only when *that item's own* text may leave — a `Sensitive` window
/// item searches by words alone and does not pin the other items' searches.
async fn collect(deps: &Deps, recent: &[Item]) -> Result<Vec<Item>, EngineError> {
    let mut ids: Vec<ItemId> = recent.iter().map(|item| item.id).collect();
    let mut seen: BTreeSet<ItemId> = ids.iter().copied().collect();
    for item in recent {
        let text = crate::context::numbered::search_text(item);
        let embedding = crate::embed::query_vector(deps, &text, item.sensitivity).await;
        // Ask for more than [`SIMILAR_LIMIT`]: the item is its own top
        // hit and other window items are already seen, so we skip those and count only
        // the new older items towards the limit.
        let hits = deps
            .store
            .search_items(&SearchQuery {
                text,
                embedding,
                limit: SIMILAR_LIMIT + SEARCH_OVERSAMPLE,
                ..SearchQuery::default()
            })
            .await?;
        let mut added = 0;
        for hit in hits {
            if added >= SIMILAR_LIMIT {
                break;
            }
            if seen.insert(hit.item) {
                ids.push(hit.item);
                added += 1;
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
    if skipped > 0 {
        tracing::info!(
            skipped,
            "knowledge: shown items beyond the cap were skipped"
        );
    }
    Ok(items)
}
