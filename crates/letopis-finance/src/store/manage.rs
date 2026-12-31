//! What the user's management commands read and change: the numbered account and
//! connection lists, labels, include flags, disconnecting and deleting. Every writer takes
//! the transaction the command also audits in.

use jiff::Timestamp;
use sqlx::{Row, Sqlite, SqliteConnection, Transaction};

use super::{Store, StoreError};

/// An account with everything `accounts` shows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AccountDetail {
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
    /// `active` or `archived`.
    pub status: String,
    /// Whether it counts for spending.
    pub include_spending: bool,
    /// Whether it counts for net worth.
    pub include_net_worth: bool,
    /// The id of the connection it was last linked through.
    pub connection_id: Option<String>,
}

impl AccountDetail {
    /// The label, falling back to the bank's name for the account.
    pub fn display_name(&self) -> &str {
        self.label.as_deref().unwrap_or(&self.name)
    }
}

/// A connection with everything `accounts` and `disconnect` need.
#[derive(Clone, PartialEq, Eq)]
pub struct ConnectionRow {
    /// The connection's id.
    pub id: String,
    /// The bank's name.
    pub aspsp: String,
    /// The bank's country.
    pub country: String,
    /// The provider's session id (a secret; never printed); `None` once the bank was told
    /// the session is over.
    pub session_id: Option<String>,
    /// `active`, `empty`, `reauth_required`, `replaced` or `disconnected`.
    pub status: String,
    /// When the consent ends.
    pub valid_until: Option<String>,
}

impl std::fmt::Debug for ConnectionRow {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ConnectionRow")
            .field("id", &self.id)
            .field("aspsp", &self.aspsp)
            .field("session_id", &"<redacted>")
            .field("status", &self.status)
            .finish()
    }
}

/// Which include flag a command changes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IncludeFlag {
    /// `include_spending`.
    Spending,
    /// `include_net_worth`.
    NetWorth,
}

/// What an account holds, for the delete preview and its audit row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AccountHoldings {
    /// Transactions stored for it.
    pub transactions: i64,
    /// Balance snapshots stored for it.
    pub balances: i64,
    /// Raw provider records stored for it.
    pub raw_records: i64,
}

/// A connection row that went with its last account.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemovedConnection {
    /// Its id.
    pub id: String,
    /// The bank's name.
    pub aspsp: String,
    /// Its status when removed; `active` means the bank's session was left running.
    pub status: String,
}

impl Store {
    /// Starts a write transaction that takes the write lock at once, so what a command
    /// resolved by number cannot change before it writes.
    pub async fn begin_write(&self) -> Result<Transaction<'static, Sqlite>, StoreError> {
        Ok(self.pool().begin_with("BEGIN IMMEDIATE").await?)
    }
}

/// All accounts, numbered by their position (first seen first).
pub async fn account_details(
    conn: &mut SqliteConnection,
) -> Result<Vec<AccountDetail>, StoreError> {
    let rows = sqlx::query(
        "SELECT a.id, a.label, a.name, a.iban_masked, a.currency, a.status, \
         a.include_spending, a.include_net_worth, \
         (SELECT l.connection_id FROM account_links l WHERE l.account_id = a.id \
          ORDER BY l.linked_at DESC, l.rowid DESC LIMIT 1) AS connection_id \
         FROM accounts a ORDER BY a.created_at, a.rowid",
    )
    .fetch_all(conn)
    .await?;
    rows.iter()
        .map(|r| {
            Ok(AccountDetail {
                id: r.try_get("id")?,
                label: r.try_get("label")?,
                name: r.try_get("name")?,
                iban_masked: r.try_get("iban_masked")?,
                currency: r.try_get("currency")?,
                status: r.try_get("status")?,
                include_spending: r.try_get::<i64, _>("include_spending")? != 0,
                include_net_worth: r.try_get::<i64, _>("include_net_worth")? != 0,
                connection_id: r.try_get("connection_id")?,
            })
        })
        .collect()
}

/// All connections, numbered by their position (first made first).
pub async fn connection_rows(
    conn: &mut SqliteConnection,
) -> Result<Vec<ConnectionRow>, StoreError> {
    let rows = sqlx::query(
        "SELECT id, aspsp, country, session_id, status, valid_until FROM connections \
         ORDER BY created_at, rowid",
    )
    .fetch_all(conn)
    .await?;
    rows.iter()
        .map(|r| {
            Ok(ConnectionRow {
                id: r.try_get("id")?,
                aspsp: r.try_get("aspsp")?,
                country: r.try_get("country")?,
                session_id: r.try_get("session_id")?,
                status: r.try_get("status")?,
                valid_until: r.try_get("valid_until")?,
            })
        })
        .collect()
}

/// Sets (or clears) an account's label.
pub async fn update_label(
    conn: &mut SqliteConnection,
    account_id: &str,
    label: Option<&str>,
) -> Result<(), StoreError> {
    sqlx::query("UPDATE accounts SET label = ? WHERE id = ?")
        .bind(label)
        .bind(account_id)
        .execute(conn)
        .await?;
    Ok(())
}

/// Sets one include flag of an account.
pub async fn set_include(
    conn: &mut SqliteConnection,
    account_id: &str,
    flag: IncludeFlag,
    on: bool,
) -> Result<(), StoreError> {
    let sql = match flag {
        IncludeFlag::Spending => "UPDATE accounts SET include_spending = ? WHERE id = ?",
        IncludeFlag::NetWorth => "UPDATE accounts SET include_net_worth = ? WHERE id = ?",
    };
    sqlx::query(sql)
        .bind(i64::from(on))
        .bind(account_id)
        .execute(conn)
        .await?;
    Ok(())
}

