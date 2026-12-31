//! Contract: `delete_passive_keys` removes exactly the named (kind, key) rows of one
//! client — the user's forget deletes exactly the rows it saved.

use super::record;
use crate::contract::FullStore;
use crate::fixtures::ts;
use letopis_core::passive::{NewPassiveRecord, PassiveKind};

/// Only the named keys of that client go: the same key under another kind or under
/// another client, unknown keys and an empty list leave everything else alone, and the
/// count is what went.
pub async fn delete_passive_keys_removes_only_the_named_keys(s: &impl FullStore) {
    s.upsert_passive(
        "desktop",
        &[
            record(
                PassiveKind::Visit,
                "shared",
                "one",
                "https://x/a",
                "text",
                "2026-12-19T10:00:00Z",
            ),
            record(
                PassiveKind::Chat,
                "shared",
                "two",
                "chatgpt",
                "text",
                "2026-12-19T10:01:00Z",
            ),
            record(
                PassiveKind::Chat,
                "c1",
                "three",
                "chatgpt",
                "text",
                "2026-12-19T10:02:00Z",
            ),
        ],
        ts("2026-12-19T12:00:00Z"),
    )
    .await
    .unwrap();
    s.upsert_passive(
        "laptop",
        &[record(
            PassiveKind::Chat,
            "shared",
            "four",
            "discord",
            "text",
            "2026-12-19T10:03:00Z",
        )],
        ts("2026-12-19T12:00:00Z"),
    )
    .await
    .unwrap();
    // Exactly the named (kind, key) of that client.
    assert_eq!(
        s.delete_passive_keys("desktop", &[(PassiveKind::Chat, "shared".into())])
            .await
            .unwrap(),
        1
    );
    // The visit under the same key and the other chat stay; the other client's row
    // under the same key stays.
    assert_eq!(
        s.count_passive("desktop", Some(PassiveKind::Visit), Some("https://x/a"))
            .await
            .unwrap(),
        1
    );
    assert_eq!(
        s.count_passive("desktop", Some(PassiveKind::Chat), None)
            .await
            .unwrap(),
        1
    );
    assert_eq!(s.count_passive("laptop", None, None).await.unwrap(), 1);
    // Unknown keys are ignored; an empty list removes nothing.
    assert_eq!(
        s.delete_passive_keys("desktop", &[(PassiveKind::Chat, "nope".into())])
            .await
            .unwrap(),
        0
    );
    assert_eq!(s.delete_passive_keys("desktop", &[]).await.unwrap(), 0);
    assert_eq!(s.count_passive("desktop", None, None).await.unwrap(), 2);
    // Several keys at once, across kinds.
    assert_eq!(
        s.delete_passive_keys(
            "desktop",
            &[
                (PassiveKind::Chat, "c1".into()),
                (PassiveKind::Visit, "shared".into())
            ]
        )
        .await
        .unwrap(),
        2
    );
    assert_eq!(s.count_passive("desktop", None, None).await.unwrap(), 0);
    assert_eq!(s.count_passive("laptop", None, None).await.unwrap(), 1);
}

/// The key delete goes past the bind-parameter limit: 33,000 keys for one client —
/// more than half of Postgres' 65,535-parameter cap once two binds per key are out of
/// the question — and the second client's rows under the same keys all stay.
pub async fn delete_passive_keys_goes_past_the_bind_parameter_limit(s: &impl FullStore) {
    let count = 33_000;
    let batch: Vec<NewPassiveRecord> = (0..count)
        .map(|n| {
            record(
                PassiveKind::Chat,
                &format!("k{n}"),
                "one",
                "chatgpt",
                "text",
                "2026-12-19T10:00:00Z",
            )
        })
        .collect();
    s.upsert_passive("desktop", &batch, ts("2026-12-19T12:00:00Z"))
        .await
        .unwrap();
    // A few rows of a second client under the same keys.
    s.upsert_passive(
        "laptop",
        &[
            record(
                PassiveKind::Chat,
                "k0",
                "two",
                "discord",
                "text",
                "2026-12-19T10:01:00Z",
            ),
            record(
                PassiveKind::Chat,
                "k1",
                "three",
                "discord",
                "text",
                "2026-12-19T10:02:00Z",
            ),
            record(
                PassiveKind::Chat,
                "k2",
                "four",
                "discord",
                "text",
                "2026-12-19T10:03:00Z",
            ),
        ],
        ts("2026-12-19T12:00:00Z"),
    )
    .await
    .unwrap();
    let keys: Vec<(PassiveKind, String)> = (0..count)
        .map(|n| (PassiveKind::Chat, format!("k{n}")))
        .collect();
    assert_eq!(
        s.delete_passive_keys("desktop", &keys).await.unwrap(),
        count as u64
    );
    assert_eq!(s.count_passive("desktop", None, None).await.unwrap(), 0);
    assert_eq!(s.count_passive("laptop", None, None).await.unwrap(), 3);
}
