//! The plan file format and its parse into one [`ChangeSet`] of a [`RunKind::User`] run.
//!
//! `{"reason": "<why, for the run>", "ops": [ … ]}` — each op is a `create`, an `update`,
//! a `remove`, a `link`, a `remove_from_collection` or a
//! `set_sensitivity`. A `<ref>` is `{"id": "<uuid>"}` or
//! `{"new": "<key of an earlier create>"}`; `New(i)` is the item the create at op `i`
//! makes. Every rejection names the op's index. Ids against the store are checked by
//! [`crate::apply_plan`] before anything is written — not here.

use crate::error::EngineError;
use crate::focus::WAITING_MET_REASON;
use letopis_core::change::{ChangeOp, ChangeSet, ItemDraft, ItemPatch, ItemRef, Relation, RunKind};
use letopis_core::ids::{CollectionId, ItemId};
use letopis_core::item::{ItemKind, ItemStatus};
use serde::Deserialize;
use std::collections::BTreeMap;

/// Reads a field `null` clears: present null → `Some(None)` (clear), a value →
/// `Some(Some(x))`, absent → the field's default `None` (leave alone). Plain
/// `Option<Option<T>>` cannot tell null from absent — both read as `None` — so the
/// distinction rides on this reader.
fn clearable<'de, T, D>(deserializer: D) -> Result<Option<Option<T>>, D::Error>
where
    T: serde::Deserialize<'de>,
    D: serde::Deserializer<'de>,
{
    Option::<T>::deserialize(deserializer).map(Some)
}

/// The whole file: a reason for the run and the ops, in order.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PlanFile {
    /// Why the plan is applied; the ops without their own reason carry it.
    reason: String,
    /// The ops as raw values: each is parsed on its own so an error can name its index.
    ops: Vec<serde_json::Value>,
}

/// Which op a file entry is.
#[derive(Clone, Copy, PartialEq, Eq)]
enum OpName {
    /// A new item.
    Create,
    /// Changes to an existing item.
    Update,
    /// Marks an existing item removed.
    Remove,
    /// Links two items.
    Link,
    /// Takes an item out of a collection, found by name.
    RemoveFromCollection,
    /// Sets one item's sensitivity.
    SetSensitivity,
}

/// A reference to an item: an existing one, or one an earlier `create` in the plan makes.
/// Exactly one of the two is set; a ref with both or neither is refused.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RefSpec {
    /// An existing item.
    #[serde(default)]
    id: Option<ItemId>,
    /// The key of an earlier create.
    #[serde(default)]
    new: Option<String>,
}

/// `{"op": "create", "key": …, "kind": …, "title": …, …}` — the op's fields only; the
/// `"op"` name itself is checked before the body is read.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CreateOp {
    /// The local name later `new` refs point at.
    key: String,
    /// The kind, by name.
    kind: String,
    /// Short name.
    title: String,
    /// Details.
    #[serde(default)]
    body: Option<String>,
    /// Status, by name; absent means the kind's default.
    #[serde(default)]
    status: Option<String>,
    /// The project.
    #[serde(default)]
    project: Option<RefSpec>,
    /// A condition it waits on.
    #[serde(default)]
    waiting_on: Option<String>,
    /// A price as written.
    #[serde(default)]
    price: Option<String>,
}

/// `{"op": "update", "id": …, …}` — only the fields named change; for the optional
/// fields, `null` clears and absence leaves alone.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct UpdateOp {
    /// Which item.
    id: ItemId,
    /// New title.
    #[serde(default)]
    title: Option<String>,
    /// New details.
    #[serde(default)]
    body: Option<String>,
    /// New kind, by name.
    #[serde(default)]
    kind: Option<String>,
    /// New status, by name.
    #[serde(default)]
    status: Option<String>,
    /// A ref sets the project, `null` clears it, absence leaves it.
    #[serde(default, deserialize_with = "clearable")]
    project: Option<Option<RefSpec>>,
    /// `null` clears the condition, absence leaves it.
    #[serde(default, deserialize_with = "clearable")]
    waiting_on: Option<Option<String>>,
    /// `null` clears the price, absence leaves it.
    #[serde(default, deserialize_with = "clearable")]
    price: Option<Option<String>>,
    /// Why; the plan's reason when absent.
    #[serde(default)]
    reason: Option<String>,
}

