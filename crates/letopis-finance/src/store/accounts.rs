//! Accounts and their links to connections, and the own-transfer marking they make possible.

use jiff::Timestamp;
use sqlx::{Row, Sqlite, SqliteConnection, Transaction};

use super::{Store, StoreError, new_id};

/// An account as a connection reports it.
#[derive(Debug, Clone)]
pub struct NewAccount {
    /// What identifies the account across sessions.
    pub identity: String,
    /// The account's name.
    pub name: String,
    /// The IBAN with the middle hidden.
    pub iban_masked: Option<String>,
    /// SHA-256 hex of the IBAN.
    pub iban_hash: Option<String>,
    /// Its currency.
    pub currency: String,
    /// The provider's account type, as sent.
    pub kind: Option<String>,
    /// The provider's id for this session.
    pub uid: String,
}

/// An account as shown to the user.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AccountView {
    /// The account's id.
    pub id: String,
    /// The user's label, when set.
    pub label: Option<String>,
    /// The account's name.
    pub name: String,
    /// The masked IBAN.
    pub iban_masked: Option<String>,
    /// Its currency.
    pub currency: String,
    /// `active` or `archived`.
    pub status: String,
}

impl AccountView {
    /// The label, falling back to the bank's name for the account.
    pub fn display_name(&self) -> &str {
        self.label.as_deref().unwrap_or(&self.name)
    }
}

impl Store {
    /// Inserts the account, or updates the one with the same identity: the label, the
    /// include flags and the creation time stay; an archived account becomes active again.
    /// Returns its id.
    pub async fn upsert_account(
        &self,
        tx: &mut Transaction<'_, Sqlite>,
        account: &NewAccount,
        now: Timestamp,
    ) -> Result<String, StoreError> {
        let row = sqlx::query(
            "INSERT INTO accounts (id, identity, name, iban_masked, iban_hash, currency, kind, \
             status, created_at) VALUES (?, ?, ?, ?, ?, ?, ?, 'active', ?) \
             ON CONFLICT(identity) DO UPDATE SET name = excluded.name, \
             iban_masked = excluded.iban_masked, iban_hash = excluded.iban_hash, \
             currency = excluded.currency, kind = excluded.kind, status = 'active' \
             RETURNING id",
        )
        .bind(new_id()?)
        .bind(&account.identity)
        .bind(&account.name)
        .bind(&account.iban_masked)
        .bind(&account.iban_hash)
        .bind(&account.currency)
        .bind(&account.kind)
        .bind(now.to_string())
        .fetch_one(&mut **tx)
        .await?;
        Ok(row.try_get("id")?)
    }

    /// Links the account to a connection under the session's `uid`; links the account had to
    /// other connections end now.
    pub async fn link_account(
        &self,
        tx: &mut Transaction<'_, Sqlite>,
        account_id: &str,
        connection_id: &str,
        uid: &str,
        now: Timestamp,
    ) -> Result<(), StoreError> {
        sqlx::query(
            "UPDATE account_links SET unlinked_at = ? WHERE account_id = ? \
             AND unlinked_at IS NULL",
        )
        .bind(now.to_string())
        .bind(account_id)
        .execute(&mut **tx)
        .await?;
        sqlx::query(
            "INSERT INTO account_links (account_id, connection_id, uid, linked_at) \
             VALUES (?, ?, ?, ?)",
        )
        .bind(account_id)
        .bind(connection_id)
        .bind(uid)
        .bind(now.to_string())
        .execute(&mut **tx)
        .await?;
        Ok(())
    }

    /// All accounts in the order they were first seen.
    pub async fn accounts(&self) -> Result<Vec<AccountView>, StoreError> {
        let rows = sqlx::query(
            "SELECT id, label, name, iban_masked, currency, status FROM accounts \
             ORDER BY created_at, rowid",
        )
        .fetch_all(self.pool())
        .await?;
        rows.iter()
            .map(|r| {
                Ok(AccountView {
                    id: r.try_get("id")?,
                    label: r.try_get("label")?,
                    name: r.try_get("name")?,
                    iban_masked: r.try_get("iban_masked")?,
                    currency: r.try_get("currency")?,
                    status: r.try_get("status")?,
                })
            })
            .collect()
    }

    /// Sets (or clears) an account's label.
    pub async fn set_label(&self, account_id: &str, label: Option<&str>) -> Result<(), StoreError> {
        sqlx::query("UPDATE accounts SET label = ? WHERE id = ?")
            .bind(label)
            .bind(account_id)
            .execute(self.pool())
            .await?;
        Ok(())
    }
}

/// Marks stored transactions whose counterparty IBAN hashes to one of the user's own
/// accounts as own transfers (`transfer = 1`). Run after any `iban_hash` is set, so rows
/// seen before a hash was known are marked here too. Returns the rows marked.
pub async fn mark_transfers(conn: &mut SqliteConnection) -> Result<u64, StoreError> {
    let rows = sqlx::query(
        "UPDATE transactions SET transfer = 1 WHERE transfer = 0 \
         AND counterparty_iban_hash IS NOT NULL \
         AND counterparty_iban_hash IN (SELECT iban_hash FROM accounts WHERE iban_hash IS NOT NULL)",
    )
    .execute(conn)
    .await?;
    Ok(rows.rows_affected())
}
