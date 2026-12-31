//! The `transactions` tool: the stored rows of the covered accounts in a date range, newest
//! first. Superseded and `other` rows are excluded; pending rows are shown and marked, and
//! own transfers are shown and marked `(own transfer)`. The text filter runs in Rust on the
//! stored text (a substring match, never a word list); the amount filters compare the
//! absolute amount on `Decimal`.

use letopis_plugin_sdk::PluginError;
use rust_decimal::Decimal;
use serde_json::{Map, Value};
use sqlx::Row as _;

use super::coverage::{
    Footer, Pending, Rows, gaps, oldest_last_success, stored_tx_currencies, stored_tx_range,
};
use super::{
    arg_date, arg_decimal, arg_limit, arg_text, assemble, clean_display, clean_text,
    covered_accounts, date_range, money, reject_unknown, store_fail, unreadable_line,
};
use crate::commands::Ctx;

/// A stored row as the tool shows it.
struct Row {
    /// The row's date (booking, else transaction, else value).
    date: String,
    /// The signed amount.
    amount: Decimal,
    /// Its currency.
    currency: String,
    /// `pending` or `booked`.
    status: String,
    /// The counterparty, as stored.
    counterparty: Option<String>,
    /// The description, as stored (the column is nullable).
    description: Option<String>,
    /// Money between the user's own accounts.
    transfer: bool,
}

/// One answer line: `date · amount currency · counterparty · description`, pending marked,
/// own transfers marked.
fn line(row: &Row) -> String {
    let counterparty = row
        .counterparty
        .as_deref()
        .map(clean_text)
        .filter(|t| !t.is_empty())
        .unwrap_or_else(|| "—".to_string());
    let description = row
        .description
        .as_deref()
        .map(clean_text)
        .filter(|t| !t.is_empty())
        .unwrap_or_else(|| "—".to_string());
    let pending = if row.status == "pending" {
        " (pending)"
    } else {
        ""
    };
    let transfer = if row.transfer { " (own transfer)" } else { "" };
    format!(
        "{} · {} · {} · {}{}{}",
        row.date,
        money(row.amount, &row.currency),
        counterparty,
        description,
        pending,
        transfer
    )
}

/// The `transactions` tool: `from`, `to` (default the last 30 days), `account`, `text`,
/// `min_amount`, `max_amount` and `limit` (default 20, capped at 50).
pub async fn transactions(ctx: &Ctx, args: &Map<String, Value>) -> Result<String, PluginError> {
    reject_unknown(
        args,
        &[
            "from",
            "to",
            "account",
            "text",
            "min_amount",
            "max_amount",
            "limit",
        ],
    )?;
    let from = arg_date(args, "from")?;
    let to = arg_date(args, "to")?;
    let (from, to) = date_range(ctx, from, to)?;
    let needle = arg_text(args, "account")?;
    let covered = covered_accounts(ctx, needle.as_deref()).await?;
    let ids: Vec<String> = covered.iter().map(|a| a.id.clone()).collect();
    let text = arg_text(args, "text")?.map(|t| t.to_lowercase());
    let min_amount = arg_decimal(args, "min_amount")?;
    let max_amount = arg_decimal(args, "max_amount")?;
    let limit = arg_limit(args, "limit")?;

    let (rows, unreadable) = if ids.is_empty() {
        (Vec::new(), 0)
    } else {
        query(ctx, &ids, &from, &to).await?
    };
    let mut shown: Vec<String> = Vec::new();
    for row in rows {
        let amount = row.amount.abs();
        if min_amount.is_some_and(|min| amount < min) {
            continue;
        }
        if max_amount.is_some_and(|max| amount > max) {
            continue;
        }
        if let Some(needle) = text.as_deref() {
            let hits = row
                .counterparty
                .as_deref()
                .is_some_and(|c| c.to_lowercase().contains(needle))
                || row
                    .description
                    .as_deref()
                    .is_some_and(|d| d.to_lowercase().contains(needle));
            if !hits {
                continue;
            }
        }
        shown.push(line(&row));
        if shown.len() >= limit {
            break;
        }
    }
    let notice = (unreadable > 0).then(|| unreadable_line(unreadable));
    let gap_lines = gaps(ctx.store.pool(), &covered, Some(&to))
        .await
        .map_err(store_fail)?;
    let footer = Footer {
        labels: covered.iter().map(clean_display).collect(),
        range: stored_tx_range(ctx.store.pool(), &ids, Rows::WithPending)
            .await
            .map_err(store_fail)?,
        pending: Pending::Marked,
        currencies: stored_tx_currencies(ctx.store.pool(), &ids, Rows::WithPending)
            .await
            .map_err(store_fail)?,
        data_as_of: oldest_last_success(ctx.store.pool(), &ids)
            .await
            .map_err(store_fail)?,
        gaps: gap_lines,
        transfers: 0,
    };
    Ok(assemble(shown, notice, &footer.text()))
}

/// The rows of the accounts in the range, newest first, and how many rows had an unreadable
/// amount: SQL binds the account and date filters only; the row's date is booking, else
/// transaction, else value date.
async fn query(
    ctx: &Ctx,
    ids: &[String],
    from: &jiff::civil::Date,
    to: &jiff::civil::Date,
) -> Result<(Vec<Row>, usize), PluginError> {
    let mut qb = sqlx::QueryBuilder::new(
        "SELECT t.amount, t.currency, t.status, t.transfer, \
         COALESCE(t.booking_date, t.transaction_date, t.value_date) AS date, \
         t.counterparty, t.description FROM transactions t \
         WHERE t.superseded_by IS NULL AND t.status != 'other' \
         AND COALESCE(t.booking_date, t.transaction_date, t.value_date) BETWEEN ",
    );
    qb.push_bind(from.to_string())
        .push(" AND ")
        .push_bind(to.to_string());
    qb.push(" AND t.account_id IN (");
    for (i, id) in ids.iter().enumerate() {
        if i > 0 {
            qb.push(", ");
        }
        qb.push_bind(id.as_str());
    }
    qb.push(") ORDER BY date DESC, t.rowid DESC");
    let rows = qb
        .build()
        .fetch_all(ctx.store.pool())
        .await
        .map_err(|e| store_fail(e.into()))?;
    let mut unreadable = 0usize;
    let parsed = rows
        .iter()
        .map(|r| {
            let amount: String = r.try_get("amount")?;
            let amount = match amount.parse::<Decimal>() {
                Ok(a) => a,
                // An unparseable amount is not shown but is counted; the raw record keeps it.
                Err(_) => {
                    unreadable += 1;
                    return Ok(None);
                }
            };
            Ok(Some(Row {
                date: r.try_get("date")?,
                amount,
                currency: r.try_get("currency")?,
                status: r.try_get("status")?,
                counterparty: r.try_get("counterparty")?,
                description: r.try_get("description")?,
                transfer: r.try_get::<i64, _>("transfer")? != 0,
            }))
        })
        .collect::<Result<Vec<Option<Row>>, sqlx::Error>>()
        .map_err(|e| store_fail(e.into()))?;
    Ok((parsed.into_iter().flatten().collect(), unreadable))
}
