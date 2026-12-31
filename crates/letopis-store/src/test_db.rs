//! The test-database helper: one fresh database per test, dropped when its value
//! drops. The one copy every Postgres test reaches for (store, hub, `letopis`).

use std::fmt;

/// A fresh database on the test server, dropped when the value drops.
///
/// `create` is the only way to build one: it names the database itself
/// (`letopis_test_<uuid simple>`, the shape the CI sweep recognises), the drop only
/// ever takes the name that this very value created, and the struct is not `Clone`:
/// the database lives exactly as long as the value that made it.
#[doc(hidden)]
pub struct TestDatabase {
    /// The server URL the database was made on (credentials inside: never printed).
    server_url: String,
    /// The database name (machine-generated, safe unquoted).
    name: String,
}

impl TestDatabase {
    /// Creates `letopis_test_<uuid simple>` on the server behind `server_url` and
    /// returns the handle that drops it. Panics when the server or the CREATE fails,
    /// with the sqlx error — never the URL, never a password: a set but broken test
    /// database must fail the tests loudly.
    #[allow(
        clippy::panic,
        reason = "a set but broken test database must fail the tests"
    )]
    pub async fn create(server_url: &str) -> Self {
        let admin = match sqlx::postgres::PgPool::connect(server_url).await {
            Ok(pool) => pool,
            Err(e) => {
                panic!("LETOPIS_TEST_DATABASE_URL is set but the test database failed: {e}")
            }
        };
        // The name is machine-generated (lowercase hex and `_`), safe unquoted.
        let name = format!("letopis_test_{}", uuid::Uuid::now_v7().as_simple());
        if let Err(e) = sqlx::query(sqlx::AssertSqlSafe(format!("CREATE DATABASE {name}")))
            .execute(&admin)
            .await
        {
            panic!("LETOPIS_TEST_DATABASE_URL is set but the test database failed: {e}");
        }
        drop(admin);
        Self {
            server_url: server_url.to_string(),
            name,
        }
    }

    /// The database name: `letopis_test_<uuid simple>`, the shape the CI sweep drops.
    pub fn name(&self) -> &str {
        &self.name
    }

    /// The URL of the fresh database: the server URL with its database part replaced,
    /// not appended to — the last `/` starts it.
    pub fn url(&self) -> String {
        let base = self.server_url.trim_end_matches('/');
        let (host_part, _) = base.rsplit_once('/').unwrap_or((base, ""));
        format!("{host_part}/{}", self.name)
    }
}

impl fmt::Debug for TestDatabase {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // The server URL carries credentials: only the name is printable.
        f.debug_struct("TestDatabase")
            .field("name", &self.name)
            .finish_non_exhaustive()
    }
}

/// The drop: a fresh thread with its own runtime, bounded by 10 s, failure logged —
/// a failed drop never fails a test; the CI sweep (`cargo xtask ci`) catches what is
/// left. Joining keeps the thread alive until the database is really gone; a detached
/// thread can lose the race against the process ending.
impl Drop for TestDatabase {
    fn drop(&mut self) {
        let server_url = self.server_url.clone();
        let name = self.name.clone();
        let spawned = std::thread::Builder::new()
            .name("letopis-drop-test-db".to_string())
            .spawn(move || {
                let Ok(runtime) = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                else {
                    cleanup_failed(format!("the cleanup runtime would not build; {name} stays"));
                    return;
                };
                runtime.block_on(async {
                    // Bounded, so a hung cleanup never outlives the test by much.
                    if tokio::time::timeout(
                        std::time::Duration::from_secs(10),
                        drop_test_database(&server_url, &name),
                    )
                    .await
                    .is_err()
                    {
                        cleanup_failed(format!("the cleanup timed out; {name} stays"));
                    }
                });
            });
        match spawned {
            Ok(handle) => {
                if let Err(e) = handle.join() {
                    cleanup_failed(format!("the cleanup thread panicked: {e:?}"));
                }
            }
            Err(e) => {
                // `self.name` is intact: only the clones went into the thread.
                cleanup_failed(format!("no thread for the cleanup of {}: {e}", self.name));
            }
        }
    }
}

