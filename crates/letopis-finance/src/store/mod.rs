//! The plugin's SQLite store: `<data_dir>/finance.sqlite`, WAL, a 5 s busy timeout and
//! embedded migrations. The hub's finance process and `letopis plugin run` processes may open
//! the same file at once.

mod accounts;
mod connections;
mod manage;
mod schema;

use std::path::{Path, PathBuf};
use std::time::Duration;

use jiff::Timestamp;
use sqlx::SqlitePool;
use sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions};

pub use accounts::{AccountView, NewAccount, mark_transfers};
pub use connections::{NewConnection, PendingAuth};
pub use manage::{
    AccountDetail, AccountHoldings, ConnectionRow, IncludeFlag, RemovedConnection, account_details,
    clear_session, connection_rows, delete_accounts, holdings, last_on_open_connection,
    mark_disconnected, set_include, update_label,
};
pub use schema::{ConnectionStatus, FINANCE_DB_FILE, LOCK_FILE};

/// A store failure. Never carries a secret: queries bind values, errors name no values.
#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    /// The database failed.
    #[error("finance store: {0}")]
    Db(#[from] sqlx::Error),
    /// The migrations could not be applied.
    #[error("finance store migration: {0}")]
    Migrate(#[from] sqlx::migrate::MigrateError),
    /// The lock file could not be opened or locked.
    #[error("finance store lock: {0}")]
    Io(#[from] std::io::Error),
    /// The system could not give random bytes.
    #[error("no randomness available")]
    Random,
}

/// The finance database.
#[derive(Debug, Clone)]
pub struct Store {
    pool: SqlitePool,
    data_dir: PathBuf,
}

impl Store {
    /// Opens (creating when missing) the database in `data_dir` and applies the migrations.
    /// Switching a fresh file to WAL and migrating it need locks the busy timeout does not
    /// cover when several processes start at once, so connecting and migrating happen under an
    /// exclusive lock on `finance.lock` in the same directory; later opens find the finished
    /// schema. Normal operation afterwards relies on the 5 s busy timeout.
    pub async fn open(data_dir: &Path) -> Result<Self, StoreError> {
        let lock_path = data_dir.join(LOCK_FILE);
        let lock = tokio::task::spawn_blocking(move || -> std::io::Result<std::fs::File> {
            let file = std::fs::OpenOptions::new()
                .create(true)
                .truncate(false)
                .write(true)
                .open(lock_path)?;
            file.lock()?;
            Ok(file)
        })
        .await
        // The join error's text carries the lock task's panic message, which can quote
        // the user's text: the sentence is fixed and names nothing.
        .map_err(|_| StoreError::Io(std::io::Error::other("the lock task died")))??;
        let options = SqliteConnectOptions::new()
            .filename(data_dir.join(FINANCE_DB_FILE))
            .create_if_missing(true)
            .journal_mode(SqliteJournalMode::Wal)
            .busy_timeout(Duration::from_secs(5))
            .foreign_keys(true);
        let pool = SqlitePoolOptions::new()
            .max_connections(4)
            .connect_with(options)
            .await?;
        sqlx::migrate!("./migrations").run(&pool).await?;
        drop(lock);
        Ok(Self {
            pool,
            data_dir: data_dir.to_path_buf(),
        })
    }

    /// The connection pool.
    pub fn pool(&self) -> &SqlitePool {
        &self.pool
    }

    /// The data directory the database lives in.
    pub fn data_dir(&self) -> &Path {
        &self.data_dir
    }

    /// Records a change to the user's data inside `tx`, so the change and its record
    /// commit together: what ran, and the state before and after (JSON text; callers keep
    /// secrets out of both).
    pub async fn audit(
        &self,
        tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
        at: Timestamp,
        command: &str,
        before: &serde_json::Value,
        after: &serde_json::Value,
    ) -> Result<(), StoreError> {
        sqlx::query("INSERT INTO audit (at, command, before, after) VALUES (?, ?, ?, ?)")
            .bind(at.to_string())
            .bind(command)
            .bind(before.to_string())
            .bind(after.to_string())
            .execute(&mut **tx)
            .await?;
        Ok(())
    }
}

/// A new random uuid, as text.
pub fn new_id() -> Result<String, StoreError> {
    let mut bytes = [0u8; 16];
    getrandom::fill(&mut bytes).map_err(|_| StoreError::Random)?;
    Ok(uuid::Builder::from_random_bytes(bytes)
        .into_uuid()
        .hyphenated()
        .to_string())
}

/// Random lowercase hex of `bytes` bytes (twice as many characters).
pub fn random_hex(bytes: usize) -> Result<String, StoreError> {
    let mut buf = vec![0u8; bytes];
    getrandom::fill(&mut buf).map_err(|_| StoreError::Random)?;
    Ok(hex::encode(buf))
}
