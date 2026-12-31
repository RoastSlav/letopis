//! Storing a page of transactions: identity, insert, update, raw payloads.
//!
//! A row with a bank `entry_reference` is identified by `(account, entry_reference)` and has
//! no fingerprint. Any other row is identified by a fingerprint of its content plus its
//! occurrence: the index among identical rows seen in the same walk.

use std::collections::HashMap;

use jiff::Timestamp;
use jiff::civil::Date;
use rust_decimal::Decimal;
use sha2::{Digest, Sha256};
use sqlx::{Row, SqliteConnection};

use super::reconcile::supersede_pending;
use crate::provider::{ProviderTransaction, TxStatus};
use crate::store::{StoreError, new_id};

/// What one page (or a whole walk) did to the stored rows.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Counts {
    /// Rows stored for the first time.
    pub new: u32,
    /// Stored rows whose status, amount or description changed.
    pub updated: u32,
    /// Stored rows seen again as they were.
    pub unchanged: u32,
    /// The ids of the rows first seen, in the order they came.
    pub new_ids: Vec<String>,
}

impl Counts {
    /// Adds another page's counts.
    pub fn add(&mut self, other: Counts) {
        self.new += other.new;
        self.updated += other.updated;
        self.unchanged += other.unchanged;
        self.new_ids.extend(other.new_ids);
    }
}

/// The occurrences handed out so far in one walk, per fingerprint. When a walk resumes, a
/// fingerprint's first use is seeded with the rows the earlier part of the walk stored.
#[derive(Debug, Default)]
pub struct Seen {
    next: HashMap<String, i64>,
    /// When the walk began, if it is a resumed one (rows touched since then were counted).
    resumed_from: Option<Timestamp>,
}

impl Seen {
    /// A fresh walk's counters; `resumed_from` is the walk's start when it is a resumed one.
    pub fn new(resumed_from: Option<Timestamp>) -> Self {
        Self {
            next: HashMap::new(),
            resumed_from,
        }
    }
}

/// Trim, collapse runs of whitespace to one space, lowercase.
pub fn normalise(text: &str) -> String {
    text.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

/// The date a row counts under: booking date, else value date, else transaction date.
pub(super) fn row_date(t: &ProviderTransaction) -> Option<Date> {
    t.booking_date.or(t.value_date).or(t.transaction_date)
}

/// The content fingerprint of a row that has no bank reference.
pub fn fingerprint(account_id: &str, t: &ProviderTransaction) -> String {
    let date = row_date(t).map(|d| d.to_string()).unwrap_or_default();
    let counterparty = t.counterparty.as_deref().map(normalise).unwrap_or_default();
    let text = format!(
        "{account_id}|{date}|{}|{}|{counterparty}|{}",
        t.amount.normalize(),
        t.currency,
        normalise(&t.description)
    );
    hex::encode(Sha256::digest(text.as_bytes()))
}

fn status_word(s: TxStatus) -> &'static str {
    match s {
        TxStatus::Booked => "booked",
        TxStatus::Pending => "pending",
        TxStatus::Other => "other",
    }
}

fn opt_date(d: Option<Date>) -> Option<String> {
    d.map(|d| d.to_string())
}

