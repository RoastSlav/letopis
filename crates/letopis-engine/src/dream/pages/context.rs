//! Assembling what the model sees for a page, and reading whether a page's scope has
//! changed since its last refresh: the scope's items, their prompt lines, and the
//! change-log scan that decides a refresh. "Changed since" is read from the change log,
//! not `updated_at`: a tidy refile or a flag change must
//! not re-refresh a page every night.

mod candidates;

pub use candidates::{Candidate, cluster_candidates, repeated_question_candidates};

use crate::deps::Deps;
use crate::error::EngineError;
use jiff::Timestamp;
use letopis_core::change::ChangeOp;
use letopis_core::ids::ItemId;
use letopis_core::item::{Item, ItemStatus};
use letopis_core::pages::{KnowledgePage, ME_OWNER_KEY, PageScope};
use letopis_core::ports::{ItemQuery, SearchQuery};

/// Most items scanned per scope for a change detection (a bounded read; every qualifying
/// change bumps `updated_at`, so the narrowed list holds every candidate anyway).
const MAX_SCOPE_SCAN: u32 = 200;
/// Most items a page's scope shows to the model: the newest
/// ones — the list is newest first — and the prompt says when it is cut.
pub const MAX_SCOPE_ITEMS: u32 = 200;
/// How much of an item's body goes into its prompt line (the knowledge module's cut).
const BODY_CHARS: usize = 150;
/// Most items a Query scope's search shows the model (the answer context's order).
const MAX_QUERY_ITEMS: u32 = 30;

/// The user's Person item, when the store knows it (the `me:owner` kv key the filing
/// step's `SetOwner` change sets with the first self fact). `None` until then: the me
/// page has nothing to refresh over, and person pages skip the user. A marker that
/// does not parse, or that points at a removed or gone item, reads as no owner with a
/// warning — never a silent dead id: the next filing makes a
/// fresh owner.
///
/// # Errors
///
/// [`EngineError::Store`] when the kv or item read fails.
pub async fn owner_item(deps: &Deps) -> Result<Option<ItemId>, EngineError> {
    let Some(value) = deps.store.kv_get(ME_OWNER_KEY).await? else {
        return Ok(None);
    };
    let Some(raw) = value.get("item").and_then(|v| v.as_str()) else {
        tracing::warn!(
            key = ME_OWNER_KEY,
            "the owner marker names no item; treating it as no owner"
        );
        return Ok(None);
    };
    let Ok(id) = raw.parse() else {
        tracing::warn!(
            key = ME_OWNER_KEY,
            "the owner marker does not parse; treating it as no owner"
        );
        return Ok(None);
    };
    match deps.store.item(id).await? {
        Some(item) if item.status != ItemStatus::Removed => Ok(Some(id)),
        Some(_) => {
            tracing::warn!(
                key = ME_OWNER_KEY,
                "the owner marker points at a removed item; treating it as no owner"
            );
            Ok(None)
        }
        None => {
            tracing::warn!(
                key = ME_OWNER_KEY,
                "the owner marker points at a gone item; treating it as no owner"
            );
            Ok(None)
        }
    }
}

/// What reading a scope gave: the items, newest first, and whether the scope holds
/// more than the list shows — the prompt says when the list is
/// cut, so the model knows there is more it does not see.
#[derive(Debug, Default)]
pub struct ScopeItems {
    /// The items, newest first, at most [`MAX_SCOPE_ITEMS`].
    pub items: Vec<Item>,
    /// Whether the scope holds more items than shown.
    pub cut: bool,
}

