//! The `accounts` and `balances` tools: what the accounts are and what they hold. The latest
//! balance wins by `reference_date`, then `fetched_at`; the `accounts` tool prefers a booked
//! balance, then available, then other.

use std::collections::HashMap;

use letopis_plugin_sdk::PluginError;
use rust_decimal::Decimal;
use serde_json::{Map, Value};
use sqlx::{Row, SqlitePool};

use super::coverage::{
    Footer, Pending, Rows, accounts_with_transactions, gaps, note, oldest_last_success,
    stored_tx_range, sync_notes,
};
use super::{
    Account, all_accounts, arg_text, assemble, clean_display, clean_kind, covered_accounts, money,
    reject_unknown, store_fail, unreadable_line,
};
use crate::commands::Ctx;

/// A stored balance as the tools show it.
struct BalanceRow {
    /// The account it belongs to.
    account_id: String,
    /// `booked`, `available` or `other`.
    kind: String,
    /// The amount.
    amount: Decimal,
    /// Its currency.
    currency: String,
    /// The reference date, else the fetch date.
    date: String,
}

/// Which balances to pick: one per account (`accounts`), or one per account, currency and
/// kind (`balances`).
enum Latest {
    /// One per account: booked, then available, then other.
    PerAccount,
    /// One per account, currency and kind.
    PerKind,
}

/// The latest balances over `account_ids`, one per the chosen split, and how many of those
/// rows had an unreadable amount.
async fn latest_balances(
    pool: &SqlitePool,
    account_ids: &[String],
    latest: Latest,
) -> Result<(Vec<BalanceRow>, usize), PluginError> {
    if account_ids.is_empty() {
        return Ok((Vec::new(), 0));
    }
    let (partition, kind_order) = match latest {
        Latest::PerAccount => (
            "b.account_id",
            "CASE b.kind WHEN 'booked' THEN 0 WHEN 'available' THEN 1 ELSE 2 END, ",
        ),
        Latest::PerKind => ("b.account_id, b.currency, b.kind", ""),
    };
    let mut qb = sqlx::QueryBuilder::new(format!(
        "SELECT account_id, kind, amount, currency, reference_date, fetched_at FROM ( \
         SELECT b.account_id, b.kind, b.amount, b.currency, b.reference_date, b.fetched_at, \
         ROW_NUMBER() OVER (PARTITION BY {partition} ORDER BY {kind_order}\
         b.reference_date DESC, b.fetched_at DESC) AS rn \
         FROM balance_snapshots b WHERE b.account_id IN ("
    ));
    for (i, id) in account_ids.iter().enumerate() {
        if i > 0 {
            qb.push(", ");
        }
        qb.push_bind(id.as_str());
    }
    qb.push(")) WHERE rn = 1");
    let rows = qb
        .build()
        .fetch_all(pool)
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
            let fetched: String = r.try_get("fetched_at")?;
            let reference: Option<String> = r.try_get("reference_date")?;
            Ok(Some(BalanceRow {
                account_id: r.try_get("account_id")?,
                kind: r.try_get("kind")?,
                amount,
                currency: r.try_get("currency")?,
                date: match reference {
                    Some(d) => d,
                    None => fetched.split('T').next().unwrap_or_default().to_string(),
                },
            }))
        })
        .collect::<Result<Vec<Option<BalanceRow>>, sqlx::Error>>()
        .map_err(|e| store_fail(e.into()))?;
    Ok((parsed.into_iter().flatten().collect(), unreadable))
}

fn distinct(items: impl IntoIterator<Item = String>) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for item in items {
        if !out.contains(&item) {
            out.push(item);
        }
    }
    out
}

