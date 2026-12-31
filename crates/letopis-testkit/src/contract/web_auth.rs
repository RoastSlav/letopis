//! Contract: the web login's storage — credentials, the TOTP step, the
//! throttle, the recovery codes and the sessions.

use super::FullStore;
use crate::fixtures::ts;
use letopis_core::error::StoreError;
use letopis_core::web_auth::{WebSession, WebThrottle};

/// Puts credentials with the password hash `hash` and the recovery codes `codes` at `at`.
async fn creds(s: &impl FullStore, hash: &str, codes: &[&str], at: &str) {
    let recovery: Vec<String> = codes.iter().map(|code| code.to_string()).collect();
    s.put_web_credentials(hash, &recovery, ts(at))
        .await
        .unwrap();
}

/// A session for `token_hash`, created and last seen at `at`, expiring 30 days later.
fn session(token_hash: &str, at: &str) -> WebSession {
    let created = ts(at);
    WebSession {
        token_hash: token_hash.into(),
        created_at: created,
        last_seen_at: created,
        expires_at: created
            .checked_add(jiff::SignedDuration::from_secs(30 * 24 * 60 * 60))
            .unwrap(),
        stepup_until: None,
        show_sensitive: false,
        csrf_token: format!("csrf-{token_hash}"),
    }
}

/// Before init there is no credentials row.
pub async fn credentials_are_none_before_init(s: &impl FullStore) {
    assert_eq!(s.web_credentials().await.unwrap(), None);
}

/// Put, then a step claim and a failure; put again: the step is gone, failed 0, no lock,
/// the old recovery codes gone and the new ones counted.
pub async fn put_credentials_stores_the_hash_and_resets_the_rest(s: &impl FullStore) {
    creds(s, "hash-one", &["old-1", "old-2"], "2026-12-08T10:00:00Z").await;
    assert!(s.claim_totp_step(100).await.unwrap());
    s.record_web_failure(ts("2026-12-08T10:01:00Z"), 5, 900)
        .await
        .unwrap();
    creds(s, "hash-two", &["new-1"], "2026-12-08T11:00:00Z").await;
    let creds = s.web_credentials().await.unwrap().expect("credentials");
    assert_eq!(creds.password_hash, "hash-two");
    assert_eq!(creds.last_totp_step, None);
    assert_eq!(creds.failed, 0);
    assert_eq!(creds.locked_until, None);
    assert_eq!(creds.updated_at, ts("2026-12-08T11:00:00Z"));
    assert_eq!(s.recovery_codes_left().await.unwrap(), 1);
    assert!(
        !s.use_recovery_code("old-1").await.unwrap(),
        "the old codes are gone"
    );
}

/// Put deletes every session.
pub async fn put_credentials_deletes_every_session(s: &impl FullStore) {
    creds(s, "hash", &[], "2026-12-08T10:00:00Z").await;
    s.insert_web_session(&session("aa", "2026-12-08T10:00:00Z"))
        .await
        .unwrap();
    creds(s, "hash", &[], "2026-12-08T11:00:00Z").await;
    assert!(s.list_web_sessions().await.unwrap().is_empty());
}

/// A step is accepted once: newer steps pass, the same and older ones do not, and with
/// no credentials row nothing is accepted.
pub async fn claim_totp_step_accepts_a_newer_step_once(s: &impl FullStore) {
    assert!(!s.claim_totp_step(1).await.unwrap(), "no credentials row");
    creds(s, "hash", &[], "2026-12-08T10:00:00Z").await;
    assert!(s.claim_totp_step(100).await.unwrap());
    assert!(
        !s.claim_totp_step(100).await.unwrap(),
        "the same step is used"
    );
    assert!(
        !s.claim_totp_step(99).await.unwrap(),
        "an older step is used"
    );
    assert!(s.claim_totp_step(101).await.unwrap());
    assert_eq!(
        s.web_credentials()
            .await
            .unwrap()
            .expect("credentials")
            .last_totp_step,
        Some(101)
    );
}

