//! `run` (not a dry run): uploads the records past the watermark to the mock hub and
//! saves the watermark per accepted batch. The fixture builder is duplicated from
//! `dry_run.rs` — `#[cfg(test)]` items are not reachable from here.

// Test code: a failed setup or assertion panicking is the point, matching the
// workspace's other integration tests.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use letopis_collect::{self, config, state};
use sqlx::ConnectOptions;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

/// A profile directory with the two fixture tables and `count` visits (ids 1..=count).
async fn fixture_profile(root: &Path, profile: &str, count: i64) {
    let dir = root.join(profile);
    std::fs::create_dir_all(&dir).expect("profile dir");
    let mut conn = sqlx::sqlite::SqliteConnectOptions::new()
        .filename(dir.join("places.sqlite"))
        .create_if_missing(true)
        .connect()
        .await
        .expect("connect");
    for sql in [
        "CREATE TABLE moz_places (id INTEGER PRIMARY KEY, url TEXT NOT NULL, title TEXT, hidden INTEGER NOT NULL DEFAULT 0)",
        "CREATE TABLE moz_historyvisits (id INTEGER PRIMARY KEY, place_id INTEGER NOT NULL, visit_date INTEGER NOT NULL, visit_type INTEGER NOT NULL)",
    ] {
        sqlx::query(sql).execute(&mut conn).await.expect("schema");
    }
    for id in 1..=count {
        sqlx::query("INSERT INTO moz_places (id, url, title, hidden) VALUES (?, ?, NULL, 0)")
            .bind(id)
            .bind(format!("https://example.com/{id}"))
            .execute(&mut conn)
            .await
            .expect("place");
        sqlx::query(
            "INSERT INTO moz_historyvisits (id, place_id, visit_date, visit_type) VALUES (?, ?, ?, 1)",
        )
        .bind(id)
        .bind(id)
        .bind(1_700_000_000_000_000 + id)
        .execute(&mut conn)
        .await
        .expect("visit");
    }
}

/// A config pointing at the fixture and the mock hub: root and profile forced, the
/// token a file in the fake home.
fn fixture_config(server: &MockServer, home: &Path, root: &Path) -> config::CollectConfig {
    std::fs::write(home.join("collect.token"), "run-test-token\n").expect("write token");
    let text = format!(
        "hub = \"{}\"\ntoken = \"file:~/collect.token\"\n[firefox]\nroot = \"{}\"\nprofile = \"prof\"\n",
        server.uri(),
        root.display()
    );
    config::from_str(&text, home).expect("fixture config")
}

#[tokio::test]
async fn run_uploads_and_saves_the_watermark() {
    letopis_collect::tls::ring_provider();
    let root = tempfile::tempdir().expect("root");
    let home = tempfile::tempdir().expect("home");
    let tmp_parent = tempfile::tempdir().expect("tmp parent");
    fixture_profile(root.path(), "prof", 2).await;
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/collect"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_string(r#"{"inserted": 2, "updated": 0, "unchanged": 0}"#),
        )
        .mount(&server)
        .await;
    let config = fixture_config(&server, home.path(), root.path());
    let state_path = home.path().join("state/collect.json");

    let result = letopis_collect::run(
        &config,
        &state::State::default(),
        home.path(),
        &state_path,
        &[std::time::Duration::ZERO],
        Some(tmp_parent.path()),
        None,
    )
    .await;
    let saved = state::load(&state_path).expect("load state");
    // A second run past the watermark finds nothing new: no request goes out.
    // The run completed, so the watermark stays and `last_run` moves.
    let result_again = letopis_collect::run(
        &config,
        &saved,
        home.path(),
        &state_path,
        &[std::time::Duration::ZERO],
        Some(tmp_parent.path()),
        None,
    )
    .await;
    let requests = server.received_requests().await.expect("requests");
    // The requests are taken and the server dropped before any unwrap or assert
    // can panic.
    drop(server);
    let outcome = result.expect("run").firefox.expect("firefox outcome");
    let report_again = result_again.expect("run again");
    assert_eq!(outcome.batches, 1);
    assert_eq!(outcome.records, 2);
    assert_eq!(outcome.inserted, 2);
    // The watermark covers both visits.
    assert_eq!(saved.firefox.map(|w| w.last_visit_id), Some(2));
    assert_eq!(report_again.firefox.expect("firefox outcome").batches, 0);
    assert_eq!(requests.len(), 1);
    let after = state::load(&state_path).expect("load state");
    assert_eq!(after.firefox, saved.firefox, "the watermark stays put");
    let last_run = after.last_run.expect("last_run is set");
    assert!(
        last_run > saved.last_run.expect("last_run is set"),
        "last_run must move on every completed run: {saved:?} -> {after:?}"
    );
}