/// Stores one raw payload and returns its id.
pub(super) async fn store_raw(
    conn: &mut SqliteConnection,
    account_id: &str,
    kind: &str,
    provider_id: Option<&str>,
    payload: &serde_json::Value,
    now: Timestamp,
    run_id: &str,
) -> Result<String, StoreError> {
    let id = new_id()?;
    sqlx::query(
        "INSERT INTO raw_records (id, account_id, kind, provider_id, payload, received_at, \
         run_id) VALUES (?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(&id)
    .bind(account_id)
    .bind(kind)
    .bind(provider_id)
    .bind(payload.to_string())
    .bind(now.to_string())
    .bind(run_id)
    .execute(conn)
    .await?;
    Ok(id)
}

/// Rows of this fingerprint already touched since `since`, i.e. counted by the earlier part
/// of a resumed walk.
async fn already_counted(
    conn: &mut SqliteConnection,
    account_id: &str,
    fingerprint: &str,
    since: Timestamp,
) -> Result<i64, StoreError> {
    let rows =
        sqlx::query("SELECT last_seen FROM transactions WHERE account_id = ? AND fingerprint = ?")
            .bind(account_id)
            .bind(fingerprint)
            .fetch_all(conn)
            .await?;
    let mut n = 0;
    for r in &rows {
        let seen: String = r.try_get("last_seen")?;
        if seen.parse::<Timestamp>().is_ok_and(|t| t >= since) {
            n += 1;
        }
    }
    Ok(n)
}

struct Existing {
    id: String,
    status: String,
    amount: String,
    description: Option<String>,
}

async fn find_existing(
    conn: &mut SqliteConnection,
    account_id: &str,
    t: &ProviderTransaction,
    seen: &mut Seen,
) -> Result<(Option<Existing>, Option<(String, i64)>), StoreError> {
    let (row, key) = if let Some(reference) = &t.entry_reference {
        let row = sqlx::query(
            "SELECT id, status, amount, description FROM transactions \
             WHERE account_id = ? AND entry_reference = ?",
        )
        .bind(account_id)
        .bind(reference)
        .fetch_optional(&mut *conn)
        .await?;
        (row, None)
    } else {
        let fp = fingerprint(account_id, t);
        if !seen.next.contains_key(&fp) {
            let seed = match seen.resumed_from {
                Some(since) => already_counted(conn, account_id, &fp, since).await?,
                None => 0,
            };
            seen.next.insert(fp.clone(), seed);
        }
        let slot = seen.next.entry(fp.clone()).or_insert(0);
        let occurrence = *slot;
        *slot += 1;
        let row = sqlx::query(
            "SELECT id, status, amount, description FROM transactions \
             WHERE account_id = ? AND fingerprint = ? AND occurrence = ?",
        )
        .bind(account_id)
        .bind(&fp)
        .bind(occurrence)
        .fetch_optional(&mut *conn)
        .await?;
        (row, Some((fp, occurrence)))
    };
    let existing = match row {
        Some(r) => Some(Existing {
            id: r.try_get("id")?,
            status: r.try_get("status")?,
            amount: r.try_get("amount")?,
            description: r.try_get("description")?,
        }),
        None => None,
    };
    Ok((existing, key))
}

/// Stores one page inside the caller's transaction: new rows are inserted (with their raw
/// payload), known rows get `last_seen` and, when status, amount or description changed,
/// their new values and a new raw payload. A new booked row supersedes its pending twin.
pub async fn ingest_page(
    conn: &mut SqliteConnection,
    account_id: &str,
    run_id: &str,
    page: &[ProviderTransaction],
    seen: &mut Seen,
    now: Timestamp,
) -> Result<Counts, StoreError> {
    let mut counts = Counts::default();
    for t in page {
        let (existing, key) = find_existing(conn, account_id, t, seen).await?;
        let status = status_word(t.status);
        match existing {
            None => {
                let id = new_id()?;
                let raw = store_raw(
                    conn,
                    account_id,
                    "transaction",
                    t.entry_reference.as_deref(),
                    &t.raw,
                    now,
                    run_id,
                )
                .await?;
                let (fp, occurrence) = match key {
                    Some((fp, occ)) => (Some(fp), Some(occ)),
                    None => (None, None),
                };
                sqlx::query(
                    "INSERT INTO transactions (id, account_id, amount, currency, status, \
                     booking_date, value_date, transaction_date, counterparty, \
                     counterparty_iban_hash, description, entry_reference, fingerprint, \
                     occurrence, first_seen, last_seen, raw_id) \
                     VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
                )
                .bind(&id)
                .bind(account_id)
                .bind(t.amount.to_string())
                .bind(&t.currency)
                .bind(status)
                .bind(opt_date(t.booking_date))
                .bind(opt_date(t.value_date))
                .bind(opt_date(t.transaction_date))
                .bind(&t.counterparty)
                .bind(&t.counterparty_iban_hash)
                .bind(&t.description)
                .bind(&t.entry_reference)
                .bind(fp)
                .bind(occurrence)
                .bind(now.to_string())
                .bind(now.to_string())
                .bind(raw)
                .execute(&mut *conn)
                .await?;
                if t.status == TxStatus::Booked {
                    supersede_pending(conn, account_id, &id, t).await?;
                }
                counts.new += 1;
                counts.new_ids.push(id);
            }
            Some(old) => {
                // A known row that turns booked is the same row, not a new booked entry, so
                // it has no pending twin to supersede (that is for rows first seen booked).
                let same_amount = old.amount.parse::<Decimal>().is_ok_and(|a| a == t.amount);
                let changed = old.status != status
                    || !same_amount
                    || old.description.as_deref() != Some(t.description.as_str());
                if changed {
                    let raw = store_raw(
                        conn,
                        account_id,
                        "transaction",
                        t.entry_reference.as_deref(),
                        &t.raw,
                        now,
                        run_id,
                    )
                    .await?;
                    sqlx::query(
                        "UPDATE transactions SET amount = ?, currency = ?, status = ?, \
                         booking_date = ?, value_date = ?, transaction_date = ?, \
                         counterparty = ?, counterparty_iban_hash = ?, description = ?, \
                         last_seen = ?, raw_id = ? WHERE id = ?",
                    )
                    .bind(t.amount.to_string())
                    .bind(&t.currency)
                    .bind(status)
                    .bind(opt_date(t.booking_date))
                    .bind(opt_date(t.value_date))
                    .bind(opt_date(t.transaction_date))
                    .bind(&t.counterparty)
                    .bind(&t.counterparty_iban_hash)
                    .bind(&t.description)
                    .bind(now.to_string())
                    .bind(raw)
                    .bind(&old.id)
                    .execute(&mut *conn)
                    .await?;
                    counts.updated += 1;
                } else {
                    sqlx::query("UPDATE transactions SET last_seen = ? WHERE id = ?")
                        .bind(now.to_string())
                        .bind(&old.id)
                        .execute(&mut *conn)
                        .await?;
                    counts.unchanged += 1;
                }
            }
        }
    }
    Ok(counts)
}
