//! The change words: what a change row says — the op's short
//! word ([`change_op`]) the item page's history reads, the run page's sentence
//! ([`change_sentence`]) and field labels ([`PatchField`]), and the undo row's
//! own word ([`run_word`]). Split out of the labels file when it neared the
//! 500-line rule (names this move).

use letopis_core::change::{ChangeOp, ChangeRecord, ItemPatch, RunKind};
use serde_json::Value;

use super::{item_kind, item_status};

/// What an undo row says: the row stores the original
/// op — undoing a create reads "Created", undoing a removal "Removed" — so an
/// undo row says what it is instead: the fixed words, true for an undo and for
/// the undo of an undo, with no chain to follow.
#[must_use]
pub fn undid() -> &'static str {
    "Undid a change"
}

/// What a change row says it did: the op's word ([`change_op`]),
/// except an undo row — one that carries `undoes_change` or stands in an undo
/// run — says what it is, [`undid`]: the row stores the original op, so its
/// own word would say the opposite of what the undo did. Older
/// undo rows carry no `undoes_change`, so the run's kind reads them too.
#[must_use]
pub fn change_word(record: &ChangeRecord) -> &'static str {
    if record.undoes_change.is_some() || record.run_kind == RunKind::Undo {
        undid()
    } else {
        change_op(&record.op)
    }
}

/// What a change-log op did, in plain words: one per op,
/// true to what it does — the item page's history rows read this; the log
/// pages keep their own words.
#[must_use]
pub fn change_op(op: &ChangeOp) -> &'static str {
    match op {
        ChangeOp::Create { .. } => "Created",
        ChangeOp::Update { .. } => "Changed",
        ChangeOp::Remove { .. } => "Removed",
        ChangeOp::Link { .. } => "Linked",
        ChangeOp::MergeTopics { .. } => "Topics merged",
        ChangeOp::CreateCollection { .. } => "Collection created",
        ChangeOp::AddToCollection { .. } => "Added to a collection",
        ChangeOp::RemoveFromCollection { .. } => "Taken out of a collection",
        ChangeOp::CreatePage { .. } => "Page created",
        ChangeOp::UpdatePage { .. } => "Page changed",
        ChangeOp::SetOwner { .. } => "Owner marked",
        ChangeOp::DropEvidence { .. } => "Evidence detached",
    }
}

/// What one change reads as a sentence on the run page: the
/// longer wording beside [`change_op`]; the item page and the log list keep
/// the short words. An exhaustive match: a new op does not compile without one.
/// `kind` tells an owner's run ([`RunKind::User`]) from an engine's: only an
/// owner's level change reads "who may see it". `before` is the
/// row's image: with it, only the fields that really changed are named
/// (6).
#[must_use]
pub fn change_sentence(op: &ChangeOp, kind: RunKind, before: Option<&Value>) -> String {
    match op {
        ChangeOp::Create { draft, .. } => {
            format!("Created a {}", item_kind(draft.kind).to_ascii_lowercase())
        }
        ChangeOp::Update { patch, .. } => update_sentence(patch, kind == RunKind::User, before),
        ChangeOp::Remove { .. } => "Removed".into(),
        ChangeOp::Link { .. } => "Linked".into(),
        ChangeOp::MergeTopics { .. } => "Topics merged".into(),
        ChangeOp::CreateCollection { .. } => "Collection created".into(),
        ChangeOp::AddToCollection { .. } => "Added to a collection".into(),
        ChangeOp::RemoveFromCollection { .. } => "Taken out of a collection".into(),
        ChangeOp::CreatePage { .. } => "Page created".into(),
        ChangeOp::UpdatePage { .. } => "Page changed".into(),
        ChangeOp::SetOwner { .. } => "Owner marked".into(),
        ChangeOp::DropEvidence { .. } => "Evidence detached".into(),
    }
}