/// Drop the database, logging any failure: the cleanup never fails a test, and the CI
/// sweep catches what is left. Private to this module, and only ever called with the
/// name this module's [`TestDatabase::create`] made.
async fn drop_test_database(server_url: &str, name: &str) {
    let result = async {
        let pool = sqlx::postgres::PgPool::connect(server_url)
            .await
            .map_err(|e| format!("connecting to the server failed: {e}"))?;
        // The name is machine-generated (lowercase hex and `_`), safe unquoted.
        sqlx::query(sqlx::AssertSqlSafe(format!(
            "DROP DATABASE IF EXISTS {name} WITH (FORCE)"
        )))
        .execute(&pool)
        .await
        .map_err(|e| format!("dropping it failed: {e}"))?;
        Ok::<(), String>(())
    }
    .await;
    if let Err(message) = result {
        cleanup_failed(format!("{message}; the test database {name} stays"));
    }
}

#[allow(
    clippy::print_stderr,
    reason = "the cleanup runs outside any logging subscriber; stderr is the only channel a failed cleanup has"
)]
fn cleanup_failed(message: String) {
    eprintln!("test database cleanup failed: {message}");
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The helper's database: named `letopis_test_` + 32 lowercase hex — the shape the
    /// CI sweep recognises — reachable under that name, and gone from `pg_database`
    /// once the value drops, while the second database the test made stays: the drop
    /// only takes the name this very value created. Skipped without
    /// LETOPIS_TEST_DATABASE_URL, like the other store tests.
    #[tokio::test]
    async fn a_test_database_has_a_name_the_sweep_drops_and_is_gone_after_drop() {
        let Some(server_url) = std::env::var("LETOPIS_TEST_DATABASE_URL").ok() else {
            eprintln!("skipped: no LETOPIS_TEST_DATABASE_URL");
            return;
        };
        let database = TestDatabase::create(&server_url).await;
        let other = TestDatabase::create(&server_url).await;
        let name = database.name().to_string();
        let suffix = name
            .strip_prefix("letopis_test_")
            .expect("the helper names it letopis_test_<uuid simple>");
        assert_eq!(suffix.len(), 32, "the name carries a uuid simple: {name}");
        assert!(
            suffix
                .bytes()
                .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')),
            "the suffix is lowercase hex, the sweep's shape: {name}"
        );
        assert!(
            database.url().ends_with(&name),
            "the url ends with the name"
        );
        // The drop joins its thread, so the name is gone the moment the value drops;
        // the other database the test made is not touched.
        drop(database);
        let pool = sqlx::postgres::PgPool::connect(&server_url)
            .await
            .expect("the test server connects");
        let gone: i64 = sqlx::query_scalar("SELECT count(*) FROM pg_database WHERE datname = $1")
            .bind(&name)
            .fetch_one(&pool)
            .await
            .expect("pg_database reads");
        assert_eq!(gone, 0, "the dropped database is gone: {name}");
        let stays: i64 = sqlx::query_scalar("SELECT count(*) FROM pg_database WHERE datname = $1")
            .bind(other.name())
            .fetch_one(&pool)
            .await
            .expect("pg_database reads");
        assert_eq!(stays, 1, "the other database the test made stays");
        drop(other);
    }

    /// A set but broken URL fails the tests loudly, and the panic carries neither the
    /// URL nor the password in it — only the sqlx error.
    #[test]
    fn a_broken_url_panics_without_the_url_or_its_password() {
        let broken = "postgres://letopis:hunter2-not-real@127.0.0.1:notaport/nowhere";
        let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("the runtime builds")
                .block_on(TestDatabase::create(broken))
        }));
        let panic = panicked.expect_err("the broken URL must fail the tests");
        let message = panic
            .downcast_ref::<String>()
            .map(String::as_str)
            .or_else(|| panic.downcast_ref::<&str>().copied())
            .unwrap_or("");
        assert!(
            message.contains("LETOPIS_TEST_DATABASE_URL is set but the test database failed"),
            "the panic names the failure: {message}"
        );
        assert!(
            !message.contains("hunter2-not-real"),
            "the password never reaches the panic: {message}"
        );
        assert!(
            !message.contains("127.0.0.1"),
            "the URL never reaches the panic: {message}"
        );
    }
}
