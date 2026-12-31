//! `run --dry-run`: reads the Firefox source past the watermark, sends nothing (the
//! upload client is) and writes no state. The fixture builder is duplicated from
//! the firefox unit tests — `#[cfg(test)]` items are not reachable from here.

// Test code: a failed setup or assertion panicking is the point, matching the
// workspace's other integration tests.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::path::Path;

use letopis_collect::{self, config, state};
use sqlx::ConnectOptions;

/// A profile directory with the two fixture tables and one visit.
async fn fixture_profile(root: &Path, profile: &str) {
    let dir = root.join(profile);
    std::fs::create_dir_all(&dir).expect("profile dir");
    let mut conn = sqlx::sqlite::SqliteConnectOptions::new()
        .filename(dir.join("places.sqlite"))
        .create_if_missing(true)
        .connect()
        .await
        .expect("connect");
    sqlx::query(
        "CREATE TABLE moz_places (id INTEGER PRIMARY KEY, url TEXT NOT NULL, title TEXT, hidden INTEGER NOT NULL DEFAULT 0)",
    )
    .execute(&mut conn)
    .await
    .expect("places");
    sqlx::query(
        "CREATE TABLE moz_historyvisits (id INTEGER PRIMARY KEY, place_id INTEGER NOT NULL, visit_date INTEGER NOT NULL, visit_type INTEGER NOT NULL)",
    )
    .execute(&mut conn)
    .await
    .expect("visits");
    sqlx::query("INSERT INTO moz_places (id, url, title, hidden) VALUES (?, ?, ?, ?)")
        .bind(1i64)
        .bind("https://example.com/x")
        .bind(Option::<String>::None)
        .bind(0i64)
        .execute(&mut conn)
        .await
        .expect("place");
    sqlx::query(
        "INSERT INTO moz_historyvisits (id, place_id, visit_date, visit_type) VALUES (?, ?, ?, ?)",
    )
    .bind(1i64)
    .bind(1i64)
    .bind(1_700_000_000_000_000i64)
    .bind(1i64)
    .execute(&mut conn)
    .await
    .expect("visit");
}

/// A config pointing at the fixture: root and profile forced, token in the fake home.
fn fixture_config(home: &Path, root: &Path) -> config::CollectConfig {
    let text = format!(
        "hub = \"https://letopis.lan\"\ntoken = \"file:~/collect.token\"\n[firefox]\nroot = \"{}\"\nprofile = \"prof\"\n",
        root.display()
    );
    config::from_str(&text, home).expect("fixture config")
}

#[tokio::test]
async fn dry_run_sends_nothing_and_writes_no_state() {
    let root = tempfile::tempdir().expect("root");
    let home = tempfile::tempdir().expect("home");
    let tmp_parent = tempfile::tempdir().expect("tmp parent");
    fixture_profile(root.path(), "prof").await;
    let fixture = fixture_config(home.path(), root.path());
    // A state file on disk; the dry run must leave it byte-identical.
    let state_path = home.path().join("state/collect.json");
    let existing = state::State::default();
    state::save(&existing, &state_path).expect("save state");
    let before = std::fs::read(&state_path).expect("read state");
    let loaded = state::load(&state_path).expect("load state");
    assert_eq!(loaded, existing);

    let report = letopis_collect::dry_run(
        &fixture,
        &loaded,
        home.path(),
        Some(tmp_parent.path()),
        None,
    )
    .await
    .expect("dry run");
    let firefox = report.firefox.expect("firefox summary");
    assert_eq!(firefox.count, 1);
    assert_eq!(firefox.after_visit_id, 0);
    assert_eq!(firefox.hosts, ["example.com"]);

    // The state file is untouched: same bytes, no staged temp next to it.
    assert_eq!(std::fs::read(&state_path).expect("read state"), before);
    assert!(!state_path.with_extension("json.tmp").exists());
    // The token file was never read or created.
    assert!(!home.path().join("collect.token").exists());
    // The private copy is gone.
    let leftovers: Vec<String> = std::fs::read_dir(tmp_parent.path())
        .expect("read tmp parent")
        .filter_map(Result::ok)
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .filter(|name| name.starts_with("letopis-collect-"))
        .collect();
    assert!(
        leftovers.is_empty(),
        "temp copies left behind: {leftovers:?}"
    );
}

#[tokio::test]
async fn disabled_source_reports_nothing() {
    let root = tempfile::tempdir().expect("root");
    let home = tempfile::tempdir().expect("home");
    let tmp_parent = tempfile::tempdir().expect("tmp parent");
    fixture_profile(root.path(), "prof").await;
    let mut fixture = fixture_config(home.path(), root.path());
    fixture.firefox.enabled = false;
    let report = letopis_collect::dry_run(
        &fixture,
        &state::State::default(),
        home.path(),
        Some(tmp_parent.path()),
        None,
    )
    .await
    .expect("dry run");
    assert!(report.firefox.is_none());
    assert!(report.folders.is_none());
}
