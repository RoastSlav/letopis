//! The money tools: read-only queries over the stored bank data, answered with text for the
//! model. Every answer ends with a coverage footer ([`coverage::Footer`]) saying what it
//! covers: which accounts, which dates, how pending rows are handled, which currencies, and
//! how fresh the data is.
//!
//! Amounts are TEXT in the store: SQL binds only account and date filters; amount filters,
//! sorting and sums run here on `Decimal`. Untrusted bank text is cleaned ([`clean_text`])
//! and never interpreted. No SQL is ever built from arguments.

pub mod accounts;
pub mod coverage;
pub mod totals;
pub mod transactions;

use jiff::ToSpan;
use jiff::civil::Date;
use letopis_plugin_sdk::PluginError;
use rust_decimal::Decimal;
use rust_decimal::RoundingStrategy;
use serde_json::{Map, Value};
use sqlx::Row;
use unicode_general_category::{GeneralCategory, get_general_category};

use crate::commands::Ctx;
use crate::store::StoreError;

/// Most rows a tool answer shows.
pub const MAX_ROWS: usize = 50;
/// Rows shown when the caller does not ask for a limit.
pub const DEFAULT_ROWS: usize = 20;
/// How many characters of an untrusted counterparty or description survive.
pub const TEXT_CUT: usize = 80;
/// The whole answer stays under this many bytes.
pub const MAX_OUTPUT_BYTES: usize = 12 * 1024;
/// The longest range a query accepts, in years.
pub const MAX_RANGE_YEARS: i64 = 3;
/// The default range, in days before `to`.
pub const DEFAULT_RANGE_DAYS: i64 = 30;

pub(crate) fn fail(message: impl Into<String>) -> PluginError {
    PluginError::failure(message)
}

/// Calls the named read-only tool with `args`; its text ends with the coverage footer.
pub async fn run_tool(
    ctx: &Ctx,
    tool: &str,
    args: Map<String, Value>,
) -> Result<String, PluginError> {
    match tool {
        "accounts" => accounts::accounts(ctx, &args).await,
        "balances" => accounts::balances(ctx, &args).await,
        "transactions" => transactions::transactions(ctx, &args).await,
        "totals" => totals::totals(ctx, &args).await,
        other => Err(fail(format!("unknown tool `{other}`"))),
    }
}

/// Refuses an argument the tool does not know (`{}` is fine).
pub fn reject_unknown(args: &Map<String, Value>, known: &[&str]) -> Result<(), PluginError> {
    for key in args.keys() {
        if !known.contains(&key.as_str()) {
            return Err(fail(format!("unknown argument `{key}`")));
        }
    }
    Ok(())
}

/// An argument as text: numbers are accepted too (the model sends them as JSON numbers).
pub fn arg_text(args: &Map<String, Value>, key: &str) -> Result<Option<String>, PluginError> {
    match args.get(key) {
        None => Ok(None),
        Some(Value::String(s)) => Ok(Some(s.clone())),
        Some(Value::Number(n)) => Ok(Some(n.to_string())),
        Some(_) => Err(fail(format!("`{key}` must be a string or a number"))),
    }
}

/// An argument as an amount.
pub fn arg_decimal(args: &Map<String, Value>, key: &str) -> Result<Option<Decimal>, PluginError> {
    match arg_text(args, key)? {
        None => Ok(None),
        Some(text) => text
            .parse()
            .map(Some)
            .map_err(|_| fail(format!("`{key}` is not a number"))),
    }
}

/// An argument as a row limit: at least 1, capped at [`MAX_ROWS`].
pub fn arg_limit(args: &Map<String, Value>, key: &str) -> Result<usize, PluginError> {
    match arg_text(args, key)? {
        None => Ok(DEFAULT_ROWS),
        Some(text) => {
            let n: i64 = text
                .parse()
                .map_err(|_| fail(format!("`{key}` is not a number")))?;
            if n < 1 {
                return Err(fail(format!("`{key}` must be at least 1")));
            }
            Ok(usize::try_from(n).unwrap_or(MAX_ROWS).min(MAX_ROWS))
        }
    }
}

