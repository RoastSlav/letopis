//! Contract: review state.

use super::{FullStore, T0, T1, create_one};
use crate::fixtures::ts;
use letopis_core::error::StoreError;
use letopis_core::ids::ItemId;
use letopis_core::item::ItemKind;

/// One item through a change set: the review rows reference items (Postgres: foreign key).
async fn one(s: &impl FullStore) -> ItemId {
    create_one(s, ItemKind::Task, "Call the dentist", T0).await
}

/// Items no review touched come back with the default state, in the order asked.
pub async fn unknown_items_are_default(s: &impl FullStore) {
    let a = ItemId::new();
    let b = ItemId::new();
    let states = s.review_states(&[a, b]).await.unwrap();
    assert_eq!(states.len(), 2);
    for (id, st) in [(a, states[0]), (b, states[1])] {
        assert_eq!(st.item, id);
        assert_eq!(st.shown, 0);
        assert_eq!(st.skips, 0);
        assert_eq!(st.last_shown, None);
        assert_eq!(st.snoozed_until, None);
        assert!(!st.background, "a fresh item is not in the background");
    }
}

/// `mark_shown` counts up and stamps `last_shown` with the latest time.
pub async fn mark_shown_counts(s: &impl FullStore) {
    let id = one(s).await;
    s.mark_shown(&[id], ts(T0)).await.unwrap();
    s.mark_shown(&[id], ts(T1)).await.unwrap();
    let st = s.review_states(&[id]).await.unwrap().remove(0);
    assert_eq!(st.shown, 2);
    assert_eq!(st.last_shown, Some(ts(T1)));
}

/// `mark_skipped` counts up and returns the count; `reset_skips` forgets it.
pub async fn skips_count_and_reset(s: &impl FullStore) {
    let id = one(s).await;
    assert_eq!(s.mark_skipped(id, ts(T0)).await.unwrap(), 1);
    assert_eq!(s.mark_skipped(id, ts(T0)).await.unwrap(), 2);
    assert_eq!(s.review_states(&[id]).await.unwrap()[0].skips, 2);
    s.reset_skips(id, ts(T1)).await.unwrap();
    let st = s.review_states(&[id]).await.unwrap().remove(0);
    assert_eq!(st.skips, 0);
    assert_eq!(st.shown, 0, "resetting the skips leaves the showings alone");
}

/// `mark_nudged` stamps the item: the default is "never nudged", after the call the
/// state carries the write's time, and a second stamp replaces it.
pub async fn mark_nudged_round_trip(s: &impl FullStore) {
    let id = one(s).await;
    let states = s.review_states(&[id]).await.unwrap();
    assert_eq!(states[0].nudged_at, None, "a fresh item was never nudged");
    s.mark_nudged(id, ts(T0)).await.unwrap();
    let st = s.review_states(&[id]).await.unwrap().remove(0);
    assert_eq!(st.nudged_at, Some(ts(T0)));
    s.mark_nudged(id, ts(T1)).await.unwrap();
    let st = s.review_states(&[id]).await.unwrap().remove(0);
    assert_eq!(st.nudged_at, Some(ts(T1)), "the latest stamp wins");
    assert_eq!(st.shown, 0, "nudging leaves the review counts alone");
    // An unknown item is `NotFound`, not a foreign-key error: both stores
    // agree on the port's contract.
    let err = s.mark_nudged(ItemId::new(), ts(T0)).await.unwrap_err();
    assert!(
        matches!(err, StoreError::NotFound(_)),
        "unknown item is NotFound, not a backend error: {err:?}"
    );
}

/// `snooze` and `set_background` round-trip. The snooze's own write time is `at`, not the
/// future `until`; the memory store keeps no `updated_at`, so the timestamp itself
/// is only observable in the Postgres store's own test.
pub async fn snooze_and_background_round_trip(s: &impl FullStore) {
    let id = one(s).await;
    let until = ts("2026-12-09T09:00:00Z");
    s.snooze(id, until, ts(T0)).await.unwrap();
    s.set_background(id, true, ts(T0)).await.unwrap();
    let st = s.review_states(&[id]).await.unwrap().remove(0);
    assert_eq!(st.snoozed_until, Some(until));
    assert!(st.background);
    s.set_background(id, false, ts(T1)).await.unwrap();
    let st = s.review_states(&[id]).await.unwrap().remove(0);
    assert!(!st.background);
    assert_eq!(
        st.snoozed_until,
        Some(until),
        "clearing the background keeps the snooze"
    );
}
