//! The waiting reads: the conditions already in use and the bounded
//! waiting-items filter.

use super::super::super::{FullStore, T0, T1, T2, T3, apply_ops};
use letopis_core::change::{ChangeOp, ItemDraft, RunKind};
use letopis_core::ids::ItemId;
use letopis_core::item::ItemKind;
use letopis_core::ports::ItemQuery;

/// The waiting conditions in use: grouped counts over live items,
/// most used first, then by name, bounded; closed items and blank conditions left out,
/// conditions trimmed into their group.
pub async fn waiting_on_values_groups_counts_and_bounds(s: &impl FullStore) {
    async fn waiting(s: &impl FullStore, title: &str, waiting_on: &str) -> ItemId {
        let mut draft = ItemDraft::new(ItemKind::Intention, title);
        draft.waiting_on = Some(waiting_on.to_string());
        apply_ops(
            s,
            RunKind::Filing,
            vec![ChangeOp::Create {
                draft,
                reason: "test".into(),
            }],
            T0,
        )
        .await
        .created(0)
        .expect("created")
    }
    waiting(s, "telescope", "money").await;
    waiting(s, "camera", "money").await;
    waiting(s, "laptop", "money").await;
    waiting(s, "trip", "time").await;
    waiting(s, "course", "time").await;
    waiting(s, "answer", "ivan's reply").await;
    // A padded condition trims into the same group.
    waiting(s, "padded", " money ").await;
    // A blank condition is left out.
    waiting(s, "blank", "   ").await;
    // A closed item's condition is not in use.
    let gone = waiting(s, "gone", "sale").await;
    apply_ops(
        s,
        RunKind::Tidy,
        vec![ChangeOp::Remove {
            id: gone,
            reason: "x".into(),
        }],
        T1,
    )
    .await;

    let v = s.waiting_on_values(20).await.unwrap();
    assert_eq!(
        v,
        vec![
            ("money".to_string(), 4),
            ("time".to_string(), 2),
            ("ivan's reply".to_string(), 1),
        ],
        "grouped counts over live items, most used first, then by name"
    );
    // The bound holds, most used first.
    let bounded = s.waiting_on_values(2).await.unwrap();
    assert_eq!(
        bounded,
        vec![("money".to_string(), 4), ("time".to_string(), 2)]
    );
}

/// The bounded waiting-items read: `has_waiting_on`
/// returns only the live items that wait on a non-blank condition, newest first,
/// bounded; a blank or missing condition stays out.
pub async fn has_waiting_on_filters_and_bounds(s: &impl FullStore) {
    async fn waiting(
        s: &impl FullStore,
        title: &str,
        waiting_on: Option<&str>,
        at: &str,
    ) -> ItemId {
        let mut draft = ItemDraft::new(ItemKind::Intention, title);
        draft.waiting_on = waiting_on.map(str::to_string);
        apply_ops(
            s,
            RunKind::Filing,
            vec![ChangeOp::Create {
                draft,
                reason: "test".into(),
            }],
            at,
        )
        .await
        .created(0)
        .expect("created")
    }
    // Four intentions a hour apart: two wait, one waits on a blank, one on nothing.
    waiting(s, "telescope", Some("money"), T0).await;
    waiting(s, "blank", Some("   "), T1).await;
    waiting(s, "no condition", None, T2).await;
    waiting(s, "camera", Some("time"), T3).await;

    let q = ItemQuery {
        kinds: vec![ItemKind::Intention],
        has_waiting_on: true,
        ..Default::default()
    };
    let titles: Vec<String> = s
        .list_items(&q)
        .await
        .unwrap()
        .into_iter()
        .map(|item| item.title)
        .collect();
    assert_eq!(
        titles,
        vec!["camera".to_string(), "telescope".to_string()],
        "newest first; the blank and the missing stay out"
    );
    // The bound holds, newest first.
    let q = ItemQuery {
        kinds: vec![ItemKind::Intention],
        has_waiting_on: true,
        limit: 1,
        ..Default::default()
    };
    let titles: Vec<String> = s
        .list_items(&q)
        .await
        .unwrap()
        .into_iter()
        .map(|item| item.title)
        .collect();
    assert_eq!(titles, vec!["camera".to_string()]);
}