/// `{"op": "remove", "id": …, "reason": …}` — the reason is required: a removal always
/// says why (a duplicate of…, not a real thing…).
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RemoveOp {
    /// Which item.
    id: ItemId,
    /// Why.
    reason: String,
}

/// `{"op": "link", "from": …, "to": …, "relation": …, "reason": …}` — links two items. `relation` is one of the four the format holds — `waits_for`,
/// `part_of`, `about`, `for`; `reason` falls back to the plan's reason when absent.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LinkOp {
    /// The source item.
    from: RefSpec,
    /// The target item.
    to: RefSpec,
    /// How they relate, by name.
    relation: String,
    /// Why; the plan's reason when absent.
    #[serde(default)]
    reason: Option<String>,
}

/// `{"op": "remove_from_collection", "collection": "<name>", "item": …, "reason": …}` —
/// takes the item out of the collection (the item stays). The collection is found by
/// folded name when the plan is reviewed; the reason is required, like a removal's.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RemoveFromCollectionOp {
    /// The collection's name.
    collection: String,
    /// Which item.
    item: ItemId,
    /// Why.
    reason: String,
}

/// Parses a plan file's text into one [`ChangeSet`] of a [`RunKind::User`] run: create →
/// [`ChangeOp::Create`], update → [`ChangeOp::Update`] with an [`ItemPatch`], remove →
/// [`ChangeOp::Remove`], link → [`ChangeOp::Link`], `new` refs → [`ItemRef::New`] of the
/// create's op index.
///
/// Rejects, before anything touches the store: an unknown op or field, an unknown kind or
/// status name, a `new` ref to a missing or later key, a duplicate key, a ref that carries
/// both ids or none, an update that changes nothing, a link relation the format does not
/// hold, a link from an item to itself, an op reason — or the plan's reason an op
/// inherits — starting with the reserved "waiting met: " prefix, and a broken
/// plan rule ([`ChangeSet::validate`]). Every error names the op's index.
///
/// # Errors
///
/// [`EngineError::Invalid`] for every rejection above, including the file's own JSON.
///
/// A `remove_from_collection` op comes out with a placeholder collection id, so this is
/// crate-private: [`parse_plan_named`]'s caller, the review, fills it in.
#[cfg(test)]
pub(crate) fn parse_plan(text: &str) -> Result<ChangeSet, EngineError> {
    parse_plan_named(text).map(|(set, _)| set)
}

/// [`parse_plan`], plus the collection name of each `remove_from_collection` op, by op
/// index — the names the review resolves against the store.
///
/// # Errors
///
/// As [`parse_plan`].
pub fn parse_plan_named(text: &str) -> Result<(ChangeSet, BTreeMap<usize, String>), EngineError> {
    let mut names: BTreeMap<usize, String> = BTreeMap::new();
    let file: PlanFile = serde_json::from_str(text)
        .map_err(|e| EngineError::Invalid(format!("the plan file is not valid: {e}")))?;
    let mut keys: BTreeMap<String, usize> = BTreeMap::new();
    let mut set = ChangeSet::new(RunKind::User, None);
    for (at, value) in file.ops.iter().enumerate() {
        match op_name(value, at)? {
            OpName::Create => {
                let op: CreateOp = op_body(value, at)?;
                if op.key.trim().is_empty() {
                    return Err(invalid(format!("op {at}: the create has an empty key")));
                }
                if let Some(first) = keys.get(&op.key) {
                    return Err(invalid(format!(
                        "op {at}: key {:?} is already defined by op {first}",
                        op.key
                    )));
                }
                let draft = create_draft(&op, &keys, at)?;
                keys.insert(op.key.clone(), at);
                check_reserved_reason(at, &file.reason)?;
                set.ops.push(ChangeOp::Create {
                    draft,
                    reason: file.reason.clone(),
                });
            }
            OpName::Update => {
                let op: UpdateOp = op_body(value, at)?;
                let patch = update_patch(&op, &keys, at)?;
                let reason = op.reason.unwrap_or_else(|| file.reason.clone());
                check_reserved_reason(at, &reason)?;
                set.ops.push(ChangeOp::Update {
                    id: op.id,
                    patch,
                    reason,
                });
            }
            OpName::Remove => {
                let op: RemoveOp = op_body(value, at)?;
                check_reserved_reason(at, &op.reason)?;
                set.ops.push(ChangeOp::Remove {
                    id: op.id,
                    reason: op.reason,
                });
            }
            OpName::RemoveFromCollection => {
                let op: RemoveFromCollectionOp = op_body(value, at)?;
                names.insert(at, op.collection);
                check_reserved_reason(at, &op.reason)?;
                set.ops.push(ChangeOp::RemoveFromCollection {
                    collection: CollectionId::new(),
                    item: op.item,
                    reason: op.reason,
                });
            }
            OpName::SetSensitivity => {
                let op = op_body(value, at)?;
                let parsed = super::set_sensitivity::parse(op, &file.reason, at)?;
                check_reserved_reason(at, parsed.reason())?;
                set.ops.push(parsed);
            }
            OpName::Link => {
                let op: LinkOp = op_body(value, at)?;
                let relation = plan_relation(&op.relation).ok_or_else(|| {
                    invalid(format!(
                        "op {at}: unknown relation {:?}; a plan links with waits_for, part_of, \
                         about or for",
                        op.relation
                    ))
                })?;
                let from = resolve_ref(&op.from, &keys, at)?;
                let to = resolve_ref(&op.to, &keys, at)?;
                if same_item(&from, &to) {
                    return Err(invalid(format!(
                        "op {at}: a link cannot run from an item to itself"
                    )));
                }
                let reason = op.reason.unwrap_or_else(|| file.reason.clone());
                check_reserved_reason(at, &reason)?;
                set.ops.push(ChangeOp::Link {
                    from,
                    to,
                    relation,
                    reason,
                });
            }
        }
    }
    // The set's own rules: a non-empty reason per op, `New(i)` pointing back at a create,
    // an update that changes nothing, draft field rules. Their messages name the op index.
    set.validate()
        .map_err(|e| EngineError::Invalid(format!("{e}")))?;
    Ok((set, names))
}