/// A profile with a nullable `visit_date`, like some Firefox builds: rows are
/// (id, date in µs, `None` for NULL).
async fn nullable_profile(root: &Path, profile: &str, rows: &[(i64, Option<i64>)]) {
    let dir = root.join(profile);
    std::fs::create_dir_all(&dir).expect("profile dir");
    let mut conn = sqlx::sqlite::SqliteConnectOptions::new()
        .filename(dir.join("places.sqlite"))
        .create_if_missing(true)
        .connect()
        .await
        .expect("connect");
    for sql in [
        "CREATE TABLE moz_places (id INTEGER PRIMARY KEY, url TEXT NOT NULL, title TEXT, hidden INTEGER NOT NULL DEFAULT 0)",
        "CREATE TABLE moz_historyvisits (id INTEGER PRIMARY KEY, place_id INTEGER NOT NULL, visit_date INTEGER, visit_type INTEGER NOT NULL)",
    ] {
        sqlx::query(sql).execute(&mut conn).await.expect("schema");
    }
    for (id, date_us) in rows {
        sqlx::query("INSERT INTO moz_places (id, url, title, hidden) VALUES (?, ?, NULL, 0)")
            .bind(id)
            .bind(format!("https://example.com/{id}"))
            .execute(&mut conn)
            .await
            .expect("place");
        sqlx::query(
            "INSERT INTO moz_historyvisits (id, place_id, visit_date, visit_type) VALUES (?, ?, ?, 1)",
        )
        .bind(id)
        .bind(id)
        .bind(date_us)
        .execute(&mut conn)
        .await
        .expect("visit");
    }
}

#[tokio::test]
async fn the_final_watermark_keeps_the_previous_date_when_the_last_rows_had_bad_dates() {
    letopis_collect::tls::ring_provider();
    let root = tempfile::tempdir().expect("root");
    let home = tempfile::tempdir().expect("home");
    let tmp_parent = tempfile::tempdir().expect("tmp parent");
    // Visit 1 has a valid date; visit 2, the last one scanned, is NULL.
    nullable_profile(
        root.path(),
        "prof",
        &[(1, Some(1_700_000_000_000_001)), (2, None)],
    )
    .await;
    let server = MockServer::start().await;
    let config = fixture_config(&server, home.path(), root.path());
    let state_path = home.path().join("state/collect.json");
    // The previous watermark holds visit 1's real date.
    let state = state::State {
        firefox: Some(state::FirefoxWatermark {
            last_visit_id: 1,
            last_visit_date_us: 1_700_000_000_000_001,
        }),
        folders: None,
        last_run: None,
    };

    let result = letopis_collect::run(
        &config,
        &state,
        home.path(),
        &state_path,
        &[std::time::Duration::ZERO],
        Some(tmp_parent.path()),
        None,
    )
    .await;
    // The requests are taken and the server dropped before the result's own
    // unwrap and the asserts can panic.
    let requests = server.received_requests().await.expect("requests");
    drop(server);
    let report = result.expect("run");
    // The NULL row makes no record: nothing to upload.
    assert_eq!(report.firefox.expect("firefox outcome").batches, 0);
    assert_eq!(requests.len(), 0);
    let saved = state::load(&state_path).expect("load state");
    // The watermark passes the bad row, but keeps the previous real date.
    assert_eq!(
        saved.firefox,
        Some(state::FirefoxWatermark {
            last_visit_id: 2,
            last_visit_date_us: 1_700_000_000_000_001,
        })
    );
}

/// A config for the folders fixture: hub and token, Firefox off, `[folders]` on the
/// tree.
fn folders_fixture_config(server: &MockServer, home: &Path, tree: &Path) -> config::CollectConfig {
    std::fs::write(home.join("collect.token"), "run-test-token\n").expect("write token");
    let text = format!(
        "hub = \"{}\"\ntoken = \"file:~/collect.token\"\n[firefox]\nenabled = false\n[folders]\nenabled = true\npaths = [\"{}\"]\n",
        server.uri(),
        tree.display()
    );
    config::from_str(&text, home).expect("fixture config")
}

