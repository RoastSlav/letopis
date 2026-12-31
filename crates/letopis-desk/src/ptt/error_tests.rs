//! The failure-path tests: a pid file that cannot be written, and programs that are
//! missing — every error gets the user's text. The fakes come from `tests.rs`; no
//! real process ever starts.

use std::io;

use super::tests::{Call, FakeProcfs, FakeSpawner, recorder};
use super::*;

#[test]
fn a_failing_pid_file_stops_the_recorder() {
    let dir = tempfile::tempdir().expect("tempdir");
    let outbox = tempfile::tempdir().expect("tempdir");
    let runtime = dir.path().join("runtime");
    // The runtime dir vanishes between the spawn and the pid file: the recorder just
    // started must get a kill -TERM, not stay with the microphone open.
    let runtime_for_hook = runtime.clone();
    let spawner = FakeSpawner::with_hook(&[100], move |_| {
        std::fs::remove_dir_all(&runtime_for_hook).expect("remove the runtime dir");
    });
    let proc = FakeProcfs::new(&[]);
    let error = recorder(
        &spawner,
        &proc,
        &runtime,
        outbox.path(),
        &PttConfig::default(),
    )
    .start()
    .expect_err("the pid file cannot be written");
    assert!(matches!(error, PttError::Io { .. }));
    let calls = spawner.calls();
    assert_eq!(calls.len(), 2, "one spawn, then the TERM");
    assert!(matches!(&calls[0], Call::Spawn(program, _) if program == "pw-record"));
    assert_eq!(
        calls[1],
        Call::Run(
            "kill".to_string(),
            vec!["-TERM".to_string(), "100".to_string()],
        )
    );
}

#[test]
fn a_missing_pw_record_says_so_in_words() {
    let dir = tempfile::tempdir().expect("tempdir");
    let outbox = tempfile::tempdir().expect("tempdir");
    let spawner = FakeSpawner::with_errors(
        Some((io::ErrorKind::NotFound, "no such file".to_string())),
        None,
    );
    let proc = FakeProcfs::new(&[]);
    let error = recorder(
        &spawner,
        &proc,
        dir.path(),
        outbox.path(),
        &PttConfig::default(),
    )
    .start()
    .expect_err("pw-record is missing");
    assert!(matches!(error, PttError::SpawnPwRecord { .. }));
    // The user's text: what failed, and the PipeWire hint — not "runtime directory".
    assert_eq!(
        error.to_string(),
        "cannot start pw-record: no such file (is PipeWire installed?)"
    );
    assert!(!error.to_string().contains("runtime directory"), "{error}");
}

#[tokio::test]
async fn a_missing_kill_says_so_in_words() {
    let dir = tempfile::tempdir().expect("tempdir");
    let outbox = tempfile::tempdir().expect("tempdir");
    std::fs::write(dir.path().join("ptt.pid"), "100\nrec-1.wav\n").expect("write the pid file");
    let spawner = FakeSpawner::with_errors(
        None,
        Some((io::ErrorKind::NotFound, "no such file".to_string())),
    );
    let proc = FakeProcfs::new(&[(100, &dir.path().join("rec-1.wav"), vec![true])]);
    let error = recorder(
        &spawner,
        &proc,
        dir.path(),
        outbox.path(),
        &PttConfig::default(),
    )
    .stop_recording()
    .await
    .expect_err("kill is missing");
    assert!(matches!(error, PttError::SignalKill { .. }));
    assert_eq!(
        error.to_string(),
        "cannot signal the recorder: no such file"
    );
    assert!(!error.to_string().contains("runtime directory"), "{error}");
}