/// The items a page's scope holds: the person's items, the project's children, the
/// topic's items, the condition's waiters, the user's items, or the query's search
/// results — newest first, at most [`MAX_SCOPE_ITEMS`]; the
/// prompt says when the list is cut). `include_closed` brings the finished and
/// removed ones too (the change scan needs them; the model never sees them).
///
/// # Errors
///
/// [`EngineError::Store`] with any store failure while reading.
pub async fn scope_items(
    deps: &Deps,
    scope: &PageScope,
    include_closed: bool,
) -> Result<ScopeItems, EngineError> {
    if let PageScope::Query { text } = scope {
        let hits = deps
            .store
            .search_items(&SearchQuery {
                text: text.clone(),
                include_closed,
                limit: MAX_QUERY_ITEMS,
                ..SearchQuery::default()
            })
            .await?;
        let ids: Vec<ItemId> = hits.into_iter().map(|hit| hit.item).collect();
        let items = deps.store.items_by_id(&ids).await?;
        return Ok(ScopeItems { items, cut: false });
    }
    let owner = match scope {
        PageScope::Me => owner_item(deps).await?,
        _ => None,
    };
    // One row more than the cap: a full page of results means the scope holds more.
    let Some(query) = scope_list_query(scope, owner, include_closed, MAX_SCOPE_ITEMS + 1) else {
        return Ok(ScopeItems::default());
    };
    let mut items = list(deps, query).await?;
    let cut = items.len() > MAX_SCOPE_ITEMS as usize;
    if cut {
        items.truncate(MAX_SCOPE_ITEMS as usize);
    }
    Ok(ScopeItems { items, cut })
}

/// Whether the scope holds any open (live, not finished) item — an existence check at
/// `LIMIT 1`, not the whole scope: the archive phase asks it
/// per page every night.
///
/// # Errors
///
/// [`EngineError::Store`] with any store failure while reading.
pub async fn has_open_items(deps: &Deps, scope: &PageScope) -> Result<bool, EngineError> {
    if let PageScope::Query { text } = scope {
        let hits = deps
            .store
            .search_items(&SearchQuery {
                text: text.clone(),
                include_closed: false,
                limit: 1,
                ..SearchQuery::default()
            })
            .await?;
        return Ok(!hits.is_empty());
    }
    let owner = match scope {
        PageScope::Me => owner_item(deps).await?,
        _ => None,
    };
    let Some(query) = scope_list_query(scope, owner, false, 1) else {
        return Ok(false);
    };
    Ok(!list(deps, query).await?.is_empty())
}

/// The list query a scope's items come from: the filter naming the scope, with the
/// caller's `include_closed` and `limit`. `None` for the me scope without an owner
/// (nothing to list); the query scope searches instead of listing.
fn scope_list_query(
    scope: &PageScope,
    owner: Option<ItemId>,
    include_closed: bool,
    limit: u32,
) -> Option<ItemQuery> {
    let base = ItemQuery {
        include_closed,
        limit,
        ..ItemQuery::default()
    };
    match scope {
        PageScope::Me => Some(ItemQuery {
            person: Some(owner?),
            ..base
        }),
        PageScope::Person { item } => Some(ItemQuery {
            person: Some(*item),
            ..base
        }),
        PageScope::Project { item } => Some(ItemQuery {
            project: Some(*item),
            ..base
        }),
        PageScope::Topic { topic } => Some(ItemQuery {
            topic: Some(topic.clone()),
            ..base
        }),
        PageScope::WaitingOn { value } => Some(ItemQuery {
            waiting_on: Some(value.clone()),
            ..base
        }),
        PageScope::Query { .. } => None,
    }
}

/// `list_items` as an engine result.
async fn list(deps: &Deps, query: ItemQuery) -> Result<Vec<Item>, EngineError> {
    Ok(deps.store.list_items(&query).await?)
}