/// The sentence of one update (6): "Renamed" for a title that
/// really changed, "Marked done" for a status that did, "Changed the due date,
/// the topics and the price" for the rest — [`changed_fields`]'s one answer,
/// their own phrases, never values — joined "; " from the actions, and an
/// owner's level change reads "who may see it". An engine's marks (provenance,
/// dormant, sensitivity) stand in no sentence: they live in the raw details.
fn update_sentence(patch: &ItemPatch, owner: bool, before: Option<&Value>) -> String {
    let changed = changed_fields(patch, before);
    let mut actions: Vec<String> = Vec::new();
    if changed.contains(&PatchField::Title) {
        actions.push("renamed".to_string());
    }
    if changed.contains(&PatchField::Status) {
        actions.extend(
            patch
                .status
                .map(|status| format!("marked {}", item_status(status).to_ascii_lowercase())),
        );
    }
    let fields: Vec<String> = changed
        .iter()
        .filter(|field| !matches!(field, PatchField::Title | PatchField::Status))
        .filter(|field| owner || !matches!(field, PatchField::WhoMaySeeIt))
        .map(|field| field.phrase().to_string())
        .collect();
    let sentence = if actions.is_empty() {
        if fields.is_empty() {
            "changed".to_string()
        } else {
            format!("changed {}", joined(&fields))
        }
    } else {
        let mut actions = actions.join("; ");
        if !fields.is_empty() {
            actions.push_str("; ");
            actions.push_str(&format!("changed {}", joined(&fields)));
        }
        actions
    };
    let mut chars = sentence.chars();
    match chars.next() {
        Some(first) => first.to_ascii_uppercase().to_string() + chars.as_str(),
        None => String::new(),
    }
}

/// The fields' list: one alone, two joined "and", three and
/// more with commas and "and" last — "the due date, the topics and the price".
fn joined(items: &[String]) -> String {
    match items.len() {
        0 => String::new(),
        1 => items[0].clone(),
        len => format!("{} and {}", items[..len - 1].join(", "), items[len - 1]),
    }
}

/// What one row of the run page says: the sentence
/// [`change_sentence`], or [`undid`] for a row that undid something — it
/// stores the original op, whose sentence would say the opposite.
#[must_use]
pub fn run_word(record: &ChangeRecord) -> String {
    if record.undoes_change.is_some() || record.run_kind == RunKind::Undo {
        undid().to_string()
    } else {
        change_sentence(&record.op, record.run_kind, record.before.as_ref())
    }
}

/// One field of [`ItemPatch`] the user knows: the exhaustive
/// enumeration the line labels, the sentence phrases and the actions all
/// choose on — never a label compared as text. A new patch field does not
/// compile until [`patch_fields`] places it.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum PatchField {
    /// The item's kind.
    Kind,
    /// The item's title.
    Title,
    /// The item's details.
    Details,
    /// The item's link.
    Link,
    /// The item's price.
    Price,
    /// The item's status.
    Status,
    /// The item's strength.
    Strength,
    /// The item's due date and its time of day.
    Due,
    /// The item's acquisition date.
    Acquired,
    /// The item's warranty end.
    WarrantyEnd,
    /// The item's recurrence.
    Recurrence,
    /// What the item waits on.
    WaitingOn,
    /// The item's aliases.
    Aliases,
    /// The item's project.
    Project,
    /// The item's person.
    Person,
    /// The item's topics.
    Topics,
    /// Who may see the item — an owner's level change, never an engine's mark.
    WhoMaySeeIt,
}

impl PatchField {
    /// Every field, in the patch's own order: the words test reads them whole.
    pub const ALL: [PatchField; 17] = [
        PatchField::Kind,
        PatchField::Title,
        PatchField::Details,
        PatchField::Link,
        PatchField::Price,
        PatchField::Status,
        PatchField::Strength,
        PatchField::Due,
        PatchField::Acquired,
        PatchField::WarrantyEnd,
        PatchField::Recurrence,
        PatchField::WaitingOn,
        PatchField::Aliases,
        PatchField::Project,
        PatchField::Person,
        PatchField::Topics,
        PatchField::WhoMaySeeIt,
    ];