/// The op's name, checked before the body is read so an unknown name names the index.
fn op_name(value: &serde_json::Value, at: usize) -> Result<OpName, EngineError> {
    let Some(obj) = value.as_object() else {
        return Err(invalid(format!("op {at} is not an object")));
    };
    let Some(name) = obj.get("op").and_then(serde_json::Value::as_str) else {
        return Err(invalid(format!("op {at} has no \"op\" name")));
    };
    match name {
        "create" => Ok(OpName::Create),
        "update" => Ok(OpName::Update),
        "remove" => Ok(OpName::Remove),
        "link" => Ok(OpName::Link),
        "remove_from_collection" => Ok(OpName::RemoveFromCollection),
        "set_sensitivity" => Ok(OpName::SetSensitivity),
        other => Err(invalid(format!("op {at}: unknown op {other:?}"))),
    }
}

/// The relation a plan's `link` op names: the four the format holds.
fn plan_relation(name: &str) -> Option<Relation> {
    match name {
        "waits_for" => Some(Relation::WaitsFor),
        "part_of" => Some(Relation::PartOf),
        "about" => Some(Relation::About),
        "for" => Some(Relation::For),
        _ => None,
    }
}

/// Whether two refs point at the same item: the same existing id, or the same create.
fn same_item(a: &ItemRef, b: &ItemRef) -> bool {
    match (a, b) {
        (ItemRef::Existing(x), ItemRef::Existing(y)) => x == y,
        (ItemRef::New(x), ItemRef::New(y)) => x == y,
        _ => false,
    }
}

/// The op's body without its `"op"` name, read into the typed struct: an unknown field or
/// a wrong type names the op's index.
fn op_body<T: serde::de::DeserializeOwned>(
    value: &serde_json::Value,
    at: usize,
) -> Result<T, EngineError> {
    let mut body = value.clone();
    if let Some(map) = body.as_object_mut() {
        map.remove("op");
    }
    serde_json::from_value(body).map_err(|e| op_err(at, e))
}

/// The create's draft: kind and status by name, the project ref resolved, the field rules
/// checked at this op's index.
fn create_draft(
    op: &CreateOp,
    keys: &BTreeMap<String, usize>,
    at: usize,
) -> Result<ItemDraft, EngineError> {
    let kind = ItemKind::parse(&op.kind).map_err(|e| op_err(at, e))?;
    let status = op
        .status
        .as_deref()
        .map(|s| ItemStatus::parse(s).map_err(|e| op_err(at, e)))
        .transpose()?;
    let mut draft = ItemDraft::new(kind, op.title.clone());
    draft.body = op.body.clone().unwrap_or_default();
    draft.status = status;
    draft.waiting_on = op.waiting_on.clone();
    draft.price = op.price.clone();
    if let Some(spec) = &op.project {
        draft.project = Some(resolve_ref(spec, keys, at)?);
    }
    draft.validate().map_err(|e| op_err(at, e))?;
    Ok(draft)
}

