//! The sensitivity rules the change-log pages follow: what the
//! session may see. The rule lives here shared by those pages: [`shown`] for an
//! item's level, [`json_marks_sensitive`] for the JSON the change log holds,
//! [`reason_shown`] for a row's free-text reason.

use std::collections::HashMap;
use std::str::FromStr;

use letopis_core::change::{ChangeOp, ChangeRecord, ItemRef};
use letopis_core::collection::Collection;
use letopis_core::ids::{CollectionId, ItemId};
use letopis_core::item::{Item, Sensitivity};
use letopis_core::pages::{PageScope, PageSection, PageState};
use serde_json::Value;

use crate::session_mw::Current;

/// The marker a hidden row shows in place of its hidden fields.
pub const HIDDEN: &str = "[sensitive — hidden]";

/// Whether the session may see data of this sensitivity: the session's
/// "show sensitive" switch, or data of the normal level.
#[must_use]
pub fn shown(current: &Current, sensitivity: Sensitivity) -> bool {
    current.view.show_sensitive || sensitivity == Sensitivity::Normal
}

/// Whether a change row may be shown: the item's current level the
/// session shows, and — with the switch off — no sensitive mark in the op or
/// in its before image. The rule moved here from the run page ([`super::log_run`])
/// so the log list reads the same one: a row that fails it gives nothing at
/// all, not even a marker.
#[must_use]
pub fn row_shown(current: &Current, record: &ChangeRecord, item: Option<&Item>) -> bool {
    let op_json = serde_json::to_value(&record.op).unwrap_or_default();
    let marked =
        json_marks_sensitive(&op_json) || record.before.as_ref().is_some_and(json_marks_sensitive);
    let item_level = item
        .map(|item| item.sensitivity)
        .unwrap_or(Sensitivity::Normal);
    shown(current, item_level) && (current.view.show_sensitive || !marked)
}

/// Whether `value` holds, anywhere — objects nested in arrays included — an
/// object key named `sensitivity` whose value is the string `sensitive`. The
/// field is the data model's own, not a word list: a key named anything else,
/// or the same key with any other value, marks nothing.
#[must_use]
pub fn json_marks_sensitive(value: &Value) -> bool {
    match value {
        Value::Object(map) => map.iter().any(|(key, child)| {
            (*key == "sensitivity" && child.as_str() == Some("sensitive"))
                || json_marks_sensitive(child)
        }),
        Value::Array(items) => items.iter().any(json_marks_sensitive),
        Value::Null | Value::Bool(_) | Value::Number(_) | Value::String(_) => false,
    }
}

/// Whether a row's free-text reason may be shown: a `Link` shows only
/// when both ends are existing, were read by the page's batched read and the
/// session shows their current level; an `Update` naming a project or person
/// in its patch, a `Create` naming one in its draft and a `SetOwner` naming
/// the user follow the same rule — and an `Update` that moves one of them
/// also hides when the before-image's old project or person cannot be shown.
/// Every other op shows: its row keeps the JSON-mark rule. A `New` ref or an
/// id the read did not return hides — the reason can name a title the page
/// may not print. An undo row copies the op, but its image is the item just
/// before the undo, so the old project or person it moved away from is
/// nowhere in it: such a row hides its reason while the switch is off. A redo
/// row carries the undo mark too, so the code hides its reason the same way —
/// the safe side, though its image is the state the undo left and holds the
/// old value. The undo run's rows repeat their change's op and reason, so the
/// same rule covers them.
#[must_use]
pub fn reason_shown(
    current: &Current,
    record: &ChangeRecord,
    by_id: &HashMap<ItemId, &Item>,
) -> bool {
    if record.undoes_change.is_some()
        && let ChangeOp::Update { patch, .. } = &record.op
        && (patch.project.is_some() || patch.person.is_some())
    {
        return current.view.show_sensitive;
    }
    let op = &record.op;
    let before = record.before.as_ref();
    match op {
        ChangeOp::Link { from, to, .. } => match (from, to) {
            (ItemRef::Existing(from), ItemRef::Existing(to)) => {
                shown_end(current, *from, by_id) && shown_end(current, *to, by_id)
            }
            _ => false,
        },
        ChangeOp::Update { patch, .. } => {
            let moves = patch.project.is_some() || patch.person.is_some();
            field_shown(
                current,
                patch.project.flatten(),
                patch.person.flatten(),
                by_id,
            ) && (!moves || old_fields_shown(current, before, by_id))
        }
        ChangeOp::Create { draft, .. } => field_shown(current, draft.project, draft.person, by_id),
        ChangeOp::SetOwner { owner, .. } => match owner {
            ItemRef::Existing(id) => shown_end(current, *id, by_id),
            ItemRef::New(_) => false,
        },
        _ => true,
    }
}