#[tokio::test]
async fn folders_run_uploads_through_the_client_and_a_second_run_sends_nothing() {
    letopis_collect::tls::ring_provider();
    let home = tempfile::tempdir().expect("home");
    let tree = tempfile::tempdir().expect("tree");
    std::fs::write(tree.path().join("note.md"), "hello").expect("note");
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/collect"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_string(r#"{"inserted": 1, "updated": 0, "unchanged": 0}"#),
        )
        .mount(&server)
        .await;
    let config = folders_fixture_config(&server, home.path(), tree.path());
    let state_path = home.path().join("state/collect.json");

    let result = letopis_collect::run(
        &config,
        &state::State::default(),
        home.path(),
        &state_path,
        &[std::time::Duration::ZERO],
        None,
        None,
    )
    .await;
    let saved = state::load(&state_path).expect("load state");
    // A second run: the file is unchanged, nothing is sent again.
    let result_again = letopis_collect::run(
        &config,
        &saved,
        home.path(),
        &state_path,
        &[std::time::Duration::ZERO],
        None,
        None,
    )
    .await;
    let requests = server.received_requests().await.expect("requests");
    // The requests are taken and the server dropped before any unwrap or assert
    // can panic.
    drop(server);
    let outcome = result.expect("run").folders.expect("folders outcome");
    let report_again = result_again.expect("run again");
    assert_eq!(outcome.records, 1);
    assert_eq!(outcome.inserted, 1);
    // The hub received a file record: kind, key = path, title, the beginning text.
    assert_eq!(requests.len(), 1);
    let body: serde_json::Value = serde_json::from_slice(&requests[0].body).expect("body is JSON");
    let record = &body["records"][0];
    assert_eq!(record["kind"], "file");
    assert_eq!(
        record["key"],
        tree.path().join("note.md").to_string_lossy().as_ref()
    );
    assert_eq!(record["title"], "note.md");
    assert_eq!(record["text"], "hello");
    // The accepted batch left the file in the state.
    let files = saved.folders.as_ref().expect("folders state").files.clone();
    assert_eq!(files.len(), 1);
    assert_eq!(report_again.folders.expect("folders outcome").records, 0);
    assert_eq!(requests.len(), 1);
}

#[tokio::test]
async fn folders_state_is_written_only_after_an_accepted_batch() {
    letopis_collect::tls::ring_provider();
    let home = tempfile::tempdir().expect("home");
    let tree = tempfile::tempdir().expect("tree");
    std::fs::write(tree.path().join("note.md"), "hello").expect("note");
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/collect"))
        .respond_with(ResponseTemplate::new(500))
        .mount(&server)
        .await;
    let config = folders_fixture_config(&server, home.path(), tree.path());
    let state_path = home.path().join("state/collect.json");
    let result = letopis_collect::run(
        &config,
        &state::State::default(),
        home.path(),
        &state_path,
        &[std::time::Duration::ZERO],
        None,
        None,
    )
    .await;
    // The server is dropped before the result's own unwrap can panic.
    drop(server);
    let err = result.expect_err("the batch fails every attempt");
    assert!(
        matches!(err, letopis_collect::RunError::Upload(_)),
        "{err:?}"
    );
    // No batch was accepted: no folders state was written.
    let saved = state::load(&state_path).expect("load state");
    assert!(saved.folders.is_none());
}

#[tokio::test]
async fn a_truncated_walk_is_reported_by_the_run() {
    letopis_collect::tls::ring_provider();
    let home = tempfile::tempdir().expect("home");
    let tree = tempfile::tempdir().expect("tree");
    for name in ["a.md", "b.md", "c.md"] {
        std::fs::write(tree.path().join(name), "x").expect("file");
    }
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/collect"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_string(r#"{"inserted": 2, "updated": 0, "unchanged": 0}"#),
        )
        .mount(&server)
        .await;
    let mut config = folders_fixture_config(&server, home.path(), tree.path());
    config.folders.max_files = 2;
    let state_path = home.path().join("state/collect.json");

    let result = letopis_collect::run(
        &config,
        &state::State::default(),
        home.path(),
        &state_path,
        &[std::time::Duration::ZERO],
        None,
        None,
    )
    .await;
    // The server is dropped before the result's own unwrap can panic.
    drop(server);
    let report = result.expect("run");
    // The walk summary is carried into the report, counts only.
    let summary = report
        .folders_walk
        .as_ref()
        .expect("the walk summary is carried");
    assert!(summary.truncated, "the stop must be reported");
    assert_eq!(summary.files_seen, 2);
    assert_eq!(report.folders.as_ref().expect("folders outcome").records, 2);
    // And the printed lines carry it.
    let lines = letopis_collect::output::run_lines(&report);
    assert!(
        lines
            .iter()
            .any(|line| line == "folders: stopped at max_files (2)"),
        "{lines:?}"
    );
}

