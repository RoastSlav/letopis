//! The stale-check basis: what the decision re-check
//! records when a proposal is added — the current values of exactly the fields the
//! change set will change, plus an exists-and-not-removed marker for the items it
//! names — and what it compares against at Accept. Bookkeeping: never in the change
//! log, never undone.

use crate::change::{ChangeOp, ItemPatch, ItemRef};
use crate::ids::ItemId;
use crate::item::{Item, ItemStatus};
use std::collections::BTreeMap;

/// Builds the proposal's stale-check basis when it is added: for every
/// existing item the change set touches, the current values of exactly the fields the
/// operations will change, plus a `removed` marker. An op's item the store does not
/// know is skipped — at Accept the proposal goes stale, which is the point.
#[must_use]
pub fn build_basis(ops: &[ChangeOp], items: &BTreeMap<ItemId, Item>) -> serde_json::Value {
    let mut out: serde_json::Map<String, serde_json::Value> = serde_json::Map::new();
    for op in ops {
        // (item, the fields this op will change on it); an empty field list records
        // only that the item existed and was not removed (the link/collection case).
        let mut touched: Vec<(ItemId, Vec<&'static str>)> = Vec::new();
        match op {
            ChangeOp::Update { id, patch, .. } => {
                touched.push((*id, patch_fields(patch)));
                // An existing project or person the patch names must
                // exist and not be removed at Accept, like a link end.
                for r in [&patch.project, &patch.person]
                    .into_iter()
                    .flatten()
                    .flatten()
                {
                    if let ItemRef::Existing(pid) = *r {
                        touched.push((pid, Vec::new()));
                    }
                }
            }
            ChangeOp::Remove { id, .. } => {
                // The removed item's linked-item set
                // rides in the basis too — the items whose `person` is the removed
                // one. At Accept the current set is recomputed from the store and a
                // difference (an item filed, removed or re-pointed since the
                // proposal) makes it stale; a merge's re-point ops would otherwise
                // leave a new item behind on the removed person.
                touched.push((*id, vec!["status", "linked_items"]));
            }
            ChangeOp::Link { from, to, .. } => {
                for r in [from, to] {
                    if let ItemRef::Existing(id) = *r {
                        touched.push((id, Vec::new()));
                    }
                }
            }
            ChangeOp::AddToCollection { item, .. } => {
                if let ItemRef::Existing(id) = *item {
                    touched.push((id, Vec::new()));
                }
            }
            ChangeOp::RemoveFromCollection { item, .. } => {
                touched.push((*item, Vec::new()));
            }
            ChangeOp::Create { draft, .. } => {
                for r in [&draft.project, &draft.person].into_iter().flatten() {
                    if let ItemRef::Existing(id) = *r {
                        touched.push((id, Vec::new()));
                    }
                }
            }
            // Topic merges name no item; collection creates touch no item yet; page
            // ops touch pages, not items — the stale check re-checks the
            // proposal's evidence items, and the page itself at apply time.
            ChangeOp::MergeTopics { .. }
            | ChangeOp::CreateCollection { .. }
            | ChangeOp::CreatePage { .. }
            | ChangeOp::UpdatePage { .. } => {}
            // The user marker targets the user Person item when it exists: a
            // removed owner makes the proposal stale at Accept.
            ChangeOp::SetOwner { owner, .. } => {
                if let ItemRef::Existing(id) = *owner {
                    touched.push((id, Vec::new()));
                }
            }
            // The leftover evidence op touches the item it detaches from.
            ChangeOp::DropEvidence { item, .. } => touched.push((*item, Vec::new())),
        }
        for (id, fields) in touched {
            let Some(item) = items.get(&id) else {
                continue;
            };
            let entry = out.entry(id.to_string()).or_insert_with(|| {
                serde_json::json!({
                    "removed": item.status == ItemStatus::Removed,
                    "fields": {},
                })
            });
            if let Some(recorded) = entry
                .as_object_mut()
                .and_then(|entry| entry.get_mut("fields"))
                .and_then(serde_json::Value::as_object_mut)
            {
                for field in fields {
                    // The linked-item set is not an item field: it is the set of
                    // items pointing at this one.
                    let value = if field == "linked_items" {
                        Some(linked_set(items, id))
                    } else {
                        field_value(item, field)
                    };
                    if let Some(value) = value {
                        recorded.insert((*field).to_string(), value);
                    }
                }
            }
        }
    }
    serde_json::Value::Object(out)
}

/// Whether the decision re-check finds the proposal stale: an evidence
/// item removed (or gone), or a target item removed (or gone) or one of its recorded
/// basis fields now differing. `items` holds the current values of every id the basis
/// and the evidence name; an id missing from it counts as removed.
#[must_use]
pub fn basis_is_stale(
    basis: &serde_json::Value,
    evidence: &[ItemId],
    items: &BTreeMap<ItemId, Item>,
) -> bool {
    // Evidence: stale only when removed.
    for id in evidence {
        match items.get(id) {
            None => return true,
            Some(item) if item.status == ItemStatus::Removed => return true,
            Some(_) => {}
        }
    }
    // Targets: from the recorded basis.
    let Some(object) = basis.as_object() else {
        return false;
    };
    for (key, entry) in object {
        let Ok(id) = key.parse::<ItemId>() else {
            return true;
        };
        let Some(item) = items.get(&id) else {
            return true;
        };
        if item.status == ItemStatus::Removed {
            return true;
        }
        let Some(fields) = entry.get("fields").and_then(serde_json::Value::as_object) else {
            continue;
        };
        for (field, expected) in fields {
            // The linked-item set is not an item field —
            // the current set is recomputed from every item in hand whose `person` is
            // this entry, and a difference from the recorded one (an item filed,
            // removed or re-pointed since the proposal) makes it stale. The caller
            // loads the items pointing at the entry, so the recomputation sees them.
            if *field == "linked_items" {
                if linked_set(items, id) != *expected {
                    return true;
                }
                continue;
            }
            match field_value(item, field) {
                Some(current) if current == *expected => {}
                _ => return true,
            }
        }
    }
    false
}

/// The linked-item set of `id`: the ids of the items in
/// `items` whose `person` is `id` and that are not removed, sorted. `build_basis`
/// records it for a removed item; `basis_is_stale` recomputes it at Accept — the two
/// agree when nothing about the set moved since the proposal.
fn linked_set(items: &BTreeMap<ItemId, Item>, id: ItemId) -> serde_json::Value {
    let mut ids: Vec<ItemId> = items
        .values()
        .filter(|item| item.person == Some(id) && item.status != ItemStatus::Removed)
        .map(|item| item.id)
        .collect();
    ids.sort_unstable();
    serde_json::json!(ids)
}

/// The fields an update patch will change, in a fixed order.
fn patch_fields(patch: &ItemPatch) -> Vec<&'static str> {
    let mut out: Vec<&'static str> = Vec::new();
    for (field, set) in [
        ("kind", patch.kind.is_some()),
        ("title", patch.title.is_some()),
        ("body", patch.body.is_some()),
        ("url", patch.url.is_some()),
        ("price", patch.price.is_some()),
        ("status", patch.status.is_some()),
        ("strength", patch.strength.is_some()),
        ("due", patch.due.is_some()),
        ("due_time", patch.due_time.is_some()),
        ("waiting_on", patch.waiting_on.is_some()),
        // The aliases a patch replaces are value-checked like
        // any other field — a changed alias list makes the proposal stale.
        ("aliases", patch.aliases.is_some()),
        ("project", patch.project.is_some()),
        ("person", patch.person.is_some()),
        ("topics", patch.topics.is_some()),
        ("provenance", patch.provenance.is_some()),
        ("dormant", patch.dormant.is_some()),
        ("sensitivity", patch.sensitivity.is_some()),
    ] {
        if set {
            out.push(field);
        }
    }
    out
}