/// The `accounts` tool: every account with its label, name, masked IBAN, currency, kind,
/// status, last balance and data-as-of note. Takes no arguments.
pub async fn accounts(ctx: &Ctx, args: &Map<String, Value>) -> Result<String, PluginError> {
    reject_unknown(args, &[])?;
    let all = all_accounts(ctx).await?;
    let ids: Vec<String> = all.iter().map(|a| a.id.clone()).collect();
    let (balances, unreadable) =
        latest_balances(ctx.store.pool(), &ids, Latest::PerAccount).await?;
    let per_account: HashMap<String, &BalanceRow> =
        balances.iter().fold(HashMap::new(), |mut acc, row| {
            acc.entry(row.account_id.clone()).or_insert(row);
            acc
        });
    let notes = sync_notes(ctx.store.pool(), &ids)
        .await
        .map_err(store_fail)?;
    let with_tx = accounts_with_transactions(ctx.store.pool(), &ids)
        .await
        .map_err(store_fail)?;
    let rows: Vec<String> = all
        .iter()
        .enumerate()
        .map(|(n, a)| {
            let balance = match per_account.get(&a.id) {
                Some(b) => format!("{} {} ({})", b.kind, money(b.amount, &b.currency), b.date),
                None => "none".to_string(),
            };
            format!(
                "{}. {} · {} · {} · {} · {} · last balance: {} · data as of: {}",
                n + 1,
                clean_display(a),
                a.iban_masked.as_deref().unwrap_or("—"),
                a.currency,
                clean_kind(a),
                a.status,
                balance,
                note(notes.get(&a.id), with_tx.contains(&a.id)),
            )
        })
        .collect();
    let notice = (unreadable > 0).then(|| unreadable_line(unreadable));
    let gap_lines = gaps(ctx.store.pool(), &all, None)
        .await
        .map_err(store_fail)?;
    let footer = Footer {
        labels: all.iter().map(clean_display).collect(),
        range: stored_tx_range(ctx.store.pool(), &ids, Rows::WithPending)
            .await
            .map_err(store_fail)?,
        pending: Pending::Excluded,
        currencies: distinct(all.iter().map(|a| a.currency.clone())),
        data_as_of: oldest_last_success(ctx.store.pool(), &ids)
            .await
            .map_err(store_fail)?,
        gaps: gap_lines,
        transfers: 0,
    };
    Ok(assemble(rows, notice, &footer.text()))
}

/// The `balances` tool: the latest booked, available and other balance per account and
/// currency. `account` (optional) names one account; archived accounts count when named.
pub async fn balances(ctx: &Ctx, args: &Map<String, Value>) -> Result<String, PluginError> {
    reject_unknown(args, &["account"])?;
    let needle = arg_text(args, "account")?;
    let covered: Vec<Account> = covered_accounts(ctx, needle.as_deref()).await?;
    let ids: Vec<String> = covered.iter().map(|a| a.id.clone()).collect();
    let (balances, unreadable) = latest_balances(ctx.store.pool(), &ids, Latest::PerKind).await?;
    let mut rows = Vec::new();
    let mut currencies: Vec<String> = Vec::new();
    for account in &covered {
        let mine: Vec<&BalanceRow> = balances
            .iter()
            .filter(|b| b.account_id == account.id)
            .collect();
        if mine.is_empty() {
            rows.push(format!("{} · no balances stored", clean_display(account)));
            continue;
        }
        for currency in distinct(mine.iter().map(|b| b.currency.clone())) {
            let parts: Vec<String> = ["booked", "available", "other"]
                .iter()
                .filter_map(|kind| {
                    mine.iter()
                        .find(|b| b.currency == currency && b.kind == *kind)
                        .map(|b| {
                            format!("{} {} ({})", b.kind, money(b.amount, &b.currency), b.date)
                        })
                })
                .collect();
            let line = format!(
                "{} · {} · {}",
                clean_display(account),
                currency,
                parts.join(" · ")
            );
            if !currencies.contains(&currency) {
                currencies.push(currency);
            }
            rows.push(line);
        }
    }
    let notice = (unreadable > 0).then(|| unreadable_line(unreadable));
    let gap_lines = gaps(ctx.store.pool(), &covered, None)
        .await
        .map_err(store_fail)?;
    let footer = Footer {
        labels: covered.iter().map(clean_display).collect(),
        range: stored_tx_range(ctx.store.pool(), &ids, Rows::WithPending)
            .await
            .map_err(store_fail)?,
        pending: Pending::Excluded,
        currencies,
        data_as_of: oldest_last_success(ctx.store.pool(), &ids)
            .await
            .map_err(store_fail)?,
        gaps: gap_lines,
        transfers: 0,
    };
    Ok(assemble(rows, notice, &footer.text()))
}
