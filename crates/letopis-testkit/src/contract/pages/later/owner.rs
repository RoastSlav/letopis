//! The user marker tests: `SetOwner` rides the change log, and the undo of the
//! marking run is blocked by a later marker or refuses a value it never left.
//! Registered under the `pages` group (re-exported by [`super`]).

use super::{FullStore, T0, T1, T2};
use crate::fixtures::ts;
use letopis_core::change::{ChangeOp, ChangeSet, ItemDraft, ItemRef, RunKind, UndoTarget};
use letopis_core::error::StoreError;
use letopis_core::ids::ItemId;
use letopis_core::item::ItemKind;
use letopis_core::pages::ME_OWNER_KEY;

/// The user marker rides the change log: `SetOwner`
/// writes the `me:owner` kv marker, the run logs the row with its before-image, and
/// undoing the run clears the marker — on both stores, so the user's Postgres undo
/// is covered too.
pub async fn set_owner_writes_and_undoes_the_marker(s: &impl FullStore) {
    // The user Person item, in its own run.
    let mut owner_set = ChangeSet::new(RunKind::Filing, None);
    owner_set.ops.push(ChangeOp::Create {
        draft: ItemDraft::new(ItemKind::Person, "Georgi"),
        reason: "said".to_string(),
    });
    let owner = s
        .apply(owner_set, ts(T0))
        .await
        .unwrap()
        .created(0)
        .expect("created");
    // The marking run: SetOwner on the existing item.
    let mut mark = ChangeSet::new(RunKind::Filing, None);
    mark.ops.push(ChangeOp::SetOwner {
        owner: ItemRef::Existing(owner),
        reason: "the first self fact".to_string(),
    });
    let applied = s.apply(mark, ts(T1)).await.unwrap();
    // The marker is there, naming the user…
    let marker = s
        .kv_get(ME_OWNER_KEY)
        .await
        .unwrap()
        .expect("the marker is set");
    assert_eq!(
        marker.get("item").and_then(serde_json::Value::as_str),
        Some(owner.to_string().as_str()),
        "the marker names the owner"
    );
    // …and the run logged the SetOwner row.
    let rows = s.run_changes(applied.run).await.unwrap();
    assert!(
        rows.iter()
            .any(|row| matches!(row.op, ChangeOp::SetOwner { .. })),
        "the run logged the marking: {rows:?}"
    );
    // Undoing the run clears the marker — the key itself, not just a dead id behind it.
    s.undo(UndoTarget::Run(applied.run), ts(T2)).await.unwrap();
    assert!(
        s.kv_get(ME_OWNER_KEY).await.unwrap().is_none(),
        "the marker key itself is gone with the run"
    );
}

/// File a Person and mark them owner, each in its own run; return the marking run's id.
async fn mark_owner(s: &impl FullStore, title: &str, at: &str) -> letopis_core::ids::RunId {
    let mut owner_set = ChangeSet::new(RunKind::Filing, None);
    owner_set.ops.push(ChangeOp::Create {
        draft: ItemDraft::new(ItemKind::Person, title),
        reason: "said".to_string(),
    });
    let owner = s
        .apply(owner_set, ts(at))
        .await
        .unwrap()
        .created(0)
        .expect("created");
    let mut mark = ChangeSet::new(RunKind::Filing, None);
    mark.ops.push(ChangeOp::SetOwner {
        owner: ItemRef::Existing(owner),
        reason: "the first self fact".to_string(),
    });
    s.apply(mark, ts(at)).await.unwrap().run
}

/// The user marker undo is blocked by a later one: the later standing
/// `SetOwner` change names the block, the newer marker stays, nothing is written.
pub async fn undo_of_the_owner_marker_is_blocked_by_a_later_one(s: &impl FullStore) {
    let first = mark_owner(s, "Georgi", T1).await;
    let second = mark_owner(s, "Mira", T2).await;
    let kept = s.kv_get(ME_OWNER_KEY).await.unwrap().expect("the marker");
    let runs_before = s.recent_runs(None, 20).await.unwrap().len();
    let err = s
        .undo(UndoTarget::Run(first), ts("2026-12-12T14:00:00Z"))
        .await
        .unwrap_err();
    let StoreError::Changed { later: Some(l), .. } = &err else {
        panic!("a later marker blocks: {err:?}");
    };
    assert_eq!(l.run, second, "the later marker is named");
    assert_eq!(
        s.kv_get(ME_OWNER_KEY).await.unwrap(),
        Some(kept),
        "the newer marker stays"
    );
    assert_eq!(
        s.recent_runs(None, 20).await.unwrap().len(),
        runs_before,
        "the refusal writes no run"
    );
}

/// The logged `SetOwner` row records the resolved owner: a `New` ref
/// in the set comes back as the `Existing` id the run created.
pub async fn the_owner_row_records_the_resolved_owner(s: &impl FullStore) {
    let mut set = ChangeSet::new(RunKind::Filing, None);
    set.ops.push(ChangeOp::Create {
        draft: ItemDraft::new(ItemKind::Person, "Georgi"),
        reason: "said".to_string(),
    });
    set.ops.push(ChangeOp::SetOwner {
        owner: ItemRef::New(0),
        reason: "the first self fact".to_string(),
    });
    let applied = s.apply(set, ts(T1)).await.unwrap();
    let owner = applied.created(0).expect("created");
    let rows = s.run_changes(applied.run).await.unwrap();
    let row = rows
        .iter()
        .find(|row| matches!(row.op, ChangeOp::SetOwner { .. }))
        .expect("the SetOwner row");
    assert_eq!(
        row.op,
        ChangeOp::SetOwner {
            owner: ItemRef::Existing(owner),
            reason: "the first self fact".to_string(),
        },
        "the row records the resolved owner"
    );
}

/// A marker value the undo never left refuses: the key changed without
/// a `SetOwner` row, so the undo answers `Changed` with no later change named and the
/// marker stays.
pub async fn undo_of_the_owner_marker_refuses_a_value_it_never_left(s: &impl FullStore) {
    let first = mark_owner(s, "Georgi", T1).await;
    // The key is written directly — no `SetOwner` row logs it.
    let stranger = serde_json::json!({ "item": ItemId::new().to_string() });
    s.kv_set(ME_OWNER_KEY, &stranger).await.unwrap();
    let kept = s.kv_get(ME_OWNER_KEY).await.unwrap().expect("the marker");
    let runs_before = s.recent_runs(None, 20).await.unwrap().len();
    let err = s.undo(UndoTarget::Run(first), ts(T2)).await.unwrap_err();
    let StoreError::Changed { later: None, .. } = &err else {
        panic!("a value the undo never left refuses: {err:?}");
    };
    assert_eq!(
        s.kv_get(ME_OWNER_KEY).await.unwrap(),
        Some(kept),
        "the marker stays"
    );
    assert_eq!(
        s.recent_runs(None, 20).await.unwrap().len(),
        runs_before,
        "the refusal writes no run"
    );
}
