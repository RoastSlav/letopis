//! The import's rerun footer read: bodies of items in any status that contain the
//! needle, plain substring.

use super::super::super::{FullStore, T0, T1, apply_ops};
use letopis_core::change::{ChangeOp, ItemDraft, ItemPatch, RunKind};
use letopis_core::ids::ItemId;
use letopis_core::item::{ItemKind, ItemStatus};

/// One Task item with `body`, filed at `T0`, returned by id.
async fn with_body(s: &impl FullStore, title: &str, body: &str) -> ItemId {
    let mut draft = ItemDraft::new(ItemKind::Task, title);
    draft.body = body.to_string();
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

/// `bodies_containing` reads every status — open, done and removed alike — and matches
/// the needle as plain text (`%` and `_` are not patterns).
pub async fn bodies_containing_reads_every_status(s: &impl FullStore) {
    let open = with_body(s, "Open footer", "kept work\n\n<!-- spike:7 -->").await;
    let done = with_body(s, "Done footer", "finished work\n\n<!-- spike:8 -->").await;
    let removed = with_body(s, "Removed footer", "gone work\n\n<!-- spike:9 -->").await;
    with_body(s, "No footer", "nothing to skip here").await;
    let pct = with_body(s, "Percent footer", "rate 100%_x here\n\n<!-- spike:10 -->").await;
    let dash = with_body(s, "Dash footer", "rate 100%-x here\n\n<!-- spike:11 -->").await;
    // Done and removed: closed statuses, read like the rest.
    apply_ops(
        s,
        RunKind::User,
        vec![ChangeOp::Update {
            id: done,
            patch: ItemPatch {
                status: Some(ItemStatus::Done),
                ..ItemPatch::default()
            },
            reason: "test".into(),
        }],
        T1,
    )
    .await;
    apply_ops(
        s,
        RunKind::User,
        vec![ChangeOp::Remove {
            id: removed,
            reason: "test".into(),
        }],
        T1,
    )
    .await;

    // The exact vector in item-id order: the seeded ids are sorted to build the
    // expectation — never the result.
    let mut expected: Vec<(ItemId, &str)> = vec![
        (open, "kept work\n\n<!-- spike:7 -->"),
        (done, "finished work\n\n<!-- spike:8 -->"),
        (removed, "gone work\n\n<!-- spike:9 -->"),
        (pct, "rate 100%_x here\n\n<!-- spike:10 -->"),
        (dash, "rate 100%-x here\n\n<!-- spike:11 -->"),
    ];
    expected.sort_by_key(|(id, _)| *id);
    let wanted: Vec<String> = expected
        .into_iter()
        .map(|(_, body)| body.to_string())
        .collect();
    let bodies = s.bodies_containing("<!-- spike:").await.unwrap();
    assert_eq!(bodies, wanted, "every status, in item-id order");
    assert!(
        !bodies.iter().any(|b| b.contains("nothing to skip")),
        "the body without the needle stays out: {bodies:?}"
    );

    // `%` and `_` are plain text: only the literal match comes back.
    let literal = s.bodies_containing("%_x").await.unwrap();
    assert_eq!(
        literal,
        vec!["rate 100%_x here\n\n<!-- spike:10 -->".to_string()],
        "% and _ are not patterns: {literal:?}"
    );
}