/// One item field as JSON, for the basis.
fn field_value(item: &Item, field: &str) -> Option<serde_json::Value> {
    match field {
        "kind" => Some(serde_json::json!(item.kind.as_str())),
        "title" => Some(serde_json::json!(item.title)),
        "body" => Some(serde_json::json!(item.body)),
        "url" => Some(serde_json::json!(item.url)),
        "price" => Some(serde_json::json!(item.price)),
        "status" => Some(serde_json::json!(item.status)),
        "strength" => Some(serde_json::json!(item.strength)),
        "due" => Some(serde_json::json!(item.due)),
        "due_time" => Some(serde_json::json!(item.due_time)),
        "waiting_on" => Some(serde_json::json!(item.waiting_on)),
        "aliases" => Some(serde_json::json!(item.aliases)),
        "project" => Some(serde_json::json!(item.project)),
        "person" => Some(serde_json::json!(item.person)),
        "topics" => Some(serde_json::json!(item.topics)),
        "provenance" => Some(serde_json::json!(item.provenance)),
        "dormant" => Some(serde_json::json!(item.dormant)),
        "sensitivity" => Some(serde_json::json!(item.sensitivity)),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::item::{ItemKind, Origin, Provenance, Sensitivity};

    /// A live item with a title and a body, for the basis tests.
    fn item_at(title: &str, body: &str) -> Item {
        Item {
            id: ItemId::new(),
            kind: ItemKind::Task,
            title: title.to_string(),
            body: body.to_string(),
            url: None,
            price: None,
            status: ItemStatus::Open,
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
            topics: Vec::new(),
            provenance: Provenance::Stated,
            origin: Origin::Said,
            dormant: false,
            dormant_since: None,
            sensitivity: Sensitivity::Normal,
            captures: Vec::new(),
            created_at: "2026-12-08T10:00:00Z".parse().unwrap(),
            updated_at: "2026-12-08T10:00:00Z".parse().unwrap(),
        }
    }

    /// The basis records exactly the fields the ops will change — an
    /// unrelated field moving on is not stale; the recorded field moving on is; a
    /// removed or gone target is.
    #[test]
    fn the_basis_records_exactly_what_the_ops_change() {
        let item = item_at("Call the dentist", "by phone");
        let id = item.id;
        let mut items = BTreeMap::new();
        items.insert(id, item.clone());
        let patch = ItemPatch {
            title: Some("Called the dentist".to_string()),
            ..ItemPatch::default()
        };
        let basis = build_basis(
            &[ChangeOp::Update {
                id,
                patch,
                reason: "x".into(),
            }],
            &items,
        );
        let entry = basis
            .as_object()
            .unwrap()
            .get(id.to_string().as_str())
            .expect("the target is in the basis");
        let fields = entry.get("fields").and_then(|f| f.as_object()).unwrap();
        assert_eq!(fields.len(), 1, "only the title is recorded");
        assert!(fields.contains_key("title"));

        // A changed recorded field is stale.
        let mut changed = item.clone();
        changed.title = "Something else".to_string();
        let mut map = BTreeMap::new();
        map.insert(id, changed);
        assert!(basis_is_stale(&basis, &[], &map));
        // An unrelated field moving on — even with a fresh `updated_at` — is not.
        let mut touched = item.clone();
        touched.body = "now by email".to_string();
        touched.updated_at = "2026-12-09T10:00:00Z".parse().unwrap();
        let mut map = BTreeMap::new();
        map.insert(id, touched);
        assert!(!basis_is_stale(&basis, &[], &map));
        // A removed target is stale, and so is a gone one.
        let mut removed = item.clone();
        removed.status = ItemStatus::Removed;
        let mut map = BTreeMap::new();
        map.insert(id, removed);
        assert!(basis_is_stale(&basis, &[], &map));
        assert!(basis_is_stale(&basis, &[], &BTreeMap::new()));
    }

    /// An aliases patch records the aliases field like any
    /// other — the list at proposal time is the basis, and a list that differs at
    /// Accept makes the proposal stale (an overwritten-newer-alias merge).
    #[test]
    fn an_aliases_patch_is_value_checked() {
        let item = item_at("Ivan", "");
        let id = item.id;
        let mut items = BTreeMap::new();
        items.insert(id, item.clone());
        let patch = ItemPatch {
            aliases: Some(vec!["my brother".to_string()]),
            ..ItemPatch::default()
        };
        let basis = build_basis(
            &[ChangeOp::Update {
                id,
                patch,
                reason: "x".into(),
            }],
            &items,
        );
        let entry = basis
            .as_object()
            .unwrap()
            .get(id.to_string().as_str())
            .expect("the target is in the basis");
        let fields = entry.get("fields").and_then(|f| f.as_object()).unwrap();
        assert_eq!(
            fields.get("aliases"),
            Some(&serde_json::json!([])),
            "the empty list at proposal time is the basis: {fields:?}"
        );
        // An alias added since: the list differs, the proposal is stale.
        let mut changed = item.clone();
        changed.aliases = vec!["my brother".to_string()];
        let mut map = BTreeMap::new();
        map.insert(id, changed);
        assert!(basis_is_stale(&basis, &[], &map));
        // The same list as at proposal time: not stale.
        let mut same = BTreeMap::new();
        same.insert(id, item);
        assert!(!basis_is_stale(&basis, &[], &same));
    }

    /// Evidence goes stale only when removed — a touched evidence item
    /// (the nightly tidy refiling it) does not.
    #[test]
    fn evidence_is_stale_only_when_removed() {
        let item = item_at("Call the dentist", "by phone");
        let id = item.id;
        let empty = serde_json::json!({});
        let mut live = BTreeMap::new();
        live.insert(id, item.clone());
        assert!(!basis_is_stale(&empty, &[id], &live));
        // Touched (updated after the proposal was made) is still fine.
        let mut touched = item.clone();
        touched.updated_at = "2026-12-09T10:00:00Z".parse().unwrap();
        let mut map = BTreeMap::new();
        map.insert(id, touched);
        assert!(!basis_is_stale(&empty, &[id], &map));
        // Removed is stale, and so is gone.
        let mut removed = item;
        removed.status = ItemStatus::Removed;
        let mut map = BTreeMap::new();
        map.insert(id, removed);
        assert!(basis_is_stale(&empty, &[id], &map));
        assert!(basis_is_stale(&empty, &[id], &BTreeMap::new()));
    }
}