/// An argument as a `YYYY-MM-DD` date: exactly ten characters, digits and two dashes, and
/// nothing else (a time or short parts are refused).
pub fn arg_date(args: &Map<String, Value>, key: &str) -> Result<Option<Date>, PluginError> {
    match arg_text(args, key)? {
        None => Ok(None),
        Some(text) => {
            let exact = text.len() == 10
                && text.bytes().enumerate().all(|(i, b)| match i {
                    0..=3 | 5..=6 | 8..=9 => b.is_ascii_digit(),
                    4 | 7 => b == b'-',
                    _ => false,
                });
            if !exact {
                return Err(fail(format!("`{key}` is not a date (YYYY-MM-DD)")));
            }
            text.parse()
                .map(Some)
                .map_err(|_| fail(format!("`{key}` is not a date (YYYY-MM-DD)")))
        }
    }
}

/// The query's date range, `from` and `to` inclusive: defaults to the last 30 days; a range
/// over [`MAX_RANGE_YEARS`] years is refused.
pub fn date_range(
    ctx: &Ctx,
    from: Option<Date>,
    to: Option<Date>,
) -> Result<(Date, Date), PluginError> {
    let to = to.unwrap_or_else(|| ctx.tz.to_datetime(ctx.clock.now()).date());
    let from = match from {
        Some(f) => f,
        None => to
            .checked_sub(DEFAULT_RANGE_DAYS.days())
            .map_err(|_| fail("`from` is out of range"))?,
    };
    if from > to {
        return Err(fail("`from` is after `to`"));
    }
    let cap = from
        .checked_add(MAX_RANGE_YEARS.years())
        .map_err(|_| fail("the range is too large"))?;
    if to > cap {
        return Err(fail(format!("the range is over {MAX_RANGE_YEARS} years")));
    }
    Ok((from, to))
}

/// One account as the tools match and name it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Account {
    /// The account's id.
    pub id: String,
    /// The user's label, when set.
    pub label: Option<String>,
    /// The account's name at the bank.
    pub name: String,
    /// The masked IBAN.
    pub iban_masked: Option<String>,
    /// Its currency.
    pub currency: String,
    /// The provider's account type, as sent.
    pub kind: Option<String>,
    /// `active` or `archived`.
    pub status: String,
}

impl Account {
    /// The label, falling back to the bank's name for the account.
    pub fn display(&self) -> &str {
        self.label.as_deref().unwrap_or(&self.name)
    }
}

/// Every account, in the order they were first seen (archived included).
pub async fn all_accounts(ctx: &Ctx) -> Result<Vec<Account>, PluginError> {
    let rows = sqlx::query(
        "SELECT id, label, name, iban_masked, currency, kind, status FROM accounts \
         ORDER BY created_at, rowid",
    )
    .fetch_all(ctx.store.pool())
    .await
    .map_err(|e| store_fail(e.into()))?;
    rows.iter()
        .map(|r| {
            Ok(Account {
                id: r.try_get("id")?,
                label: r.try_get("label")?,
                name: r.try_get("name")?,
                iban_masked: r.try_get("iban_masked")?,
                currency: r.try_get("currency")?,
                kind: r.try_get("kind")?,
                status: r.try_get("status")?,
            })
        })
        .collect::<Result<Vec<Account>, StoreError>>()
        .map_err(store_fail)
}

/// The account a tool call names: the number first (its position in the user's list), then
/// the label or the name, case-insensitive and exact. Unknown is an error the model can retry.
pub fn pick_account(accounts: &[Account], needle: &str) -> Result<Account, PluginError> {
    if let Ok(n) = needle.trim().parse::<i64>() {
        let idx =
            usize::try_from(n - 1).map_err(|_| fail(format!("unknown account `{needle}`")))?;
        return accounts
            .get(idx)
            .cloned()
            .ok_or_else(|| fail(format!("unknown account `{needle}`")));
    }
    let wanted = needle.to_lowercase();
    accounts
        .iter()
        .find(|a| {
            a.label
                .as_deref()
                .is_some_and(|l| l.to_lowercase() == wanted)
                || a.name.to_lowercase() == wanted
        })
        .cloned()
        .ok_or_else(|| fail(format!("unknown account `{needle}`")))
}