/// Whether this record is one of the three collection rows: the rows whose
/// name and level live in a collection, not in the row.
#[must_use]
pub fn is_collection_row(record: &ChangeRecord) -> bool {
    matches!(
        record.op,
        ChangeOp::CreateCollection { .. }
            | ChangeOp::AddToCollection { .. }
            | ChangeOp::RemoveFromCollection { .. }
    )
}

/// Whether a collection row's details and reason may be shown: they follow
/// the collection's **current** level, so a `Sensitive` collection the session does
/// not show hides them, and a collection that is gone hides them too — the name can
/// be private text. Every other op answers true: its own rules are
/// [`reason_shown`] and the row's own marks.
#[must_use]
pub fn collection_shown(
    current: &Current,
    record: &ChangeRecord,
    by_collection: &HashMap<CollectionId, &Collection>,
) -> bool {
    if !is_collection_row(record) {
        return true;
    }
    match record.collection.and_then(|id| by_collection.get(&id)) {
        Some(collection) => shown(current, collection.sensitivity),
        None => false,
    }
}

/// The ids [`reason_shown`] checks for one op and its image: the `Link` ends,
/// the patch's and draft's project and person, the `SetOwner` owner, the
/// image's old project and person when the patch moves one of them, and the
/// ids a page op names ([`page_named_ids`]). Pages batch-read these with the
/// rows' own items in one `items_by_id`, so the rules need no second read.
#[must_use]
pub fn named_ids(op: &ChangeOp, before: Option<&Value>) -> Vec<ItemId> {
    let mut ids = Vec::new();
    match op {
        ChangeOp::Link { from, to, .. } => {
            ids.extend([*from, *to].into_iter().filter_map(existing_id));
        }
        ChangeOp::Update { patch, .. } => {
            ids.extend(field_ids(patch.project.flatten(), patch.person.flatten()));
            if (patch.project.is_some() || patch.person.is_some())
                && let Some(old) = before_ids(before)
            {
                ids.extend(old);
            }
        }
        ChangeOp::Create { draft, .. } => {
            ids.extend(field_ids(draft.project, draft.person));
        }
        ChangeOp::SetOwner { owner, .. } => match owner {
            ItemRef::Existing(id) => ids.push(*id),
            ItemRef::New(_) => {}
        },
        ChangeOp::CreatePage { .. } | ChangeOp::UpdatePage { .. } => {
            if let Some(page_ids) = page_named_ids(op, before) {
                ids.extend(page_ids);
            }
        }
        _ => {}
    }
    ids
}

/// Whether a page row's details and reason may be shown: a
/// `CreatePage` or `UpdatePage` row hides both when any item its scope or its
/// blocks cite — in the op or in the image — was not read or the session does
/// not show it. An image that is there and is no page state hides the row the
/// same way while the switch is off. Every other op answers true: its
/// details hide only with the row.
#[must_use]
pub fn page_shown(
    current: &Current,
    record: &ChangeRecord,
    by_id: &HashMap<ItemId, &Item>,
) -> bool {
    match page_named_ids(&record.op, record.before.as_ref()) {
        Some(ids) => ids.into_iter().all(|id| shown_end(current, id, by_id)),
        None => current.view.show_sensitive,
    }
}

/// The ids a page op and its image name: the scope's person or project (from
/// the op and from the image) and every block's `based_on` (from the op and
/// from the image). The question is built from the person's title and the
/// details print the texts, so [`page_shown`] hides a row about an item the
/// session does not show, question and reason together. `None` when the image
/// is there and is no page state.
#[must_use]
pub fn page_named_ids(op: &ChangeOp, before: Option<&Value>) -> Option<Vec<ItemId>> {
    let mut ids = Vec::new();
    match op {
        ChangeOp::CreatePage { scope, .. } => ids.extend(scope_ids(scope)),
        ChangeOp::UpdatePage { sections, .. } => ids.extend(section_ids(sections)),
        _ => return Some(ids),
    }
    ids.extend(image_ids(before)?);
    Some(ids)
}