/// A recovery code works once: known true, the same false, unknown false, and the
/// count goes 3 -> 2.
pub async fn use_recovery_code_works_once(s: &impl FullStore) {
    creds(s, "hash", &["r1", "r2", "r3"], "2026-12-08T10:00:00Z").await;
    assert_eq!(s.recovery_codes_left().await.unwrap(), 3);
    assert!(s.use_recovery_code("r2").await.unwrap());
    assert!(
        !s.use_recovery_code("r2").await.unwrap(),
        "a code works once"
    );
    assert!(!s.use_recovery_code("nope").await.unwrap());
    assert_eq!(s.recovery_codes_left().await.unwrap(), 2);
}

/// Three failures at max 3 lock the row for 900 s and reset the count.
pub async fn failures_lock_after_the_limit(s: &impl FullStore) {
    creds(s, "hash", &[], "2026-12-08T10:00:00Z").await;
    let t0 = ts("2026-12-08T10:00:00Z");
    assert_eq!(s.record_web_failure(t0, 3, 900).await.unwrap().failed, 1);
    let second = s.record_web_failure(t0, 3, 900).await.unwrap();
    assert_eq!(second.failed, 2);
    assert_eq!(second.locked_until, None, "two failures do not lock");
    let third = s.record_web_failure(t0, 3, 900).await.unwrap();
    assert_eq!(third.failed, 0, "the locking failure resets the count");
    assert_eq!(
        third.locked_until,
        Some(
            t0.checked_add(jiff::SignedDuration::from_secs(900))
                .unwrap()
        ),
        "the third failure locks for 900 s"
    );
}

/// While locked, a failure changes nothing and returns the same lock.
pub async fn a_failure_while_locked_changes_nothing(s: &impl FullStore) {
    creds(s, "hash", &[], "2026-12-08T10:00:00Z").await;
    let t0 = ts("2026-12-08T10:00:00Z");
    for _ in 0..3 {
        s.record_web_failure(t0, 3, 900).await.unwrap();
    }
    let locked_until = t0
        .checked_add(jiff::SignedDuration::from_secs(900))
        .unwrap();
    let during = s
        .record_web_failure(
            t0.checked_add(jiff::SignedDuration::from_secs(60)).unwrap(),
            3,
            900,
        )
        .await
        .unwrap();
    assert_eq!(
        during.locked_until,
        Some(locked_until),
        "the lock does not move"
    );
    assert_eq!(during.failed, 0);
}

/// After the lock ran out, failures count again from one.
pub async fn a_failure_after_the_lock_ran_out_counts_again(s: &impl FullStore) {
    creds(s, "hash", &[], "2026-12-08T10:00:00Z").await;
    let t0 = ts("2026-12-08T10:00:00Z");
    for _ in 0..3 {
        s.record_web_failure(t0, 3, 900).await.unwrap();
    }
    let after = t0
        .checked_add(jiff::SignedDuration::from_secs(901))
        .unwrap();
    let throttle = s.record_web_failure(after, 3, 900).await.unwrap();
    assert_eq!(throttle.failed, 1);
    assert_eq!(throttle.locked_until, None);
}

/// A failure without credentials is a no-op: the default throttle comes back and
/// still no credentials row.
pub async fn record_failure_without_credentials_is_a_no_op(s: &impl FullStore) {
    let throttle = s
        .record_web_failure(ts("2026-12-08T10:00:00Z"), 3, 900)
        .await
        .unwrap();
    assert_eq!(throttle, WebThrottle::default());
    assert_eq!(s.web_credentials().await.unwrap(), None);
}

/// Clearing resets the count and the lock.
pub async fn clear_failures_resets_the_count_and_the_lock(s: &impl FullStore) {
    creds(s, "hash", &[], "2026-12-08T10:00:00Z").await;
    let t0 = ts("2026-12-08T10:00:00Z");
    for _ in 0..3 {
        s.record_web_failure(t0, 3, 900).await.unwrap();
    }
    assert!(
        s.web_credentials()
            .await
            .unwrap()
            .expect("credentials")
            .locked_until
            .is_some()
    );
    s.clear_web_failures().await.unwrap();
    let creds = s.web_credentials().await.unwrap().expect("credentials");
    assert_eq!(creds.failed, 0);
    assert_eq!(creds.locked_until, None);
}

/// A session reads back as stored; an unknown hash has none.
pub async fn a_session_reads_back_as_stored(s: &impl FullStore) {
    let stored = session("aa", "2026-12-08T10:00:00Z");
    s.insert_web_session(&stored).await.unwrap();
    assert_eq!(s.web_session("aa").await.unwrap(), Some(stored));
    assert_eq!(s.web_session("bb").await.unwrap(), None);
}