/// Answers `POST /v1/collect` and removes `gone` when the first request arrives, then
/// answers at once — no delay, no timer, deterministic. Batch 2 — built only after
/// batch 1 was accepted — reads its own text now and finds the file gone; if texts
/// were read up front, batch 2's record would still carry the text and the test fails.
struct RemoveOnFirstRequest {
    gone: PathBuf,
    first: AtomicBool,
}

impl wiremock::Respond for RemoveOnFirstRequest {
    fn respond(&self, _request: &wiremock::Request) -> ResponseTemplate {
        let first = !self.first.swap(true, Ordering::SeqCst);
        if first {
            std::fs::remove_file(&self.gone).expect("remove f500");
        }
        let inserted = if first { 500 } else { 1 };
        ResponseTemplate::new(200).set_body_string(format!(
            r#"{{"inserted": {inserted}, "updated": 0, "unchanged": 0}}"#
        ))
    }
}

#[tokio::test]
async fn each_batch_reads_its_own_text_after_the_previous_batch() {
    letopis_collect::tls::ring_provider();
    let home = tempfile::tempdir().expect("home");
    let tree = tempfile::tempdir().expect("tree");
    // 501 files: batch 1 holds 500 records, batch 2 holds one.
    for i in 0..501u32 {
        std::fs::write(tree.path().join(format!("f{i:03}.md")), format!("text{i}")).expect("file");
    }
    let server = MockServer::start().await;
    // The first request removes the batch-2 file as it arrives, so batch 2 — built
    // only after batch 1 was accepted — reads its own text and finds it gone.
    let last = tree.path().join("f500.md");
    Mock::given(method("POST"))
        .and(path("/v1/collect"))
        .respond_with(RemoveOnFirstRequest {
            gone: last,
            first: AtomicBool::new(false),
        })
        .mount(&server)
        .await;
    let config = folders_fixture_config(&server, home.path(), tree.path());
    let state_path = home.path().join("state/collect.json");

    let result = letopis_collect::run(
        &config,
        &state::State::default(),
        home.path(),
        &state_path,
        &[std::time::Duration::ZERO],
        None,
        None,
    )
    .await;
    // The requests are taken and the server dropped before the result's own
    // unwrap and the asserts can panic.
    let requests = server.received_requests().await.expect("requests");
    drop(server);
    let report = result.expect("run");
    assert_eq!(
        report.folders.as_ref().expect("folders outcome").records,
        501
    );
    assert_eq!(requests.len(), 2);
    let first: serde_json::Value = serde_json::from_slice(&requests[0].body).expect("body 1");
    assert_eq!(first["records"].as_array().expect("records 1").len(), 500);
    let second: serde_json::Value = serde_json::from_slice(&requests[1].body).expect("body 2");
    let record = &second["records"][0];
    assert_eq!(record["title"], "f500.md");
    assert!(
        record["text"].is_null(),
        "batch 2 reads its own text after the delete: {record}"
    );
    // Every file is tracked, the removed one with its metadata only.
    let saved = state::load(&state_path).expect("load state");
    assert_eq!(saved.folders.expect("folders state").files.len(), 501);
}

