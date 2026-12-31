//! Rename collision tests.

use super::tests::{capture, ctx, reply, stored};
use super::{Known, to_change_set_with};
use crate::context::NumberedItem;
use letopis_core::change::ChangeOp;
use letopis_core::item::ItemKind;
use serde_json::json;
use std::collections::BTreeMap;

/// A person rename onto another live person's name is refused with a warning.
#[test]
fn renaming_a_person_onto_another_live_person_is_refused() {
    let ivan = stored(ItemKind::Person, "Ivan", "");
    let brother = stored(ItemKind::Person, "my brother", "");
    let known = Known::new(vec![ivan.clone(), brother.clone()]);
    let context = ctx(vec![NumberedItem {
        id: brother.id,
        kind: ItemKind::Person,
        title: brother.title.clone(),
        line: "[1] person \"my brother\"".into(),
    }]);
    let json = reply(json!({
        "intent": "capture", "question": null,
        "items": [], "people": [], "projects": [],
        "self": { "name": null, "facts": [] },
        "updates": [{"item": 1, "title": "Ivan"}],
        "verdicts": [], "met": [],
        "preferences": [], "word_fixes": []
    }));
    let (set, summary) = to_change_set_with(
        &json,
        &context,
        &capture("my brother is actually Ivan"),
        &known,
        None,
        &[ivan.clone(), brother.clone()],
        &BTreeMap::new(),
        &jiff::tz::TimeZone::UTC,
    )
    .unwrap();
    assert!(
        set.ops.is_empty(),
        "the rename was refused, no ops: {:?}",
        set.ops
    );
    assert!(
        summary
            .warnings
            .iter()
            .any(|w| w.contains("is already another person's") && w.contains("Ivan")),
        "warning says the name belongs to another person: {:?}",
        summary.warnings
    );
}

/// Renaming to the same person's alias makes that name the title and drops the
/// duplicate alias while keeping the old title as alias.
#[test]
fn renaming_to_same_persons_alias_drops_duplicate_alias() {
    let mut brother = stored(ItemKind::Person, "my brother", "");
    brother.aliases = vec!["Ivan".to_string()];
    let known = Known::new(vec![brother.clone()]);
    let context = ctx(vec![NumberedItem {
        id: brother.id,
        kind: ItemKind::Person,
        title: brother.title.clone(),
        line: "[1] person \"my brother\"".into(),
    }]);
    let json = reply(json!({
        "intent": "capture", "question": null,
        "items": [], "people": [], "projects": [],
        "self": { "name": null, "facts": [] },
        "updates": [{"item": 1, "title": "Ivan"}],
        "verdicts": [], "met": [],
        "preferences": [], "word_fixes": []
    }));
    let (set, summary) = to_change_set_with(
        &json,
        &context,
        &capture("call him Ivan"),
        &known,
        None,
        std::slice::from_ref(&brother),
        &BTreeMap::new(),
        &jiff::tz::TimeZone::UTC,
    )
    .unwrap();
    assert!(
        summary.warnings.is_empty(),
        "no conflict warning: {:?}",
        summary.warnings
    );
    assert_eq!(set.ops.len(), 1, "one update: {:?}", set.ops);
    match &set.ops[0] {
        ChangeOp::Update { id, patch, .. } => {
            assert_eq!(*id, brother.id);
            assert_eq!(patch.title.as_deref(), Some("Ivan"));
            let aliases = patch.aliases.clone().unwrap_or_default();
            assert!(
                !aliases.iter().any(|a| a == "Ivan"),
                "Ivan must not be duplicated as alias: {aliases:?}"
            );
            assert!(
                aliases.iter().any(|a| a == "my brother"),
                "old title kept as alias: {aliases:?}"
            );
        }
        other => panic!("expected an update, got {other:?}"),
    }
}
