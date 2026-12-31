//! The coverage footer: what every tool answer says about what it covers. The footer is built
//! from the stored data itself (dates, currencies, sync state), never from the arguments.

use std::collections::{HashMap, HashSet};

use jiff::civil::Date;
use sqlx::{Row, SqlitePool};

use super::{Account, clean_display};
use crate::store::StoreError;

/// How pending rows are treated in an answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pending {
    /// Pending rows are included and marked.
    Marked,
    /// Pending rows are not part of the answer.
    Excluded,
}

impl Pending {
    /// The word the footer uses.
    pub fn word(self) -> &'static str {
        match self {
            Self::Marked => "marked",
            Self::Excluded => "excluded",
        }
    }
}

/// What one account's `sync_state` row says about its sync.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyncNote {
    /// Whether the account's first walk over the data finished.
    pub backfilled: bool,
    /// Until when the account's stored data is covered, as stored.
    pub covered_until: Option<String>,
    /// When the account last synced successfully, as stored.
    pub last_success: Option<String>,
}

/// What a tool answer covers; rendered as one footer line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Footer {
    /// The accounts the answer covers, in display order.
    pub labels: Vec<String>,
    /// The first and last stored date over those accounts' rows.
    pub range: Option<(String, String)>,
    /// How pending rows are treated.
    pub pending: Pending,
    /// The currencies the covered data is in (never converted).
    pub currencies: Vec<String>,
    /// The oldest `last_success` over the covered accounts, as stored.
    pub data_as_of: Option<String>,
    /// The accounts whose data does not reach the answer ([`gaps`]), in the accounts' order.
    pub gaps: Vec<String>,
    /// Own-transfer rows the answer leaves out (`totals` counts them; a listing shows them).
    pub transfers: usize,
}

impl Footer {
    /// The footer line: kept in every answer, even when rows are dropped for size. When
    /// there are coverage gaps, a `gaps:` line follows the footer line. When the joined
    /// account labels grow past 1000 characters, the accounts part collapses to
    /// `N accounts` (N = the number of labels); the rest of the line is unchanged.
    pub fn text(&self) -> String {
        let range = match &self.range {
            Some((first, last)) => format!("{first}–{last}"),
            None => "none".to_string(),
        };
        let as_of = self
            .data_as_of
            .clone()
            .unwrap_or_else(|| "never synced".into());
        let joined = join(&self.labels);
        let accounts = if joined.chars().count() > 1000 {
            format!("{} accounts", self.labels.len())
        } else {
            joined
        };
        let mut text = format!(
            "accounts: {accounts} · range: {range} · pending: {} · currencies: {} (not converted) · data as of {as_of}",
            self.pending.word(),
            join(&self.currencies),
        );
        if self.transfers > 0 {
            text.push_str(&format!(" · own transfers excluded ({})", self.transfers));
        }
        if !self.gaps.is_empty() {
            text.push_str("\ngaps: ");
            text.push_str(&self.gaps.join(" · "));
        }
        text
    }
}

fn join(items: &[String]) -> String {
    if items.is_empty() {
        "none".to_string()
    } else {
        items.join(", ")
    }
}

/// The account's coverage note: the "data as of" date, or why there is none.
pub fn note(sync: Option<&SyncNote>, has_transactions: bool) -> String {
    match sync {
        None => "never synced".into(),
        Some(s) if !s.backfilled => "first sync not finished".into(),
        Some(_s) if !has_transactions => "no transactions stored".into(),
        Some(s) => s
            .last_success
            .clone()
            .unwrap_or_else(|| "never synced".into()),
    }
}

/// The coverage gaps: one entry per account whose data does not reach the answer, in the
/// accounts' order — an account never synced, an account whose first sync never finished,
/// and (when `to` is given) an account whose stored data ends before `to` ("has data only
/// until …"). `accounts` and `balances` have no `to` and pass `None`. Empty when every
/// account is synced and covers the answer. No account is named twice.
pub async fn gaps(
    pool: &SqlitePool,
    accounts: &[Account],
    to: Option<&Date>,
) -> Result<Vec<String>, StoreError> {
    let ids: Vec<String> = accounts.iter().map(|a| a.id.clone()).collect();
    let notes = sync_notes(pool, &ids).await?;
    let last = to.map(|d| d.to_string());
    let mut out = Vec::new();
    for account in accounts {
        let name = clean_display(account);
        match notes.get(&account.id) {
            None => out.push(format!("{name} never synced")),
            Some(sync) if !sync.backfilled => out.push(format!("{name} first sync not finished")),
            Some(sync) => {
                if let (Some(last), Some(until)) = (last.as_deref(), sync.covered_until.as_deref())
                    && until < last
                {
                    out.push(format!("{name} has data only until {until}"));
                }
            }
        }
    }
    Ok(out)
}

