//! The flows behind the commands: `ptt start|stop|resend`, `status` and the failure
//! texts they share. Every flow collects its lines and notices into a [`RunOutcome`];
//! errors go to stderr and, when `[ptt] notify` is on, to a notice too.

use std::io::Write;
use std::path::Path;
use std::process::ExitCode;
use std::time::Duration;

use crate::cli::{Cli, Deps, Flow, PttAction, RunOutcome, TITLE};
use crate::config::{self, DeskConfig};
use crate::follow::{self, Waits as FollowWaits};
use crate::notify::{Gated, KEY_STATUS, Notice};
use crate::proc::Procfs;
use crate::ptt::{Recorder, StartOutcome, StopOutcome};
use crate::upload::{self, Outcome as SendOutcome, UploadError};

/// A failed run: the text on stderr and, when notifications are on (`notify`), as a
/// status notification. With `[ptt] notify = false` nothing is shown — the stderr line
/// and the exit code stay. Before the config is read the flag is unknown, and the
/// error is shown (the default is on).
pub(crate) fn failure(deps: &Deps<'_>, notify: bool, text: String) -> RunOutcome {
    let notice = Notice {
        title: TITLE.to_string(),
        body: text.clone(),
        key: KEY_STATUS,
    };
    if notify {
        deps.notifier.show(&notice);
    }
    RunOutcome {
        exit: ExitCode::FAILURE,
        out: Vec::new(),
        err: vec![text],
        notices: vec![notice],
    }
}

/// A failure after the recording reached the outbox: the reason, and the resend hint.
fn kept_failure(deps: &Deps<'_>, notify: bool, error: UploadError) -> RunOutcome {
    failure(
        deps,
        notify,
        format!("{}. It is kept. Run: letopis-desk ptt resend", error),
    )
}

/// The config: the `--config` flag or `~/.config/letopis/desk.toml`, parsed and
/// validated; the error text for the failure path.
fn load_config(cli: &Cli, deps: &Deps<'_>) -> Result<DeskConfig, String> {
    let path = cli
        .config
        .clone()
        .unwrap_or_else(|| deps.home.join(".config/letopis/desk.toml"));
    config::load(&path, deps.home).map_err(|error| error.to_string())
}

/// The flow for one command: notices gated by `[ptt] notify`.
fn flow<'a>(deps: &'a Deps<'_>, config: &DeskConfig) -> Flow<'a> {
    Flow::new(Gated::new(deps.notifier, config.ptt.notify))
}

/// Makes the outbox directory ready: the `~/.local/state` fallback may live under a
/// directory that does not exist yet, and the recorder's move fails when the outbox
/// path has no parent. The recorder makes the outbox itself private (0700) when it
/// moves into it; a failure here is left to the recorder's own error texts.
fn prepare_outbox(outbox: &Path) {
    let _ = std::fs::create_dir_all(outbox);
}

/// How long a locked stop waits for the other sender to take the recording.
const LOCKED_WAIT: Duration = Duration::from_secs(5);

