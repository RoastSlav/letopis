//! The stale-key restart: rows the abandoned pass counted are counted once, not twice.
#![allow(clippy::expect_used, clippy::panic)]

mod common;

use std::collections::VecDeque;
use std::sync::Mutex;

use async_trait::async_trait;
use common::{store_with_account, tx};
use jiff::tz::TimeZone;
use letopis_finance::provider::{
    Application, AuthRequest, AuthStart, Balance, Institution, Provider, ProviderAccount,
    ProviderError, ProviderTransaction, SessionInfo, SessionStatus, TxPage, TxQuery, TxStatus,
};
use letopis_finance::store::Store;
use letopis_finance::sync::sync_account;

/// Answers the scripted pages in order; balances are empty.
#[derive(Default)]
struct Scripted {
    pages: Mutex<VecDeque<Result<TxPage, ProviderError>>>,
}

impl Scripted {
    fn script(&self, pages: Vec<Result<TxPage, ProviderError>>) {
        *self.pages.lock().expect("lock") = pages.into();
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
    async fn transactions(&self, _: &str, _: TxQuery) -> Result<TxPage, ProviderError> {
        self.pages
            .lock()
            .expect("lock")
            .pop_front()
            .unwrap_or_else(|| Err(ProviderError::Invalid("no page scripted".into())))
    }
}

fn booked(reference: &str, date: &str) -> ProviderTransaction {
    tx(
        Some(reference),
        TxStatus::Booked,
        date,
        "-5.00",
        Some("Shop"),
        reference,
    )
}

fn page(txs: Vec<ProviderTransaction>, key: Option<&str>) -> Result<TxPage, ProviderError> {
    Ok(TxPage {
        transactions: txs,
        continuation_key: key.map(str::to_owned),
    })
}

async fn run(
    p: &Scripted,
    store: &Store,
    acc: &str,
    now: &str,
) -> Result<letopis_finance::sync::SyncReport, String> {
    sync_account(
        store,
        p,
        acc,
        "u1",
        now.parse().expect("time"),
        &TimeZone::UTC,
    )
    .await
    .map_err(|e| e.to_string())
}

#[tokio::test]
async fn a_stale_key_restart_counts_a_known_row_once() {
    let (_d, store, acc) = store_with_account().await;
    let p = Scripted::default();
    // The first walk stores row x and completes.
    p.script(vec![page(vec![booked("x", "2026-12-01")], None)]);
    run(&p, &store, &acc, "2026-12-19T10:00:00Z")
        .await
        .expect("first walk");
    // The next walk re-serves x (unchanged), then a stale key, then the restart re-serves
    // x and a new row y: x must count as unchanged once, y once as new.
    p.script(vec![
        page(vec![booked("x", "2026-12-01")], Some("k1")),
        Err(ProviderError::WrongContinuation),
        page(
            vec![booked("x", "2026-12-01"), booked("y", "2026-12-02")],
            None,
        ),
    ]);
    let r = run(&p, &store, &acc, "2026-12-20T10:00:00Z")
        .await
        .expect("restart");
    assert_eq!(
        (r.counts.new, r.counts.updated, r.counts.unchanged),
        (1, 0, 1),
        "the restart must not count x again"
    );
}