#[tokio::test]
async fn a_refused_batch_two_leaves_batch_one_in_the_state() {
    letopis_collect::tls::ring_provider();
    let home = tempfile::tempdir().expect("home");
    let tree = tempfile::tempdir().expect("tree");
    // 501 files: batch 1 (500 records) is accepted, batch 2 (one) is refused.
    for i in 0..501u32 {
        std::fs::write(tree.path().join(format!("f{i:03}.md")), format!("text{i}")).expect("file");
    }
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/collect"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_string(r#"{"inserted": 500, "updated": 0, "unchanged": 0}"#),
        )
        .up_to_n_times(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/v1/collect"))
        .respond_with(ResponseTemplate::new(400))
        .mount(&server)
        .await;
    let config = folders_fixture_config(&server, home.path(), tree.path());
    let state_path = home.path().join("state/collect.json");

    let result = letopis_collect::run(
        &config,
        &state::State::default(),
        home.path(),
        &state_path,
        &[std::time::Duration::ZERO],
        None,
        None,
    )
    .await;
    // The requests are taken and the server dropped before the result's own
    // unwrap and the asserts can panic.
    let requests = server.received_requests().await.expect("requests");
    drop(server);
    let err = result.expect_err("batch 2 is refused");
    // Batch 1 was accepted, batch 2 refused at once: two requests went out.
    assert_eq!(requests.len(), 2);
    assert!(
        matches!(
            err,
            letopis_collect::RunError::Upload(letopis_collect::upload::UploadError::Refused(400))
        ),
        "{err:?}"
    );
    // The state holds exactly batch 1's files: 500 tracked, the batch-2 file gone
    // from the state (never deleted on the hub, simply not yet sent).
    let saved = state::load(&state_path).expect("load state");
    let files = saved.folders.as_ref().expect("folders state").files.clone();
    assert_eq!(files.len(), 500);
    let last = tree.path().join("f500.md").to_string_lossy().into_owned();
    assert!(
        !files.contains_key(&last),
        "batch 2's file is not in the state"
    );
    // The next run resends only batch 2's file.
    let server2 = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/collect"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_string(r#"{"inserted": 1, "updated": 0, "unchanged": 0}"#),
        )
        .mount(&server2)
        .await;
    let mut config = config;
    config.hub = server2.uri();
    let result = letopis_collect::run(
        &config,
        &saved,
        home.path(),
        &state_path,
        &[std::time::Duration::ZERO],
        None,
        None,
    )
    .await;
    // The requests are taken and the server dropped before the result's own
    // unwrap and the asserts can panic.
    let requests = server2.received_requests().await.expect("requests");
    drop(server2);
    let report = result.expect("second run");
    assert_eq!(report.folders.as_ref().expect("folders outcome").records, 1);
    assert_eq!(requests.len(), 1);
    let body: serde_json::Value = serde_json::from_slice(&requests[0].body).expect("body");
    let record = &body["records"][0];
    assert_eq!(record["title"], "f500.md");
    let saved = state::load(&state_path).expect("load state");
    assert_eq!(saved.folders.expect("folders state").files.len(), 501);
}

#[tokio::test]
async fn run_uses_the_hubs_firefox_exclude_hosts() {
    letopis_collect::tls::ring_provider();
    let root = tempfile::tempdir().expect("root");
    let home = tempfile::tempdir().expect("home");
    let tmp_parent = tempfile::tempdir().expect("tmp parent");
    // The fixture's visits are all on example.com.
    fixture_profile(root.path(), "prof", 2).await;
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/v1/collect/settings"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_string(r#"{"firefox": {"exclude_hosts": ["example.com"]}}"#),
        )
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/v1/collect"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_string(r#"{"inserted": 2, "updated": 0, "unchanged": 0}"#),
        )
        .mount(&server)
        .await;
    let base = fixture_config(&server, home.path(), root.path());
    let state_path = home.path().join("state/collect.json");

    // The hub's exclusions apply: every visit is excluded, nothing is uploaded.
    let (config, settings) =
        letopis_collect::hub_settings::resolve(base.clone(), home.path(), true).await;
    let result = letopis_collect::run(
        &config,
        &state::State::default(),
        home.path(),
        &state_path,
        &[std::time::Duration::ZERO],
        Some(tmp_parent.path()),
        None,
    )
    .await;
    let first_requests = server.received_requests().await.expect("requests");
    // `--no-hub-settings` (resolve disabled): the file's config, records posted.
    let (config, disabled_settings) =
        letopis_collect::hub_settings::resolve(base, home.path(), false).await;
    let result_again = letopis_collect::run(
        &config,
        &state::State::default(),
        home.path(),
        &state_path,
        &[std::time::Duration::ZERO],
        Some(tmp_parent.path()),
        None,
    )
    .await;
    let requests = server.received_requests().await.expect("requests");
    // The requests are taken and the server dropped before any unwrap or assert
    // can panic.
    drop(server);
    let report = result.expect("run");
    let report_again = result_again.expect("run");
    assert!(
        matches!(settings, letopis_collect::hub_settings::Settings::Remote(_)),
        "{settings:?}"
    );
    assert_eq!(report.firefox.expect("firefox outcome").batches, 0);
    assert_eq!(
        first_requests
            .iter()
            .filter(|r| r.url.path() == "/v1/collect")
            .count(),
        0,
        "no upload reaches the mock while the hub's exclusions apply"
    );
    assert_eq!(
        disabled_settings,
        letopis_collect::hub_settings::Settings::Local(
            letopis_collect::hub_settings::Reason::Disabled
        )
    );
    assert!(
        config.firefox.exclude_hosts.is_empty(),
        "the file's config is kept"
    );
    assert_eq!(report_again.firefox.expect("firefox outcome").records, 2);
    assert_eq!(
        requests
            .iter()
            .filter(|r| r.url.path() == "/v1/collect")
            .count(),
        1
    );
}
