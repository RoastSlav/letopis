//! Contract: mentions — the record of items talked about or repeated,
//! which the recall boosts read.

use super::{FullStore, apply_ops};
use crate::fixtures::{create, ts};
use letopis_core::change::RunKind;
use letopis_core::ids::ItemId;
use letopis_core::item::ItemKind;

/// Mentions round-trip: a mention is recorded, the count and the latest time come back,
/// items without a mention do not, and an unknown item is refused.
pub async fn mentions_round_trip(s: &impl FullStore) {
    let applied = apply_ops(
        s,
        RunKind::Filing,
        vec![
            create(ItemKind::Note, "Telescope", &[]),
            create(ItemKind::Note, "Rack", &[]),
        ],
        "2026-12-08T10:00:00Z",
    )
    .await;
    let telescope = applied.created(0).unwrap();
    let rack = applied.created(1).unwrap();

    assert!(
        s.mention_stats(&[telescope, rack])
            .await
            .unwrap()
            .is_empty(),
        "no mention yet"
    );

    s.add_mention(telescope, None, ts("2026-12-08T11:00:00Z"))
        .await
        .unwrap();
    s.add_mention(telescope, None, ts("2026-12-09T11:00:00Z"))
        .await
        .unwrap();
    s.add_mention(rack, None, ts("2026-12-09T12:00:00Z"))
        .await
        .unwrap();

    let stats = s.mention_stats(&[telescope, rack]).await.unwrap();
    assert_eq!(stats.len(), 2);
    let stat = stats.iter().find(|stat| stat.item == telescope).unwrap();
    assert_eq!(stat.count, 2, "two mentions of the telescope");
    assert_eq!(
        stat.latest,
        ts("2026-12-09T11:00:00Z"),
        "the latest mention"
    );
    let stat = stats.iter().find(|stat| stat.item == rack).unwrap();
    assert_eq!(stat.count, 1);

    // An item without a mention does not come back.
    let quiet = apply_ops(
        s,
        RunKind::Filing,
        vec![create(ItemKind::Note, "Quiet", &[])],
        "2026-12-08T10:00:00Z",
    )
    .await
    .created(0)
    .unwrap();
    let stats = s.mention_stats(&[quiet]).await.unwrap();
    assert!(stats.is_empty(), "an item without a mention has no row");

    // An unknown item is refused, not stored.
    let unknown = ItemId::new();
    assert!(
        s.add_mention(unknown, None, ts("2026-12-09T11:00:00Z"))
            .await
            .is_err()
    );
}
