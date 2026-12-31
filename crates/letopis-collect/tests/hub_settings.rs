//! `resolve` over wiremock: the hub's answer applied over the file, the fallbacks
//! (404, a refused token, 5xx, unreachable, an invalid answer, disabled), and the
//! director's rule tested on the **real binary**: a run that cannot learn its
//! settings exits non-zero having sent nothing. Every test starts with
//! `letopis_collect::tls::ring_provider()` (as `tests/run_upload.rs` does) and writes
//! its token file in a tempdir `home`.

// Test code: a failed setup or assertion panicking is the point, matching the
// workspace's other integration tests.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::path::{Path, PathBuf};

use letopis_collect::{config, hub_settings};
use sqlx::ConnectOptions;
use wiremock::matchers::{header, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

/// The fixed token text every test writes to its tempdir home.
const TOKEN: &str = "hub-settings-test-token";

/// A config pointing at `server_uri`, the token a file in `home` (never an env var —
/// `set_var` is refused), no CA cert.
fn fixture(server_uri: &str, home: &Path) -> config::CollectConfig {
    std::fs::write(home.join("collect.token"), format!("{TOKEN}\n")).expect("write token");
    config::from_str(
        &format!("hub = \"{server_uri}\"\ntoken = \"file:~/collect.token\"\n"),
        home,
    )
    .expect("fixture config")
}

/// The mock for `GET /v1/collect/settings` answering `template`; the request must
/// carry the fixed token as bearer.
fn settings_mock(template: ResponseTemplate) -> Mock {
    Mock::given(method("GET"))
        .and(path("/v1/collect/settings"))
        .and(header("authorization", format!("Bearer {TOKEN}")))
        .respond_with(template)
}

#[tokio::test]
async fn a_hub_section_overrides_the_file() {
    letopis_collect::tls::ring_provider();
    let server = MockServer::start().await;
    settings_mock(
        ResponseTemplate::new(200).set_body_string(
            r#"{"firefox": {"exclude_hosts": ["example.com"], "keep_query": true}}"#,
        ),
    )
    .mount(&server)
    .await;
    let home = tempfile::tempdir().expect("home");
    let base = fixture(&server.uri(), home.path());
    let (merged, settings) = hub_settings::resolve(base.clone(), home.path(), true).await;
    // The requests are taken and the server dropped before any assert can
    // panic: a `MockServer` dropped during a panic's unwind parks in
    // its verify and hangs the test binary.
    let requests = server.received_requests().await.expect("requests");
    drop(server);
    assert_eq!(requests.len(), 1);
    assert_eq!(
        settings,
        hub_settings::Settings::Remote(hub_settings::Applied {
            firefox: true,
            folders: false
        })
    );
    assert_eq!(merged.firefox.exclude_hosts, ["example.com"]);
    assert!(merged.firefox.keep_query);
    // The machine-local keys stay the file's.
    assert_eq!(merged.hub, base.hub);
    assert_eq!(merged.token, base.token);
    assert_eq!(merged.ca_cert, base.ca_cert);
    // Absent keys keep the file's value.
    assert_eq!(merged.firefox.enabled, base.firefox.enabled);
    assert_eq!(merged.folders, base.folders);
}

#[tokio::test]
async fn a_404_means_the_file_is_used() {
    letopis_collect::tls::ring_provider();
    let server = MockServer::start().await;
    settings_mock(ResponseTemplate::new(404).set_body_string(r#"{"error": "not found"}"#))
        .expect(1)
        .mount(&server)
        .await;
    let home = tempfile::tempdir().expect("home");
    let base = fixture(&server.uri(), home.path());
    let (merged, settings) = hub_settings::resolve(base.clone(), home.path(), true).await;
    // The requests are taken and the server dropped before any assert can
    // panic.
    let requests = server.received_requests().await.expect("requests");
    drop(server);
    assert_eq!(requests.len(), 1);
    assert_eq!(
        settings,
        hub_settings::Settings::Local(hub_settings::Reason::NoSection)
    );
    assert_eq!(merged, base, "the untouched file config is used");
}

#[tokio::test]
async fn a_plain_text_404_is_unreachable_and_names_the_proxy() {
    letopis_collect::tls::ring_provider();
    let server = MockServer::start().await;
    // A proxy that does not forward the route answers a 404 of its own (nginx,
    // say: plain text "not found"): not the hub's, so nothing is sent with the
    // file's settings.
    settings_mock(
        ResponseTemplate::new(404)
            .insert_header("content-type", "text/plain")
            .set_body_string("not found\n"),
    )
    .expect(1)
    .mount(&server)
    .await;
    let home = tempfile::tempdir().expect("home");
    let base = fixture(&server.uri(), home.path());
    let (merged, settings) = hub_settings::resolve(base.clone(), home.path(), true).await;
    // The requests are taken and the server dropped before any assert can
    // panic.
    let requests = server.received_requests().await.expect("requests");
    drop(server);
    assert_eq!(requests.len(), 1);
    assert!(
        matches!(
            settings,
            hub_settings::Settings::Local(hub_settings::Reason::Unreachable(_))
        ),
        "{settings:?}"
    );
    assert!(
        hub_settings::failed(&settings),
        "a foreign 404 is a hard failure"
    );
    let detail = hub_settings::detail(&settings).expect("the cause is carried");
    assert!(
        detail.contains("the address answered, but not as Letopis"),
        "{detail}"
    );
    assert!(
        detail.contains("does the proxy forward /v1/collect/settings?"),
        "{detail}"
    );
    assert_eq!(merged, base, "the untouched file config is used");
}

#[tokio::test]
async fn a_json_404_that_is_not_the_hubs_is_unreachable() {
    letopis_collect::tls::ring_provider();
    let server = MockServer::start().await;
    // JSON, but not the hub's own `{"error": "not found"}`: still not a "no
    // section" answer.
    settings_mock(ResponseTemplate::new(404).set_body_string(r#"{"error": "nope"}"#))
        .expect(1)
        .mount(&server)
        .await;
    let home = tempfile::tempdir().expect("home");
    let base = fixture(&server.uri(), home.path());
    let (merged, settings) = hub_settings::resolve(base.clone(), home.path(), true).await;
    // The requests are taken and the server dropped before any assert can
    // panic.
    let requests = server.received_requests().await.expect("requests");
    drop(server);
    assert_eq!(requests.len(), 1);
    assert!(
        matches!(
            settings,
            hub_settings::Settings::Local(hub_settings::Reason::Unreachable(_))
        ),
        "{settings:?}"
    );
    assert!(
        hub_settings::detail(&settings).is_some(),
        "the cause is carried"
    );
    assert_eq!(merged, base, "the untouched file config is used");
}

#[tokio::test]
async fn a_refused_token_falls_back() {
    letopis_collect::tls::ring_provider();
    let server = MockServer::start().await;
    settings_mock(ResponseTemplate::new(401))
        .expect(1)
        .mount(&server)
        .await;
    let home = tempfile::tempdir().expect("home");
    let base = fixture(&server.uri(), home.path());
    let (merged, settings) = hub_settings::resolve(base.clone(), home.path(), true).await;
    // The requests are taken and the server dropped before any assert can
    // panic.
    let requests = server.received_requests().await.expect("requests");
    drop(server);
    assert_eq!(requests.len(), 1);
    assert_eq!(
        settings,
        hub_settings::Settings::Local(hub_settings::Reason::Rejected)
    );
    assert_eq!(merged, base, "the untouched file config is used");
}

#[tokio::test]
async fn a_5xx_falls_back_without_retrying() {
    letopis_collect::tls::ring_provider();
    let server = MockServer::start().await;
    settings_mock(ResponseTemplate::new(500))
        .expect(1)
        .mount(&server)
        .await;
    let home = tempfile::tempdir().expect("home");
    let base = fixture(&server.uri(), home.path());
    let (merged, settings) = hub_settings::resolve(base.clone(), home.path(), true).await;
    // Exactly one request: the settings fetch never retries. The requests are
    // taken and the server dropped before any assert can panic.
    let requests = server.received_requests().await.expect("requests");
    drop(server);
    assert_eq!(requests.len(), 1);
    assert_eq!(
        settings,
        hub_settings::Settings::Local(hub_settings::Reason::Unreachable(None))
    );
    assert_eq!(merged, base, "the untouched file config is used");
}

#[tokio::test]
async fn an_unreachable_hub_falls_back() {
    letopis_collect::tls::ring_provider();
    // A closed port: connection refusal is immediate, no short-timeout client needed.
    let home = tempfile::tempdir().expect("home");
    std::fs::write(home.path().join("collect.token"), format!("{TOKEN}\n")).expect("write token");
    let base = config::from_str(
        "hub = \"http://127.0.0.1:1\"\ntoken = \"file:~/collect.token\"\n",
        home.path(),
    )
    .expect("fixture config");
    let (merged, settings) = hub_settings::resolve(base.clone(), home.path(), true).await;
    assert_eq!(
        settings,
        hub_settings::Settings::Local(hub_settings::Reason::Unreachable(None))
    );
    assert_eq!(merged, base, "the untouched file config is used");
}

#[tokio::test]
async fn a_missing_token_file_names_the_problem_and_never_a_token() {
    letopis_collect::tls::ring_provider();
    // A missing token file: the stop carries the upload step's own words, which
    // name the file problem and never hold a token value.
    let home = tempfile::tempdir().expect("home");
    std::fs::write(home.path().join("collect.token"), format!("{TOKEN}\n")).expect("write token");
    let base = config::from_str(
        "hub = \"http://127.0.0.1:1\"\ntoken = \"file:~/missing.token\"\n",
        home.path(),
    )
    .expect("fixture config");
    let (merged, settings) = hub_settings::resolve(base.clone(), home.path(), true).await;
    assert_eq!(merged, base, "the untouched file config is used");
    let detail = hub_settings::detail(&settings).expect("the cause is carried");
    assert!(detail.contains("token file"), "{detail}");
    assert!(
        !detail.contains(TOKEN),
        "the token must never appear: {detail}"
    );
    // A bad CA cert is named the same way.
    let home = tempfile::tempdir().expect("home2");
    std::fs::write(home.path().join("collect.token"), format!("{TOKEN}\n")).expect("write token");
    let base = config::from_str(
        "hub = \"http://127.0.0.1:1\"\ntoken = \"file:~/collect.token\"\nca_cert = \"~/missing-ca.crt\"\n",
        home.path(),
    )
    .expect("fixture config");
    let (_, settings) = hub_settings::resolve(base, home.path(), true).await;
    let detail = hub_settings::detail(&settings).expect("the cause is carried");
    assert!(detail.contains("ca_cert"), "{detail}");
    assert!(
        !detail.contains(TOKEN),
        "the token must never appear: {detail}"
    );
}

#[tokio::test]
async fn disabled_never_calls_the_hub() {
    letopis_collect::tls::ring_provider();
    let server = MockServer::start().await;
    settings_mock(ResponseTemplate::new(200).set_body_string(r#"{"firefox": {"enabled": false}}"#))
        .expect(0)
        .mount(&server)
        .await;
    let home = tempfile::tempdir().expect("home");
    let base = fixture(&server.uri(), home.path());
    let (merged, settings) = hub_settings::resolve(base.clone(), home.path(), false).await;
    // The requests are taken and the server dropped before any assert can
    // panic.
    let requests = server.received_requests().await.expect("requests");
    drop(server);
    assert_eq!(requests.len(), 0);
    assert_eq!(
        settings,
        hub_settings::Settings::Local(hub_settings::Reason::Disabled)
    );
    assert_eq!(merged, base, "the untouched file config is used");
}

#[tokio::test]
async fn an_empty_hub_answer_is_no_section() {
    letopis_collect::tls::ring_provider();
    let server = MockServer::start().await;
    settings_mock(ResponseTemplate::new(200).set_body_string("{}"))
        .expect(1)
        .mount(&server)
        .await;
    let home = tempfile::tempdir().expect("home");
    let base = fixture(&server.uri(), home.path());
    let (merged, settings) = hub_settings::resolve(base.clone(), home.path(), true).await;
    // The requests are taken and the server dropped before any assert can
    // panic.
    let requests = server.received_requests().await.expect("requests");
    drop(server);
    assert_eq!(requests.len(), 1);
    assert_eq!(
        settings,
        hub_settings::Settings::Local(hub_settings::Reason::NoSection)
    );
    assert_eq!(
        merged, base,
        "an answer that supplies nothing changes nothing"
    );
}

#[tokio::test]
async fn invalid_hub_answers_fall_back_whole() {
    letopis_collect::tls::ring_provider();
    let server = MockServer::start().await;
    // One valid key alongside a machine-local one: the whole answer is ignored.
    settings_mock(ResponseTemplate::new(200).set_body_string(
        r#"{"firefox": {"exclude_hosts": ["example.com"], "root": "/elsewhere"}}"#,
    ))
    .expect(1)
    .mount(&server)
    .await;
    let home = tempfile::tempdir().expect("home");
    let base = fixture(&server.uri(), home.path());
    let (merged, settings) = hub_settings::resolve(base.clone(), home.path(), true).await;
    // The requests are taken and the server dropped before any assert can
    // panic.
    let requests = server.received_requests().await.expect("requests");
    drop(server);
    assert_eq!(requests.len(), 1);
    assert_eq!(
        settings,
        hub_settings::Settings::Local(hub_settings::Reason::Invalid)
    );
    assert_eq!(merged, base, "the whole answer is ignored, nothing applied");
}

#[tokio::test]
async fn the_token_never_appears_in_any_returned_value() {
    letopis_collect::tls::ring_provider();
    // One server per answer shape: a success, each failure, and disabled (no call).
    let answers = [
        ResponseTemplate::new(200)
            .set_body_string(r#"{"firefox": {"exclude_hosts": ["example.com"]}}"#),
        ResponseTemplate::new(404),
        ResponseTemplate::new(401),
        ResponseTemplate::new(500),
        ResponseTemplate::new(200).set_body_string(r#"{"firefox": {"root": "/x"}}"#),
    ];
    for answer in answers {
        let server = MockServer::start().await;
        settings_mock(answer.clone()).mount(&server).await;
        let home = tempfile::tempdir().expect("home");
        let (merged, settings) =
            hub_settings::resolve(fixture(&server.uri(), home.path()), home.path(), true).await;
        // The server is dropped before any assert can panic.
        drop(server);
        let text = format!("{merged:?} {settings:?}");
        assert!(
            !text.contains(TOKEN),
            "the token leaked into a returned value: {text}"
        );
    }
    // Disabled: the hub is never asked, and nothing returned carries the token.
    let server = MockServer::start().await;
    settings_mock(ResponseTemplate::new(200))
        .expect(0)
        .mount(&server)
        .await;
    let home = tempfile::tempdir().expect("home");
    let (merged, settings) =
        hub_settings::resolve(fixture(&server.uri(), home.path()), home.path(), false).await;
    // The server is dropped before any assert can panic.
    drop(server);
    let text = format!("{merged:?} {settings:?}");
    assert!(
        !text.contains(TOKEN),
        "the token leaked into a returned value: {text}"
    );
}

/// A profile directory with `count` visits (ids 1..=count), all on example.com —
/// the fixture builder duplicated from `tests/run_upload.rs`.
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

/// The shared binary-test fixture: a profile with two visits (all on example.com),
/// the token, the config and a pre-written state file. The mock answers while the
/// spawned process runs (the binary tests are multi-thread tokio tests). The root
/// TempDir is returned last so the caller keeps it alive until the test ends.
async fn binary_fixture(server_uri: &str) -> (tempfile::TempDir, PathBuf, tempfile::TempDir) {
    let root = tempfile::tempdir().expect("root");
    fixture_profile(root.path(), "prof", 2).await;
    let home = tempfile::tempdir().expect("home");
    std::fs::write(home.path().join("collect.token"), format!("{TOKEN}\n")).expect("write token");
    std::fs::write(
        home.path().join("collect.toml"),
        format!(
            "hub = \"{server_uri}\"\ntoken = \"file:~/collect.token\"\n[firefox]\nroot = \"{}\"\nprofile = \"prof\"\n",
            root.path().display()
        ),
    )
    .expect("config");
    let state_path = home.path().join("state/collect.json");
    std::fs::create_dir_all(state_path.parent().expect("state parent")).expect("state dir");
    std::fs::write(&state_path, "{}\n").expect("initial state");
    (home, state_path, root)
}

// The test spawns the collector's own binary to check the wiring — the binary is
// the composition root (R5), and only the binary knows the stop rule.
#[allow(
    clippy::disallowed_methods,
    reason = "test spawns the collector binary to check the CLI wiring"
)]
/// Runs the real binary with the fixture config and `args`; returns its output.
fn run_binary(home: &Path, args: &[&str]) -> std::process::Output {
    let mut command = std::process::Command::new(env!("CARGO_BIN_EXE_letopis-collect"));
    command
        .args(args)
        .arg("--config")
        .arg(home.join("collect.toml"))
        .arg("--state")
        .arg(home.join("state/collect.json"))
        .env("HOME", home)
        // The mock is on loopback: a machine-wide proxy must never take its
        // request away.
        .env("NO_PROXY", "127.0.0.1,localhost");
    command.output().expect("spawn the binary")
}

/// A settings failure stops the real run before any source is read: non-zero exit,
/// no request to the working upload route, the state file's bytes unchanged, and
/// the output says nothing was sent. `answer` is the settings route's answer.
async fn a_settings_failure_stops_the_binary(answer: ResponseTemplate) {
    letopis_collect::tls::ring_provider();
    let server = MockServer::start().await;
    settings_mock(answer).mount(&server).await;
    Mock::given(method("POST"))
        .and(path("/v1/collect"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_string(r#"{"inserted": 2, "updated": 0, "unchanged": 0}"#),
        )
        .expect(0)
        .mount(&server)
        .await;
    let (home, state_path, _root) = binary_fixture(&server.uri()).await;
    let before = std::fs::read(&state_path).expect("read state");

    let output = run_binary(home.path(), &["run"]);
    // The requests are taken and the server dropped before any assert can
    // panic: a `MockServer` dropped during a panic's unwind parks in
    // its verify and hangs the test binary.
    let requests = server.received_requests().await.expect("requests");
    drop(server);
    assert!(
        !output.status.success(),
        "a settings failure exits non-zero, like a failed upload"
    );
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(text.contains("nothing was sent"), "{text}");
    assert_eq!(
        requests
            .iter()
            .filter(|r| r.url.path() == "/v1/collect")
            .count(),
        0,
        "the working upload route must see no request"
    );
    let after = std::fs::read(&state_path).expect("read state");
    assert_eq!(before, after, "the state file must be unchanged");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn settings_500_stops_the_binary_sending_nothing() {
    a_settings_failure_stops_the_binary(ResponseTemplate::new(500)).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_html_settings_answer_stops_the_binary_sending_nothing() {
    a_settings_failure_stops_the_binary(
        ResponseTemplate::new(200).set_body_string("<html><body>not json</body></html>"),
    )
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_refused_token_stops_the_binary_sending_nothing() {
    a_settings_failure_stops_the_binary(ResponseTemplate::new(401)).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_302_to_a_404_stops_the_run_sending_nothing() {
    letopis_collect::tls::ring_provider();
    let server = MockServer::start().await;
    // The settings route answers 302 to a path that answers 404: following it
    // would read as "no section" and use the local file — the settings fetch
    // follows no redirects, so the 302 itself is the failure.
    settings_mock(ResponseTemplate::new(302).insert_header("location", "/elsewhere"))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/elsewhere"))
        .respond_with(ResponseTemplate::new(404).set_body_string(r#"{"error": "not found"}"#))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/v1/collect"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_string(r#"{"inserted": 2, "updated": 0, "unchanged": 0}"#),
        )
        .expect(0)
        .mount(&server)
        .await;
    let (home, _state_path, _root) = binary_fixture(&server.uri()).await;
    let output = run_binary(home.path(), &["run"]);
    // The requests are taken and the server dropped before any assert can
    // panic.
    let requests = server.received_requests().await.expect("requests");
    drop(server);
    assert!(
        !output.status.success(),
        "a 302 ends the run, not a redirect to a 404"
    );
    assert_eq!(
        requests
            .iter()
            .filter(|r| r.url.path() == "/elsewhere")
            .count(),
        0,
        "the redirect is never followed"
    );
    assert_eq!(
        requests
            .iter()
            .filter(|r| r.url.path() == "/v1/collect")
            .count(),
        0,
        "nothing is uploaded"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_plain_text_404_stops_the_run_sending_nothing() {
    // A proxy that does not forward the route answers a 404 of its own (nginx,
    // say: plain text "not found"): the run stops, nothing is sent — the file's
    // settings are never trusted as "no section".
    a_settings_failure_stops_the_binary(
        ResponseTemplate::new(404)
            .insert_header("content-type", "text/plain")
            .set_body_string("not found\n"),
    )
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_hubs_json_404_uses_the_file() {
    letopis_collect::tls::ring_provider();
    let server = MockServer::start().await;
    // The hub's own 404 — JSON `{"error": "not found"}`: "no section", and the
    // file's config uploads as written.
    settings_mock(ResponseTemplate::new(404).set_body_string(r#"{"error": "not found"}"#))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/v1/collect"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_string(r#"{"inserted": 2, "updated": 0, "unchanged": 0}"#),
        )
        .expect(1)
        .mount(&server)
        .await;
    let (home, _state_path, _root) = binary_fixture(&server.uri()).await;
    let output = run_binary(home.path(), &["run"]);
    // The requests are taken and the server dropped before any assert can
    // panic.
    let requests = server.received_requests().await.expect("requests");
    drop(server);
    assert!(output.status.success(), "{output:?}");
    assert_eq!(
        requests
            .iter()
            .filter(|r| r.url.path() == "/v1/collect/settings")
            .count(),
        1,
        "the hub is asked once"
    );
    assert_eq!(
        requests
            .iter()
            .filter(|r| r.url.path() == "/v1/collect")
            .count(),
        1,
        "the file's config uploads the fixture's visits"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn no_hub_settings_runs_from_the_file_without_asking_the_hub() {
    letopis_collect::tls::ring_provider();
    let server = MockServer::start().await;
    settings_mock(ResponseTemplate::new(200).set_body_string("{}"))
        .expect(0)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/v1/collect"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_string(r#"{"inserted": 2, "updated": 0, "unchanged": 0}"#),
        )
        .expect(1)
        .mount(&server)
        .await;
    let (home, _state_path, _root) = binary_fixture(&server.uri()).await;
    let output = run_binary(home.path(), &["run", "--no-hub-settings"]);
    // The requests are taken and the server dropped before any assert can
    // panic.
    let requests = server.received_requests().await.expect("requests");
    drop(server);
    assert!(output.status.success(), "{output:?}");
    assert_eq!(
        requests
            .iter()
            .filter(|r| r.url.path() == "/v1/collect/settings")
            .count(),
        0,
        "the hub is never asked with --no-hub-settings"
    );
    assert_eq!(
        requests
            .iter()
            .filter(|r| r.url.path() == "/v1/collect")
            .count(),
        1,
        "the file's config uploads the fixture's visits"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn dry_run_goes_on_with_the_local_file_after_a_settings_failure() {
    letopis_collect::tls::ring_provider();
    let server = MockServer::start().await;
    settings_mock(ResponseTemplate::new(500))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/v1/collect"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_string(r#"{"inserted": 2, "updated": 0, "unchanged": 0}"#),
        )
        .expect(0)
        .mount(&server)
        .await;
    let (home, _state_path, _root) = binary_fixture(&server.uri()).await;
    let output = run_binary(home.path(), &["run", "--dry-run"]);
    // The requests are taken and the server dropped before any assert can
    // panic.
    let requests = server.received_requests().await.expect("requests");
    drop(server);
    assert!(output.status.success(), "{output:?}");
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        text.contains("the hub's exclusions are not applied"),
        "{text}"
    );
    assert_eq!(
        requests
            .iter()
            .filter(|r| r.url.path() == "/v1/collect")
            .count(),
        0,
        "a dry run uploads nothing"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_missing_token_file_stops_the_binary_and_names_it_on_stderr() {
    letopis_collect::tls::ring_provider();
    // The token file is missing: the settings fetch cannot read the token, the
    // run stops before it reads any source, and the stop names the file on
    // stderr — never a token value. A `collect.token` holding the fixture's
    // token sits next to the config, so the leak check below can actually fail.
    let root = tempfile::tempdir().expect("root");
    fixture_profile(root.path(), "prof", 2).await;
    let home = tempfile::tempdir().expect("home");
    std::fs::write(home.path().join("collect.token"), format!("{TOKEN}\n")).expect("write token");
    std::fs::write(
        home.path().join("collect.toml"),
        format!(
            "hub = \"http://127.0.0.1:1\"\ntoken = \"file:~/missing.token\"\n[firefox]\nroot = \"{}\"\nprofile = \"prof\"\n",
            root.path().display()
        ),
    )
    .expect("config");
    let state_path = home.path().join("state/collect.json");
    std::fs::create_dir_all(state_path.parent().expect("state parent")).expect("state dir");
    std::fs::write(&state_path, "{}\n").expect("initial state");
    let output = run_binary(home.path(), &["run"]);
    assert!(
        !output.status.success(),
        "a missing token file exits non-zero, like a settings failure"
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("token file"), "{stderr}");
    assert!(stderr.contains("missing.token"), "{stderr}");
    assert!(stderr.contains("nothing was sent"), "{stderr}");
    // The run stopped before the upload step: the token problem is named once,
    // as the settings cause — never again as an upload error.
    assert_eq!(
        stderr.matches("token file").count(),
        1,
        "the token problem is reported once: {stderr}"
    );
    assert!(
        !stderr.contains(TOKEN),
        "the token value must never appear: {stderr}"
    );
    // The state file is untouched: nothing was sent, so nothing moved.
    let state = std::fs::read_to_string(&state_path).expect("read state");
    assert_eq!(state, "{}\n", "the state file is untouched");
}
