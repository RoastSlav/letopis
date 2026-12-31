//! The `totals` tool: money in, money out and net per currency over booked rows of the
//! accounts that count for spending, grouped by counterparty, by month or not at all. The
//! sums run here on `Decimal`; SQL binds only the account and date filters. Own transfers
//! (money between the user's own accounts) are not income and not spending: they are left
//! out of the sums and counted in the footer.

use std::collections::{HashMap, HashSet};

use jiff::civil::Date;
use letopis_plugin_sdk::PluginError;
use rust_decimal::Decimal;
use serde_json::{Map, Value};
use sqlx::Row as _;

use super::coverage::{
    Footer, Pending, Rows, gaps, oldest_last_success, stored_tx_currencies, stored_tx_range,
};
use super::{
    Account, all_accounts, arg_date, arg_text, assemble, clean_display, clean_text, date_range,
    fail, money, pick_account, reject_unknown, store_fail, unreadable_line,
};
use crate::commands::Ctx;

/// Groups shown when `top` is not given.
pub const DEFAULT_TOP: usize = 10;
/// The most groups `top` shows.
pub const MAX_TOP: usize = 20;
/// The most month rows shown per currency.
pub const MAX_MONTHS: usize = 36;

/// How the groups are chosen (`by`).
enum By {
    /// One group per counterparty.
    Counterparty,
    /// One group per `YYYY-MM` month of the row's date.
    Month,
    /// No groups: one row per currency.
    None,
}

/// A stored booked row as the tool sums it.
struct Row {
    /// The row's date (booking, else transaction, else value).
    date: String,
    /// The signed amount.
    amount: Decimal,
    /// Its currency.
    currency: String,
    /// The counterparty, as stored.
    counterparty: Option<String>,
}

/// One group's money: what came in and what went out (out as a positive amount).
#[derive(Default)]
struct Sums {
    /// The sum of the positive amounts.
    income: Decimal,
    /// The sum of the absolute amounts of the negative rows.
    expense: Decimal,
}

impl Sums {
    /// Adds one signed amount.
    fn add(&mut self, amount: Decimal) {
        if amount.is_sign_positive() {
            self.income += amount;
        } else {
            self.expense += amount.abs();
        }
    }

    /// In minus out, signed.
    fn net(&self) -> Decimal {
        self.income - self.expense
    }

    /// Everything that moved, for ordering the biggest groups first.
    fn movement(&self) -> Decimal {
        self.income + self.expense
    }
}

/// The `top` argument: at least 1, default [`DEFAULT_TOP`], capped at [`MAX_TOP`].
fn arg_top(args: &Map<String, Value>) -> Result<usize, PluginError> {
    match arg_text(args, "top")? {
        None => Ok(DEFAULT_TOP),
        Some(text) => {
            let n: i64 = text.parse().map_err(|_| fail("`top` is not a number"))?;
            if n < 1 {
                return Err(fail("`top` must be at least 1"));
            }
            Ok(usize::try_from(n).unwrap_or(MAX_TOP).min(MAX_TOP))
        }
    }
}

/// The accounts `totals` answers for: the one named (archived allowed), else every active
/// account that counts for spending.
async fn covered_for_totals(ctx: &Ctx, needle: Option<&str>) -> Result<Vec<Account>, PluginError> {
    let all = all_accounts(ctx).await?;
    match needle {
        Some(needle) => Ok(vec![pick_account(&all, needle)?]),
        None => {
            let spending: HashSet<String> =
                sqlx::query("SELECT id FROM accounts WHERE include_spending = 1")
                    .fetch_all(ctx.store.pool())
                    .await
                    .map_err(|e| store_fail(e.into()))?
                    .iter()
                    .map(|r| r.try_get("id").map_err(|e| store_fail(e.into())))
                    .collect::<Result<HashSet<String>, PluginError>>()?;
            Ok(all
                .into_iter()
                .filter(|a| a.status == "active" && spending.contains(&a.id))
                .collect())
        }
    }
}