/// Touch moves last_seen only.
pub async fn touch_moves_last_seen_only(s: &impl FullStore) {
    let at = "2026-12-08T10:00:00Z";
    s.insert_web_session(&session("aa", at)).await.unwrap();
    let later = "2026-12-08T12:00:00Z";
    s.touch_web_session("aa", ts(later)).await.unwrap();
    let got = s.web_session("aa").await.unwrap().expect("session");
    assert_eq!(got.last_seen_at, ts(later));
    assert_eq!(got.created_at, ts(at));
    assert_eq!(got.expires_at, session("aa", at).expires_at);
}

/// The sensitive flag flips both ways; an unknown hash is false.
pub async fn set_show_sensitive_flips_the_flag(s: &impl FullStore) {
    s.insert_web_session(&session("aa", "2026-12-08T10:00:00Z"))
        .await
        .unwrap();
    assert!(s.set_web_show_sensitive("aa", true).await.unwrap());
    assert!(
        s.web_session("aa")
            .await
            .unwrap()
            .expect("session")
            .show_sensitive
    );
    assert!(s.set_web_show_sensitive("aa", false).await.unwrap());
    assert!(
        !s.web_session("aa")
            .await
            .unwrap()
            .expect("session")
            .show_sensitive
    );
    assert!(
        !s.set_web_show_sensitive("bb", true).await.unwrap(),
        "unknown hash"
    );
}

/// Replace swaps the old row for the new one; a missing old hash swaps nothing and
/// inserts nothing.
pub async fn replace_session_swaps_atomically(s: &impl FullStore) {
    s.insert_web_session(&session("aa", "2026-12-08T10:00:00Z"))
        .await
        .unwrap();
    let fresh = session("bb", "2026-12-08T11:00:00Z");
    assert!(s.replace_web_session("aa", &fresh).await.unwrap());
    assert_eq!(
        s.web_session("aa").await.unwrap(),
        None,
        "the old row is gone"
    );
    assert_eq!(s.web_session("bb").await.unwrap(), Some(fresh));
    let another = session("cc", "2026-12-08T12:00:00Z");
    assert!(!s.replace_web_session("missing", &another).await.unwrap());
    assert_eq!(s.web_session("cc").await.unwrap(), None, "nothing inserted");
}

/// Delete says whether the session existed.
pub async fn delete_session_says_whether_it_existed(s: &impl FullStore) {
    s.insert_web_session(&session("aa", "2026-12-08T10:00:00Z"))
        .await
        .unwrap();
    assert!(s.delete_web_session("aa").await.unwrap());
    assert!(!s.delete_web_session("aa").await.unwrap());
}

/// The list is newest created_at first.
pub async fn list_sessions_is_newest_first(s: &impl FullStore) {
    s.insert_web_session(&session("aa", "2026-12-08T10:00:00Z"))
        .await
        .unwrap();
    s.insert_web_session(&session("bb", "2026-12-08T12:00:00Z"))
        .await
        .unwrap();
    s.insert_web_session(&session("cc", "2026-12-08T11:00:00Z"))
        .await
        .unwrap();
    let hashes: Vec<String> = s
        .list_web_sessions()
        .await
        .unwrap()
        .into_iter()
        .map(|s| s.token_hash)
        .collect();
    assert_eq!(hashes, ["bb", "cc", "aa"]);
}

/// Prefix delete removes only the matching hashes and returns the count.
pub async fn delete_with_prefix_removes_only_matching_hashes(s: &impl FullStore) {
    let at = "2026-12-08T10:00:00Z";
    for hash in ["aabb01", "aabb02", "ccdd03"] {
        s.insert_web_session(&session(hash, at)).await.unwrap();
    }
    assert_eq!(s.delete_web_sessions_with_prefix("aabb").await.unwrap(), 2);
    let left: Vec<String> = s
        .list_web_sessions()
        .await
        .unwrap()
        .into_iter()
        .map(|s| s.token_hash)
        .collect();
    assert_eq!(left, ["ccdd03"]);
}