    /// The label the run page's field line reads ("Due", "Warranty end").
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::Kind => "Kind",
            Self::Title => "Title",
            Self::Details => "Details",
            Self::Link => "Link",
            Self::Price => "Price",
            Self::Status => "Status",
            Self::Strength => "Strength",
            Self::Due => "Due",
            Self::Acquired => "Acquired",
            Self::WarrantyEnd => "Warranty end",
            Self::Recurrence => "Recurrence",
            Self::WaitingOn => "Waiting on",
            Self::Aliases => "Aliases",
            Self::Project => "Project",
            Self::Person => "Person",
            Self::Topics => "Topics",
            Self::WhoMaySeeIt => "Who may see it",
        }
    }

    /// The phrase the sentence reads ("the due date", "who may see it").
    #[must_use]
    pub fn phrase(self) -> &'static str {
        match self {
            Self::Kind => "the kind",
            Self::Title => "the title",
            Self::Details => "the details",
            Self::Link => "the link",
            Self::Price => "the price",
            Self::Status => "the status",
            Self::Strength => "the strength",
            Self::Due => "the due date",
            Self::Acquired => "the purchase date",
            Self::WarrantyEnd => "the warranty end",
            Self::Recurrence => "the recurrence",
            Self::WaitingOn => "what it waits on",
            Self::Aliases => "the aliases",
            Self::Project => "the project",
            Self::Person => "the person",
            Self::Topics => "the topics",
            Self::WhoMaySeeIt => "who may see it",
        }
    }

    /// The patch's JSON key (6): the key [`changed_fields`]
    /// reads the patch's value at, against the before image's.
    fn key(self) -> &'static str {
        match self {
            Self::Kind => "kind",
            Self::Title => "title",
            Self::Details => "body",
            Self::Link => "url",
            Self::Price => "price",
            Self::Status => "status",
            Self::Strength => "strength",
            Self::Due => "due",
            Self::Acquired => "acquired",
            Self::WarrantyEnd => "warranty_until",
            Self::Recurrence => "repeat",
            Self::WaitingOn => "waiting_on",
            Self::Aliases => "aliases",
            Self::Project => "project",
            Self::Person => "person",
            Self::Topics => "topics",
            Self::WhoMaySeeIt => "sensitivity",
        }
    }
}

/// The fields that really changed (6): the UNCUT new value
/// against the before image, per [`PatchField`] — the one answer the sentence
/// and the lines both read. Without a before image every field in the patch
/// counts as changed.
#[must_use]
pub fn changed_fields(patch: &ItemPatch, before: Option<&Value>) -> Vec<PatchField> {
    let patch_json = serde_json::to_value(patch).unwrap_or_default();
    PatchField::ALL
        .into_iter()
        .filter(|field| match before {
            None => set(*field, &patch_json),
            Some(before) => set(*field, &patch_json) && really_changed(*field, &patch_json, before),
        })
        .collect()
}

/// Whether the patch holds the field at all (6): the
/// double-option fields write their key when set — null and a value alike
/// (null clears) — every other field writes `null` for unchanged, so only a
/// value reads as set. Due reads two keys: the date and its time of day.
fn set(field: PatchField, patch: &Value) -> bool {
    match field {
        PatchField::Due => patch.get("due").is_some() || patch.get("due_time").is_some(),
        PatchField::Link
        | PatchField::Price
        | PatchField::Strength
        | PatchField::Acquired
        | PatchField::WarrantyEnd
        | PatchField::Recurrence
        | PatchField::WaitingOn
        | PatchField::Project
        | PatchField::Person => patch.get(field.key()).is_some(),
        other => patch.get(other.key()).is_some_and(|value| !value.is_null()),
    }
}

/// Whether the patch really changed the field against the image: the UNCUT
/// values at the field's keys differ — Due reads its date and its time, a
/// change of either is the field's change; project and person read their ids;
/// every other field compares its JSON structurally (6).
fn really_changed(field: PatchField, patch: &Value, before: &Value) -> bool {
    match field {
        PatchField::Due => {
            changed_key("due", patch, before) || changed_key("due_time", patch, before)
        }
        PatchField::Project | PatchField::Person => {
            let key = field.key();
            let new = patch.get(key).filter(|value| !value.is_null());
            let old = before.get(key).filter(|value| !value.is_null());
            match (new, old) {
                (None, None) => false,
                (Some(new), Some(old)) => {
                    new.get("existing").and_then(Value::as_str) != old.as_str()
                }
                _ => true,
            }
        }
        other => changed_key(other.key(), patch, before),
    }
}

