//! The money-in step: after a completed walk, booked credits become captures the normal
//! filing reads, so a wait on "more money" can come back on its own. The first backfill
//! makes no captures; a row is captured once (`in:<id>` keeps retries idempotent) and at
//! most [`MAX_PER_RUN`] go one by one — the rest fold into one capture.

use async_trait::async_trait;
use jiff::Timestamp;
use jiff::tz::TimeZone;
use letopis_plugin_sdk::HostHandle;
use letopis_plugin_sdk::protocol::LogLevel;
use rust_decimal::Decimal;
use sqlx::{Row, SqlitePool};

use super::run::SyncError;
use crate::config::Config;
use crate::store::Store;
use crate::tools::{clean_text, money};

/// The most individual captures one account's run sends; the rest fold into one.
pub const MAX_PER_RUN: usize = 5;

/// The plugin's port on the host's `capture.add`.
#[async_trait]
pub trait Captures: Send + Sync {
    /// One `capture.add`. `Ok(true)` when the host took it (added or duplicate);
    /// `Ok(false)` when it could not be sent: the row stays pending for the next run.
    async fn capture(
        &self,
        key: &str,
        text: &str,
        said_at: Option<Timestamp>,
    ) -> Result<bool, SyncError>;
}

/// The host port over the plugin's handle: a failure is logged and reported as not sent.
pub struct HostCaptures {
    host: HostHandle,
}

impl HostCaptures {
    /// A port over `host`.
    pub fn new(host: HostHandle) -> Self {
        Self { host }
    }
}

#[async_trait]
impl Captures for HostCaptures {
    async fn capture(
        &self,
        key: &str,
        text: &str,
        said_at: Option<Timestamp>,
    ) -> Result<bool, SyncError> {
        match self.host.capture(key, text, said_at).await {
            Ok(_) => Ok(true),
            Err(e) => {
                self.host.log(
                    LogLevel::Warn,
                    &format!("a money-in capture could not be sent: {e}"),
                );
                Ok(false)
            }
        }
    }
}

/// What the step needs: the user's minimum and the host port.
pub struct MoneyIn<'a> {
    /// The smallest credit captured (`money_in_min`), in the transaction's currency.
    pub min: Decimal,
    /// The host's `capture.add` port.
    pub captures: &'a dyn Captures,
}

/// The step's input from the plugin's config and the host port; `None` when the user
/// turned the step off (`money_in_captures = false`) or no host is wired.
pub fn from_config<'a>(config: &Config, captures: &'a Option<HostCaptures>) -> Option<MoneyIn<'a>> {
    if !config.money_in_captures {
        return None;
    }
    Some(MoneyIn {
        min: config.money_in_min,
        captures: captures.as_ref()?,
    })
}

/// A stored row the step works on.
struct CaptureRow {
    id: String,
    amount: Decimal,
    currency: String,
    counterparty: Option<String>,
    /// The row's date (booking, else transaction, else value), as stored.
    date: Option<String>,
}

/// The columns every row query selects.
const ROW_COLUMNS: &str = "t.id, t.amount, t.currency, t.counterparty, \
     COALESCE(t.booking_date, t.transaction_date, t.value_date) AS date";

/// The rows of one account awaiting the host, oldest first by when they were seen.
async fn load_rows(pool: &SqlitePool, account_id: &str) -> Result<Vec<CaptureRow>, SyncError> {
    let mut qb = sqlx::QueryBuilder::new("SELECT ");
    qb.push(ROW_COLUMNS);
    qb.push(" FROM transactions t WHERE t.account_id = ");
    qb.push_bind(account_id);
    qb.push(
        " AND t.money_in_state = 'pending' AND t.superseded_by IS NULL \
           ORDER BY t.first_seen, t.rowid",
    );
    let rows = qb.build().fetch_all(pool).await?;
    let mut out = Vec::new();
    for r in &rows {
        let amount: String = r.try_get("amount")?;
        // Amounts are stored `Decimal` text; one that cannot be read is left for the
        // next run rather than captured with a wrong amount.
        let Ok(amount) = amount.parse::<Decimal>() else {
            continue;
        };
        out.push(CaptureRow {
            id: r.try_get("id")?,
            amount,
            currency: r.try_get("currency")?,
            counterparty: r.try_get("counterparty")?,
            date: r.try_get("date")?,
        });
    }
    Ok(out)
}

/// The account the step captures for: its name (label, else the bank's) and whether it
/// counts for spending. `None` when the account is gone.
async fn account(store: &Store, account_id: &str) -> Result<Option<(String, bool)>, SyncError> {
    let row = sqlx::query("SELECT label, name, include_spending FROM accounts WHERE id = ?")
        .bind(account_id)
        .fetch_optional(store.pool())
        .await?;
    let Some(r) = row else {
        return Ok(None);
    };
    let label: Option<String> = r.try_get("label")?;
    let name: String = r.try_get("name")?;
    let include_spending: i64 = r.try_get("include_spending")?;
    Ok(Some((label.unwrap_or(name), include_spending != 0)))
}