/// The booked rows of `ids` in the range, newest first: SQL binds the account and date
/// filters only; an unparseable amount is not summed but counted. Own-transfer rows are
/// counted (and left out of the sums), not returned.
async fn booked_rows(
    ctx: &Ctx,
    ids: &[String],
    from: &Date,
    to: &Date,
) -> Result<(Vec<Row>, usize, usize), PluginError> {
    if ids.is_empty() {
        return Ok((Vec::new(), 0, 0));
    }
    let mut qb = sqlx::QueryBuilder::new(
        "SELECT t.amount, t.currency, t.counterparty, t.transfer, \
         COALESCE(t.booking_date, t.transaction_date, t.value_date) AS date FROM transactions t \
         WHERE t.superseded_by IS NULL AND t.status = 'booked' \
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
    let mut transfers = 0usize;
    let parsed = rows
        .iter()
        .map(|r| {
            if r.try_get::<i64, _>("transfer")? != 0 {
                transfers += 1;
                return Ok(None);
            }
            let amount: String = r.try_get("amount")?;
            let amount = match amount.parse::<Decimal>() {
                Ok(a) => a,
                // An unparseable amount is not summed but is counted; the raw record keeps it.
                Err(_) => {
                    unreadable += 1;
                    return Ok(None);
                }
            };
            Ok(Some(Row {
                date: r.try_get("date")?,
                amount,
                currency: r.try_get("currency")?,
                counterparty: r.try_get("counterparty")?,
            }))
        })
        .collect::<Result<Vec<Option<Row>>, sqlx::Error>>()
        .map_err(|e| store_fail(e.into()))?;
    Ok((
        parsed.into_iter().flatten().collect(),
        unreadable,
        transfers,
    ))
}

/// One group's line: the label when the grouping names it, then in, out and net.
fn line(label: Option<&str>, sums: &Sums, currency: &str) -> String {
    let money = format!(
        "in {} · out {} · net {}",
        money(sums.income, currency),
        money(sums.expense, currency),
        money(sums.net(), currency)
    );
    match label {
        Some(label) => format!("{label} · {money}"),
        None => money,
    }
}

/// The answer's rows: every group of `rows` in display order. Currencies are never mixed,
/// so each group carries its currency; `by` picks the grouping and `top` caps the
/// counterparty groups.
fn group_rows(rows: &[Row], by: &By, top: usize) -> Vec<String> {
    let mut groups: HashMap<(String, String), Sums> = HashMap::new();
    let mut currency_order: Vec<String> = Vec::new();
    for row in rows {
        let label = match by {
            By::None => String::new(),
            By::Month => row.date.get(..7).unwrap_or(&row.date).to_string(),
            By::Counterparty => row
                .counterparty
                .as_deref()
                .map(clean_text)
                .filter(|t| !t.is_empty())
                .unwrap_or_else(|| "—".to_string()),
        };
        if !currency_order.contains(&row.currency) {
            currency_order.push(row.currency.clone());
        }
        groups
            .entry((label, row.currency.clone()))
            .or_default()
            .add(row.amount);
    }
    let order = |currency: &String| {
        currency_order
            .iter()
            .position(|c| c == currency)
            .unwrap_or(0)
    };
    let mut items: Vec<(String, String, Sums)> = groups
        .into_iter()
        .map(|((label, currency), sums)| (label, currency, sums))
        .collect();
    match by {
        By::None => items.sort_by_key(|item| order(&item.1)),
        By::Month => {
            // Newest month first; per currency at most [`MAX_MONTHS`] months.
            items.sort_by(|a, b| b.0.cmp(&a.0).then(order(&a.1).cmp(&order(&b.1))));
            let mut seen: HashMap<String, usize> = HashMap::new();
            items.retain(|(_, currency, _)| {
                let count = seen.entry(currency.clone()).or_insert(0);
                *count += 1;
                *count <= MAX_MONTHS
            });
        }
        By::Counterparty => {
            // The biggest movers first, per currency: one currency's big groups cannot
            // crowd out another currency's; ties by label.
            let mut lines = Vec::new();
            for currency in &currency_order {
                let mut mine: Vec<(&String, &Sums)> = items
                    .iter()
                    .filter(|(_, c, _)| c == currency)
                    .map(|(label, _, sums)| (label, sums))
                    .collect();
                mine.sort_by(|a, b| b.1.movement().cmp(&a.1.movement()).then(a.0.cmp(b.0)));
                for (label, sums) in mine.into_iter().take(top) {
                    lines.push(line(Some(label), sums, currency));
                }
            }
            return lines;
        }
    }
    items
        .iter()
        .map(|(label, currency, sums)| {
            let label = if label.is_empty() {
                None
            } else {
                Some(label.as_str())
            };
            line(label, sums, currency)
        })
        .collect()
}

/// The `totals` tool: `from`, `to` (default the last 30 days), `account`, `by` (`month`
/// by default; `counterparty`, `month` or `none`) and `top` (default 10, capped at 20) over
/// booked rows of the spending accounts. Money in, out and net per currency.
pub async fn totals(ctx: &Ctx, args: &Map<String, Value>) -> Result<String, PluginError> {
    reject_unknown(args, &["from", "to", "account", "by", "top"])?;
    let from = arg_date(args, "from")?;
    let to = arg_date(args, "to")?;
    let (from, to) = date_range(ctx, from, to)?;
    let needle = arg_text(args, "account")?;
    let covered = covered_for_totals(ctx, needle.as_deref()).await?;
    let by = match arg_text(args, "by")?.as_deref() {
        None | Some("month") => By::Month,
        Some("counterparty") => By::Counterparty,
        Some("none") => By::None,
        Some(other) => {
            return Err(fail(format!(
                "`by` must be counterparty, month or none, not `{other}`"
            )));
        }
    };
    let top = arg_top(args)?;
    let ids: Vec<String> = covered.iter().map(|a| a.id.clone()).collect();
    let (rows, unreadable, transfers) = booked_rows(ctx, &ids, &from, &to).await?;
    let shown = group_rows(&rows, &by, top);
    let notice = (unreadable > 0).then(|| unreadable_line(unreadable));
    let gap_lines = gaps(ctx.store.pool(), &covered, Some(&to))
        .await
        .map_err(store_fail)?;
    let footer = Footer {
        labels: covered.iter().map(clean_display).collect(),
        range: stored_tx_range(ctx.store.pool(), &ids, Rows::Booked)
            .await
            .map_err(store_fail)?,
        pending: Pending::Excluded,
        currencies: stored_tx_currencies(ctx.store.pool(), &ids, Rows::Booked)
            .await
            .map_err(store_fail)?,
        data_as_of: oldest_last_success(ctx.store.pool(), &ids)
            .await
            .map_err(store_fail)?,
        gaps: gap_lines,
        transfers,
    };
    Ok(assemble(shown, notice, &footer.text()))
}
