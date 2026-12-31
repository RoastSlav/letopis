//! Searching and reading one item for the HTTP API.

use std::collections::BTreeMap;

use letopis_core::ids::ItemId;
use letopis_core::item::{Item, ItemStatus, Sensitivity};
use letopis_core::ports::SearchQuery;

use super::{visible, visible_projects};
use crate::deps::Deps;
use crate::embed::query_vector;
use crate::error::EngineError;
use crate::item_line::item_line;

/// The most hits a search returns, whatever the caller asks for.
pub const MAX_SEARCH_LIMIT: u32 = 20;

/// Searches the knowledge by words and, when an embedder answers, by meaning. Returns
/// each item with its one-line form, best first. Removed items never come back; finished
/// ones only with `include_closed`. An untrusted client never gets a `Sensitive` item.
///
/// # Errors
///
/// [`EngineError::Store`] when the store cannot be read.
pub async fn search(
    deps: &Deps,
    text: &str,
    limit: u32,
    include_closed: bool,
    trusted: bool,
) -> Result<Vec<(Item, String)>, EngineError> {
    let query = SearchQuery {
        text: text.to_string(),
        embedding: query_vector(deps, text, Sensitivity::Normal).await,
        include_closed,
        limit: limit.clamp(1, MAX_SEARCH_LIMIT),
        ..Default::default()
    };
    let hits = crate::recall::search(deps, &query, Sensitivity::Normal).await?;
    let ids: Vec<ItemId> = hits.iter().map(|hit| hit.item).collect();
    let mut loaded: BTreeMap<ItemId, Item> = deps
        .store
        .items_by_id(&ids)
        .await?
        .into_iter()
        .map(|item| (item.id, item))
        .collect();
    let items: Vec<Item> = ids
        .iter()
        .filter_map(|id| loaded.remove(id))
        .filter(|item| item.status != ItemStatus::Removed && visible(item, trusted))
        .collect();
    let projects = visible_projects(deps, &items, trusted).await?;
    let tz = deps.clock.time_zone();
    Ok(items
        .into_iter()
        .map(|item| {
            let line = item_line(&item, &projects, &tz);
            (item, line)
        })
        .collect())
}

/// One item with the title of its project and its one-line form.
#[derive(Debug, Clone)]
pub struct ItemDetail {
    /// The item.
    pub item: Item,
    /// Its project's id and title, when it has one that can be read.
    pub project: Option<(ItemId, String)>,
    /// Its line, as `look_up` would show it.
    pub line: String,
}

/// One item by id. `None` for an unknown id, a removed item, and (for an untrusted
/// client) a `Sensitive` item, so the three look alike.
///
/// # Errors
///
/// [`EngineError::Store`] when the store cannot be read.
pub async fn item(
    deps: &Deps,
    id: ItemId,
    trusted: bool,
) -> Result<Option<ItemDetail>, EngineError> {
    let Some(item) = deps.store.item(id).await? else {
        return Ok(None);
    };
    if item.status == ItemStatus::Removed || !visible(&item, trusted) {
        return Ok(None);
    }
    let projects = visible_projects(deps, std::slice::from_ref(&item), trusted).await?;
    let project = item
        .project
        .and_then(|project| projects.get(&project).map(|title| (project, title.clone())));
    let line = item_line(&item, &projects, &deps.clock.time_zone());
    Ok(Some(ItemDetail {
        item,
        project,
        line,
    }))
}