/// The qualifying change rows a page's scope holds since its last refresh: the metric
/// that decides whether the page refreshes tonight and orders most-changed first. The
/// item list is narrowed by `updated_at` — every qualifying change bumps it — but the
/// change log decides, never the timestamp.
///
/// # Errors
///
/// [`EngineError::Store`] with any store failure while reading.
pub async fn scope_changes(deps: &Deps, page: &KnowledgePage) -> Result<usize, EngineError> {
    let since = page.refreshed_at;
    let mut query = ItemQuery {
        include_closed: true,
        updated_since: since,
        limit: MAX_SCOPE_SCAN,
        ..ItemQuery::default()
    };
    match &page.scope {
        PageScope::Me => {
            let Some(owner) = owner_item(deps).await? else {
                return Ok(0);
            };
            query.person = Some(owner);
        }
        PageScope::Person { item } => query.person = Some(*item),
        PageScope::Project { item } => query.project = Some(*item),
        PageScope::Topic { topic } => query.topic = Some(topic.clone()),
        PageScope::WaitingOn { value } => query.waiting_on = Some(value.clone()),
        // A Query scope has no list filter of its own: its items come from the search,
        // and a result updated since the last refresh is a change in the scope.
        PageScope::Query { text } => {
            let hits = deps
                .store
                .search_items(&SearchQuery {
                    text: text.clone(),
                    include_closed: true,
                    limit: MAX_QUERY_ITEMS,
                    ..SearchQuery::default()
                })
                .await?;
            let ids: Vec<ItemId> = hits.into_iter().map(|hit| hit.item).collect();
            let items = deps.store.items_by_id(&ids).await?;
            return Ok(items
                .into_iter()
                .filter(|item| since.is_none_or(|at| item.updated_at >= at))
                .count());
        }
    }
    let items = list(deps, query).await?;
    // One batched read for the whole scope, not one history
    // per item. The store reads at or after `since` — rows before the refresh never
    // count: a change in the same second is safer to refresh over than to lose.
    let ids: Vec<ItemId> = items.iter().map(|item| item.id).collect();
    let from = since.unwrap_or(Timestamp::UNIX_EPOCH);
    let mut rows = 0;
    for record in deps.store.item_changes(&ids, from).await? {
        // An undone change is as if it never happened.
        if record.undone_at.is_some() {
            continue;
        }
        if qualifies(&record.op) {
            rows += 1;
        }
    }
    Ok(rows)
}

/// Whether a change-log op is a real change to an item in a page's scope: a new item, a
/// removed one, or an edit that changes its substance or what it belongs to (status,
/// title, body, due, due_time, person, project, topics, the condition it waits on). A dormant flip
/// or a provenance-only touch is not — those must not re-refresh the page every night.
fn qualifies(op: &ChangeOp) -> bool {
    match op {
        ChangeOp::Create { .. } | ChangeOp::Remove { .. } => true,
        ChangeOp::Update { patch, .. } => {
            patch.status.is_some()
                || patch.title.is_some()
                || patch.body.is_some()
                || patch.due.is_some()
                || patch.due_time.is_some()
                || patch.person.is_some()
                || patch.project.is_some()
                || patch.topics.is_some()
                || patch.waiting_on.is_some()
        }
        _ => false,
    }
}

/// One shown item as a prompt line: `[3] intention "Buy a telescope" (waiting on money,
/// price: 1200 lv, due 2026-12-10, topics: home) — body`, the markers the model should
/// respect. Titles are cut char-safely to the domain cap (R13).
#[must_use]
pub fn item_line(number: usize, item: &Item) -> String {
    let mut attrs: Vec<String> = Vec::new();
    if let Some(waiting) = &item.waiting_on {
        attrs.push(format!("waiting on {waiting}"));
    }
    if let Some(price) = &item.price {
        attrs.push(format!("price: {price}"));
    }
    if let Some(due) = item.due {
        attrs.push(format!("due {due}"));
    }
    if !item.topics.is_empty() {
        let topics: Vec<String> = item.topics.iter().map(ToString::to_string).collect();
        attrs.push(format!("topics: {}", topics.join(", ")));
    }
    if item.status != item.kind.default_status() {
        attrs.push(format!("status: {}", item.status.as_str()));
    }
    let attrs = if attrs.is_empty() {
        String::new()
    } else {
        format!(" ({})", attrs.join(", "))
    };
    let title: String = item
        .title
        .chars()
        .take(letopis_core::item::MAX_TITLE_CHARS)
        .collect();
    let mut line = format!("[{number}] {} \"{title}\"{attrs}", item.kind);
    let body = item.body.trim();
    if !body.is_empty() {
        let cut: String = body.chars().take(BODY_CHARS).collect();
        line.push_str(&format!(" — {}", cut.replace('\n', " ")));
    }
    line
}

