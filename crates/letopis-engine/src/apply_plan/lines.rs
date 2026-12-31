//! The plain-words lines `letopis apply` shows: one per op, with the current titles —
//! `move "X": Home Lab → Smart Home`, `rename project "AI server" → "Local AI"`,
//! `remove "Y" (duplicate of Z)`, `update "Z": kind intention → thing, status open → owned`,
//! `link "X" waits for "Y"`, `wait met: "X" was waiting on "Y"`. Reads the store only to
//! name what the plan changes; it writes nothing.

use crate::deps::Store;
use crate::error::EngineError;
use crate::focus::WAITING_MET_REASON;
use letopis_core::change::{ChangeOp, ChangeSet, ItemPatch, ItemRef, Relation};
use letopis_core::collection::Collection;
use letopis_core::ids::ItemId;
use letopis_core::item::{Item, ItemKind, Sensitivity};
use std::collections::HashMap;

/// What [`named_by_lines`] read while building the lines: the lines themselves,
/// every item they name a title from with its sensitivity as the store holds it,
/// and every collection they name with its level. One list feeds both the receipt
/// and the proposal's sensitivity answer, so what the lines show and what hides
/// them cannot drift.
#[derive(Debug, Default)]
pub struct Named {
    /// The lines, one per op, in op order.
    pub lines: Vec<String>,
    /// Every item a line names, with its sensitivity.
    pub items: Vec<(ItemId, Sensitivity)>,
    /// Every collection a line names, with its level.
    pub collections: Vec<Collection>,
}

/// One line per op, in op order, with the current titles. Every id the lines name
/// exists (the caller checked); an op whose item cannot be read is a broken
/// store, and the error says which op.
///
/// # Errors
///
/// [`EngineError::Invalid`] when a named item cannot be read or a `new` ref does not
/// point at a create; [`EngineError::Store`] when a read fails.
pub async fn lines(store: &dyn Store, set: &ChangeSet) -> Result<Vec<String>, EngineError> {
    Ok(named_by_lines(store, set).await?.lines)
}

/// The lines **and** what they name: every item a line takes a title from — the op
/// targets, the refs, each update target's current project (the "from" of a move) —
/// and every collection a line names. The proposal's sensitivity answer reads this
/// one list, so it hides exactly what the lines would show.
///
/// # Errors
///
/// As [`lines`].
pub async fn named_by_lines(store: &dyn Store, set: &ChangeSet) -> Result<Named, EngineError> {
    // The items the lines name: update and remove targets, existing project refs, and
    // the current project of every update target (its title is the "from" of a move).
    let mut ids: Vec<ItemId> = Vec::new();
    for op in &set.ops {
        match op {
            ChangeOp::Update { id, patch, .. } => {
                ids.push(*id);
                if let Some(Some(ItemRef::Existing(project))) = &patch.project {
                    ids.push(*project);
                }
            }
            ChangeOp::Remove { id, .. } | ChangeOp::RemoveFromCollection { item: id, .. } => {
                ids.push(*id);
            }
            ChangeOp::Link { from, to, .. } => {
                for end in [from, to] {
                    if let ItemRef::Existing(id) = *end {
                        ids.push(id);
                    }
                }
            }
            ChangeOp::Create { draft, .. } => {
                if let Some(ItemRef::Existing(project)) = draft.project {
                    ids.push(project);
                }
            }
            _ => {}
        }
    }
    let mut found = store.items_by_id(&ids).await?;
    let mut more: Vec<ItemId> = Vec::new();
    for op in &set.ops {
        if let ChangeOp::Update { id, patch, .. } = op
            && patch.project.is_some()
            && let Some(item) = found.iter().find(|item| item.id == *id)
            && let Some(project) = item.project
            && !found.iter().any(|item| item.id == project)
        {
            more.push(project);
        }
    }
    if !more.is_empty() {
        found.extend(store.items_by_id(&more).await?);
    }
    let by_id: HashMap<ItemId, &Item> = found.iter().map(|item| (item.id, item)).collect();
    // The collection names, read only when the plan takes someone out of one.
    let collections = if set
        .ops
        .iter()
        .any(|op| matches!(op, ChangeOp::RemoveFromCollection { .. }))
    {
        store.collections().await?
    } else {
        Vec::new()
    };
    let mut out: Vec<String> = Vec::new();
    let mut named_collections: Vec<Collection> = Vec::new();
    for (at, op) in set.ops.iter().enumerate() {
        if let ChangeOp::RemoveFromCollection {
            collection,
            item,
            reason,
        } = op
        {
            let item = item_or_err(&by_id, *item, at)?;
            let found_collection = collections.iter().find(|(c, _)| c.id == *collection);
            let name = found_collection.map_or("?", |(c, _)| c.name.as_str());
            if let Some((found, _)) = found_collection {
                named_collections.push(found.clone());
            }
            out.push(format!(
                "remove \"{}\" from the collection \"{name}\" ({reason})",
                item.title
            ));
            continue;
        }
        out.push(line(set, &by_id, op, at)?);
    }
    let items = found
        .iter()
        .map(|item| (item.id, item.sensitivity))
        .collect();
    Ok(Named {
        lines: out,
        items,
        collections: named_collections,
    })
}

