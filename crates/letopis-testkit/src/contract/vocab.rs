//! Contract: forgetting a vocabulary entry.

use super::FullStore;
use crate::fixtures::ts;
use letopis_core::prefs::VocabularyEntry;

/// Removing a word fix drops that one row (any case of `heard`), says whether a row went,
/// and leaves the others alone.
pub async fn remove_vocabulary_forgets_one_entry(s: &impl FullStore) {
    let e = |h: &str, r: &str| VocabularyEntry {
        heard: h.into(),
        right: r.into(),
    };
    s.add_vocabulary(&e("designer", "any"), ts("2026-12-08T10:00:00Z"))
        .await
        .unwrap();
    s.add_vocabulary(&e("Kubernetis", "Kubernetes"), ts("2026-12-08T10:01:00Z"))
        .await
        .unwrap();

    assert!(!s.remove_vocabulary("missing").await.unwrap());
    assert_eq!(s.vocabulary().await.unwrap().len(), 2);

    assert!(s.remove_vocabulary("DESIGNER").await.unwrap());
    let left = s.vocabulary().await.unwrap();
    assert_eq!(left.len(), 1);
    assert_eq!(left[0].right, "Kubernetes");
    assert!(
        !s.remove_vocabulary("designer").await.unwrap(),
        "already gone"
    );
}