/// The ids a scope names: the person or project item; a topic, condition,
/// question or the me scope names no item.
fn scope_ids(scope: &PageScope) -> Vec<ItemId> {
    match scope {
        PageScope::Person { item } | PageScope::Project { item } => vec![*item],
        PageScope::Topic { .. }
        | PageScope::WaitingOn { .. }
        | PageScope::Query { .. }
        | PageScope::Me => Vec::new(),
    }
}

/// The ids the sections' blocks cite.
fn section_ids(sections: &[PageSection]) -> Vec<ItemId> {
    sections
        .iter()
        .flat_map(|section| section.blocks.iter())
        .flat_map(|block| block.based_on.iter().copied())
        .collect()
}

/// The ids the image names: the page state's scope and its sections' blocks.
/// `None` when the image is there and is no page state.
fn image_ids(before: Option<&Value>) -> Option<Vec<ItemId>> {
    let Some(value) = before else {
        return Some(Vec::new());
    };
    let page = serde_json::from_value::<PageState>(value.clone()).ok()?;
    let mut ids = scope_ids(&page.scope);
    ids.extend(section_ids(&page.sections));
    Some(ids)
}

/// One field's new value shown: an existing reference must have been read and
/// the session must show its level; a `New` reference cannot be looked up and
/// hides; nothing set names nothing.
fn field_shown(
    current: &Current,
    project: Option<ItemRef>,
    person: Option<ItemRef>,
    by_id: &HashMap<ItemId, &Item>,
) -> bool {
    [project, person]
        .into_iter()
        .all(|reference| match reference {
            Some(ItemRef::Existing(id)) => shown_end(current, id, by_id),
            Some(ItemRef::New(_)) => false,
            None => true,
        })
}

/// One named item shown: it must have been read and the session must show its
/// current level.
fn shown_end(current: &Current, id: ItemId, by_id: &HashMap<ItemId, &Item>) -> bool {
    by_id
        .get(&id)
        .is_some_and(|item| shown(current, item.sensitivity))
}

/// The id an existing reference names; a `New` ref names none the page can
/// read, so it names nothing.
fn existing_id(reference: ItemRef) -> Option<ItemId> {
    match reference {
        ItemRef::Existing(id) => Some(id),
        ItemRef::New(_) => None,
    }
}

/// The existing ids a project and a person reference name.
fn field_ids(project: Option<ItemRef>, person: Option<ItemRef>) -> Vec<ItemId> {
    [project, person]
        .into_iter()
        .flatten()
        .filter_map(existing_id)
        .collect()
}

/// The item ids the before-image's `project` and `person` fields hold. `None`
/// when a field holds a value that is no id — the row hides while the switch
/// is off; null or absent names nothing.
fn before_ids(before: Option<&Value>) -> Option<Vec<ItemId>> {
    let Some(Value::Object(map)) = before else {
        return Some(Vec::new());
    };
    let mut ids = Vec::new();
    for key in ["project", "person"] {
        match map.get(key) {
            None | Some(Value::Null) => {}
            Some(Value::String(text)) => match ItemId::from_str(text) {
                Ok(id) => ids.push(id),
                Err(_) => return None,
            },
            Some(_) => return None,
        }
    }
    Some(ids)
}