/// Marks the connection `disconnected`, ends its live account links and archives the
/// accounts that were linked through it (their history stays). Returns those account ids.
pub async fn mark_disconnected(
    conn: &mut SqliteConnection,
    connection_id: &str,
    now: Timestamp,
) -> Result<Vec<String>, StoreError> {
    let ids: Vec<String> = sqlx::query(
        "SELECT account_id FROM account_links WHERE connection_id = ? AND unlinked_at IS NULL",
    )
    .bind(connection_id)
    .fetch_all(&mut *conn)
    .await?
    .iter()
    .map(|r| r.try_get("account_id"))
    .collect::<Result<_, _>>()?;
    for id in &ids {
        sqlx::query("UPDATE accounts SET status = 'archived' WHERE id = ?")
            .bind(id)
            .execute(&mut *conn)
            .await?;
    }
    sqlx::query(
        "UPDATE account_links SET unlinked_at = ? WHERE connection_id = ? AND unlinked_at IS NULL",
    )
    .bind(now.to_string())
    .bind(connection_id)
    .execute(&mut *conn)
    .await?;
    sqlx::query("UPDATE connections SET status = 'disconnected' WHERE id = ?")
        .bind(connection_id)
        .execute(&mut *conn)
        .await?;
    Ok(ids)
}

/// What the account holds.
pub async fn holdings(
    conn: &mut SqliteConnection,
    account_id: &str,
) -> Result<AccountHoldings, StoreError> {
    async fn n(
        conn: &mut SqliteConnection,
        sql: &'static str,
        id: &str,
    ) -> Result<i64, StoreError> {
        let row = sqlx::query(sql).bind(id).fetch_one(conn).await?;
        Ok(row.try_get("n")?)
    }
    Ok(AccountHoldings {
        transactions: n(
            conn,
            "SELECT COUNT(*) AS n FROM transactions WHERE account_id = ?",
            account_id,
        )
        .await?,
        balances: n(
            conn,
            "SELECT COUNT(*) AS n FROM balance_snapshots WHERE account_id = ?",
            account_id,
        )
        .await?,
        raw_records: n(
            conn,
            "SELECT COUNT(*) AS n FROM raw_records WHERE account_id = ?",
            account_id,
        )
        .await?,
    })
}

/// Deletes the accounts; the cascades take their links, transactions, balances, raw records
/// and sync rows. A connection left with no account link goes too (an `empty` connection
/// never had one and stays). Returns the connections removed.
pub async fn delete_accounts(
    conn: &mut SqliteConnection,
    account_ids: &[String],
) -> Result<Vec<RemovedConnection>, StoreError> {
    let mut touched: Vec<String> = Vec::new();
    for id in account_ids {
        let rows =
            sqlx::query("SELECT DISTINCT connection_id FROM account_links WHERE account_id = ?")
                .bind(id)
                .fetch_all(&mut *conn)
                .await?;
        for r in &rows {
            let c: String = r.try_get("connection_id")?;
            if !touched.contains(&c) {
                touched.push(c);
            }
        }
    }
    for id in account_ids {
        sqlx::query("DELETE FROM accounts WHERE id = ?")
            .bind(id)
            .execute(&mut *conn)
            .await?;
    }
    let mut removed = Vec::new();
    for c in touched {
        let row = sqlx::query(
            "DELETE FROM connections WHERE id = ? \
             AND NOT EXISTS (SELECT 1 FROM account_links WHERE connection_id = ?) \
             RETURNING id, aspsp, status",
        )
        .bind(&c)
        .bind(&c)
        .fetch_optional(&mut *conn)
        .await?;
        if let Some(r) = row {
            removed.push(RemovedConnection {
                id: r.try_get("id")?,
                aspsp: r.try_get("aspsp")?,
                status: r.try_get("status")?,
            });
        }
    }
    Ok(removed)
}

/// Forgets the session id: the bank has been told the session is over.
pub async fn clear_session(
    conn: &mut SqliteConnection,
    connection_id: &str,
) -> Result<(), StoreError> {
    sqlx::query("UPDATE connections SET session_id = NULL WHERE id = ?")
        .bind(connection_id)
        .execute(conn)
        .await?;
    Ok(())
}

/// Of the accounts to delete, the ones whose connection would lose its last link while the
/// connection still holds a session id: `(account id, connection id)` pairs.
pub async fn last_on_open_connection(
    conn: &mut SqliteConnection,
    account_ids: &[String],
) -> Result<Vec<(String, String)>, StoreError> {
    let mut blocked = Vec::new();
    for id in account_ids {
        let rows = sqlx::query(
            "SELECT DISTINCT l.connection_id FROM account_links l \
             JOIN connections c ON c.id = l.connection_id \
             WHERE l.account_id = ? AND c.session_id IS NOT NULL",
        )
        .bind(id)
        .fetch_all(&mut *conn)
        .await?;
        for r in &rows {
            let c: String = r.try_get("connection_id")?;
            let others = sqlx::query(
                "SELECT DISTINCT account_id FROM account_links WHERE connection_id = ?",
            )
            .bind(&c)
            .fetch_all(&mut *conn)
            .await?;
            let mut all_going = true;
            for o in &others {
                let a: String = o.try_get("account_id")?;
                all_going &= account_ids.contains(&a);
            }
            if all_going && !blocked.iter().any(|(_, bc): &(String, String)| *bc == c) {
                blocked.push((id.clone(), c));
            }
        }
    }
    Ok(blocked)
}