/// The update's patch: only the named fields, `null` clearing, refs resolved.
fn update_patch(
    op: &UpdateOp,
    keys: &BTreeMap<String, usize>,
    at: usize,
) -> Result<ItemPatch, EngineError> {
    let mut patch = ItemPatch::default();
    if let Some(title) = &op.title {
        patch.title = Some(title.clone());
    }
    if let Some(body) = &op.body {
        patch.body = Some(body.clone());
    }
    if let Some(kind) = &op.kind {
        patch.kind = Some(ItemKind::parse(kind).map_err(|e| op_err(at, e))?);
    }
    if let Some(status) = &op.status {
        patch.status = Some(ItemStatus::parse(status).map_err(|e| op_err(at, e))?);
    }
    if let Some(project) = &op.project {
        patch.project = Some(match project {
            Some(spec) => Some(resolve_ref(spec, keys, at)?),
            None => None,
        });
    }
    if let Some(waiting) = &op.waiting_on {
        patch.waiting_on = Some(waiting.clone());
    }
    if let Some(price) = &op.price {
        patch.price = Some(price.clone());
    }
    Ok(patch)
}

/// A ref to an item: `{"id": …}` is an existing item, `{"new": key}` the create that
/// defined `key` earlier — a missing or later key names this op's index.
fn resolve_ref(
    spec: &RefSpec,
    keys: &BTreeMap<String, usize>,
    at: usize,
) -> Result<ItemRef, EngineError> {
    match (&spec.id, &spec.new) {
        (Some(id), None) => Ok(ItemRef::Existing(*id)),
        (None, Some(key)) => keys
            .get(key.as_str())
            .map(|index| ItemRef::New(*index))
            .ok_or_else(|| {
                invalid(format!(
                    "op {at}: key {key:?} was never defined by an earlier create"
                ))
            }),
        _ => Err(invalid(format!(
            "op {at}: a ref must carry exactly one of \"id\" or \"new\""
        ))),
    }
}

/// The error for a field of one op.
fn op_err(at: usize, e: impl std::fmt::Display) -> EngineError {
    invalid(format!("op {at}: {e}"))
}

/// A plain invalid-input error.
fn invalid(message: String) -> EngineError {
    EngineError::Invalid(message)
}

