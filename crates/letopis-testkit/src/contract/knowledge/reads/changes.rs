//! The batched change-log reads: the item scan and the run read.

use super::super::super::{FullStore, T0, T1, T2, apply_ops};
use super::super::{one, update};
use crate::fixtures::ts;
use letopis_core::change::{ItemPatch, RunKind};
use letopis_core::ids::{ItemId, RunId};
use letopis_core::item::ItemKind;

/// The batched change read: every change row for any of
/// `items` at or after `since`, oldest first — rows of other items, rows before
/// `since` and an empty `items` do not come back.
pub async fn item_changes_batches_the_scan(s: &impl FullStore) {
    let a = one(s, ItemKind::Note, "a", &[]).await;
    let b = one(s, ItemKind::Note, "b", &[]).await;
    let other = one(s, ItemKind::Note, "other", &[]).await;
    // An update on `a` at T2.
    apply_ops(
        s,
        RunKind::User,
        vec![update(
            a,
            ItemPatch {
                title: Some("a v2".into()),
                ..ItemPatch::default()
            },
        )],
        T2,
    )
    .await;

    // Both items' rows since T0, oldest first: the two creates and the update.
    let rows = s.item_changes(&[a, b], ts(T0)).await.unwrap();
    let items: Vec<ItemId> = rows.iter().filter_map(|r| r.item).collect();
    assert_eq!(rows.len(), 3, "two creates and one update: {rows:?}");
    assert!(items.contains(&a) && items.contains(&b));
    assert!(!items.contains(&other), "the other item's rows stay out");
    assert!(
        rows.windows(2).all(|w| w[0].at <= w[1].at),
        "oldest first: {rows:?}"
    );
    // `since` is inclusive: `a`'s rows at T0 and T2 both come back at T0.
    assert_eq!(s.item_changes(&[a], ts(T0)).await.unwrap().len(), 2);
    // After `since`: only the T2 update.
    assert_eq!(s.item_changes(&[a], ts(T1)).await.unwrap().len(), 1);
    // An empty `items` reads as no rows.
    assert!(s.item_changes(&[], ts(T0)).await.unwrap().is_empty());
}

/// The batched run read: every row
/// of the runs asked, grouped in the order the runs were asked — newest first here —
/// inside a run as `run_changes`' rows; an unknown id and an empty list give nothing;
/// a run asked twice comes back once, at its first position.
pub async fn runs_changes_returns_each_runs_rows_in_the_order_asked(s: &impl FullStore) {
    let a = one(s, ItemKind::Note, "a", &[]).await;
    let b = one(s, ItemKind::Note, "b", &[]).await;
    // An older run (T1) with two updates on `a`, in op order.
    let older = apply_ops(
        s,
        RunKind::User,
        vec![
            update(
                a,
                ItemPatch {
                    title: Some("a v1".into()),
                    ..ItemPatch::default()
                },
            ),
            update(
                a,
                ItemPatch {
                    title: Some("a v2".into()),
                    ..ItemPatch::default()
                },
            ),
        ],
        T1,
    )
    .await;
    // A newer run (T2) with one update on `b` — an item the older run never touches.
    let newer = apply_ops(
        s,
        RunKind::User,
        vec![update(
            b,
            ItemPatch {
                title: Some("b v1".into()),
                ..ItemPatch::default()
            },
        )],
        T2,
    )
    .await;

    // Newest first, then the older run, then an id no run has.
    let unknown = RunId::new();
    let rows = s
        .runs_changes(&[newer.run, older.run, unknown])
        .await
        .unwrap();
    let items: Vec<ItemId> = rows.iter().filter_map(|row| row.item).collect();
    assert_eq!(
        items,
        vec![b, a, a],
        "the newer run's row first, then the older run's two, in op order: {rows:?}"
    );
    // Each run's rows are exactly its `run_changes` rows, in that order.
    assert_eq!(
        rows,
        [
            s.run_changes(newer.run).await.unwrap(),
            s.run_changes(older.run).await.unwrap(),
        ]
        .concat()
    );
    // An unknown id gives nothing; an empty list gives nothing.
    assert!(s.runs_changes(&[unknown]).await.unwrap().is_empty());
    assert!(s.runs_changes(&[]).await.unwrap().is_empty());
    // A run asked twice comes back once, at its first position: the newer run's
    // row is there once, not again after the older run's.
    let twice = s
        .runs_changes(&[newer.run, older.run, newer.run])
        .await
        .unwrap();
    let items: Vec<ItemId> = twice.iter().filter_map(|row| row.item).collect();
    assert_eq!(
        items,
        vec![b, a, a],
        "the newer run's row once, at its first position: {twice:?}"
    );
    // The asked order, not the runs' times: older first, older's rows first. A
    // store that sorted the runs newest first passes the asks above and fails here.
    let reversed = s.runs_changes(&[older.run, newer.run]).await.unwrap();
    let items: Vec<ItemId> = reversed.iter().filter_map(|row| row.item).collect();
    assert_eq!(
        items,
        vec![a, a, b],
        "the older run first, as asked: {reversed:?}"
    );
}
