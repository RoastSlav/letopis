//! Turning the validated collection actions into change ops: a new
//! collection is a `CreateCollection` the adds refer to with `CollectionRef::New`, an
//! existing one is found by name. Numbers map through the shown items (rule R12); the
//! shown collections and the store's membership lists carry the rest.

use super::apply::{Plan, why_text};
use super::context::ShownCollection;
use super::reply::CollectionJson;
use crate::deps::Deps;
use crate::error::EngineError;
use letopis_core::change::{ChangeOp, CollectionRef, ItemRef};
use letopis_core::ids::ItemId;
use letopis_core::item::{Item, ItemKind, Sensitivity};
use letopis_core::ports::ItemQuery;

/// Builds the collection ops of one validated reply into `plan`, in reply order: each
/// action adds its members to an existing collection, or creates a new one and adds to
/// it. An action whose name turned out to be one the model called new (or not shown at
/// all, though validation checked) is skipped and logged. Every op carries the request's
/// sensitivity (`sensitivity`): the collection starts there and is raised,
/// never lowered, when a stricter run adds members.
///
/// # Errors
///
/// [`EngineError::Store`] when reading an existing collection's members fails.
pub(super) async fn build(
    deps: &Deps,
    reply_collections: &[CollectionJson],
    shown: &[Item],
    collections: &[ShownCollection],
    sensitivity: Sensitivity,
    plan: &mut Plan,
) -> Result<(), EngineError> {
    // Every name in the store, Unicode-folded: a "new" collection whose
    // name clashes with one — shown or hidden, in or beyond the cap — is skipped here
    // instead of failing the whole night's set at the unique index.
    let known: std::collections::BTreeSet<String> = deps
        .store
        .collections()
        .await?
        .into_iter()
        .map(|(collection, _)| collection.name.to_lowercase())
        .collect();
    // One query: the live projects, for the mirror guard.
    let projects: std::collections::BTreeMap<ItemId, String> = deps
        .store
        .list_items(&ItemQuery {
            kinds: vec![ItemKind::Project],
            ..ItemQuery::default()
        })
        .await?
        .into_iter()
        .map(|item| (item.id, item.title))
        .collect();
    for action in reply_collections {
        let name = action.name.trim().to_string();
        let folded = name.to_lowercase();
        let why = why_text(&action.why);
        let mut members: Vec<&Item> = action
            .add
            .iter()
            .filter_map(|number| crate::prompt::item_at(shown, *number))
            .collect();
        // A collection never holds a project item: the project is its own grouping.
        let before = members.len();
        members.retain(|item| item.kind != ItemKind::Project);
        if members.len() < before {
            tracing::warn!(name = %name, "tidy dropped project items from a collection action");
        }
        if members.is_empty() {
            // Validated before the call for a new collection; an empty add to an existing
            // one changes nothing.
            continue;
        }
        // The collection as it would be after the action: for an existing one, its
        // current members plus the action's; a new one is its own members.
        let mut after: Vec<Option<ItemId>> = members.iter().map(|item| item.project).collect();
        if action.existing
            && let Some(row) = collections
                .iter()
                .find(|row| row.collection.name.to_lowercase() == folded)
        {
            let current = deps.store.collection_items(row.collection.id).await?;
            let others: Vec<ItemId> = current
                .into_iter()
                .filter(|id| !members.iter().any(|item| item.id == *id))
                .collect();
            if !others.is_empty() {
                after.extend(
                    deps.store
                        .items_by_id(&others)
                        .await?
                        .into_iter()
                        .map(|item| item.project),
                );
            }
        }
        if let Some(title) = copied_project(deps, &folded, &after, &projects).await? {
            tracing::warn!(name = %name, project = %title, "tidy skipped a collection that copies a project");
            plan.details.push(format!(
                "skipped a collection that copies the project {title}"
            ));
            continue;
        }
        if action.existing {
            let Some(row) = collections
                .iter()
                .find(|row| row.collection.name.to_lowercase() == folded)
            else {
                tracing::warn!(name = %name, "tidy skipped a collection action: no shown collection has that name");
                continue;
            };
            // Members already in the collection are skipped: a re-add must not build an
            // op whose undo would remove the older membership. The model
            // sees only name + count, so re-adds are common.
            let current = deps.store.collection_items(row.collection.id).await?;
            let fresh: Vec<&Item> = members
                .into_iter()
                .filter(|item| !current.contains(&item.id))
                .collect();
            if fresh.is_empty() {
                continue;
            }
            for item in &fresh {
                plan.ops.push(ChangeOp::AddToCollection {
                    collection: CollectionRef::Existing(row.collection.id),
                    item: ItemRef::Existing(item.id),
                    sensitivity,
                    reason: why.clone(),
                });
            }
            plan.grouped += 1;
            plan.details.push(format!(
                "added {} {} to \"{name}\"",
                fresh.len(),
                crate::text::plural_word(fresh.len(), "item")
            ));
        } else {
            if known.contains(&folded) {
                tracing::warn!(name = %name, "tidy skipped a \"new\" collection action: the name already exists");
                continue;
            }
            let create_index = plan.ops.len();
            plan.ops.push(ChangeOp::CreateCollection {
                name: name.clone(),
                sensitivity,
                reason: why.clone(),
            });
            for item in &members {
                plan.ops.push(ChangeOp::AddToCollection {
                    collection: CollectionRef::New(create_index),
                    item: ItemRef::Existing(item.id),
                    sensitivity,
                    reason: why.clone(),
                });
            }
            plan.grouped += 1;
            plan.details.push(format!(
                "created \"{name}\" with {} {}",
                members.len(),
                crate::text::plural_word(members.len(), "item")
            ));
        }
    }
    Ok(())
}

/// The title of the project a collection action would only copy, if any: the action's
/// folded name equals a live project's title, or every member of the collection as it
/// would be after the action sits in one and the same project. `after` holds those
/// members' projects.
async fn copied_project(
    deps: &Deps,
    folded_name: &str,
    after: &[Option<ItemId>],
    projects: &std::collections::BTreeMap<ItemId, String>,
) -> Result<Option<String>, EngineError> {
    if let Some(title) = projects
        .values()
        .find(|title| title.trim().to_lowercase() == folded_name)
    {
        return Ok(Some(title.clone()));
    }
    let Some(first) = after.first().copied().flatten() else {
        return Ok(None);
    };
    if after.iter().any(|project| *project != Some(first)) {
        return Ok(None);
    }
    if let Some(title) = projects.get(&first) {
        return Ok(Some(title.clone()));
    }
    // A closed project is not in the live map; its title still names the copy.
    let title = deps
        .store
        .item(first)
        .await?
        .map_or_else(|| first.to_string(), |item| item.title);
    Ok(Some(title))
}