/// One op's line.
fn line(
    set: &ChangeSet,
    by_id: &HashMap<ItemId, &Item>,
    op: &ChangeOp,
    at: usize,
) -> Result<String, EngineError> {
    match op {
        ChangeOp::Create { draft, .. } => {
            let mut text = format!("create {} \"{}\"", draft.kind, draft.title);
            if let Some(project) = &draft.project {
                text.push_str(&format!(" in {}", ref_name(set, by_id, project, at)?));
            }
            Ok(text)
        }
        ChangeOp::Update { id, patch, reason } => {
            let item = item_or_err(by_id, *id, at)?;
            // The met record a closure appends says what it met, not
            // "no longer waits" — the condition rode out in the reason.
            if let Some(condition) = reason.strip_prefix(WAITING_MET_REASON) {
                return Ok(format!(
                    "wait met: \"{}\" was waiting on \"{condition}\"",
                    item.title
                ));
            }
            update_line(item, patch, set, by_id, at)
        }
        ChangeOp::Remove { id, reason } => {
            let item = item_or_err(by_id, *id, at)?;
            Ok(format!("remove \"{}\" ({reason})", item.title))
        }
        ChangeOp::Link {
            from, to, relation, ..
        } => {
            let from_name = ref_name(set, by_id, from, at)?;
            let to_name = ref_name(set, by_id, to, at)?;
            Ok(format!(
                "link \"{}\" {} \"{}\"",
                from_name,
                relation_phrase(*relation),
                to_name
            ))
        }
        // The plan format holds no other op; anything else falls back to its reason.
        other => Ok(format!("op {at}: {}", other.reason())),
    }
}

/// The plain words for a plan link's relation: `waits_for` is the new
/// one, the other three the format also holds. `SameAs` and `Replaces` are not plan
/// relations — the parse refuses them — and the fallback keeps the match whole.
fn relation_phrase(relation: Relation) -> &'static str {
    match relation {
        Relation::WaitsFor => "waits for",
        Relation::PartOf => "is part of",
        Relation::About => "is about",
        Relation::For => "is for",
        Relation::SameAs | Relation::Replaces => "is related to",
    }
}

/// The update's line: a move or a rename leads, the rest of the changes ride on it; with
/// neither, one `update "title": …` line carries them all.
fn update_line(
    item: &Item,
    patch: &ItemPatch,
    set: &ChangeSet,
    by_id: &HashMap<ItemId, &Item>,
    at: usize,
) -> Result<String, EngineError> {
    let mut parts: Vec<String> = Vec::new();
    if let Some(project) = &patch.project {
        let old = match item.project {
            Some(pid) => title(by_id, pid),
            None => "(no project)".to_string(),
        };
        let new = match project {
            Some(r) => ref_name(set, by_id, r, at)?,
            None => "(no project)".to_string(),
        };
        parts.push(format!("move \"{}\": {old} → {new}", item.title));
    }
    if let Some(title) = &patch.title {
        if item.kind == ItemKind::Project {
            parts.push(format!("rename project \"{}\" → \"{title}\"", item.title));
        } else {
            parts.push(format!("rename \"{}\" → \"{title}\"", item.title));
        }
    }
    if let Some(kind) = &patch.kind {
        parts.push(format!("kind {} → {}", item.kind, kind));
    }
    if let Some(status) = &patch.status {
        parts.push(format!(
            "status {} → {}",
            item.status.as_str(),
            status.as_str()
        ));
    }
    if patch.body.is_some() {
        parts.push("body rewritten".to_string());
    }
    if let Some(level) = patch.sensitivity {
        parts.push(format!(
            "sensitivity {} → {}",
            sensitivity_name(item.sensitivity),
            sensitivity_name(level)
        ));
    }
    match &patch.waiting_on {
        Some(Some(waiting)) => parts.push(format!("waits on \"{waiting}\"")),
        Some(None) => parts.push("no longer waits".to_string()),
        None => {}
    }
    match &patch.price {
        Some(Some(price)) => parts.push(format!("price {price}")),
        Some(None) => parts.push("price cleared".to_string()),
        None => {}
    }
    if parts.is_empty() {
        return Ok(format!("update \"{}\"", item.title));
    }
    let joined = parts.join(", ");
    // The move and rename lines already carry the item's name; the rest are named too.
    if joined.starts_with("move ") || joined.starts_with("rename ") {
        Ok(joined)
    } else {
        Ok(format!("update \"{}\": {joined}", item.title))
    }
}

/// A sensitivity as the plan spells it.
fn sensitivity_name(level: Sensitivity) -> &'static str {
    match level {
        Sensitivity::Normal => "normal",
        Sensitivity::Sensitive => "sensitive",
    }
}

/// The name a ref points at: an existing item's title, or the title of the create whose
/// key the ref named.
fn ref_name(
    set: &ChangeSet,
    by_id: &HashMap<ItemId, &Item>,
    r: &ItemRef,
    at: usize,
) -> Result<String, EngineError> {
    match r {
        ItemRef::Existing(id) => Ok(title(by_id, *id)),
        ItemRef::New(index) => match set.ops.get(*index) {
            Some(ChangeOp::Create { draft, .. }) => Ok(draft.title.clone()),
            _ => Err(EngineError::Invalid(format!(
                "op {at}: ref points at op {index}, which is not a create"
            ))),
        },
    }
}

/// An item's title, or its id when the store cannot read it.
fn title(by_id: &HashMap<ItemId, &Item>, id: ItemId) -> String {
    by_id
        .get(&id)
        .map(|item| item.title.clone())
        .unwrap_or_else(|| id.to_string())
}

/// The item an op names, or an error naming the op.
fn item_or_err<'a>(
    by_id: &'a HashMap<ItemId, &'a Item>,
    id: ItemId,
    at: usize,
) -> Result<&'a Item, EngineError> {
    by_id
        .get(&id)
        .copied()
        .ok_or_else(|| EngineError::Invalid(format!("op {at}: item {id} does not exist")))
}