/// Whether one key changed (2): a key ABSENT from the patch is
/// not a change — only an explicit `null` clears, and clearing changes
/// something only when something stood.
fn changed_key(key: &str, patch: &Value, before: &Value) -> bool {
    let Some(new) = patch.get(key) else {
        return false;
    };
    let old = before.get(key).filter(|value| !value.is_null());
    match new.is_null() {
        true => old.is_some(),
        false => Some(new) != old,
    }
}

/// The user-visible fields of [`ItemPatch`], in the patch's own order, as
/// `(field, set)`: one exhaustive destructuring names every field — a new
/// field does not compile until it is placed. The engine's own fields
/// (provenance, dormant) are named and stand in no variant: they live in the
/// raw details; sensitivity reads only in an owner's run.
#[must_use]
pub fn patch_fields(patch: &ItemPatch, owner: bool) -> Vec<(PatchField, bool)> {
    let ItemPatch {
        kind,
        title,
        body,
        url,
        price,
        status,
        strength,
        due,
        due_time,
        acquired,
        warranty_until,
        repeat,
        waiting_on,
        aliases,
        project,
        person,
        topics,
        provenance,
        dormant,
        sensitivity,
    } = patch;
    let _ = (provenance, dormant);
    vec![
        (PatchField::Kind, kind.is_some()),
        (PatchField::Title, title.is_some()),
        (PatchField::Details, body.is_some()),
        (PatchField::Link, url.is_some()),
        (PatchField::Price, price.is_some()),
        (PatchField::Status, status.is_some()),
        (PatchField::Strength, strength.is_some()),
        (PatchField::Due, due.is_some() || due_time.is_some()),
        (PatchField::Acquired, acquired.is_some()),
        (PatchField::WarrantyEnd, warranty_until.is_some()),
        (PatchField::Recurrence, repeat.is_some()),
        (PatchField::WaitingOn, waiting_on.is_some()),
        (PatchField::Aliases, aliases.is_some()),
        (PatchField::Project, project.is_some()),
        (PatchField::Person, person.is_some()),
        (PatchField::Topics, topics.is_some()),
        (PatchField::WhoMaySeeIt, owner && sensitivity.is_some()),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use letopis_core::item::{ItemKind, ItemStatus};

    /// Every [`ChangeOp`] variant, one of each: the label and
    /// the sentence tests both read this, so a new variant reaches both.
    fn all_change_ops() -> Vec<ChangeOp> {
        use letopis_core::change::{CollectionRef, ItemDraft, ItemPatch, ItemRef, Relation};
        use letopis_core::ids::{CaptureId, CollectionId, ItemId, PageId};
        use letopis_core::item::{Sensitivity, Topic};
        use letopis_core::pages::PageScope;
        vec![
            ChangeOp::Create {
                draft: ItemDraft::new(ItemKind::Note, "x"),
                reason: "r".into(),
            },
            ChangeOp::Update {
                id: ItemId::new(),
                patch: ItemPatch::default(),
                reason: "r".into(),
            },
            ChangeOp::Remove {
                id: ItemId::new(),
                reason: "r".into(),
            },
            ChangeOp::Link {
                from: ItemRef::Existing(ItemId::new()),
                to: ItemRef::Existing(ItemId::new()),
                relation: Relation::About,
                reason: "r".into(),
            },
            ChangeOp::MergeTopics {
                from: vec![Topic::parse("old").expect("a topic")],
                into: Topic::parse("new").expect("a topic"),
                reason: "r".into(),
            },
            ChangeOp::CreateCollection {
                name: "c".into(),
                sensitivity: Sensitivity::Normal,
                reason: "r".into(),
            },
            ChangeOp::AddToCollection {
                collection: CollectionRef::Existing(CollectionId::new()),
                item: ItemRef::Existing(ItemId::new()),
                sensitivity: Sensitivity::Normal,
                reason: "r".into(),
            },
            ChangeOp::RemoveFromCollection {
                collection: CollectionId::new(),
                item: ItemId::new(),
                reason: "r".into(),
            },
            ChangeOp::CreatePage {
                question: "q".into(),
                scope: PageScope::Topic {
                    topic: Topic::parse("t").expect("a topic"),
                },
                built_in: None,
                sensitivity: Sensitivity::Normal,
                reason: "r".into(),
            },
            ChangeOp::UpdatePage {
                id: PageId::new(),
                question: None,
                sections: vec![],
                sensitivity: Sensitivity::Normal,
                archived: false,
                refreshed_at: None,
                reason: "r".into(),
            },
            ChangeOp::SetOwner {
                owner: ItemRef::Existing(ItemId::new()),
                reason: "r".into(),
            },
            ChangeOp::DropEvidence {
                item: ItemId::new(),
                capture: CaptureId::new(),
                reason: "r".into(),
            },
        ]
    }

    /// Every change op with its exact label: one per op,
    /// true to what it does. The table builds every variant, so a new op
    /// without a row fails the count.
    #[test]
    fn every_change_op_has_a_label() {
        let ops = all_change_ops();
        let pairs: Vec<(&ChangeOp, &'static str)> = vec![
            (&ops[0], "Created"),
            (&ops[1], "Changed"),
            (&ops[2], "Removed"),
            (&ops[3], "Linked"),
            (&ops[4], "Topics merged"),
            (&ops[5], "Collection created"),
            (&ops[6], "Added to a collection"),
            (&ops[7], "Taken out of a collection"),
            (&ops[8], "Page created"),
            (&ops[9], "Page changed"),
            (&ops[10], "Owner marked"),
            (&ops[11], "Evidence detached"),
        ];
        // The rules across the table: every label exact, none holds `_`, none
        // repeats. A new op without a label fails to compile — the match in
        // [`change_op`] is exhaustive, so the table needs no count of its own.
        let mut seen: Vec<&str> = Vec::new();
        for (op, expected) in &pairs {
            assert_eq!(change_op(op), *expected, "{expected}");
            assert!(!expected.contains('_'), "{expected}");
            assert!(!seen.contains(expected), "repeated: {expected}");
            seen.push(expected);
        }
    }

    /// Every change kind with its sentence: all variants —
    /// `SetOwner` and `DropEvidence` too — none empty, none holds `_`.
    #[test]
    fn every_change_kind_reads_as_a_sentence() {
        for op in all_change_ops() {
            let sentence = change_sentence(&op, RunKind::User, None);
            assert!(!sentence.is_empty(), "{op:?}");
            assert!(!sentence.contains('_'), "{sentence}");
        }
    }

    /// The update sentence names its changed fields: due and
    /// topics read "Changed the due date and the topics", three read "Changed
    /// the due date, the topics and the price", a title with a field reads
    /// "Renamed; changed the due date", a title alone "Renamed", a status
    /// "Marked done", an owner's level change "Changed who may see it" — and
    /// an engine's marks (sensitivity raised by a filing, dormant) read
    /// "Changed": no line and no word for them.
    #[test]
    fn an_update_sentence_names_its_changed_fields() {
        use letopis_core::ids::ItemId;
        use letopis_core::item::{Sensitivity, Topic};
        let due = "2026-12-11".parse().expect("a date");
        let update = |patch: ItemPatch| ChangeOp::Update {
            id: ItemId::new(),
            patch,
            reason: "r".into(),
        };
        assert_eq!(
            change_sentence(
                &update(ItemPatch {
                    due: Some(Some(due)),
                    topics: Some(vec![Topic::parse("home-lab").expect("a topic")]),
                    ..Default::default()
                }),
                RunKind::User,
                None
            ),
            "Changed the due date and the topics"
        );
        assert_eq!(
            change_sentence(
                &update(ItemPatch {
                    due: Some(Some(due)),
                    topics: Some(vec![Topic::parse("home-lab").expect("a topic")]),
                    price: Some(Some("10".into())),
                    ..Default::default()
                }),
                RunKind::User,
                None
            ),
            "Changed the price, the due date and the topics"
        );
        assert_eq!(
            change_sentence(
                &update(ItemPatch {
                    title: Some("New name".into()),
                    due: Some(Some(due)),
                    ..Default::default()
                }),
                RunKind::User,
                None
            ),
            "Renamed; changed the due date"
        );
        assert_eq!(
            change_sentence(
                &update(ItemPatch {
                    title: Some("New name".into()),
                    ..Default::default()
                }),
                RunKind::User,
                None
            ),
            "Renamed"
        );
        assert_eq!(
            change_sentence(
                &update(ItemPatch {
                    status: Some(ItemStatus::Done),
                    ..Default::default()
                }),
                RunKind::User,
                None
            ),
            "Marked done"
        );
        assert_eq!(
            change_sentence(
                &update(ItemPatch {
                    sensitivity: Some(Sensitivity::Sensitive),
                    ..Default::default()
                }),
                RunKind::User,
                None
            ),
            "Changed who may see it"
        );
        assert_eq!(
            change_sentence(
                &update(ItemPatch {
                    sensitivity: Some(Sensitivity::Sensitive),
                    ..Default::default()
                }),
                RunKind::Filing,
                None
            ),
            "Changed"
        );
        assert_eq!(
            change_sentence(
                &update(ItemPatch {
                    dormant: Some(true),
                    ..Default::default()
                }),
                RunKind::User,
                None
            ),
            "Changed"
        );
        // With a before image, a title set to what it was reads no "Renamed"
        // (6): the one answer says the field did not change.
        let before = serde_json::json!({"title": "Old name"});
        assert_eq!(
            change_sentence(
                &update(ItemPatch {
                    title: Some("Old name".into()),
                    ..Default::default()
                }),
                RunKind::User,
                Some(&before)
            ),
            "Changed"
        );
    }

    /// Every field with its words: the label and the phrase read
    /// — none empty, none holds `_`, and [`PatchField::ALL`] keeps them whole:
    /// a variant without words fails the loop.
    #[test]
    fn every_patch_field_has_words() {
        for field in PatchField::ALL {
            assert!(!field.label().is_empty(), "{field:?}");
            assert!(!field.label().contains('_'), "{field:?}: {}", field.label());
            assert!(!field.phrase().is_empty(), "{field:?}");
            assert!(
                !field.phrase().contains('_'),
                "{field:?}: {}",
                field.phrase()
            );
        }
        assert_eq!(PatchField::Due.label(), "Due");
        assert_eq!(PatchField::Due.phrase(), "the due date");
        assert_eq!(PatchField::WhoMaySeeIt.phrase(), "who may see it");
    }

    /// A change row's word: one record of each sort — a row that
    /// carries `undoes_change` and an older one that stands in an undo run
    /// read "Undid a change", never the op's word; an ordinary row keeps it.
    #[test]
    fn an_undo_row_says_what_it_is() {
        use jiff::Timestamp;
        use letopis_core::change::{ItemDraft, ItemPatch};
        use letopis_core::ids::{ChangeId, ItemId, RunId};
        let create = ChangeOp::Create {
            draft: ItemDraft::new(ItemKind::Note, "x"),
            reason: "r".into(),
        };
        let update = ChangeOp::Update {
            id: ItemId::new(),
            patch: ItemPatch::default(),
            reason: "r".into(),
        };
        let record = |run_kind: RunKind, undoes: Option<ChangeId>, op: ChangeOp| ChangeRecord {
            id: ChangeId::new(),
            run: RunId::new(),
            run_kind,
            capture: None,
            item: None,
            collection: None,
            page: None,
            op,
            before: None,
            at: Timestamp::UNIX_EPOCH,
            undone_at: None,
            undoes_change: undoes,
        };
        // An undone create: the op's word would say "Created" — the row says
        // what it is instead.
        assert_eq!(
            change_word(&record(
                RunKind::Filing,
                Some(ChangeId::new()),
                create.clone()
            )),
            "Undid a change"
        );
        // An older undo row, no `undoes_change`: the run's kind reads it.
        assert_eq!(
            change_word(&record(RunKind::Undo, None, create.clone())),
            "Undid a change"
        );
        // An ordinary row keeps its op's word.
        assert_eq!(
            change_word(&record(RunKind::Filing, None, create)),
            "Created"
        );
        assert_eq!(change_word(&record(RunKind::User, None, update)), "Changed");
    }
}
