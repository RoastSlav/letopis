//! The hidden-value tests, split out of `tests.rs` so
//! every file of the module stays under the line rule.

use std::sync::Arc;

use super::*;
use letopis_core::admin::{
    AdminReply, BootstrapKind, DiffLine, KeyLayer, KeyView, SectionSource, ValueKind, ValueType,
};
use letopis_testkit::FakeClock;

/// One hidden key's line texts: every value a line could hold.
fn line_texts(line: &DiffLine) -> Vec<String> {
    match line {
        DiffLine::Added { value, .. } | DiffLine::Removed { value, .. } => vec![value.clone()],
        DiffLine::Changed { from, to, .. } => vec![from.clone(), to.clone()],
    }
}

/// Hidden values never reach a page: set, remove and undo the
/// seeded hidden key — no diff line holds the literal or its items, the way the
/// real diff masks secret fields on both sides, and the restored key keeps its
/// hidden kind so the section page masks it too.
#[tokio::test]
async fn hidden_values_never_reach_a_line() {
    let admin = Arc::new(FakeAdmin::default());
    let clock = Arc::new(FakeClock::new());
    admin.set_sections(Ok(vec![SectionView {
        name: "tokens".into(),
        source: SectionSource::File,
        bootstrap: BootstrapKind::No,
        keys: vec![KeyView {
            path: "tokens.backup".into(),
            value: "LEAKY-SECRET-VALUE".into(),
            kind: ValueKind::Hidden,
            layer: KeyLayer::File,
            ty: ValueType::List,
            items: vec!["LEAKY-ITEM".into()],
        }],
    }]));
    let state = Stateful::new(admin, clock).await;
    let set = state
        .set_setting("tokens.backup", "NEW-SECRET-VALUE")
        .await
        .unwrap();
    assert!(
        matches!(set, AdminReply::Done(_)),
        "the write went through: {set:?}"
    );
    let undone = state.unset_setting("tokens.backup").await.unwrap();
    let AdminReply::Done(undone) = undone else {
        panic!("the removal went through");
    };
    let change = undone.change.expect("the change row").to_string();
    let undo = state.undo_setting(&change).await.unwrap();
    assert!(
        matches!(undo, AdminReply::Done(_)),
        "the undo went through: {undo:?}"
    );
    for diff in state.settings_diffs(u32::MAX).await.unwrap() {
        for line in diff.lines {
            for text in line_texts(&line) {
                assert!(
                    !text.contains("LEAKY") && !text.contains("NEW-SECRET"),
                    "a line holds a hidden literal: {text}"
                );
            }
        }
    }
    let sections = state.sections().await.unwrap();
    let tokens = sections
        .iter()
        .find(|entry| entry.name == "tokens")
        .unwrap();
    let key = tokens
        .keys
        .iter()
        .find(|key| key.path == "tokens.backup")
        .unwrap();
    assert_eq!(
        key.kind,
        ValueKind::Hidden,
        "the restored key keeps its hidden kind, so the page masks it"
    );
}