/// The accounts a tool answers for: the one named (archived allowed), else every active one.
pub async fn covered_accounts(
    ctx: &Ctx,
    needle: Option<&str>,
) -> Result<Vec<Account>, PluginError> {
    let all = all_accounts(ctx).await?;
    match needle {
        Some(needle) => Ok(vec![pick_account(&all, needle)?]),
        None => Ok(all.into_iter().filter(|a| a.status == "active").collect()),
    }
}

pub(crate) fn store_fail(e: StoreError) -> PluginError {
    fail(e.to_string())
}

/// A character that must not reach the model as itself: Unicode control (Cc), format (Cf),
/// unassigned (Cn) and private-use (Co) characters, plus the two variation-selector ranges.
fn untrusted(c: char) -> bool {
    matches!(
        get_general_category(c),
        GeneralCategory::Control
            | GeneralCategory::Format
            | GeneralCategory::Unassigned
            | GeneralCategory::PrivateUse
    ) || matches!(c, '\u{FE00}'..='\u{FE0F}' | '\u{E0100}'..='\u{E01EF}')
}

/// Untrusted bank text (counterparty, description) for the answer: control and format
/// characters become a space, whitespace runs collapse, and the text is cut to [`TEXT_CUT`]
/// characters (counted in characters, not bytes).
pub fn clean_text(text: &str) -> String {
    let replaced: String = text
        .chars()
        .map(|c| if untrusted(c) { ' ' } else { c })
        .collect();
    let collapsed = replaced.split_whitespace().collect::<Vec<_>>().join(" ");
    collapsed.chars().take(TEXT_CUT).collect()
}

/// The account's name for an answer: its display text cleaned and cut like bank text.
pub fn clean_display(account: &Account) -> String {
    clean_text(account.display())
}

/// The account's kind for an answer: cleaned and cut, `—` when there is none.
pub fn clean_kind(account: &Account) -> String {
    account
        .kind
        .as_deref()
        .map(clean_text)
        .filter(|t| !t.is_empty())
        .unwrap_or_else(|| "—".to_string())
}

/// The line that tells the model some rows were left out because their amount could not be
/// read: singular for one, plural otherwise.
pub fn unreadable_line(count: usize) -> String {
    if count == 1 {
        "1 row not shown (unreadable amount)".to_string()
    } else {
        format!("{count} rows not shown (unreadable amount)")
    }
}

/// An amount for the answer: two decimals, rounded half away from zero, never `-0.00`, then
/// the currency code (`-12.30 BGN`).
pub fn money(amount: Decimal, currency: &str) -> String {
    let rounded = amount.round_dp_with_strategy(2, RoundingStrategy::MidpointAwayFromZero);
    if rounded.is_zero() {
        format!("0.00 {currency}")
    } else {
        format!("{rounded:.2} {currency}")
    }
}

/// The answer's text: the rows (newest first), the optional notice and the footer. At most
/// [`MAX_ROWS`] rows and the whole text under [`MAX_OUTPUT_BYTES`]; data rows are dropped
/// from the oldest end first, the notice and the footer are always kept (the notice counts
/// towards the budget).
pub fn assemble(rows: Vec<String>, notice: Option<String>, footer: &str) -> String {
    let mut keep = rows.len().min(MAX_ROWS);
    let mut text = render(&rows[..keep], notice.as_deref(), footer);
    while text.len() > MAX_OUTPUT_BYTES && keep > 0 {
        keep -= 1;
        text = render(&rows[..keep], notice.as_deref(), footer);
    }
    text
}

fn render(rows: &[String], notice: Option<&str>, footer: &str) -> String {
    let mut text = rows.join("\n");
    if !text.is_empty() {
        text.push('\n');
    }
    if let Some(notice) = notice {
        text.push_str(notice);
        text.push('\n');
    }
    text.push_str(footer);
    text
}