/// Whether the image's old project and person are all shown: every id must
/// have been read and the session must show its level. A value that is no id
/// hides while the switch is off — the reason may name a title the read
/// cannot reach.
fn old_fields_shown(
    current: &Current,
    before: Option<&Value>,
    by_id: &HashMap<ItemId, &Item>,
) -> bool {
    match before_ids(before) {
        Some(ids) => ids.into_iter().all(|id| shown_end(current, id, by_id)),
        None => current.view.show_sensitive,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pages::testutil::current;
    use jiff::Timestamp;
    use letopis_core::change::{ChangeOp, ChangeRecord, ItemPatch, ItemRef, Relation, RunKind};
    use letopis_core::ids::{ChangeId, ItemId, PageId, RunId};
    use letopis_core::item::{ItemKind, Origin, Provenance};
    use serde_json::json;

    /// A change row with `op`, its before-image and the undo mark, for the rule
    /// tests: the ids are fresh, the kind a user run, the time the epoch.
    fn record(op: ChangeOp, before: Option<serde_json::Value>) -> ChangeRecord {
        ChangeRecord {
            id: ChangeId::new(),
            run: RunId::new(),
            run_kind: RunKind::User,
            capture: None,
            item: None,
            collection: None,
            page: None,
            op,
            before,
            at: Timestamp::UNIX_EPOCH,
            undone_at: None,
            undoes_change: None,
        }
    }

    #[test]
    fn json_marks_sensitive_finds_a_nested_sensitivity_key() {
        assert!(json_marks_sensitive(
            &json!({"a": {"b": {"sensitivity": "sensitive"}}})
        ));
        // Inside an array, under a path of arrays and objects.
        assert!(json_marks_sensitive(
            &json!({"list": [{"x": 1}, {"sensitivity": "sensitive"}]})
        ));
        assert!(!json_marks_sensitive(
            &json!({"a": {"sensitivity": "normal"}})
        ));
    }

    #[test]
    fn json_marks_sensitive_ignores_normal_and_other_keys_holding_the_word() {
        assert!(!json_marks_sensitive(&json!({"note": "sensitive"})));
        assert!(!json_marks_sensitive(&json!({"sensitivity": "normal"})));
        assert!(!json_marks_sensitive(&json!({"sensitivity": true})));
    }

    #[test]
    fn shown_follows_the_session_flag() {
        assert!(shown(&current(false), Sensitivity::Normal));
        assert!(!shown(&current(false), Sensitivity::Sensitive));
        assert!(shown(&current(true), Sensitivity::Sensitive));
    }

    #[test]
    fn a_link_end_that_cannot_be_looked_up_hides_the_reason() {
        let current = current(false);
        let by_id: HashMap<ItemId, &Item> = HashMap::new();
        let link = |from: ItemRef, to: ItemRef| ChangeOp::Link {
            from,
            to,
            relation: Relation::WaitsFor,
            reason: "x".into(),
        };
        // A `New` ref cannot be looked up by id.
        assert!(!reason_shown(
            &current,
            &record(
                link(ItemRef::New(0), ItemRef::Existing(ItemId::new())),
                None
            ),
            &by_id
        ));
        // An existing end the batched read did not return hides too.
        assert!(!reason_shown(
            &current,
            &record(
                link(
                    ItemRef::Existing(ItemId::new()),
                    ItemRef::Existing(ItemId::new())
                ),
                None
            ),
            &by_id
        ));
    }

    #[test]
    fn a_link_hides_when_the_from_end_was_not_read_even_if_the_to_end_shows() {
        let current = current(false);
        let to_id = ItemId::new();
        let item = Item {
            id: to_id,
            kind: ItemKind::Note,
            title: "Marta".into(),
            body: String::new(),
            url: None,
            price: None,
            status: ItemKind::Note.default_status(),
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
            provenance: Provenance::Extracted,
            origin: Origin::Said,
            dormant: false,
            dormant_since: None,
            sensitivity: Sensitivity::Normal,
            captures: Vec::new(),
            created_at: Timestamp::UNIX_EPOCH,
            updated_at: Timestamp::UNIX_EPOCH,
        };
        let by_id: HashMap<ItemId, &Item> = HashMap::from([(to_id, &item)]);
        let link = ChangeOp::Link {
            from: ItemRef::Existing(ItemId::new()),
            to: ItemRef::Existing(to_id),
            relation: Relation::WaitsFor,
            reason: "x".into(),
        };
        // The `from` end was not read: the reason hides even though the `to`
        // end shows.
        assert!(!reason_shown(&current, &record(link, None), &by_id));
    }

    #[test]
    fn a_page_row_hides_when_its_image_is_no_page_state() {
        let update = ChangeOp::UpdatePage {
            id: PageId::new(),
            question: None,
            sections: Vec::new(),
            sensitivity: Sensitivity::Normal,
            archived: false,
            refreshed_at: None,
            reason: "x".into(),
        };
        let record = record(update, Some(json!({ "not": "a page state" })));
        let by_id: HashMap<ItemId, &Item> = HashMap::new();
        // An image that is there and is no page state hides while the switch
        // is off, and shows with it on.
        assert!(!page_shown(&current(false), &record, &by_id));
        assert!(page_shown(&current(true), &record, &by_id));
    }

    #[test]
    fn an_image_field_that_is_no_id_hides_the_reason() {
        let update = ChangeOp::Update {
            id: ItemId::new(),
            patch: ItemPatch {
                project: Some(None),
                ..Default::default()
            },
            reason: "x".into(),
        };
        let record = record(update, Some(json!({ "project": "not-an-id" })));
        let by_id: HashMap<ItemId, &Item> = HashMap::new();
        // The image's project value is no id: the reason hides while the
        // switch is off, and shows with it on.
        assert!(!reason_shown(&current(false), &record, &by_id));
        assert!(reason_shown(&current(true), &record, &by_id));
    }
}