/// The reserved-reason check: a plan op may not carry a reason starting with
/// [`WAITING_MET_REASON`] — the prefix belongs to the met records the engine appends,
/// and a plan reason must not fake one. The code-built records ride in after the parse,
/// so they are unaffected.
fn check_reserved_reason(at: usize, reason: &str) -> Result<(), EngineError> {
    if reason.starts_with(WAITING_MET_REASON) {
        return Err(invalid(format!(
            "op {at}: a reason must not start with \"waiting met: \""
        )));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use letopis_core::change::ChangeOp;
    use serde_json::json;

    fn uuid(n: u8) -> ItemId {
        let mut bytes = [0u8; 16];
        bytes[0] = n;
        ItemId(uuid::Uuid::from_bytes(bytes))
    }

    fn parse(text: &str) -> Result<ChangeSet, EngineError> {
        parse_plan(text)
    }

    /// A valid file parses into the expected set: ops, refs and patches.
    #[test]
    fn a_valid_plan_parses_into_the_expected_set() {
        let text = serde_json::json!({
            "reason": "the grand reorganisation",
            "ops": [
                { "op": "create", "key": "hub", "kind": "project", "title": "Smart Home" },
                { "op": "update", "id": uuid(1), "project": { "new": "hub" }, "status": "done" },
                { "op": "update", "id": uuid(2), "project": null, "waiting_on": null },
                { "op": "remove", "id": uuid(3), "reason": "duplicate of Z" },
            ],
        })
        .to_string();
        let set = parse(&text).expect("the plan is valid");
        assert_eq!(set.run, RunKind::User);
        assert_eq!(set.capture, None);
        assert_eq!(set.ops.len(), 4);
        match &set.ops[0] {
            ChangeOp::Create { draft, reason } => {
                assert_eq!(draft.kind, ItemKind::Project);
                assert_eq!(draft.title, "Smart Home");
                assert_eq!(draft.body, "");
                assert_eq!(draft.project, None);
                assert_eq!(reason, "the grand reorganisation");
            }
            other => panic!("op 0 must be a create, got {other:?}"),
        }
        match &set.ops[1] {
            ChangeOp::Update { id, patch, reason } => {
                assert_eq!(*id, uuid(1));
                assert_eq!(patch.project, Some(Some(ItemRef::New(0))));
                assert_eq!(patch.status, Some(ItemStatus::Done));
                assert_eq!(reason, "the grand reorganisation");
            }
            other => panic!("op 1 must be an update, got {other:?}"),
        }
        match &set.ops[2] {
            ChangeOp::Update { patch, .. } => {
                // null clears: the patch carries the clear, not silence.
                assert_eq!(patch.project, Some(None));
                assert_eq!(patch.waiting_on, Some(None));
            }
            other => panic!("op 2 must be an update, got {other:?}"),
        }
        match &set.ops[3] {
            ChangeOp::Remove { id, reason } => {
                assert_eq!(*id, uuid(3));
                assert_eq!(reason, "duplicate of Z");
            }
            other => panic!("op 3 must be a remove, got {other:?}"),
        }
    }

    /// The rejections that name an op's index: unknown op, unknown field, unknown kind
    /// and status names, broken refs, an empty update.
    #[test]
    fn every_rejection_names_the_op_index() {
        // An unknown op name.
        let err = parse(&plan_text(json!([{ "op": "frob", "id": uuid(1) }]))).unwrap_err();
        assert!(err.to_string().contains("op 0"), "{err}");
        assert!(err.to_string().contains("unknown op"), "{err}");
        // An unknown field on each kind of op.
        let err = parse(&plan_text(json!([
            { "op": "create", "key": "a", "kind": "note", "title": "T", "titel": "x" }
        ])))
        .unwrap_err();
        assert!(
            err.to_string().contains("op 0") && err.to_string().contains("titel"),
            "{err}"
        );
        let err = parse(&plan_text(json!([
            { "op": "update", "id": uuid(1), "titel": "x" }
        ])))
        .unwrap_err();
        assert!(
            err.to_string().contains("op 0") && err.to_string().contains("titel"),
            "{err}"
        );
        let err = parse(&plan_text(json!([
            { "op": "remove", "id": uuid(1), "reason": "x", "extra": 1 }
        ])))
        .unwrap_err();
        assert!(
            err.to_string().contains("op 0") && err.to_string().contains("extra"),
            "{err}"
        );
        // An unknown kind and status name.
        let err = parse(&plan_text(json!([
            { "op": "create", "key": "a", "kind": "widget", "title": "T" }
        ])))
        .unwrap_err();
        assert!(
            err.to_string().contains("op 0") && err.to_string().contains("unknown kind"),
            "{err}"
        );
        let err = parse(&plan_text(json!([
            { "op": "create", "key": "a", "kind": "task", "title": "T", "status": "wibble" }
        ])))
        .unwrap_err();
        assert!(
            err.to_string().contains("op 0") && err.to_string().contains("unknown status"),
            "{err}"
        );
        // A new ref to a missing key, and to a later key.
        let err = parse(&plan_text(json!([
            { "op": "update", "id": uuid(1), "project": { "new": "nope" } }
        ])))
        .unwrap_err();
        assert!(
            err.to_string().contains("op 0") && err.to_string().contains("never defined"),
            "{err}"
        );
        let err = parse(&plan_text(json!([
            { "op": "update", "id": uuid(1), "project": { "new": "later" } },
            { "op": "create", "key": "later", "kind": "project", "title": "L" },
        ])))
        .unwrap_err();
        assert!(
            err.to_string().contains("op 0") && err.to_string().contains("never defined"),
            "{err}"
        );
        // A duplicate key, and a ref with both ids or none.
        let err = parse(&plan_text(json!([
            { "op": "create", "key": "a", "kind": "project", "title": "A" },
            { "op": "create", "key": "a", "kind": "project", "title": "B" },
        ])))
        .unwrap_err();
        assert!(
            err.to_string().contains("op 1") && err.to_string().contains("already defined"),
            "{err}"
        );
        let err = parse(&plan_text(json!([
            { "op": "create", "key": "a", "kind": "task", "title": "T", "project": { "id": uuid(1), "new": "a" } },
        ])))
        .unwrap_err();
        assert!(
            err.to_string().contains("op 0") && err.to_string().contains("exactly one"),
            "{err}"
        );
        let err = parse(&plan_text(json!([
            { "op": "create", "key": "a", "kind": "task", "title": "T", "project": {} },
        ])))
        .unwrap_err();
        assert!(
            err.to_string().contains("op 0") && err.to_string().contains("exactly one"),
            "{err}"
        );
        // An update that changes nothing (only a reason) is refused by the set's rules.
        let err = parse(&plan_text(json!([
            { "op": "update", "id": uuid(1), "reason": "nothing to do" }
        ])))
        .unwrap_err();
        assert!(err.to_string().contains("op 0"), "{err}");
    }

    /// The file's own shape: a broken JSON, an unknown top-level field, an op that is not
    /// an object, a missing id.
    #[test]
    fn a_broken_file_is_refused() {
        assert!(parse("{ not json").is_err());
        let err = parse(&serde_json::json!({ "reason": "x", "ops": [], "extra": 1 }).to_string())
            .unwrap_err();
        assert!(err.to_string().contains("extra"), "{err}");
        let err = parse(&plan_text(json!([42]))).unwrap_err();
        assert!(err.to_string().contains("op 0"), "{err}");
        let err = parse(&plan_text(json!([
            { "op": "update", "title": "x" }
        ])))
        .unwrap_err();
        assert!(err.to_string().contains("op 0"), "{err}");
    }

    fn plan_text(ops: serde_json::Value) -> String {
        serde_json::json!({ "reason": "the grand reorganisation", "ops": ops }).to_string()
    }

    /// A `link` op parses into a `ChangeOp::Link`: refs resolve like
    /// every other op's, and the reason falls back to the plan's.
    #[test]
    fn a_link_op_parses_into_a_link() {
        let text = serde_json::json!({
            "reason": "the grand reorganisation",
            "ops": [
                { "op": "create", "key": "hub", "kind": "project", "title": "Smart Home" },
                { "op": "link", "from": { "id": uuid(1) }, "to": { "new": "hub" }, "relation": "waits_for" },
            ],
        })
        .to_string();
        let set = parse(&text).expect("the plan is valid");
        match &set.ops[1] {
            ChangeOp::Link {
                from,
                to,
                relation,
                reason,
            } => {
                assert_eq!(*from, ItemRef::Existing(uuid(1)));
                assert_eq!(*to, ItemRef::New(0));
                assert_eq!(*relation, Relation::WaitsFor);
                assert_eq!(reason, "the grand reorganisation");
            }
            other => panic!("op 1 must be a link, got {other:?}"),
        }
        assert!(set.validate().is_ok());
    }

    /// The link rejections: a relation the format does not hold, a link
    /// from an item to itself — the same id or the same create — and an unknown field;
    /// each names the op's index.
    #[test]
    fn the_link_rejections_name_the_op_index() {
        let err = parse(&plan_text(json!([
            { "op": "link", "from": { "id": uuid(1) }, "to": { "id": uuid(2) }, "relation": "same_as" }
        ])))
        .unwrap_err();
        assert!(
            err.to_string().contains("op 0") && err.to_string().contains("unknown relation"),
            "{err}"
        );
        let err = parse(&plan_text(json!([
            { "op": "link", "from": { "id": uuid(1) }, "to": { "id": uuid(1) }, "relation": "waits_for" }
        ])))
        .unwrap_err();
        assert!(
            err.to_string().contains("op 0") && err.to_string().contains("itself"),
            "{err}"
        );
        let err = parse(&plan_text(json!([
            { "op": "create", "key": "a", "kind": "task", "title": "T" },
            { "op": "link", "from": { "new": "a" }, "to": { "new": "a" }, "relation": "about" }
        ])))
        .unwrap_err();
        assert!(
            err.to_string().contains("op 1") && err.to_string().contains("itself"),
            "{err}"
        );
        let err = parse(&plan_text(json!([
            { "op": "link", "from": { "id": uuid(1) }, "to": { "id": uuid(2) }, "relation": "about", "titel": "x" }
        ])))
        .unwrap_err();
        assert!(
            err.to_string().contains("op 0") && err.to_string().contains("titel"),
            "{err}"
        );
    }
}