/// Waits up to `limit` for `path` to leave the outbox: the other sender deletes it
/// after its 201. True when it is gone.
async fn wait_for_removal(path: &Path, limit: Duration) -> bool {
    let deadline = tokio::time::Instant::now() + limit;
    loop {
        if !path.exists() {
            return true;
        }
        if tokio::time::Instant::now() >= deadline {
            return false;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// Writes the capture id of the recording being followed: a follower whose id is no
/// longer in the file ends silently — a newer recording replaced it. Best effort: a
/// failure here leaves the follower running, which is the old behaviour.
fn write_follow_marker(dir: &Path, capture: &str) {
    use std::os::unix::fs::OpenOptionsExt;
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true).mode(0o600);
    if let Ok(mut file) = options.open(dir.join("follow")) {
        let _ = file.write_all(capture.as_bytes());
    }
}

/// `ptt start`: the recorder starts; the notice carries the outcome texts, including
/// an earlier recording kept in the outbox and a leftover that could not be kept.
pub(crate) async fn start(deps: &Deps<'_>, cli: &Cli, dir: &Path, outbox: &Path) -> RunOutcome {
    let config = match load_config(cli, deps) {
        Ok(config) => config,
        Err(text) => return failure(deps, true, text),
    };
    prepare_outbox(outbox);
    let recorder = Recorder::new(deps.spawner, deps.proc, dir, outbox, &config.ptt);
    match recorder.start() {
        Err(error) => failure(deps, config.ptt.notify, error.to_string()),
        Ok(StartOutcome::AlreadyRecording) => {
            let mut flow = flow(deps, &config);
            flow.line("already recording");
            flow.done()
        }
        Ok(StartOutcome::Started {
            notice,
            kept_earlier,
            problem,
        }) => {
            let mut flow = flow(deps, &config);
            let mut body = notice;
            if kept_earlier {
                body.push_str(&format!(
                    "\nAn earlier recording was not sent; it is kept in {}.",
                    outbox.display()
                ));
            }
            if let Some(problem) = problem {
                body.push('\n');
                body.push_str(&problem);
            }
            flow.tell(body);
            flow.done()
        }
    }
}

/// `ptt stop`: the recorder ends; a ready recording is uploaded and followed.
pub(crate) async fn stop(deps: &Deps<'_>, cli: &Cli, dir: &Path, outbox: &Path) -> RunOutcome {
    let config = match load_config(cli, deps) {
        Ok(config) => config,
        Err(text) => return failure(deps, true, text),
    };
    prepare_outbox(outbox);
    let recorder = Recorder::new(deps.spawner, deps.proc, dir, outbox, &config.ptt);
    let outcome = match recorder.stop_recording().await {
        Ok(outcome) => outcome,
        Err(error) => return failure(deps, config.ptt.notify, error.to_string()),
    };
    match outcome {
        StopOutcome::NotRecording => {
            let mut flow = flow(deps, &config);
            flow.line("not recording");
            flow.done()
        }
        StopOutcome::TooShort { notice } => {
            let mut flow = flow(deps, &config);
            flow.tell(notice);
            flow.done()
        }
        StopOutcome::Ready {
            path,
            seconds,
            limited,
        } => send_and_follow(deps, &config, dir, &path, seconds, limited, outbox).await,
    }
}

/// The upload of a ready recording: one line `sent <capture id>` and the "Sent"
/// notice (with the limited note when the sample cap was reached), then the follow
/// loop, then — silently — every unsent recording of the outbox, so one made while
/// the hub was away goes out with the next. A failure keeps the recording: the
/// notice says why and how to resend.
async fn send_and_follow(
    deps: &Deps<'_>,
    config: &DeskConfig,
    dir: &Path,
    path: &Path,
    seconds: f64,
    limited: bool,
    outbox: &Path,
) -> RunOutcome {
    let mut flow = flow(deps, config);
    let token = match upload::load_token(&config.token) {
        Ok(token) => token,
        Err(error) => return kept_failure(deps, config.ptt.notify, error),
    };
    let client = match upload::build_client(config.ca_cert.as_deref()) {
        Ok(client) => client,
        Err(error) => return kept_failure(deps, config.ptt.notify, error),
    };
    match upload::send_wav(&client, &config.hub, &token, path, seconds).await {
        SendOutcome::Sent(sent) => {
            flow.line(format!("sent {}", sent.capture));
            let mut body = "Sent".to_string();
            if limited {
                body.push_str(&format!(
                    ". Only the first {:.0} seconds were recorded.",
                    seconds
                ));
            }
            flow.tell(body);
            follow_after_sent(config, dir, &client, &token, &sent, &mut flow).await;
            // The silent resend: a recording it sent but could not remove is named
            // here too, with the same text stop uses — as a notice, because a key
            // press shows notices and nobody sees stdout. The user deletes it.
            let report = upload::send_all(&client, &config.hub, &token, outbox).await;
            for path in &report.left {
                flow.tell(format!(
                    "It was sent, but {} could not be removed. Delete it yourself.",
                    path.display()
                ));
            }
            flow.done()
        }
        // Sent, but the file could not be removed: never resend it — the user
        // deletes it, and the silent resend below would send it twice.
        SendOutcome::SentButNotRemoved(sent, path) => {
            flow.line(format!("sent {}", sent.capture));
            flow.tell(format!(
                "It was sent, but {} could not be removed. Delete it yourself.",
                path.display()
            ));
            follow_after_sent(config, dir, &client, &token, &sent, &mut flow).await;
            flow.done()
        }
        // Another sender holds it: wait up to 5 s for it to leave the outbox, then
        // say it went with the others — or that it is kept.
        SendOutcome::Locked => {
            if wait_for_removal(path, LOCKED_WAIT).await {
                flow.tell("Sent with the others");
            } else {
                flow.tell("It is kept. Run: letopis-desk ptt resend");
            }
            flow.done()
        }
        SendOutcome::KeptPermanent(error) | SendOutcome::KeptStopping(error) => {
            kept_failure(deps, config.ptt.notify, error)
        }
    }
}

/// Marks this recording as the one being followed, then follows its answer.
async fn follow_after_sent(
    config: &DeskConfig,
    dir: &Path,
    client: &reqwest::Client,
    token: &str,
    sent: &upload::Sent,
    flow: &mut Flow<'_>,
) {
    // Only the newest follower lives: the capture id marks this recording's
    // follower; an older one ends silently at its next poll.
    write_follow_marker(dir, &sent.capture);
    follow::follow(
        client,
        &config.hub,
        token,
        &sent.capture,
        sent.after,
        &dir.join("follow"),
        flow,
        &FollowWaits::default(),
    )
    .await;
}

/// `ptt resend`: every unsent recording, oldest first; prints "sent <n>, <m> left".
/// A 400/413 recording is kept and named and the run goes on; any other failure
/// stops it.
pub(crate) async fn resend(deps: &Deps<'_>, cli: &Cli, outbox: &Path) -> RunOutcome {
    let config = match load_config(cli, deps) {
        Ok(config) => config,
        Err(text) => return failure(deps, true, text),
    };
    let token = match upload::load_token(&config.token) {
        Ok(token) => token,
        Err(error) => return failure(deps, config.ptt.notify, error.to_string()),
    };
    let client = match upload::build_client(config.ca_cert.as_deref()) {
        Ok(client) => client,
        Err(error) => return failure(deps, config.ptt.notify, error.to_string()),
    };
    let report = upload::send_all(&client, &config.hub, &token, outbox).await;
    let mut flow = flow(deps, &config);
    for (name, reason) in &report.kept {
        flow.line(format!("kept {name}: {reason}"));
    }
    // Sent, but the file could not be removed: the same text `stop` uses — the
    // owner deletes it, and no run sends it again (the file carries the marker).
    for path in &report.left {
        flow.line(format!(
            "It was sent, but {} could not be removed. Delete it yourself.",
            path.display()
        ));
    }
    flow.line(format!(
        "sent {}, {} left",
        report.sent,
        upload::unsent(outbox).len()
    ));
    match report.stopped {
        Some(error) => {
            flow.err_line(error.to_string());
            // A stopped resend shows its reason as a notice too (gated by notify).
            flow.tell(error.to_string());
            flow.failed()
        }
        None => flow.done(),
    }
}

/// `status`: one line — whether a recording is running and how many are unsent.
pub(crate) fn status(cli: &Cli, deps: &Deps<'_>) -> RunOutcome {
    let dir = match config::runtime_dir(cli.runtime_dir.clone(), deps.xdg_runtime.clone()) {
        Ok(dir) => dir,
        // The config is not read here: the notify flag is unknown, show.
        Err(error) => return failure(deps, true, error.to_string()),
    };
    let outbox = config::outbox_dir(None, deps.xdg_state.clone(), deps.home);
    let recording = recording_running(deps.proc, &dir);
    RunOutcome {
        exit: ExitCode::SUCCESS,
        out: vec![format!(
            "recording: {}, {} unsent",
            if recording { "yes" } else { "no" },
            upload::unsent(&outbox).len()
        )],
        err: Vec::new(),
        notices: Vec::new(),
    }
}

/// Whether a recording is running: the pid file names a live recorder.
fn recording_running(proc: &dyn Procfs, dir: &Path) -> bool {
    let Ok(text) = std::fs::read_to_string(dir.join("ptt.pid")) else {
        return false;
    };
    let mut lines = text.lines();
    let pid = lines
        .next()
        .and_then(|line| line.trim().parse::<u32>().ok());
    let name = lines.next().map(str::trim);
    match (pid, name) {
        (Some(pid), Some(name)) if !name.is_empty() => proc.is_recorder(pid, &dir.join(name)),
        _ => false,
    }
}

/// Which action `ptt toggle` picks: stop when a recording is running, start otherwise.
pub(crate) fn toggle_action(proc: &dyn Procfs, dir: &Path) -> PttAction {
    if recording_running(proc, dir) {
        PttAction::Stop
    } else {
        PttAction::Start
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cli::run;
    use crate::notify::{Notifier, RecordingNotifier};
    use crate::ptt::tests::{FakeProcfs, FakeSpawner, write_wav};
    use crate::spawn::Spawner;
    use crate::tls;
    use clap::Parser;
    use std::ffi::OsString;
    use std::os::unix::fs::PermissionsExt;
    use std::path::PathBuf;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    /// The 201 answer for one capture.
    fn accepted(capture: &str) -> ResponseTemplate {
        ResponseTemplate::new(201)
            .set_body_string(format!(r#"{{"capture": "{capture}", "after": 0}}"#))
    }

    /// The terminal, empty answer: an untrusted client sees nothing.
    fn filed_empty() -> ResponseTemplate {
        ResponseTemplate::new(200)
            .set_body_string(r#"{"status": "filed", "transcript": null, "messages": [], "seq": 0}"#)
    }

    /// A config file in `home` pointing at `hub` with a file token holding `token`.
    fn config_file(home: &Path, hub: &str, token: &str) -> PathBuf {
        let token_path = home.join("desk.token");
        std::fs::write(&token_path, format!("{token}\n")).expect("write the token");
        let path = home.join("desk.toml");
        std::fs::write(
            &path,
            format!(
                "hub = \"{hub}\"\ntoken = \"file:{}\"\n",
                token_path.display()
            ),
        )
        .expect("write the config");
        path
    }

    /// A config file in `home` pointing at `hub` with a file token holding `token`
    /// and the extra `[ptt]` lines.
    fn config_with(home: &Path, hub: &str, token: &str, ptt: &str) -> PathBuf {
        let token_path = home.join("desk.token");
        std::fs::write(&token_path, format!("{token}\n")).expect("write the token");
        let path = home.join("desk.toml");
        std::fs::write(
            &path,
            format!(
                "hub = \"{hub}\"\ntoken = \"file:{}\"\n\n[ptt]\n{ptt}\n",
                token_path.display()
            ),
        )
        .expect("write the config");
        path
    }

    /// A parse, or a panic: every test command line is valid.
    fn cli(args: &[&str]) -> Cli {
        Cli::try_parse_from(args).expect("the command line parses")
    }

    /// A stop fixture: a runtime dir with a 1 s recording and its pid file, a home
    /// whose `.local/state` holds the outbox, and a config for `hub`.
    struct StopFixture {
        dir: tempfile::TempDir,
        home: tempfile::TempDir,
        outbox: PathBuf,
        config_path: PathBuf,
    }

    impl StopFixture {
        fn new(hub: &str, token: &str) -> Self {
            let home = tempfile::tempdir().expect("tempdir");
            let dir = tempfile::tempdir().expect("tempdir");
            write_wav(&dir.path().join("rec-1.wav"), 44 + 32_000);
            std::fs::write(dir.path().join("ptt.pid"), "100\nrec-1.wav\n")
                .expect("write the pid file");
            let outbox = home.path().join(".local/state/letopis-desk/unsent");
            let config_path = config_file(home.path(), hub, token);
            Self {
                dir,
                home,
                outbox,
                config_path,
            }
        }

        /// The deps over this fixture's home and outbox location.
        fn deps<'a>(
            &'a self,
            spawner: &'a dyn Spawner,
            proc: &'a dyn Procfs,
            notifier: &'a dyn Notifier,
        ) -> Deps<'a> {
            Deps {
                spawner,
                proc,
                notifier,
                home: self.home.path(),
                xdg_runtime: None,
                xdg_state: Some(OsString::from(self.home.path().join(".local/state"))),
            }
        }

        /// The `--config`/`--runtime-dir` flags for this fixture, then the command.
        fn args(&self, command: &[&str]) -> Vec<String> {
            let mut args = vec![
                "letopis-desk".to_string(),
                "--config".to_string(),
                self.config_path.to_string_lossy().into_owned(),
                "--runtime-dir".to_string(),
                self.dir.path().to_string_lossy().into_owned(),
            ];
            args.extend(command.iter().map(|arg| arg.to_string()));
            args
        }
    }
    #[test]
    fn status_reports_the_recording_and_the_unsent_count() {
        let home = tempfile::tempdir().expect("tempdir");
        let dir = tempfile::tempdir().expect("tempdir");
        write_wav(&dir.path().join("rec-1.wav"), 44 + 32_000);
        std::fs::write(dir.path().join("ptt.pid"), "100\nrec-1.wav\n").expect("write the pid file");
        let outbox = home.path().join(".local/state/letopis-desk/unsent");
        std::fs::create_dir_all(&outbox).expect("make the outbox");
        write_wav(&outbox.join("rec-a.wav"), 44 + 32_000);
        write_wav(&outbox.join("rec-b.wav"), 44 + 32_000);
        let spawner = FakeSpawner::new(&[]);
        let proc = FakeProcfs::new(&[(100, &dir.path().join("rec-1.wav"), vec![true])]);
        let notifier = RecordingNotifier::new();
        let deps = Deps {
            spawner: &spawner,
            proc: &proc,
            notifier: &notifier,
            home: home.path(),
            xdg_runtime: None,
            xdg_state: Some(OsString::from(home.path().join(".local/state"))),
        };
        let cli = cli(&[
            "letopis-desk",
            "--runtime-dir",
            dir.path().to_str().expect("utf-8"),
            "status",
        ]);
        let outcome = status(&cli, &deps);
        assert_eq!(outcome.exit, ExitCode::SUCCESS);
        assert_eq!(outcome.out, vec!["recording: yes, 2 unsent".to_string()]);
        assert!(outcome.notices.is_empty());
    }

    #[tokio::test]
    async fn errors_are_notified_and_exit_1() {
        tls::ring_provider();
        let home = tempfile::tempdir().expect("tempdir");
        let runtime = tempfile::tempdir().expect("tempdir");
        let spawner = FakeSpawner::new(&[]);
        let proc = FakeProcfs::new(&[]);
        let notifier = RecordingNotifier::new();
        let deps = Deps {
            spawner: &spawner,
            proc: &proc,
            notifier: &notifier,
            home: home.path(),
            xdg_runtime: None,
            xdg_state: None,
        };
        // A config that cannot be read: the text goes to stderr and to a notification.
        let cli = cli(&[
            "letopis-desk",
            "--config",
            "/nonexistent/desk.toml",
            "--runtime-dir",
            runtime.path().to_str().expect("utf-8"),
            "ptt",
            "start",
        ]);
        let outcome = run(&cli, &deps).await;
        assert_eq!(outcome.exit, ExitCode::FAILURE);
        assert_eq!(outcome.err.len(), 1);
        assert!(
            outcome.err[0].contains("cannot read config"),
            "{}",
            outcome.err[0]
        );
        assert!(outcome.out.is_empty());
        assert_eq!(outcome.notices.len(), 1);
        assert_eq!(notifier.notices().len(), 1);
        assert!(spawner.calls().is_empty());
    }

    #[tokio::test]
    async fn a_refused_token_keeps_the_wav_and_notifies() {
        tls::ring_provider();
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/voice"))
            .respond_with(ResponseTemplate::new(401))
            .mount(&server)
            .await;
        let fixture = StopFixture::new(&server.uri(), "desk-secret");
        let spawner = FakeSpawner::new(&[]);
        let proc = FakeProcfs::new(&[(100, &fixture.dir.path().join("rec-1.wav"), vec![false])]);
        let notifier = RecordingNotifier::new();
        let args = fixture.args(&["ptt", "stop"]);
        let cli = cli(&args.iter().map(String::as_str).collect::<Vec<_>>());
        let outcome = run(&cli, &fixture.deps(&spawner, &proc, &notifier)).await;
        // The server is dropped before the asserts can unwind.
        drop(server);
        assert_eq!(outcome.exit, ExitCode::FAILURE);
        // The recording stays in the outbox; the notice says why and how to resend.
        assert!(fixture.outbox.join("rec-1.wav").exists());
        assert_eq!(outcome.err.len(), 1);
        let body = &outcome.notices[0].body;
        assert!(body.contains("Hub refused the token"), "{body}");
        assert!(
            body.contains("It is kept. Run: letopis-desk ptt resend"),
            "{body}"
        );
        assert_eq!(notifier.notices().len(), 1);
        assert!(spawner.calls().is_empty(), "the recorder was already gone");
    }

    #[tokio::test]
    async fn the_token_never_appears_in_output_or_notifications() {
        tls::ring_provider();
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/voice"))
            .respond_with(accepted("cap-1"))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/v1/voice/cap-1"))
            .respond_with(filed_empty())
            .mount(&server)
            .await;
        let fixture = StopFixture::new(&server.uri(), "super-secret-token-value");
        let spawner = FakeSpawner::new(&[]);
        let proc = FakeProcfs::new(&[(100, &fixture.dir.path().join("rec-1.wav"), vec![false])]);
        let notifier = RecordingNotifier::new();
        let args = fixture.args(&["ptt", "stop"]);
        let cli = cli(&args.iter().map(String::as_str).collect::<Vec<_>>());
        let outcome = run(&cli, &fixture.deps(&spawner, &proc, &notifier)).await;
        // The requests are taken and the server dropped before the asserts can
        // unwind.
        let requests = server.received_requests().await.expect("requests");
        drop(server);
        assert_eq!(outcome.exit, ExitCode::SUCCESS);
        let mut everything: Vec<String> = outcome.out.clone();
        everything.extend(outcome.err.clone());
        everything.extend(outcome.notices.iter().map(|notice| notice.body.clone()));
        everything.extend(notifier.notices().into_iter().map(|notice| notice.body));
        everything.extend(spawner.calls().into_iter().map(|call| format!("{call:?}")));
        for text in &everything {
            assert!(
                !text.contains("super-secret-token-value"),
                "the token leaked: {text}"
            );
        }
        // The token rode in the Authorization header, never in a body.
        for request in &requests {
            assert!(
                !String::from_utf8_lossy(&request.body).contains("super-secret-token-value"),
                "the token leaked into a request body"
            );
        }
    }

    #[tokio::test]
    async fn untrusted_answers_notify_only_sent() {
        tls::ring_provider();
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/voice"))
            .respond_with(accepted("cap-1"))
            .mount(&server)
            .await;
        // An untrusted client: null transcript, no messages — nothing to show.
        Mock::given(method("GET"))
            .and(path("/v1/voice/cap-1"))
            .respond_with(filed_empty())
            .mount(&server)
            .await;
        let fixture = StopFixture::new(&server.uri(), "desk-secret");
        let spawner = FakeSpawner::new(&[]);
        let proc = FakeProcfs::new(&[(100, &fixture.dir.path().join("rec-1.wav"), vec![false])]);
        let notifier = RecordingNotifier::new();
        let args = fixture.args(&["ptt", "stop"]);
        let cli = cli(&args.iter().map(String::as_str).collect::<Vec<_>>());
        let outcome = run(&cli, &fixture.deps(&spawner, &proc, &notifier)).await;
        // The server is dropped before the asserts can unwind.
        drop(server);
        assert_eq!(outcome.exit, ExitCode::SUCCESS);
        assert_eq!(outcome.out, vec!["sent cap-1".to_string()]);
        // The marker names this recording's follower: an older one ends at its next poll.
        assert_eq!(
            std::fs::read_to_string(fixture.dir.path().join("follow")).expect("read the marker"),
            "cap-1"
        );
        let bodies: Vec<String> = outcome
            .notices
            .iter()
            .map(|notice| notice.body.clone())
            .collect();
        assert_eq!(bodies, ["Sent"]);
        assert_eq!(notifier.notices().len(), 1);
    }

    #[tokio::test]
    async fn the_unremovable_file_is_reported_as_sent_not_resend() {
        tls::ring_provider();
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/voice"))
            .respond_with(
                ResponseTemplate::new(201).set_body_string(r#"{"capture": "cap-1", "after": 0}"#),
            )
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/v1/voice/cap-1"))
            .respond_with(filed_empty())
            .mount(&server)
            .await;
        let home = tempfile::tempdir().expect("tempdir");
        let dir = tempfile::tempdir().expect("tempdir");
        let outbox = tempfile::tempdir().expect("tempdir");
        let config_path = config_file(home.path(), &server.uri(), "t");
        let config = config::load(&config_path, home.path()).expect("the config loads");
        // The recording sits in a directory without the write bit: sent, not removable.
        let rec_dir = tempfile::tempdir().expect("tempdir");
        let path = rec_dir.path().join("rec-1.wav");
        write_wav(&path, 44 + 32_000);
        std::fs::set_permissions(rec_dir.path(), std::fs::Permissions::from_mode(0o500))
            .expect("lock the dir");
        let spawner = FakeSpawner::new(&[]);
        let proc = FakeProcfs::new(&[]);
        let notifier = RecordingNotifier::new();
        let deps = Deps {
            spawner: &spawner,
            proc: &proc,
            notifier: &notifier,
            home: home.path(),
            xdg_runtime: None,
            xdg_state: Some(OsString::from(home.path().join(".local/state"))),
        };
        let outcome =
            send_and_follow(&deps, &config, dir.path(), &path, 1.0, false, outbox.path()).await;
        // The server is dropped before the unlock's own unwrap and the asserts can
        // unwind.
        drop(server);
        std::fs::set_permissions(rec_dir.path(), std::fs::Permissions::from_mode(0o700))
            .expect("unlock the dir");
        assert_eq!(outcome.exit, ExitCode::SUCCESS);
        assert_eq!(outcome.out, vec!["sent cap-1".to_string()]);
        // Sent, not kept: the user deletes the leftover; a resend would duplicate.
        let body = &outcome.notices[0].body;
        assert!(body.contains("It was sent, but"), "{body}");
        assert!(
            body.contains("could not be removed. Delete it yourself."),
            "{body}"
        );
        assert!(!body.contains("resend"), "{body}");
    }

    /// A port nothing listens on: a locked send never reaches HTTP.
    fn closed_port() -> String {
        let addr = {
            let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
            listener.local_addr().expect("local addr")
        };
        format!("http://{addr}")
    }

    #[tokio::test]
    async fn a_locked_stop_says_sent_with_the_others() {
        tls::ring_provider();
        let home = tempfile::tempdir().expect("tempdir");
        let dir = tempfile::tempdir().expect("tempdir");
        let outbox = tempfile::tempdir().expect("tempdir");
        let config_path = config_file(home.path(), &closed_port(), "t");
        let config = config::load(&config_path, home.path()).expect("the config loads");
        let rec_dir = tempfile::tempdir().expect("tempdir");
        let path = rec_dir.path().join("rec-1.wav");
        write_wav(&path, 44 + 32_000);
        // Another sender holds the file and takes it a moment later.
        let holder = std::fs::File::open(&path).expect("open the wav");
        holder.try_lock().expect("take the lock");
        let removal = path.clone();
        std::thread::spawn(move || {
            #[allow(
                clippy::disallowed_methods,
                reason = "test stages the race on a plain thread"
            )]
            std::thread::sleep(Duration::from_millis(200));
            drop(holder);
            std::fs::remove_file(&removal).expect("remove the taken wav");
        });
        let spawner = FakeSpawner::new(&[]);
        let proc = FakeProcfs::new(&[]);
        let notifier = RecordingNotifier::new();
        let deps = Deps {
            spawner: &spawner,
            proc: &proc,
            notifier: &notifier,
            home: home.path(),
            xdg_runtime: None,
            xdg_state: Some(OsString::from(home.path().join(".local/state"))),
        };
        let outcome =
            send_and_follow(&deps, &config, dir.path(), &path, 1.0, false, outbox.path()).await;
        assert_eq!(outcome.exit, ExitCode::SUCCESS);
        assert!(outcome.out.is_empty());
        assert_eq!(outcome.notices[0].body, "Sent with the others");
    }

    #[tokio::test]
    async fn a_locked_stop_that_stays_kept() {
        tls::ring_provider();
        let home = tempfile::tempdir().expect("tempdir");
        let dir = tempfile::tempdir().expect("tempdir");
        let outbox = tempfile::tempdir().expect("tempdir");
        let config_path = config_file(home.path(), &closed_port(), "t");
        let config = config::load(&config_path, home.path()).expect("the config loads");
        let rec_dir = tempfile::tempdir().expect("tempdir");
        let path = rec_dir.path().join("rec-1.wav");
        write_wav(&path, 44 + 32_000);
        // Another sender holds the file the whole time: the wait runs out.
        let holder = std::fs::File::open(&path).expect("open the wav");
        holder.try_lock().expect("take the lock");
        let spawner = FakeSpawner::new(&[]);
        let proc = FakeProcfs::new(&[]);
        let notifier = RecordingNotifier::new();
        let deps = Deps {
            spawner: &spawner,
            proc: &proc,
            notifier: &notifier,
            home: home.path(),
            xdg_runtime: None,
            xdg_state: Some(OsString::from(home.path().join(".local/state"))),
        };
        let outcome =
            send_and_follow(&deps, &config, dir.path(), &path, 1.0, false, outbox.path()).await;
        assert_eq!(outcome.exit, ExitCode::SUCCESS);
        assert_eq!(
            outcome.notices[0].body,
            "It is kept. Run: letopis-desk ptt resend"
        );
        drop(holder);
    }

    #[tokio::test]
    async fn a_stopping_resend_notifies_its_reason() {
        tls::ring_provider();
        let home = tempfile::tempdir().expect("tempdir");
        let dir = tempfile::tempdir().expect("tempdir");
        let outbox = home.path().join(".local/state/letopis-desk/unsent");
        std::fs::create_dir_all(&outbox).expect("make the outbox");
        write_wav(&outbox.join("rec-1.wav"), 44 + 32_000);
        let config_path = config_file(home.path(), &closed_port(), "t");
        let spawner = FakeSpawner::new(&[]);
        let proc = FakeProcfs::new(&[]);
        let notifier = RecordingNotifier::new();
        let deps = Deps {
            spawner: &spawner,
            proc: &proc,
            notifier: &notifier,
            home: home.path(),
            xdg_runtime: None,
            xdg_state: Some(OsString::from(home.path().join(".local/state"))),
        };
        let cli = cli(&[
            "letopis-desk",
            "--config",
            config_path.to_str().expect("utf-8"),
            "--runtime-dir",
            dir.path().to_str().expect("utf-8"),
            "ptt",
            "resend",
        ]);
        let outcome = run(&cli, &deps).await;
        assert_eq!(outcome.exit, ExitCode::FAILURE);
        assert_eq!(outcome.out, vec!["sent 0, 1 left".to_string()]);
        // The reason goes to stderr and to a notice too.
        assert_eq!(outcome.err, vec!["Hub unreachable".to_string()]);
        assert_eq!(outcome.notices[0].body, "Hub unreachable");
        assert_eq!(notifier.notices().len(), 1);
        assert!(outbox.join("rec-1.wav").exists(), "the recording stays");
    }

    #[tokio::test]
    async fn a_resend_names_a_leftover_with_the_stop_text() {
        tls::ring_provider();
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/voice"))
            .respond_with(accepted("cap-1"))
            .mount(&server)
            .await;
        let home = tempfile::tempdir().expect("tempdir");
        let dir = tempfile::tempdir().expect("tempdir");
        let outbox = home.path().join(".local/state/letopis-desk/unsent");
        std::fs::create_dir_all(&outbox).expect("make the outbox");
        write_wav(&outbox.join("rec-1.wav"), 44 + 32_000);
        let config_path = config_file(home.path(), &server.uri(), "t");
        // The outbox directory loses its write bit: the 201 lands, the removal
        // cannot — the leftover is named with the stop text, and a later run does
        // not send it again (the marker).
        std::fs::set_permissions(&outbox, std::fs::Permissions::from_mode(0o500))
            .expect("lock the dir");
        let spawner = FakeSpawner::new(&[]);
        let proc = FakeProcfs::new(&[]);
        let notifier = RecordingNotifier::new();
        let deps = Deps {
            spawner: &spawner,
            proc: &proc,
            notifier: &notifier,
            home: home.path(),
            xdg_runtime: None,
            xdg_state: Some(OsString::from(home.path().join(".local/state"))),
        };
        let cli = cli(&[
            "letopis-desk",
            "--config",
            config_path.to_str().expect("utf-8"),
            "--runtime-dir",
            dir.path().to_str().expect("utf-8"),
            "ptt",
            "resend",
        ]);
        let outcome = run(&cli, &deps).await;
        // The server is dropped before the unlock's own unwrap and the asserts can
        // unwind.
        drop(server);
        std::fs::set_permissions(&outbox, std::fs::Permissions::from_mode(0o700))
            .expect("unlock the dir");
        assert_eq!(outcome.exit, ExitCode::SUCCESS);
        let body = outcome.out.join("\n");
        assert!(body.contains("It was sent, but"), "{body}");
        assert!(
            body.contains("could not be removed. Delete it yourself."),
            "{body}"
        );
        assert!(body.contains("rec-1.wav"), "{body}");
        // Sent and counted: the leftover is no longer "left", and no resend hint.
        assert!(
            outcome.out.contains(&"sent 1, 0 left".to_string()),
            "{:?}",
            outcome.out
        );
        assert!(!body.contains("resend"), "{body}");
        assert!(outbox.join("rec-1.wav").exists(), "the file stays");
    }

    #[tokio::test]
    async fn a_stop_leftover_is_not_sent_again_by_resend() {
        tls::ring_provider();
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/voice"))
            .respond_with(accepted("cap-1"))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/v1/voice/cap-1"))
            .respond_with(filed_empty())
            .mount(&server)
            .await;
        let home = tempfile::tempdir().expect("tempdir");
        let dir = tempfile::tempdir().expect("tempdir");
        // The recording sits in the outbox itself, and the outbox directory loses
        // its write bit: stop sends it, cannot remove it, and marks it.
        let outbox = home.path().join(".local/state/letopis-desk/unsent");
        std::fs::create_dir_all(&outbox).expect("make the outbox");
        let path = outbox.join("rec-1.wav");
        write_wav(&path, 44 + 32_000);
        std::fs::set_permissions(&outbox, std::fs::Permissions::from_mode(0o500))
            .expect("lock the dir");
        let config_path = config_file(home.path(), &server.uri(), "t");
        let config = config::load(&config_path, home.path()).expect("the config loads");
        let spawner = FakeSpawner::new(&[]);
        let proc = FakeProcfs::new(&[]);
        let notifier = RecordingNotifier::new();
        let deps = Deps {
            spawner: &spawner,
            proc: &proc,
            notifier: &notifier,
            home: home.path(),
            xdg_runtime: None,
            xdg_state: Some(OsString::from(home.path().join(".local/state"))),
        };
        let first = send_and_follow(&deps, &config, dir.path(), &path, 1.0, false, &outbox).await;
        // A resend afterwards: the marker keeps it out — no second request.
        let cli = cli(&[
            "letopis-desk",
            "--config",
            config_path.to_str().expect("utf-8"),
            "--runtime-dir",
            dir.path().to_str().expect("utf-8"),
            "ptt",
            "resend",
        ]);
        let outcome = run(&cli, &deps).await;
        // The requests are taken and the server dropped before the unlock's own
        // unwrap and the asserts can unwind.
        let requests = server.received_requests().await.expect("requests");
        drop(server);
        std::fs::set_permissions(&outbox, std::fs::Permissions::from_mode(0o700))
            .expect("unlock the dir");
        assert_eq!(first.exit, ExitCode::SUCCESS);
        assert!(
            first.notices[0]
                .body
                .contains("could not be removed. Delete it yourself."),
            "{}",
            first.notices[0].body
        );
        assert!(path.exists(), "the file stays for the owner to delete");
        assert_eq!(outcome.exit, ExitCode::SUCCESS);
        assert_eq!(outcome.out, vec!["sent 0, 0 left".to_string()]);
        assert_eq!(
            requests
                .iter()
                .filter(|r| r.url.path() == "/v1/voice")
                .count(),
            1,
            "the stop sent it once and the resend never again"
        );
    }

    #[tokio::test]
    async fn the_silent_resend_names_what_it_left() {
        tls::ring_provider();
        let server = MockServer::start().await;
        // Two 201s: the stop's own recording, then the leftover the silent resend
        // sends but cannot remove.
        Mock::given(method("POST"))
            .and(path("/v1/voice"))
            .respond_with(accepted("cap-1"))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/v1/voice/cap-1"))
            .respond_with(filed_empty())
            .mount(&server)
            .await;
        let home = tempfile::tempdir().expect("tempdir");
        let dir = tempfile::tempdir().expect("tempdir");
        let config_path = config_file(home.path(), &server.uri(), "t");
        let config = config::load(&config_path, home.path()).expect("the config loads");
        // The stop's own recording: sent and removed. The outbox: locked, with one
        // leftover the silent resend sends and cannot remove.
        let rec = tempfile::tempdir().expect("tempdir");
        let path = rec.path().join("rec-1.wav");
        write_wav(&path, 44 + 32_000);
        let outbox = tempfile::tempdir().expect("tempdir");
        let leftover = outbox.path().join("rec-old.wav");
        write_wav(&leftover, 44 + 32_000);
        std::fs::set_permissions(outbox.path(), std::fs::Permissions::from_mode(0o500))
            .expect("lock the dir");
        let spawner = FakeSpawner::new(&[]);
        let proc = FakeProcfs::new(&[]);
        let notifier = RecordingNotifier::new();
        let deps = Deps {
            spawner: &spawner,
            proc: &proc,
            notifier: &notifier,
            home: home.path(),
            xdg_runtime: None,
            xdg_state: Some(OsString::from(home.path().join(".local/state"))),
        };
        let outcome =
            send_and_follow(&deps, &config, dir.path(), &path, 1.0, false, outbox.path()).await;
        // The server is dropped before the unlock's own unwrap and the asserts can
        // unwind.
        drop(server);
        std::fs::set_permissions(outbox.path(), std::fs::Permissions::from_mode(0o700))
            .expect("unlock the dir");
        assert_eq!(outcome.exit, ExitCode::SUCCESS);
        // The stop's own line on stdout; the leftover named as a notice — a key
        // press shows notices, not stdout.
        assert_eq!(outcome.out, vec!["sent cap-1".to_string()]);
        let bodies: Vec<String> = outcome.notices.iter().map(|n| n.body.clone()).collect();
        assert_eq!(bodies.len(), 2, "{bodies:?}");
        assert_eq!(bodies[0], "Sent");
        assert!(bodies[1].contains("It was sent, but"), "{bodies:?}");
        assert!(
            bodies[1].contains("could not be removed. Delete it yourself."),
            "{bodies:?}"
        );
        assert!(leftover.exists(), "the leftover stays for the owner");
    }

    #[tokio::test]
    async fn notify_false_runs_no_notify_send() {
        tls::ring_provider();
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/voice"))
            .respond_with(ResponseTemplate::new(401))
            .mount(&server)
            .await;
        let home = tempfile::tempdir().expect("tempdir");
        let dir = tempfile::tempdir().expect("tempdir");
        write_wav(&dir.path().join("rec-1.wav"), 44 + 32_000);
        std::fs::write(dir.path().join("ptt.pid"), "100\nrec-1.wav\n").expect("write the pid file");
        let config_path = config_with(home.path(), &server.uri(), "t", "notify = false");
        let spawner = FakeSpawner::new(&[]);
        let proc = FakeProcfs::new(&[(100, &dir.path().join("rec-1.wav"), vec![false])]);
        let notifier = RecordingNotifier::new();
        let deps = Deps {
            spawner: &spawner,
            proc: &proc,
            notifier: &notifier,
            home: home.path(),
            xdg_runtime: None,
            xdg_state: Some(OsString::from(home.path().join(".local/state"))),
        };
        let args = [
            "letopis-desk",
            "--config",
            config_path.to_str().expect("utf-8"),
            "--runtime-dir",
            dir.path().to_str().expect("utf-8"),
            "ptt",
            "stop",
        ];
        let cli = cli(&args);
        let outcome = run(&cli, &deps).await;
        // The server is dropped before the asserts can unwind.
        drop(server);
        // notify = false: nothing is shown, errors included — the stderr line, the
        // collected notice and the exit code stay.
        assert_eq!(outcome.exit, ExitCode::FAILURE);
        assert!(
            outcome.err[0].contains("Hub refused the token"),
            "{}",
            outcome.err[0]
        );
        assert!(
            outcome.notices[0].body.contains("It is kept"),
            "{}",
            outcome.notices[0].body
        );
        assert!(spawner.calls().is_empty(), "no notify-send ran");
        assert!(
            std::fs::metadata(
                home.path()
                    .join(".local/state/letopis-desk/unsent/rec-1.wav")
            )
            .is_ok(),
            "the recording stays in the outbox"
        );
    }

    #[tokio::test]
    async fn the_started_notice_holds_the_kept_earlier_text() {
        let home = tempfile::tempdir().expect("tempdir");
        let dir = tempfile::tempdir().expect("tempdir");
        // A leftover from a stop that never came: start keeps it in the outbox.
        write_wav(&dir.path().join("rec-1.wav"), 44 + 32_000);
        let config_path = config_file(home.path(), &closed_port(), "t");
        let spawner = FakeSpawner::new(&[100]);
        let proc = FakeProcfs::new(&[]);
        let notifier = RecordingNotifier::new();
        let deps = Deps {
            spawner: &spawner,
            proc: &proc,
            notifier: &notifier,
            home: home.path(),
            xdg_runtime: None,
            xdg_state: Some(OsString::from(home.path().join(".local/state"))),
        };
        let args = [
            "letopis-desk",
            "--config",
            config_path.to_str().expect("utf-8"),
            "--runtime-dir",
            dir.path().to_str().expect("utf-8"),
            "ptt",
            "start",
        ];
        let outcome = run(&cli(&args), &deps).await;
        assert_eq!(outcome.exit, ExitCode::SUCCESS);
        let outbox = home.path().join(".local/state/letopis-desk/unsent");
        let body = &outcome.notices[0].body;
        assert!(body.starts_with("Recording…"), "{body}");
        assert!(
            body.contains("An earlier recording was not sent; it is kept in"),
            "{body}"
        );
        assert!(body.contains(&outbox.display().to_string()), "{body}");
        assert!(!body.contains("cannot keep"), "{body}");
    }

    #[tokio::test]
    async fn the_started_notice_holds_the_problem_text() {
        let home = tempfile::tempdir().expect("tempdir");
        let dir = tempfile::tempdir().expect("tempdir");
        write_wav(&dir.path().join("rec-1.wav"), 44 + 32_000);
        // The outbox path is a plain file: the leftover cannot be kept, and the
        // recording starts anyway with the problem named.
        let state = home.path().join(".local/state/letopis-desk");
        std::fs::create_dir_all(&state).expect("make the state dir");
        std::fs::write(state.join("unsent"), b"not a directory").expect("write the blocker");
        let config_path = config_file(home.path(), &closed_port(), "t");
        let spawner = FakeSpawner::new(&[100]);
        let proc = FakeProcfs::new(&[]);
        let notifier = RecordingNotifier::new();
        let deps = Deps {
            spawner: &spawner,
            proc: &proc,
            notifier: &notifier,
            home: home.path(),
            xdg_runtime: None,
            xdg_state: Some(OsString::from(home.path().join(".local/state"))),
        };
        let args = [
            "letopis-desk",
            "--config",
            config_path.to_str().expect("utf-8"),
            "--runtime-dir",
            dir.path().to_str().expect("utf-8"),
            "ptt",
            "start",
        ];
        let outcome = run(&cli(&args), &deps).await;
        assert_eq!(outcome.exit, ExitCode::SUCCESS);
        let body = &outcome.notices[0].body;
        assert!(body.starts_with("Recording…"), "{body}");
        assert!(body.contains("cannot keep the recording"), "{body}");
        assert!(!body.contains("An earlier recording"), "{body}");
    }

    #[tokio::test]
    async fn the_limited_notice_adds_its_sentence() {
        tls::ring_provider();
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/voice"))
            .respond_with(
                ResponseTemplate::new(201).set_body_string(r#"{"capture": "cap-1", "after": 0}"#),
            )
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/v1/voice/cap-1"))
            .respond_with(filed_empty())
            .mount(&server)
            .await;
        let home = tempfile::tempdir().expect("tempdir");
        let dir = tempfile::tempdir().expect("tempdir");
        // 5.0 s of audio under a 5 s cap: the recording reached the sample cap.
        write_wav(&dir.path().join("rec-1.wav"), 44 + 5 * 32_000);
        std::fs::write(dir.path().join("ptt.pid"), "100\nrec-1.wav\n").expect("write the pid file");
        let config_path = config_with(home.path(), &server.uri(), "t", "max_seconds = 5");
        let spawner = FakeSpawner::new(&[]);
        let proc = FakeProcfs::new(&[(100, &dir.path().join("rec-1.wav"), vec![false])]);
        let notifier = RecordingNotifier::new();
        let deps = Deps {
            spawner: &spawner,
            proc: &proc,
            notifier: &notifier,
            home: home.path(),
            xdg_runtime: None,
            xdg_state: Some(OsString::from(home.path().join(".local/state"))),
        };
        let args = [
            "letopis-desk",
            "--config",
            config_path.to_str().expect("utf-8"),
            "--runtime-dir",
            dir.path().to_str().expect("utf-8"),
            "ptt",
            "stop",
        ];
        let outcome = run(&cli(&args), &deps).await;
        // The server is dropped before the asserts can unwind.
        drop(server);
        assert_eq!(outcome.exit, ExitCode::SUCCESS);
        assert_eq!(outcome.out, vec!["sent cap-1".to_string()]);
        assert_eq!(
            outcome.notices[0].body,
            "Sent. Only the first 5 seconds were recorded."
        );
    }

    #[tokio::test]
    async fn a_successful_stop_also_sends_what_was_left() {
        tls::ring_provider();
        let server = MockServer::start().await;
        // The stop's own recording first, then the leftover from when the hub was away.
        Mock::given(method("POST"))
            .and(path("/v1/voice"))
            .respond_with(accepted("cap-1"))
            .up_to_n_times(1)
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/v1/voice"))
            .respond_with(accepted("cap-2"))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/v1/voice/cap-1"))
            .respond_with(filed_empty())
            .mount(&server)
            .await;
        let fixture = StopFixture::new(&server.uri(), "desk-secret");
        // The leftover: an unsent recording already in the outbox.
        std::fs::create_dir_all(&fixture.outbox).expect("make the outbox");
        write_wav(&fixture.outbox.join("rec-old.wav"), 44 + 32_000);
        let spawner = FakeSpawner::new(&[]);
        let proc = FakeProcfs::new(&[(100, &fixture.dir.path().join("rec-1.wav"), vec![false])]);
        let notifier = RecordingNotifier::new();
        let args = fixture.args(&["ptt", "stop"]);
        let cli = cli(&args.iter().map(String::as_str).collect::<Vec<_>>());
        let outcome = run(&cli, &fixture.deps(&spawner, &proc, &notifier)).await;
        // The requests are taken and the server dropped before the asserts can
        // unwind.
        let requests = server.received_requests().await.expect("requests");
        drop(server);
        assert_eq!(outcome.exit, ExitCode::SUCCESS);
        // The resend is silent: the only line is the stop's own.
        assert_eq!(outcome.out, vec!["sent cap-1".to_string()]);
        assert!(!fixture.outbox.join("rec-1.wav").exists());
        assert!(
            !fixture.outbox.join("rec-old.wav").exists(),
            "the leftover went out too"
        );
        // POST (the stop's own), two follow polls, POST (the leftover resend).
        assert_eq!(requests.len(), 4);
    }
}
