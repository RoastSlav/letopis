//! Expiry notices: at 14, 7 and 1 days before the consent ends, one notice each, the
//! smallest reached threshold first with the larger ones marked, and never an amount.
#![allow(clippy::expect_used, clippy::panic)]

mod common;

use std::collections::{HashMap, VecDeque};
use std::sync::Mutex;

use async_trait::async_trait;
use common::{store_with_connection, tx};
use jiff::Timestamp;
use jiff::tz::TimeZone;
use letopis_finance::provider::{
    Application, AuthRequest, AuthStart, Balance, Institution, Provider, ProviderAccount,
    ProviderError, SessionInfo, SessionStatus, TxPage, TxQuery, TxStatus,
};
use letopis_finance::store::Store;
use letopis_finance::sync::{Sink, SyncError, expiry_text, run_batch};
use sqlx::Row;

/// Answers each uid's scripted pages in order; balances are empty.
#[derive(Default)]
struct Scripted {
    pages: Mutex<HashMap<String, VecDeque<Result<TxPage, ProviderError>>>>,
}

impl Scripted {
    fn script(&self, uid: &str, pages: Vec<Result<TxPage, ProviderError>>) {
        self.pages
            .lock()
            .expect("lock")
            .insert(uid.to_owned(), pages.into());
    }
}

#[async_trait]
impl Provider for Scripted {
    async fn application(&self) -> Result<Application, ProviderError> {
        Err(ProviderError::Invalid("no".into()))
    }
    async fn aspsps(&self, _: &str) -> Result<Vec<Institution>, ProviderError> {
        Ok(vec![])
    }
    async fn start_auth(&self, _: AuthRequest) -> Result<AuthStart, ProviderError> {
        Err(ProviderError::Invalid("no".into()))
    }
    async fn create_session(&self, _: &str) -> Result<SessionInfo, ProviderError> {
        Err(ProviderError::Invalid("no".into()))
    }
    async fn session(&self, _: &str) -> Result<SessionStatus, ProviderError> {
        Err(ProviderError::Invalid("no".into()))
    }
    async fn delete_session(&self, _: &str) -> Result<(), ProviderError> {
        Ok(())
    }
    async fn account_details(&self, uid: &str) -> Result<ProviderAccount, ProviderError> {
        Ok(common::empty_account(uid))
    }
    async fn balances(&self, _: &str) -> Result<Vec<Balance>, ProviderError> {
        Ok(vec![])
    }
    async fn transactions(&self, uid: &str, _: TxQuery) -> Result<TxPage, ProviderError> {
        self.pages
            .lock()
            .expect("lock")
            .get_mut(uid)
            .and_then(VecDeque::pop_front)
            .unwrap_or_else(|| Err(ProviderError::Invalid("no page scripted".into())))
    }
}

/// Records the notices it was given.
#[derive(Default)]
struct Rec {
    notices: Mutex<Vec<String>>,
}

#[async_trait]
impl Sink for Rec {
    async fn send(&self, text: &str) -> Result<bool, SyncError> {
        self.notices.lock().expect("lock").push(text.to_owned());
        Ok(true)
    }
    fn record(&self) -> bool {
        true
    }
}

fn at(s: &str) -> Timestamp {
    s.parse().expect("time")
}

fn empty() -> Result<TxPage, ProviderError> {
    Ok(TxPage {
        transactions: vec![],
        continuation_key: None,
    })
}

async fn set_valid_until(store: &Store, v: &str) {
    sqlx::query("UPDATE connections SET valid_until = ?")
        .bind(v)
        .execute(store.pool())
        .await
        .expect("update");
}

/// The (14, 7, 1) flags of the connection.
async fn notified(store: &Store) -> (i64, i64, i64) {
    let r =
        sqlx::query("SELECT notified_14 AS a, notified_7 AS b, notified_1 AS c FROM connections")
            .fetch_one(store.pool())
            .await
            .expect("flags");
    (r.get("a"), r.get("b"), r.get("c"))
}

async fn batch(store: &Store, p: &Scripted, now: &str, sink: &Rec) -> usize {
    let out = run_batch(
        store,
        p,
        at(now),
        &TimeZone::UTC,
        u32::MAX,
        None,
        sink,
        None,
    )
    .await
    .expect("batch");
    assert_eq!(out.attempted, 2);
    sink.notices.lock().expect("lock").len()
}

