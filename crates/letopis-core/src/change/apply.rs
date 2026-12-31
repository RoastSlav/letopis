//! The change-set helpers both stores share: resolving item references against the ids a set
//! has created so far, applying an [`ItemPatch`] to an item, merging topics, and the
//! confirmed-item rule. One copy, so the two stores cannot drift apart.

use jiff::Timestamp;

use crate::change::{ItemPatch, ItemRef, RunKind};
use crate::error::StoreError;
use crate::ids::ItemId;
use crate::item::{Item, Provenance, Topic};

/// Resolves an item reference to a real id. `New(i)` must point at a `Create` earlier in the
/// same set, which `ChangeSet::validate` already checked.
pub fn resolve(r: &ItemRef, created: &[Option<ItemId>]) -> Result<ItemId, StoreError> {
    match r {
        ItemRef::Existing(id) => Ok(*id),
        ItemRef::New(i) => {
            created.get(*i).copied().flatten().ok_or_else(|| {
                StoreError::Backend(format!("item ref to op {i}, which made no item"))
            })
        }
    }
}

/// An optional reference, resolved, for the recorded operation.
pub fn resolve_opt(
    r: Option<&ItemRef>,
    created: &[Option<ItemId>],
) -> Result<Option<ItemRef>, StoreError> {
    r.map(|r| resolve(r, created).map(ItemRef::Existing))
        .transpose()
}

/// An optional reference, resolved to an id.
pub fn resolve_opt_id(
    r: Option<&ItemRef>,
    created: &[Option<ItemId>],
) -> Result<Option<ItemId>, StoreError> {
    r.map(|r| resolve(r, created)).transpose()
}

/// A reference from an already-recorded operation, which always holds real ids.
pub fn resolved_id(r: &ItemRef) -> Result<ItemId, StoreError> {
    match r {
        ItemRef::Existing(id) => Ok(*id),
        ItemRef::New(i) => Err(StoreError::Backend(format!(
            "unresolved item ref to op {i}"
        ))),
    }
}

/// A copy of the patch with its item refs resolved, for the change log.
pub fn resolve_patch(
    patch: &ItemPatch,
    created: &[Option<ItemId>],
) -> Result<ItemPatch, StoreError> {
    let mut out = patch.clone();
    if let Some(project) = &mut out.project {
        *project = resolve_opt(project.as_ref(), created)?;
    }
    if let Some(person) = &mut out.person {
        *person = resolve_opt(person.as_ref(), created)?;
    }
    Ok(out)
}

/// Applies a patch to an item in place. `Some(None)` clears an optional field.
pub fn apply_patch(
    item: &mut Item,
    patch: &ItemPatch,
    created: &[Option<ItemId>],
) -> Result<(), StoreError> {
    if let Some(kind) = patch.kind {
        item.kind = kind;
    }
    if let Some(title) = &patch.title {
        item.title = title.clone();
    }
    if let Some(body) = &patch.body {
        item.body = body.clone();
    }
    if let Some(url) = &patch.url {
        item.url = url.clone();
    }
    if let Some(price) = &patch.price {
        item.price = price.clone();
    }
    if let Some(status) = patch.status {
        item.status = status;
    }
    if let Some(strength) = &patch.strength {
        item.strength = *strength;
    }
    if let Some(due) = &patch.due {
        item.due = *due;
        // A time of day reads with its date: clearing the date clears the time
        // unless the patch sets one in the same change.
        if due.is_none() && patch.due_time.is_none() {
            item.due_time = None;
        }
    }
    if let Some(due_time) = &patch.due_time {
        item.due_time = *due_time;
    }
    if let Some(acquired) = &patch.acquired {
        item.acquired = *acquired;
    }
    if let Some(warranty_until) = &patch.warranty_until {
        item.warranty_until = *warranty_until;
    }
    if let Some(repeat) = &patch.repeat {
        item.repeat = *repeat;
    }
    if let Some(waiting_on) = &patch.waiting_on {
        item.waiting_on = waiting_on.clone();
    }
    if let Some(aliases) = &patch.aliases {
        item.aliases = crate::aliases::normalize(aliases);
    }
    if let Some(project) = &patch.project {
        item.project = resolve_opt_id(project.as_ref(), created)?;
    }
    if let Some(person) = &patch.person {
        item.person = resolve_opt_id(person.as_ref(), created)?;
    }
    if let Some(topics) = &patch.topics {
        item.topics = topics.clone();
    }
    if let Some(provenance) = patch.provenance {
        item.provenance = provenance;
    }
    if let Some(dormant) = patch.dormant {
        item.dormant = dormant;
    }
    if let Some(sensitivity) = patch.sensitivity {
        item.sensitivity = sensitivity;
    }
    Ok(())
}

/// Stamps [`Item::dormant_since`] the way both stores stamp it after [`apply_patch`]: an awake item holds `None`; an item that just went dormant takes `at`;
/// an item that stays dormant keeps what it has. Callers pass the same value they
/// give `updated_at`, so an import keeps the source's time.
pub fn stamp_dormant_since(item: &mut Item, was_dormant: bool, at: Timestamp) {
    if !item.dormant {
        item.dormant_since = None;
    } else if !was_dormant {
        item.dormant_since = Some(at);
    }
}

/// The topics an item keeps after merging `from` into `into`: the first `from` topic becomes
/// `into` (unless it is already there), the other `from` topics drop, duplicates collapse and
/// the order stays.
pub fn merged_topics(topics: &[Topic], from: &[Topic], into: &Topic) -> Vec<Topic> {
    let mut out: Vec<Topic> = Vec::new();
    let mut have_into = false;
    for t in topics {
        if from.contains(t) {
            if !have_into && !out.contains(into) {
                out.push(into.clone());
                have_into = true;
            }
        } else if !out.contains(t) {
            out.push(t.clone());
        }
    }
    out
}

/// Whether `run` is a model run (filing, check, tidy) that must not touch confirmed items.
fn is_model_run(run: RunKind) -> bool {
    matches!(run, RunKind::Filing | RunKind::Check | RunKind::Tidy)
}

/// Refuses a change to a `Confirmed` item coming from a model run with [`StoreError::Conflict`].
pub fn refuse_confirmed(
    id: ItemId,
    provenance: Provenance,
    run: RunKind,
) -> Result<(), StoreError> {
    if provenance == Provenance::Confirmed && is_model_run(run) {
        return Err(StoreError::Conflict(format!(
            "item {id} is confirmed; the {run:?} run can't change it"
        )));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn topic(s: &str) -> Topic {
        Topic::parse(s).expect("a valid topic")
    }

    /// The first `from` topic becomes `into`, the rest drop, order stays.
    #[test]
    fn merged_topics_replaces_from_with_into() {
        let topics = [topic("a"), topic("b"), topic("c")];
        let from = [topic("b"), topic("c")];
        let into = topic("x");
        assert_eq!(
            merged_topics(&topics, &from, &into),
            vec![topic("a"), topic("x")]
        );
    }

    /// `into` already on the item: no duplicate appears.
    #[test]
    fn merged_topics_does_not_duplicate_a_present_into() {
        let topics = [topic("a"), topic("b"), topic("c")];
        let from = [topic("b"), topic("c")];
        let into = topic("a");
        assert_eq!(merged_topics(&topics, &from, &into), vec![topic("a")]);
    }
}
