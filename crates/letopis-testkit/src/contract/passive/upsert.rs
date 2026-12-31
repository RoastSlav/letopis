//! Contract: passive upsert semantics — insert, update, unchanged, sensitivity.

use super::{batch, query};
use crate::contract::FullStore;
use crate::fixtures::ts;
use letopis_core::item::Sensitivity;
use letopis_core::passive::{NewPassiveRecord, PassiveQuery, UpsertCounts};

/// A batch inserts, the same batch again is all unchanged, and the same key under another
/// client is its own row.
pub async fn upsert_inserts_then_the_same_batch_is_all_unchanged(s: &impl FullStore) {
    let batch = batch();
    let counts = s
        .upsert_passive("desktop", &batch, ts("2026-12-19T12:00:00Z"))
        .await
        .unwrap();
    assert_eq!(
        counts,
        UpsertCounts {
            inserted: 2,
            updated: 0,
            unchanged: 0
        }
    );
    let again = s
        .upsert_passive("desktop", &batch, ts("2026-12-19T13:00:00Z"))
        .await
        .unwrap();
    assert_eq!(
        again,
        UpsertCounts {
            inserted: 0,
            updated: 0,
            unchanged: 2
        }
    );
    let one = s
        .upsert_passive("laptop", &batch[..1], ts("2026-12-19T13:00:00Z"))
        .await
        .unwrap();
    assert_eq!(one.inserted, 1);
    assert_eq!(s.count_passive("desktop", None, None).await.unwrap(), 2);
    assert_eq!(s.count_passive("laptop", None, None).await.unwrap(), 1);
}

/// A changed title updates only that record, keeps its `created_at` and takes the new
/// `updated_at`; a changed meta updates too.
pub async fn a_changed_title_updates_only_that_record(s: &impl FullStore) {
    let batch = batch();
    s.upsert_passive("desktop", &batch, ts("2026-12-19T12:00:00Z"))
        .await
        .unwrap();
    let mut changed = batch[0].clone();
    changed.title = "Alpha page, renamed".into();
    let counts = s
        .upsert_passive(
            "desktop",
            &[changed, batch[1].clone()],
            ts("2026-12-19T13:00:00Z"),
        )
        .await
        .unwrap();
    assert_eq!(
        counts,
        UpsertCounts {
            inserted: 0,
            updated: 1,
            unchanged: 1
        }
    );
    let found = s.search_passive(&query(&["alpha"])).await.unwrap();
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].title, "Alpha page, renamed");
    assert_eq!(found[0].created_at, ts("2026-12-19T12:00:00Z"));
    assert_eq!(found[0].updated_at, ts("2026-12-19T13:00:00Z"));
    // The same record with a changed meta updates again.
    let mut meta_changed = found[0].clone();
    meta_changed.meta = serde_json::json!({"tag": "x"});
    let new = NewPassiveRecord {
        kind: meta_changed.kind,
        key: meta_changed.key.clone(),
        title: meta_changed.title.clone(),
        location: meta_changed.location.clone(),
        text: meta_changed.text.clone(),
        at: meta_changed.at,
        meta: meta_changed.meta.clone(),
    };
    let counts = s
        .upsert_passive("desktop", &[new], ts("2026-12-19T14:00:00Z"))
        .await
        .unwrap();
    assert_eq!(
        counts,
        UpsertCounts {
            inserted: 0,
            updated: 1,
            unchanged: 0
        }
    );
}

/// Passive data is sensitive by default: every stored record reads back
/// `Sensitive`.
pub async fn a_record_is_stored_sensitive(s: &impl FullStore) {
    s.upsert_passive("desktop", &batch(), ts("2026-12-19T12:00:00Z"))
        .await
        .unwrap();
    let found = s.search_passive(&PassiveQuery::default()).await.unwrap();
    assert_eq!(found.len(), 2);
    for record in found {
        assert_eq!(record.sensitivity, Sensitivity::Sensitive);
    }
}