#[tokio::test]
async fn notices_fire_at_14_7_and_1_days_once_each() {
    let (_d, store, _conn, _ids) = store_with_connection("Test Bank").await;
    let p = Scripted::default();
    for uid in ["u1", "u2"] {
        p.script(uid, vec![empty()]);
    }
    let sink = Rec::default();
    set_valid_until(&store, "2027-01-03T10:00:00Z").await;
    assert_eq!(batch(&store, &p, "2026-12-20T10:00:00Z", &sink).await, 1);
    assert_eq!(
        sink.notices.lock().expect("lock")[0],
        expiry_text("Test Bank", "2027-01-03".parse().expect("date"))
    );
    assert_eq!(notified(&store).await, (1, 0, 0));
    // The same threshold again: nothing new.
    assert_eq!(batch(&store, &p, "2026-12-20T12:00:00Z", &sink).await, 1);
    set_valid_until(&store, "2026-12-27T10:00:00Z").await;
    assert_eq!(batch(&store, &p, "2026-12-21T10:00:00Z", &sink).await, 2);
    assert_eq!(
        sink.notices.lock().expect("lock")[1],
        expiry_text("Test Bank", "2026-12-27".parse().expect("date"))
    );
    assert_eq!(notified(&store).await, (1, 1, 0));
    set_valid_until(&store, "2026-12-22T10:00:00Z").await;
    assert_eq!(batch(&store, &p, "2026-12-21T12:00:00Z", &sink).await, 3);
    assert_eq!(
        sink.notices.lock().expect("lock")[2],
        expiry_text("Test Bank", "2026-12-22".parse().expect("date"))
    );
    assert_eq!(notified(&store).await, (1, 1, 1));
    assert_eq!(batch(&store, &p, "2026-12-22T12:00:00Z", &sink).await, 3);
}

#[tokio::test]
async fn only_the_smallest_reached_threshold_is_sent_and_the_larger_ones_marked() {
    let (_d, store, _conn, _ids) = store_with_connection("Test Bank").await;
    let p = Scripted::default();
    for uid in ["u1", "u2"] {
        p.script(uid, vec![empty()]);
    }
    let sink = Rec::default();
    // Five days out: the 7-day notice is the smallest reached; 14 is marked too.
    set_valid_until(&store, "2026-12-25T10:00:00Z").await;
    assert_eq!(batch(&store, &p, "2026-12-20T10:00:00Z", &sink).await, 1);
    assert_eq!(
        sink.notices.lock().expect("lock")[0],
        expiry_text("Test Bank", "2026-12-25".parse().expect("date"))
    );
    assert_eq!(notified(&store).await, (1, 1, 0));
    assert_eq!(batch(&store, &p, "2026-12-20T12:00:00Z", &sink).await, 1);
    // One day out: the 1-day notice goes now.
    set_valid_until(&store, "2026-12-21T10:00:00Z").await;
    assert_eq!(batch(&store, &p, "2026-12-20T13:00:00Z", &sink).await, 2);
    assert_eq!(
        sink.notices.lock().expect("lock")[1],
        expiry_text("Test Bank", "2026-12-21".parse().expect("date"))
    );
    assert_eq!(notified(&store).await, (1, 1, 1));
}

#[tokio::test]
async fn a_notice_carries_no_digits_of_an_amount() {
    let (_d, store, _conn, _ids) = store_with_connection("Test Bank").await;
    let p = Scripted::default();
    let rent = tx(
        Some("r1"),
        TxStatus::Booked,
        "2026-12-01",
        "983.42",
        Some("Landlord"),
        "rent",
    );
    p.script(
        "u1",
        vec![Ok(TxPage {
            transactions: vec![rent],
            continuation_key: None,
        })],
    );
    p.script("u2", vec![empty()]);
    let sink = Rec::default();
    // Seed the amount first (no consent end known yet, so no notice).
    let _ = batch(&store, &p, "2026-12-20T09:00:00Z", &sink).await;
    assert!(sink.notices.lock().expect("lock").is_empty());
    set_valid_until(&store, "2026-12-27T10:00:00Z").await;
    assert_eq!(batch(&store, &p, "2026-12-20T10:00:00Z", &sink).await, 1);
    let notice = sink.notices.lock().expect("lock")[0].clone();
    assert_eq!(
        notice,
        expiry_text("Test Bank", "2026-12-27".parse().expect("date"))
    );
    for part in ["983.42", "983", "42"] {
        assert!(
            !notice.contains(part),
            "notice carries an amount digit: {notice}"
        );
    }
}

#[tokio::test]
async fn an_ended_consent_gets_no_expiry_notice() {
    let (_d, store, _conn, _ids) = store_with_connection("Test Bank").await;
    let p = Scripted::default();
    for uid in ["u1", "u2"] {
        p.script(uid, vec![empty()]);
    }
    let sink = Rec::default();
    // The consent ended yesterday; the 1-day notice was never sent: nothing goes out, the
    // re-login path is for that.
    set_valid_until(&store, "2026-12-19T10:00:00Z").await;
    assert_eq!(batch(&store, &p, "2026-12-20T10:00:00Z", &sink).await, 0);
    assert!(sink.notices.lock().expect("lock").is_empty());
    assert_eq!(notified(&store).await, (0, 0, 0));
}
