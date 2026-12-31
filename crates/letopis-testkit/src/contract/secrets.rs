//! Contract: sealed secrets.

use super::FullStore;
use crate::fixtures::ts;
use letopis_core::error::StoreError;
use letopis_core::settings::SealedSecret;

fn secret(name: &str, byte: u8, created: &str, updated: &str) -> SealedSecret {
    SealedSecret {
        name: name.into(),
        nonce: vec![byte; 12],
        ciphertext: vec![byte, byte + 1, byte + 2],
        created_at: ts(created),
        updated_at: ts(updated),
    }
}

/// A stored secret reads back with the same bytes; an unknown name finds nothing.
pub async fn put_then_get_returns_the_bytes(s: &impl FullStore) {
    let sealed = secret(
        "discord_token",
        7,
        "2026-12-19T10:00:00Z",
        "2026-12-19T10:00:00Z",
    );
    s.put_secret(&sealed).await.unwrap();
    assert_eq!(s.secret("discord_token").await.unwrap(), Some(sealed));
    assert_eq!(s.secret("other").await.unwrap(), None);
}

/// Putting again replaces the bytes, keeps `created_at` and takes the new `updated_at`.
pub async fn put_again_replaces_and_keeps_created_at(s: &impl FullStore) {
    let first = secret("key", 1, "2026-12-19T10:00:00Z", "2026-12-19T10:00:00Z");
    s.put_secret(&first).await.unwrap();
    let second = secret("key", 9, "2026-12-19T11:00:00Z", "2026-12-19T11:00:00Z");
    s.put_secret(&second).await.unwrap();
    let stored = s.secret("key").await.unwrap().unwrap();
    assert_eq!(stored.nonce, second.nonce);
    assert_eq!(stored.ciphertext, second.ciphertext);
    assert_eq!(stored.created_at, first.created_at);
    assert_eq!(stored.updated_at, second.updated_at);
    assert_eq!(s.secrets().await.unwrap().len(), 1);
}

/// `secrets()` is sorted by name.
pub async fn secrets_are_sorted_by_name(s: &impl FullStore) {
    for name in ["zeta", "alpha", "mid_1"] {
        s.put_secret(&secret(
            name,
            1,
            "2026-12-19T10:00:00Z",
            "2026-12-19T10:00:00Z",
        ))
        .await
        .unwrap();
    }
    let names: Vec<String> = s
        .secrets()
        .await
        .unwrap()
        .into_iter()
        .map(|x| x.name)
        .collect();
    assert_eq!(names, ["alpha", "mid_1", "zeta"]);
}

/// Delete says true once, then false.
pub async fn delete_says_whether_it_existed(s: &impl FullStore) {
    s.put_secret(&secret(
        "key",
        1,
        "2026-12-19T10:00:00Z",
        "2026-12-19T10:00:00Z",
    ))
    .await
    .unwrap();
    assert!(s.delete_secret("key").await.unwrap());
    assert!(!s.delete_secret("key").await.unwrap());
    assert_eq!(s.secret("key").await.unwrap(), None);
}

/// A name outside `[a-z0-9_]{1,64}` is refused on every store and nothing is written.
pub async fn a_bad_name_is_refused(s: &impl FullStore) {
    for bad in ["Bad-Name", "", &"a".repeat(65)] {
        let err = s
            .put_secret(&secret(
                bad,
                1,
                "2026-12-19T10:00:00Z",
                "2026-12-19T10:00:00Z",
            ))
            .await;
        assert!(matches!(err, Err(StoreError::Invalid(_))), "{bad}: {err:?}");
    }
    assert!(s.secrets().await.unwrap().is_empty());
}
