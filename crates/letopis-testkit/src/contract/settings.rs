//! Contract: settings sections and their change history.

use super::FullStore;
use crate::fixtures::ts;
use letopis_core::error::StoreError;
use serde_json::{Value, json};
use uuid::Uuid;

const BY: &str = "owner";

fn at(minute: u32) -> jiff::Timestamp {
    ts(&format!("2026-12-19T10:{minute:02}:00Z"))
}

/// A set section is read back and logged with `before: None`.
pub async fn set_section_logs_the_change(s: &impl FullStore) {
    let value = json!({"model": "a"});
    let change = s
        .set_section("llm", Some(value.clone()), BY, at(0))
        .await
        .unwrap();
    assert_eq!(change.before, None);
    assert_eq!(change.after, Some(value.clone()));
    assert_eq!((change.at, change.by.as_str()), (at(0), BY));
    assert_eq!(change.undoes, None);
    assert_eq!(
        s.settings_all().await.unwrap(),
        [("llm".to_string(), value)]
    );
    assert_eq!(s.settings_history(10).await.unwrap(), vec![change.clone()]);
    assert_eq!(s.settings_change(change.id).await.unwrap(), Some(change));
}

/// Setting again logs a second change whose `before` is the first value, even for equal values.
pub async fn setting_again_links_before(s: &impl FullStore) {
    s.set_section("llm", Some(json!({"v": 1})), BY, at(0))
        .await
        .unwrap();
    let second = s
        .set_section("llm", Some(json!({"v": 2})), BY, at(1))
        .await
        .unwrap();
    assert_eq!(second.before, Some(json!({"v": 1})));
    let third = s
        .set_section("llm", Some(json!({"v": 2})), BY, at(2))
        .await
        .unwrap();
    assert_eq!(third.before, Some(json!({"v": 2})));
    assert_eq!(s.settings_history(10).await.unwrap().len(), 3);
    s.set_section("a", Some(json!({})), BY, at(3))
        .await
        .unwrap();
    let names: Vec<String> = s
        .settings_all()
        .await
        .unwrap()
        .into_iter()
        .map(|r| r.0)
        .collect();
    assert_eq!(names, ["a", "llm"]);
}

/// `None` removes the section and logs `after: None`.
pub async fn removing_a_section(s: &impl FullStore) {
    s.set_section("llm", Some(json!({"v": 1})), BY, at(0))
        .await
        .unwrap();
    let change = s.set_section("llm", None, BY, at(1)).await.unwrap();
    assert_eq!(change.before, Some(json!({"v": 1})));
    assert_eq!(change.after, None);
    assert!(s.settings_all().await.unwrap().is_empty());
}

/// A value that is not a JSON object is refused and nothing is written.
pub async fn a_non_object_value_is_refused(s: &impl FullStore) {
    for bad in [json!(3), json!("x"), json!([1]), Value::Null] {
        let err = s.set_section("llm", Some(bad), BY, at(0)).await;
        assert!(matches!(err, Err(StoreError::Invalid(_))), "{err:?}");
    }
    assert!(s.settings_all().await.unwrap().is_empty());
    assert!(s.settings_history(10).await.unwrap().is_empty());
}

/// Undoing the latest change restores the previous value and logs `undoes`.
pub async fn undo_restores_the_previous_value(s: &impl FullStore) {
    s.set_section("llm", Some(json!({"v": 1})), BY, at(0))
        .await
        .unwrap();
    let second = s
        .set_section("llm", Some(json!({"v": 2})), BY, at(1))
        .await
        .unwrap();
    let undo = s.undo_setting(second.id, "hermes", at(2)).await.unwrap();
    assert_eq!(undo.undoes, Some(second.id));
    assert_eq!(undo.before, Some(json!({"v": 2})));
    assert_eq!(undo.after, Some(json!({"v": 1})));
    assert_eq!(undo.by, "hermes");
    assert_eq!(s.settings_all().await.unwrap()[0].1, json!({"v": 1}));
    // The section holds the first change's `after` again, so undoing it removes the section.
    let first = s.settings_history(10).await.unwrap().pop().unwrap();
    assert_eq!(first.before, None);
    s.undo_setting(first.id, BY, at(3)).await.unwrap();
    assert!(s.settings_all().await.unwrap().is_empty());
}

/// Undoing an older change after a newer one is a conflict and writes nothing.
pub async fn undo_after_a_newer_change_conflicts(s: &impl FullStore) {
    let first = s
        .set_section("llm", Some(json!({"v": 1})), BY, at(0))
        .await
        .unwrap();
    s.set_section("llm", Some(json!({"v": 2})), BY, at(1))
        .await
        .unwrap();
    let err = s.undo_setting(first.id, BY, at(2)).await;
    assert!(matches!(err, Err(StoreError::Conflict(_))), "{err:?}");
    assert_eq!(s.settings_all().await.unwrap()[0].1, json!({"v": 2}));
    assert_eq!(s.settings_history(10).await.unwrap().len(), 2);
}

/// Undoing the same change twice conflicts; undoing the undo (a redo) works.
pub async fn undo_twice_conflicts_and_redo_works(s: &impl FullStore) {
    s.set_section("llm", Some(json!({"v": 1})), BY, at(0))
        .await
        .unwrap();
    let second = s
        .set_section("llm", Some(json!({"v": 2})), BY, at(1))
        .await
        .unwrap();
    let undo = s.undo_setting(second.id, BY, at(2)).await.unwrap();
    let again = s.undo_setting(second.id, BY, at(3)).await;
    assert!(matches!(again, Err(StoreError::Conflict(_))), "{again:?}");
    let redo = s.undo_setting(undo.id, BY, at(4)).await.unwrap();
    assert_eq!(redo.after, Some(json!({"v": 2})));
    assert_eq!(redo.undoes, Some(undo.id));
    assert_eq!(s.settings_all().await.unwrap()[0].1, json!({"v": 2}));
}

/// An unknown change id is not found.
pub async fn undo_of_an_unknown_id_is_not_found(s: &impl FullStore) {
    let err = s.undo_setting(Uuid::now_v7(), BY, at(0)).await;
    assert!(matches!(err, Err(StoreError::NotFound(_))), "{err:?}");
}

/// History comes back newest first and honours the limit.
pub async fn history_is_newest_first_with_a_limit(s: &impl FullStore) {
    let a = s
        .set_section("a", Some(json!({"v": 1})), BY, at(0))
        .await
        .unwrap();
    let b = s
        .set_section("b", Some(json!({"v": 1})), BY, at(1))
        .await
        .unwrap();
    let c = s
        .set_section("a", Some(json!({"v": 2})), BY, at(2))
        .await
        .unwrap();
    assert_eq!(
        s.settings_history(10).await.unwrap(),
        vec![c.clone(), b.clone(), a]
    );
    assert_eq!(s.settings_history(2).await.unwrap(), vec![c, b]);
}
