//! Contract: passive counting and the user's forget.

use super::{batch, record};
use crate::contract::FullStore;
use crate::fixtures::ts;
use letopis_core::passive::{PassiveKind, PassiveStats};

/// Forget removes only what the client, kind and location match.
pub async fn delete_passive_by_client_and_kind_removes_only_those(s: &impl FullStore) {
    s.upsert_passive(
        "desktop",
        &[
            record(
                PassiveKind::Visit,
                "v1",
                "one",
                "https://x/a",
                "text",
                "2026-12-19T10:00:00Z",
            ),
            record(
                PassiveKind::File,
                "f1",
                "two",
                "/home/notes",
                "text",
                "2026-12-19T10:01:00Z",
            ),
        ],
        ts("2026-12-19T12:00:00Z"),
    )
    .await
    .unwrap();
    s.upsert_passive(
        "laptop",
        &[record(
            PassiveKind::Visit,
            "v2",
            "three",
            "https://x/a",
            "text",
            "2026-12-19T10:02:00Z",
        )],
        ts("2026-12-19T12:00:00Z"),
    )
    .await
    .unwrap();
    assert_eq!(
        s.delete_passive("desktop", Some(PassiveKind::Visit), None)
            .await
            .unwrap(),
        1
    );
    assert_eq!(s.count_passive("desktop", None, None).await.unwrap(), 1);
    assert_eq!(s.count_passive("laptop", None, None).await.unwrap(), 1);
    assert_eq!(
        s.delete_passive("desktop", Some(PassiveKind::File), Some("/home/notes"))
            .await
            .unwrap(),
        1
    );
    assert_eq!(s.delete_passive("desktop", None, None).await.unwrap(), 0);
    assert_eq!(s.delete_passive("nobody", None, None).await.unwrap(), 0);
}

/// The counts filter by client, kind and exact location.
pub async fn count_passive_filters_by_client_kind_and_location(s: &impl FullStore) {
    s.upsert_passive(
        "desktop",
        &[
            record(
                PassiveKind::Visit,
                "v1",
                "one",
                "https://x/a",
                "text",
                "2026-12-19T10:00:00Z",
            ),
            record(
                PassiveKind::File,
                "f1",
                "two",
                "/home/notes",
                "text",
                "2026-12-19T10:01:00Z",
            ),
        ],
        ts("2026-12-19T12:00:00Z"),
    )
    .await
    .unwrap();
    assert_eq!(s.count_passive("desktop", None, None).await.unwrap(), 2);
    assert_eq!(
        s.count_passive("desktop", Some(PassiveKind::Visit), None)
            .await
            .unwrap(),
        1
    );
    assert_eq!(
        s.count_passive("desktop", None, Some("https://x/a"))
            .await
            .unwrap(),
        1
    );
    assert_eq!(
        s.count_passive("desktop", Some(PassiveKind::File), Some("/home/notes"))
            .await
            .unwrap(),
        1
    );
    assert_eq!(
        s.count_passive("desktop", Some(PassiveKind::File), Some("https://x/a"))
            .await
            .unwrap(),
        0
    );
    assert_eq!(s.count_passive("nobody", None, None).await.unwrap(), 0);
}

/// The stats: the total count and the client of the newest `updated_at`.
pub async fn stats_count_and_last_from_updated_at(s: &impl FullStore) {
    assert_eq!(
        s.passive_stats().await.unwrap(),
        PassiveStats {
            count: 0,
            last: None
        }
    );
    s.upsert_passive("desktop", &batch(), ts("2026-12-19T12:00:00Z"))
        .await
        .unwrap();
    let stats = s.passive_stats().await.unwrap();
    assert_eq!(stats.count, 2);
    assert_eq!(
        stats.last,
        Some(("desktop".into(), ts("2026-12-19T12:00:00Z")))
    );
    s.upsert_passive("laptop", &batch(), ts("2026-12-19T13:00:00Z"))
        .await
        .unwrap();
    let stats = s.passive_stats().await.unwrap();
    assert_eq!(stats.count, 4);
    assert_eq!(
        stats.last,
        Some(("laptop".into(), ts("2026-12-19T13:00:00Z")))
    );
}
