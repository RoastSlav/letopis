//! Keeping pending and booked rows honest: a booked row supersedes its pending twin, and a
//! pending row the bank stopped returning becomes `other`. Nothing is deleted.

use jiff::Timestamp;
use jiff::civil::Date;
use rust_decimal::Decimal;
use sqlx::{Row, SqliteConnection};

use super::ingest::{normalise, row_date};
use crate::provider::ProviderTransaction;
use crate::store::StoreError;

/// A pending row and its booked twin must be this many days apart at most.
const TWIN_DAYS: i32 = 5;

fn parse_date(text: Option<String>) -> Option<Date> {
    text.and_then(|s| s.parse().ok())
}

/// The date of a stored row: booking, else value, else transaction date.
fn stored_date(r: &sqlx::sqlite::SqliteRow) -> Result<Option<Date>, StoreError> {
    for col in ["booking_date", "value_date", "transaction_date"] {
        let d = parse_date(r.try_get(col)?);
        if d.is_some() {
            return Ok(d);
        }
    }
    Ok(None)
}

/// Marks the pending row that the new booked row `booked_id` settles as superseded by it:
/// same account, amount and currency, dates within five days, and the same counterparty when
/// both have one. The closest pending row wins.
pub(super) async fn supersede_pending(
    conn: &mut SqliteConnection,
    account_id: &str,
    booked_id: &str,
    booked: &ProviderTransaction,
) -> Result<(), StoreError> {
    let Some(booked_date) = row_date(booked) else {
        return Ok(());
    };
    let rows = sqlx::query(
        "SELECT id, amount, counterparty, booking_date, value_date, transaction_date \
         FROM transactions WHERE account_id = ? AND currency = ? AND status = 'pending' \
         AND superseded_by IS NULL AND id != ?",
    )
    .bind(account_id)
    .bind(&booked.currency)
    .bind(booked_id)
    .fetch_all(&mut *conn)
    .await?;
    let booked_party = booked.counterparty.as_deref().map(normalise);
    let mut best: Option<(i64, String)> = None;
    for r in &rows {
        let amount: String = r.try_get("amount")?;
        if !amount.parse::<Decimal>().is_ok_and(|a| a == booked.amount) {
            continue;
        }
        let party: Option<String> = r.try_get("counterparty")?;
        let party = party.as_deref().map(normalise);
        if let (Some(a), Some(b)) = (&party, &booked_party)
            && a != b
        {
            continue;
        }
        let Some(date) = stored_date(r)? else {
            continue;
        };
        let apart = (booked_date
            .since(date)
            .map_or(i64::MAX, |s| i64::from(s.get_days())))
        .abs();
        if apart > i64::from(TWIN_DAYS) {
            continue;
        }
        if best.as_ref().is_none_or(|(d, _)| apart < *d) {
            best = Some((apart, r.try_get("id")?));
        }
    }
    if let Some((_, pending_id)) = best {
        sqlx::query("UPDATE transactions SET superseded_by = ? WHERE id = ?")
            .bind(booked_id)
            .bind(pending_id)
            .execute(conn)
            .await?;
    }
    Ok(())
}

/// After a completed walk: pending rows that this walk (which began at `walk_started`) did
/// not return, whose date lies inside the walk's window (`date_from` and later) and is on or
/// before `cutoff` (ten days before the fetch day), become `other`. Superseded rows stay as
/// they are. Returns how many rows changed.
pub async fn age_out_pending(
    conn: &mut SqliteConnection,
    account_id: &str,
    walk_started: Timestamp,
    date_from: Option<Date>,
    cutoff: Date,
) -> Result<u64, StoreError> {
    let rows = sqlx::query(
        "SELECT id, last_seen, booking_date, value_date, transaction_date FROM transactions \
         WHERE account_id = ? AND status = 'pending' AND superseded_by IS NULL",
    )
    .bind(account_id)
    .fetch_all(&mut *conn)
    .await?;
    let mut changed = 0;
    for r in &rows {
        let last_seen: String = r.try_get("last_seen")?;
        let unseen = last_seen
            .parse::<Timestamp>()
            .is_ok_and(|t| t < walk_started);
        let Some(date) = stored_date(r)? else {
            continue;
        };
        if unseen && date <= cutoff && date_from.is_none_or(|from| date >= from) {
            let id: String = r.try_get("id")?;
            sqlx::query("UPDATE transactions SET status = 'other' WHERE id = ?")
                .bind(id)
                .execute(&mut *conn)
                .await?;
            changed += 1;
        }
    }
    Ok(changed)
}