/// Marks the run's new rows that qualify (`booked`, positive, not a transfer, at least
/// `min`) as pending for the host.
async fn mark_pending(
    store: &Store,
    account_id: &str,
    new_ids: &[String],
    min: Decimal,
) -> Result<(), SyncError> {
    if new_ids.is_empty() {
        return Ok(());
    }
    let mut qb = sqlx::QueryBuilder::new("SELECT ");
    qb.push(ROW_COLUMNS);
    qb.push(", t.status, t.transfer FROM transactions t WHERE t.account_id = ");
    qb.push_bind(account_id);
    qb.push(" AND t.money_in_state = '' AND t.superseded_by IS NULL AND t.id IN (");
    for (i, id) in new_ids.iter().enumerate() {
        if i > 0 {
            qb.push(", ");
        }
        qb.push_bind(id.as_str());
    }
    qb.push(")");
    let rows = qb.build().fetch_all(store.pool()).await?;
    for r in &rows {
        let status: String = r.try_get("status")?;
        let transfer: i64 = r.try_get("transfer")?;
        if status != "booked" || transfer != 0 {
            continue;
        }
        let amount: String = r.try_get("amount")?;
        let Ok(amount) = amount.parse::<Decimal>() else {
            continue;
        };
        if amount <= Decimal::ZERO || amount < min {
            continue;
        }
        let id: String = r.try_get("id")?;
        sqlx::query("UPDATE transactions SET money_in_state = 'pending' WHERE id = ?")
            .bind(&id)
            .execute(store.pool())
            .await?;
    }
    Ok(())
}

/// Records that the host took the capture of these rows.
async fn mark_sent(store: &Store, ids: &[&str]) -> Result<(), SyncError> {
    for id in ids {
        sqlx::query("UPDATE transactions SET money_in_state = 'sent' WHERE id = ?")
            .bind(id)
            .execute(store.pool())
            .await?;
    }
    Ok(())
}

/// One capture's text: `Money came in: <amount> <currency> from <counterparty or
/// 'unknown'> to <account> on <booking date>.` The counterparty and the account name go
/// through the tools' cleaner, never interpreted.
fn capture_text(row: &CaptureRow, display: &str) -> String {
    let party = row
        .counterparty
        .as_deref()
        .map(clean_text)
        .filter(|t| !t.is_empty())
        .unwrap_or_else(|| "unknown".to_string());
    let mut text = format!(
        "Money came in: {} from {} to {}",
        money(row.amount, &row.currency),
        party,
        display
    );
    match row.date.as_deref() {
        Some(date) => text.push_str(&format!(" on {date}.")),
        None => text.push('.'),
    }
    text
}

/// The per-currency totals of the rows that fold into one capture.
fn totals(rows: &[CaptureRow]) -> String {
    let mut sums: Vec<(String, Decimal)> = Vec::new();
    for row in rows {
        match sums.iter_mut().find(|(c, _)| *c == row.currency) {
            Some((_, sum)) => *sum += row.amount,
            None => sums.push((row.currency.clone(), row.amount)),
        }
    }
    sums.iter()
        .map(|(currency, sum)| money(*sum, currency))
        .collect::<Vec<_>>()
        .join(", ")
}

/// 12:00 on the row's date in the plugin's zone, when the row has a date.
fn said_at(row: &CaptureRow, tz: &TimeZone) -> Result<Option<Timestamp>, SyncError> {
    let Some(date) = row
        .date
        .as_deref()
        .and_then(|d| d.parse::<jiff::civil::Date>().ok())
    else {
        return Ok(None);
    };
    Ok(Some(
        date.at(12, 0, 0, 0)
            .to_zoned_datetime(tz.clone())?
            .timestamp(),
    ))
}

/// Runs the step for one account's completed run: the qualifying new rows become pending,
/// then the account's pending rows are captured — at most [`MAX_PER_RUN`] one by one, the
/// rest in one capture — and marked `sent` once the host took them. Rows whose capture
/// could not be sent stay pending for the next run. Returns how many captures the host
/// took.
pub async fn run(
    store: &Store,
    account_id: &str,
    new_ids: &[String],
    money: &MoneyIn<'_>,
    tz: &TimeZone,
) -> Result<usize, SyncError> {
    let Some((name, include_spending)) = account(store, account_id).await? else {
        return Ok(0);
    };
    if !include_spending {
        return Ok(0);
    }
    let display = clean_text(&name);
    mark_pending(store, account_id, new_ids, money.min).await?;
    let rows = load_rows(store.pool(), account_id).await?;
    let mut taken = 0;
    let mut tail = None;
    for (i, row) in rows.iter().enumerate() {
        if i >= MAX_PER_RUN {
            tail = Some(&rows[i..]);
            break;
        }
        let text = capture_text(row, &display);
        let at = said_at(row, tz)?;
        if money
            .captures
            .capture(&format!("in:{}", row.id), &text, at)
            .await?
        {
            mark_sent(store, &[&row.id]).await?;
            taken += 1;
        }
    }
    if let Some(rest) = tail {
        // The key names the set it covers, so a retry of the same set is one capture.
        let key = format!("in-more:{}:{}", rest.len(), rest[0].id);
        let noun = if rest.len() == 1 {
            "payment"
        } else {
            "payments"
        };
        let text = format!("{} more {} came in: {}", rest.len(), noun, totals(rest));
        if money.captures.capture(&key, &text, None).await? {
            let ids: Vec<&str> = rest.iter().map(|r| r.id.as_str()).collect();
            mark_sent(store, &ids).await?;
            taken += 1;
        }
    }
    Ok(taken)
}