/// Delete all returns the count and empties the list.
pub async fn delete_all_sessions_returns_the_count(s: &impl FullStore) {
    let at = "2026-12-08T10:00:00Z";
    s.insert_web_session(&session("aa", at)).await.unwrap();
    s.insert_web_session(&session("bb", at)).await.unwrap();
    assert_eq!(s.delete_all_web_sessions().await.unwrap(), 2);
    assert!(s.list_web_sessions().await.unwrap().is_empty());
    assert_eq!(s.delete_all_web_sessions().await.unwrap(), 0);
}

/// Five concurrent failures on a store with credentials are all counted: the sixth
/// call sees failed == 6.
pub async fn concurrent_failures_are_all_counted(s: &impl FullStore) {
    creds(s, "hash", &[], "2026-12-08T10:00:00Z").await;
    let now = ts("2026-12-08T10:00:00Z");
    tokio::try_join!(
        s.record_web_failure(now, 100, 900),
        s.record_web_failure(now, 100, 900),
        s.record_web_failure(now, 100, 900),
        s.record_web_failure(now, 100, 900),
        s.record_web_failure(now, 100, 900),
    )
    .unwrap();
    let sixth = s.record_web_failure(now, 100, 900).await.unwrap();
    assert_eq!(sixth.failed, 6, "every concurrent failure was counted");
    assert_eq!(sixth.locked_until, None);
}

/// Two concurrent claims of the same step: exactly one wins.
pub async fn a_concurrent_claim_has_one_winner(s: &impl FullStore) {
    creds(s, "hash", &[], "2026-12-08T10:00:00Z").await;
    let (first, second) = tokio::try_join!(s.claim_totp_step(7), s.claim_totp_step(7)).unwrap();
    assert_ne!(first, second, "exactly one claim wins");
    assert_eq!(
        s.web_credentials()
            .await
            .unwrap()
            .expect("credentials")
            .last_totp_step,
        Some(7)
    );
}

/// A duplicate recovery hash in the list is a conflict: the old row and codes stay.
pub async fn duplicate_recovery_hashes_are_a_conflict(s: &impl FullStore) {
    creds(s, "hash", &["a", "b"], "2026-12-08T10:00:00Z").await;
    let err = s
        .put_web_credentials(
            "other",
            &["dup".to_string(), "dup".to_string()],
            ts("2026-12-08T11:00:00Z"),
        )
        .await
        .unwrap_err();
    assert!(matches!(err, StoreError::Conflict(_)), "{err:?}");
    let creds = s.web_credentials().await.unwrap().expect("credentials");
    assert_eq!(creds.password_hash, "hash", "the old row stays");
    assert_eq!(creds.updated_at, ts("2026-12-08T10:00:00Z"));
    assert_eq!(
        s.recovery_codes_left().await.unwrap(),
        2,
        "the old codes stay"
    );
}

/// Inserting a session whose hash already exists is a conflict: the first stays.
pub async fn insert_session_with_an_existing_hash_is_a_conflict(s: &impl FullStore) {
    let first = session("aa", "2026-12-08T10:00:00Z");
    s.insert_web_session(&first).await.unwrap();
    let err = s
        .insert_web_session(&session("aa", "2026-12-08T11:00:00Z"))
        .await
        .unwrap_err();
    assert!(matches!(err, StoreError::Conflict(_)), "{err:?}");
    assert_eq!(
        s.web_session("aa").await.unwrap(),
        Some(first),
        "the first stays"
    );
}

/// Replacing onto a hash that belongs to another session is a conflict and rolls back:
/// the old session and the other one both stay.
pub async fn replace_onto_an_existing_hash_is_a_conflict_and_keeps_the_old(s: &impl FullStore) {
    let aa = session("aa", "2026-12-08T10:00:00Z");
    let bb = session("bb", "2026-12-08T10:00:00Z");
    s.insert_web_session(&aa).await.unwrap();
    s.insert_web_session(&bb).await.unwrap();
    let err = s
        .replace_web_session("aa", &session("bb", "2026-12-08T11:00:00Z"))
        .await
        .unwrap_err();
    assert!(matches!(err, StoreError::Conflict(_)), "{err:?}");
    assert_eq!(
        s.web_session("aa").await.unwrap(),
        Some(aa),
        "the old stays"
    );
    assert_eq!(
        s.web_session("bb").await.unwrap(),
        Some(bb),
        "the other stays"
    );
}
