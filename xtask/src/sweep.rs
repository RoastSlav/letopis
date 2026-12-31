//! The CI sweep: drop leftover test databases around the test gate. Every
//! Postgres test creates a database and drops it when its store drops; this catches
//! leftovers from killed runs or failed cleanups. Only names matching
//! [`is_test_database_name`] are touched — the main `letopis` database and anything
//! else is skipped.

use anyhow::Context;
use sqlx::Row;

/// Whether `name` is a test database the sweep may drop: `letopis_test_<32 lowercase
/// hex>`, the one shape the test helpers create; `letopis_hub_test_<32 lowercase hex>`
/// is accepted only for leftovers of older runs. Checked in Rust before the name
/// reaches SQL; everything else is skipped.
pub fn is_test_database_name(name: &str) -> bool {
    let Some(after_letopis) = name.strip_prefix("letopis_") else {
        return false;
    };
    let suffix = match after_letopis.strip_prefix("hub_test_") {
        Some(suffix) => suffix,
        None => match after_letopis.strip_prefix("test_") {
            Some(suffix) => suffix,
            None => return false,
        },
    };
    suffix.len() == 32 && suffix.bytes().all(is_lowercase_hex)
}

/// Whether one byte is `[0-9a-f]` (the pattern is lowercase only).
fn is_lowercase_hex(byte: u8) -> bool {
    byte.is_ascii_digit() || matches!(byte, b'a'..=b'f')
}

/// Drop every leftover test database on the server behind `server_url`; returns how
/// many were dropped. Runs when no test is running (before and after the test gate),
/// so `WITH (FORCE)` is safe. A failed drop fails CI with the name and the error.
pub fn sweep(server_url: &str) -> anyhow::Result<usize> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .context("building a runtime for the test-database sweep")?;
    runtime.block_on(sweep_on_server(server_url))
}

/// Connect, list, filter and drop: the sweep's SQL, in the runtime [`sweep`] builds.
async fn sweep_on_server(server_url: &str) -> anyhow::Result<usize> {
    let pool = sqlx::postgres::PgPool::connect(server_url)
        .await
        .context("connecting to the test server for the sweep")?;
    let rows = sqlx::query("SELECT datname FROM pg_database")
        .fetch_all(&pool)
        .await
        .context("listing databases for the sweep")?;
    let mut dropped = 0;
    for row in rows {
        let name: String = row
            .try_get(0)
            .context("reading a database name from pg_database")?;
        if !is_test_database_name(&name) {
            continue;
        }
        // The name passed [`is_test_database_name`]: lowercase hex and `_`, safe unquoted.
        sqlx::query(sqlx::AssertSqlSafe(format!(
            "DROP DATABASE IF EXISTS {name} WITH (FORCE)"
        )))
        .execute(&pool)
        .await
        .with_context(|| format!("dropping the test database {name}"))?;
        dropped += 1;
    }
    Ok(dropped)
}

#[cfg(test)]
mod tests {
    use super::is_test_database_name;

    /// The one shape the helpers create (`letopis_test_<32 lowercase hex>`) and the
    /// older shape kept for leftovers of older runs (`letopis_hub_test_<32 lowercase
    /// hex>`).
    #[test]
    fn the_helper_shapes_are_test_databases() {
        let hex = "0123456789abcdef0123456789abcdef";
        assert!(is_test_database_name(&format!("letopis_test_{hex}")));
        assert!(is_test_database_name(&format!("letopis_hub_test_{hex}")));
    }

    /// Everything else is skipped: the main database, empty, short or long suffixes,
    /// non-hex characters, upper case, wrong prefixes.
    #[test]
    fn everything_else_is_skipped() {
        let hex = "0123456789abcdef0123456789abcdef";
        let skip = |name: &str| {
            assert!(!is_test_database_name(name), "{name:?} must be skipped");
        };
        skip("letopis");
        skip("letopis_hub");
        skip("letopis_test_");
        skip("letopis_hub_test_");
        skip("letopis_test_short");
        skip(&format!("letopis_test_{}", &hex[..31]));
        skip(&format!("letopis_test_{}0", hex));
        skip(&format!("letopis_test_{}", "g".repeat(32)));
        skip(&format!("letopis_test_{}g", &hex[..31]));
        skip(&format!("LETOPIS_TEST_{hex}"));
        skip(&format!("letopis_TEST_{hex}"));
        skip(&format!("letopis_hub_{hex}"));
        skip("postgres");
        skip("template1");
        skip("");
    }
}