/// The shown items' ids in prompt order — the list the reply's numbers index (rule R12).
#[must_use]
pub fn shown_ids(items: &[Item]) -> Vec<ItemId> {
    items.iter().map(|item| item.id).collect()
}

/// The page's sections as the refresh prompt shows them: each section's name and its
/// blocks numbered across the whole page (the numbers the model's ops name), and every
/// block id in the same number order (what the validated ops carry).
#[must_use]
pub fn section_lines(page: &KnowledgePage) -> (Vec<String>, Vec<letopis_core::ids::BlockId>) {
    let mut sections = Vec::new();
    let mut ids = Vec::new();
    let mut number = 1;
    for section in &page.sections {
        let mut lines = vec![format!("- {}", section.name)];
        for block in &section.blocks {
            // The flag reaches the model: a flagged block cites
            // items that are gone, and the refresh may rewrite or remove it.
            let mark = if block.flagged {
                " (flagged: revise or remove)"
            } else {
                ""
            };
            lines.push(format!("  [{}] {}{}", number, block.text, mark));
            ids.push(block.id);
            number += 1;
        }
        sections.push(lines.join("\n"));
    }
    (sections, ids)
}

#[cfg(test)]
mod tests {
    use super::{MAX_SCOPE_ITEMS, qualifies, scope_list_query};
    use letopis_core::change::{ChangeOp, ItemPatch};
    use letopis_core::ids::ItemId;
    use letopis_core::item::Topic;
    use letopis_core::pages::PageScope;

    /// A change that only moves an item's time of day ("it's at 3 pm instead") is a real
    /// change to the item, like a new date — the page must refresh for it.
    #[test]
    fn a_time_only_update_qualifies() {
        assert!(qualifies(&ChangeOp::Update {
            id: ItemId::new(),
            patch: ItemPatch {
                due_time: Some(Some("15:00".parse().unwrap())),
                ..ItemPatch::default()
            },
            reason: "moved to the afternoon".into(),
        }));
    }

    /// The archive phase asks whether a scope holds any open
    /// item, so its query asks the store for one open item (`LIMIT 1`), not the whole
    /// scope — and the filter still names the scope. The me scope lists nothing
    /// without an owner; the query scope searches instead of listing.
    #[test]
    fn the_existence_query_asks_for_one_open_item() {
        let topic = Topic::parse("home").unwrap();
        let query = scope_list_query(
            &PageScope::Topic {
                topic: topic.clone(),
            },
            None,
            false,
            1,
        )
        .expect("a topic lists");
        assert_eq!(query.limit, 1);
        assert!(!query.include_closed);
        assert_eq!(query.topic, Some(topic));
        let person = ItemId::new();
        let query = scope_list_query(&PageScope::Person { item: person }, None, false, 1)
            .expect("a person lists");
        assert_eq!(query.person, Some(person));
        assert_eq!(query.limit, 1);
        // The me scope without an owner lists nothing…
        assert!(scope_list_query(&PageScope::Me, None, false, 1).is_none());
        // …and with one, lists the user's items.
        let owner = ItemId::new();
        let query = scope_list_query(&PageScope::Me, Some(owner), false, 1)
            .expect("the owner's items list");
        assert_eq!(query.person, Some(owner));
        // A query scope searches instead of listing.
        assert!(
            scope_list_query(
                &PageScope::Query {
                    text: "telescope".to_string(),
                },
                None,
                false,
                1
            )
            .is_none()
        );
        // The model-facing read asks one row over the cap, to detect the cut.
        assert_eq!(MAX_SCOPE_ITEMS, 200);
    }
}
