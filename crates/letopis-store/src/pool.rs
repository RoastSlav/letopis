//! [`PgStore`]: connecting, migrations, and the fresh database tests get.

use std::str::FromStr;
use std::sync::Arc;

use letopis_core::error::StoreError;
use sqlx::{
    PgPool,
    postgres::{PgConnectOptions, PgPoolOptions},
};

use crate::error::{backend, db};
use crate::test_db::TestDatabase;

/// The PostgreSQL store. Cheap to clone (it holds a pool).
#[derive(Debug, Clone)]
pub struct PgStore {
    pub(crate) pool: PgPool,
    /// The test database this store owns, dropped with `FORCE` when the last clone
    /// drops. `None` for stores connected outside the test helper.
    /// Nothing reads the field: its only job is the drop it owns.
    _test_db: Option<Arc<TestDatabase>>,
}

impl PgStore {
    /// Connects (search_path `letopis,public`) and runs pending migrations.
    pub async fn connect(url: &str) -> Result<Self, StoreError> {
        let pool = make_pool(url).await?;
        migrate(&pool).await?;
        Ok(Self {
            pool,
            _test_db: None,
        })
    }

    /// The pool this store is on, so a caller can run a statement of its own: the app
    /// outbox's concurrency test opens a transaction by hand and holds its advisory lock.
    pub fn pool(&self) -> &PgPool {
        &self.pool
    }

    /// For tests: when `LETOPIS_TEST_DATABASE_URL` is set, creates a new database named
    /// `letopis_test_<uuid simple>` on that server, connects to it and migrates; `None` only
    /// when the variable is not set. A set but broken URL fails the tests loudly, so a typo
    /// never masquerades as a missing database. The database is dropped when the store
    /// drops; a failed drop is logged, not fatal — the CI sweep catches it.
    #[allow(
        clippy::panic,
        reason = "a set but broken test database must fail the tests"
    )]
    pub async fn fresh_test_db() -> Option<Self> {
        let url = std::env::var("LETOPIS_TEST_DATABASE_URL").ok()?;
        match Self::create_test_db(&url).await {
            Ok(store) => Some(store),
            Err(e) => {
                panic!("LETOPIS_TEST_DATABASE_URL is set but the test database failed: {e}")
            }
        }
    }

    /// Creates the fresh test database and connects to it. The helper's own failure
    /// (server or CREATE) panics inside [`TestDatabase::create`]; a failure to connect
    /// or migrate returns `Err` and drops the database the helper made.
    async fn create_test_db(url: &str) -> Result<Self, StoreError> {
        let database = TestDatabase::create(url).await;
        let pool = connect_pool(connect_options(url)?.database(database.name())).await?;
        migrate(&pool).await?;
        Ok(Self {
            pool,
            _test_db: Some(Arc::new(database)),
        })
    }
}

/// Runs the pending migrations, with the `letopis` schema created first and the
/// `_sqlx_migrations` table left unqualified so it lands there.
///
/// Without `create_schema`, the first run puts `_sqlx_migrations` in `public` (the
/// `letopis` schema does not exist yet) and the next run creates an empty
/// `letopis._sqlx_migrations` — first in the search path — and re-runs the migrations,
/// which fail because the tables already exist. Creating the schema first makes repeat
/// connects idempotent (`letopis migrate` twice, or `serve` after `migrate`).
async fn migrate(pool: &PgPool) -> Result<(), StoreError> {
    let mut migrator = sqlx::migrate!("./migrations");
    migrator.create_schema("letopis");
    migrator.run(pool).await.map_err(backend)
}

/// A pool of at most 8 connections with search_path `letopis,public`.
async fn make_pool(url: &str) -> Result<PgPool, StoreError> {
    connect_pool(connect_options(url)?).await
}

/// The connection options for `url` with search_path `letopis,public`.
fn connect_options(url: &str) -> Result<PgConnectOptions, StoreError> {
    Ok(PgConnectOptions::from_str(url)
        .map_err(backend)?
        .options([("search_path", "letopis,public")]))
}

/// A pool of at most 8 connections for `options`.
async fn connect_pool(options: PgConnectOptions) -> Result<PgPool, StoreError> {
    PgPoolOptions::new()
        .max_connections(8)
        .connect_with(options)
        .await
        .map_err(db)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The helper's database is gone after the store drops — the cleanup
    /// guard runs the drop on its own thread and the name disappears from the server.
    /// Skipped without LETOPIS_TEST_DATABASE_URL, like the other store tests.
    #[tokio::test]
    async fn the_helper_database_is_gone_after_the_store_drops() {
        let Some(store) = PgStore::fresh_test_db().await else {
            eprintln!("skipped: no LETOPIS_TEST_DATABASE_URL");
            return;
        };
        let server_url = std::env::var("LETOPIS_TEST_DATABASE_URL").unwrap();
        let name: String = sqlx::query_scalar("SELECT current_database()")
            .fetch_one(&store.pool)
            .await
            .unwrap();
        assert!(
            name.starts_with("letopis_test_"),
            "the helper names it {name:?}"
        );
        // The guard drops the database when the store drops.
        drop(store);
        let pool = sqlx::postgres::PgPool::connect(&server_url).await.unwrap();
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(10);
        loop {
            let left: i64 =
                sqlx::query_scalar("SELECT count(*) FROM pg_database WHERE datname = $1")
                    .bind(&name)
                    .fetch_one(&pool)
                    .await
                    .unwrap();
            if left == 0 {
                return;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "the cleanup did not drop {name}"
            );
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
    }
}