/// A query over `account_ids`: `head`, then `WHERE [condition AND ]account_id IN (...)`,
/// every id bound as a parameter (never interpolated into SQL).
fn in_query(
    head: &str,
    condition: &str,
    account_ids: &[String],
) -> sqlx::QueryBuilder<sqlx::Sqlite> {
    let mut qb = sqlx::QueryBuilder::new(head);
    qb.push(" WHERE ");
    if !condition.is_empty() {
        qb.push(condition);
        qb.push(" AND ");
    }
    qb.push("account_id IN (");
    for (i, id) in account_ids.iter().enumerate() {
        if i > 0 {
            qb.push(", ");
        }
        qb.push_bind(id.as_str());
    }
    qb.push(")");
    qb
}

/// Which stored rows the coverage range and currency queries count.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Rows {
    /// Booked and pending rows: the listings show pending rows, marked.
    WithPending,
    /// Booked rows only: `totals` sums booked rows only, so its footer says the same.
    Booked,
}

/// The SQL condition for [`Rows`]: superseded and `other` rows are always left out (the
/// listings hide them).
fn rows_condition(rows: Rows) -> &'static str {
    match rows {
        Rows::WithPending => "superseded_by IS NULL AND status != 'other'",
        Rows::Booked => "superseded_by IS NULL AND status = 'booked'",
    }
}

/// The first and last stored date over `account_ids`: the row's date (booking, else
/// transaction, else value date), rows [`rows_condition`] leaves out. `None` when there
/// are no rows.
pub async fn stored_tx_range(
    pool: &SqlitePool,
    account_ids: &[String],
    rows: Rows,
) -> Result<Option<(String, String)>, StoreError> {
    if account_ids.is_empty() {
        return Ok(None);
    }
    let row = in_query(
        "SELECT MIN(d) AS first_d, MAX(d) AS last_d FROM ( \
         SELECT COALESCE(booking_date, transaction_date, value_date) AS d FROM transactions",
        rows_condition(rows),
        account_ids,
    )
    .push(")")
    .build()
    .fetch_one(pool)
    .await?;
    let (Some(first), Some(last)): (Option<String>, Option<String>) =
        (row.try_get("first_d")?, row.try_get("last_d")?)
    else {
        return Ok(None);
    };
    Ok(Some((first, last)))
}

/// The distinct currencies of the stored rows over `account_ids` (rows
/// [`rows_condition`] leaves out), in first-seen order.
pub async fn stored_tx_currencies(
    pool: &SqlitePool,
    account_ids: &[String],
    rows: Rows,
) -> Result<Vec<String>, StoreError> {
    if account_ids.is_empty() {
        return Ok(Vec::new());
    }
    let rows_q = in_query(
        "SELECT currency FROM transactions",
        rows_condition(rows),
        account_ids,
    )
    .push(" ORDER BY rowid")
    .build()
    .fetch_all(pool)
    .await?;
    let mut out: Vec<String> = Vec::new();
    for r in &rows_q {
        let currency: String = r.try_get("currency")?;
        if !out.contains(&currency) {
            out.push(currency);
        }
    }
    Ok(out)
}

/// The oldest `last_success` over the accounts that have one.
pub async fn oldest_last_success(
    pool: &SqlitePool,
    account_ids: &[String],
) -> Result<Option<String>, StoreError> {
    if account_ids.is_empty() {
        return Ok(None);
    }
    let row = in_query(
        "SELECT MIN(last_success) AS oldest FROM sync_state",
        "",
        account_ids,
    )
    .build()
    .fetch_one(pool)
    .await?;
    Ok(row.try_get("oldest")?)
}

/// Each account's sync state, keyed by account id.
pub async fn sync_notes(
    pool: &SqlitePool,
    account_ids: &[String],
) -> Result<HashMap<String, SyncNote>, StoreError> {
    let mut out = HashMap::new();
    if account_ids.is_empty() {
        return Ok(out);
    }
    let rows = in_query(
        "SELECT account_id, covered_until, backfilled, last_success FROM sync_state",
        "",
        account_ids,
    )
    .build()
    .fetch_all(pool)
    .await?;
    for r in &rows {
        out.insert(
            r.try_get("account_id")?,
            SyncNote {
                backfilled: r.try_get::<i64, _>("backfilled")? != 0,
                covered_until: r.try_get("covered_until")?,
                last_success: r.try_get("last_success")?,
            },
        );
    }
    Ok(out)
}

/// The accounts that have at least one stored (non-superseded) transaction.
pub async fn accounts_with_transactions(
    pool: &SqlitePool,
    account_ids: &[String],
) -> Result<HashSet<String>, StoreError> {
    let mut out = HashSet::new();
    if account_ids.is_empty() {
        return Ok(out);
    }
    let rows = in_query(
        "SELECT DISTINCT account_id FROM transactions",
        "superseded_by IS NULL",
        account_ids,
    )
    .build()
    .fetch_all(pool)
    .await?;
    for r in &rows {
        out.insert(r.try_get("account_id")?);
    }
    Ok(out)
}
