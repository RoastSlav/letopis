//! The stop-side tests: the same fakes as `tests.rs`, no real process ever starts.

use std::sync::Arc;

use super::tests::{Call, FakeProcfs, FakeSpawner, recorder, wav_bytes, write_wav};
use super::*;

/// The pid file naming pid 100 and `rec-1.wav`, as `start` writes it.
fn pid_file(dir: &Path, name: &str) -> std::path::PathBuf {
    let path = dir.join("ptt.pid");
    std::fs::write(&path, format!("100\n{name}\n")).expect("write the pid file");
    path
}

#[tokio::test]
async fn stop_without_a_recording_is_a_clean_no_op() {
    let dir = tempfile::tempdir().expect("tempdir");
    let outbox = tempfile::tempdir().expect("tempdir");
    let spawner = FakeSpawner::new(&[]);
    let proc = FakeProcfs::new(&[]);
    let outcome = recorder(
        &spawner,
        &proc,
        dir.path(),
        outbox.path(),
        &PttConfig::default(),
    )
    .stop_recording()
    .await
    .expect("stop works");
    assert_eq!(outcome, StopOutcome::NotRecording);
    assert!(spawner.calls().is_empty());
}

#[tokio::test]
async fn stop_works_on_the_pids_wav_only() {
    let dir = tempfile::tempdir().expect("tempdir");
    let outbox = tempfile::tempdir().expect("tempdir");
    pid_file(dir.path(), "rec-1.wav");
    // The named wav and a decoy: only the named one is measured and kept.
    let wav = dir.path().join("rec-1.wav");
    let decoy = dir.path().join("decoy.wav");
    write_wav(&wav, 44 + 32_000);
    write_wav(&decoy, 44 + 32_000);
    let spawner = FakeSpawner::new(&[]);
    let proc = FakeProcfs::new(&[(100, &wav, vec![false])]);
    let outcome = recorder(
        &spawner,
        &proc,
        dir.path(),
        outbox.path(),
        &PttConfig::default(),
    )
    .stop_recording()
    .await
    .expect("stop works");
    assert_eq!(
        outcome,
        StopOutcome::Ready {
            path: outbox.path().join("rec-1.wav"),
            seconds: 1.0,
            limited: false,
        }
    );
    assert!(decoy.exists(), "the other wav is untouched");
    assert!(!wav.exists(), "the named wav moved to the outbox");
}

#[tokio::test]
async fn stop_without_a_wav_is_an_error() {
    let dir = tempfile::tempdir().expect("tempdir");
    let outbox = tempfile::tempdir().expect("tempdir");
    pid_file(dir.path(), "rec-1.wav");
    let spawner = FakeSpawner::new(&[]);
    let proc = FakeProcfs::new(&[(100, &dir.path().join("rec-1.wav"), vec![true, false])]);
    let error = recorder(
        &spawner,
        &proc,
        dir.path(),
        outbox.path(),
        &PttConfig::default(),
    )
    .stop_recording()
    .await
    .expect_err("a pid file with no wav is an error");
    assert!(matches!(error, PttError::NothingRecorded));
    assert_eq!(error.to_string(), "Nothing was recorded");
    // One INT, no TERM; the pid file is gone.
    assert_eq!(
        spawner.calls(),
        vec![Call::Run(
            "kill".to_string(),
            vec!["-INT".to_string(), "100".to_string()],
        )]
    );
    assert!(!dir.path().join("ptt.pid").exists());
}

#[tokio::test]
async fn stop_sends_int_then_term_when_needed() {
    let dir = tempfile::tempdir().expect("tempdir");
    let outbox = tempfile::tempdir().expect("tempdir");
    pid_file(dir.path(), "rec-1.wav");
    // 1.0 s of audio, ready to keep.
    write_wav(&dir.path().join("rec-1.wav"), 44 + 32_000);
    let spawner = FakeSpawner::new(&[]);
    // Alive through the whole INT grace and the check after it, stopped once the
    // TERM arrives.
    let mut alive = vec![true; 8];
    alive.push(false);
    let proc = FakeProcfs::new(&[(100, &dir.path().join("rec-1.wav"), alive)]);
    let outcome = recorder(
        &spawner,
        &proc,
        dir.path(),
        outbox.path(),
        &PttConfig::default(),
    )
    .stop_recording()
    .await
    .expect("stop works");
    assert!(matches!(outcome, StopOutcome::Ready { limited: false, .. }));
    assert_eq!(
        spawner.calls(),
        vec![
            Call::Run(
                "kill".to_string(),
                vec!["-INT".to_string(), "100".to_string()],
            ),
            Call::Run(
                "kill".to_string(),
                vec!["-TERM".to_string(), "100".to_string()],
            ),
        ]
    );
    assert!(!dir.path().join("ptt.pid").exists());
    assert!(
        outbox.path().join("rec-1.wav").exists(),
        "kept in the outbox"
    );
}

#[tokio::test]
async fn a_recorder_that_ignores_the_first_two_ints_ends_at_the_third() {
    let dir = tempfile::tempdir().expect("tempdir");
    let outbox = tempfile::tempdir().expect("tempdir");
    pid_file(dir.path(), "rec-1.wav");
    // 1.0 s of audio, ready to keep.
    write_wav(&dir.path().join("rec-1.wav"), 44 + 32_000);
    let spawner = FakeSpawner::new(&[]);
    // Alive through the first two INTs (three polls each at 1 ms over 2 ms); the
    // third INT ends it.
    let mut alive = vec![true; 7];
    alive.push(false);
    let proc = FakeProcfs::new(&[(100, &dir.path().join("rec-1.wav"), alive)]);
    let outcome = recorder(
        &spawner,
        &proc,
        dir.path(),
        outbox.path(),
        &PttConfig::default(),
    )
    .with_waits(Waits {
        poll: Duration::from_millis(1),
        graceful: Duration::from_millis(5),
        forceful: Duration::from_millis(5),
        repeat: Duration::from_millis(2),
        start_wait: Duration::from_millis(5),
    })
    .stop_recording()
    .await
    .expect("stop works");
    assert!(matches!(outcome, StopOutcome::Ready { .. }));
    // Three INTs and no TERM: the lost ones are sent again.
    let calls = spawner.calls();
    assert_eq!(calls.len(), 3, "three INTs, no TERM");
    for call in &calls {
        let Call::Run(program, args) = call else {
            panic!("only kill runs");
        };
        assert_eq!(program, "kill");
        assert_eq!(args[0], "-INT", "every signal is an INT, never a TERM");
    }
}

#[tokio::test]
async fn stop_fails_when_the_recorder_will_not_die() {
    let dir = tempfile::tempdir().expect("tempdir");
    let outbox = tempfile::tempdir().expect("tempdir");
    pid_file(dir.path(), "rec-1.wav");
    let spawner = FakeSpawner::new(&[]);
    // Alive forever: the last verdict repeats.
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
    .expect_err("the recorder does not stop");
    assert!(matches!(error, PttError::DidNotStop));
    assert_eq!(error.to_string(), "the recorder did not stop");
    assert_eq!(
        spawner.calls(),
        vec![
            Call::Run(
                "kill".to_string(),
                vec!["-INT".to_string(), "100".to_string()],
            ),
            Call::Run(
                "kill".to_string(),
                vec!["-TERM".to_string(), "100".to_string()],
            ),
        ]
    );
}

#[tokio::test]
async fn a_short_recording_is_dropped() {
    let dir = tempfile::tempdir().expect("tempdir");
    let outbox = tempfile::tempdir().expect("tempdir");
    pid_file(dir.path(), "rec-1.wav");
    let wav = dir.path().join("rec-1.wav");
    write_wav(&wav, 100); // 0.00175 s, under the 0.5 s minimum
    let spawner = FakeSpawner::new(&[]);
    let proc = FakeProcfs::new(&[(100, &wav, vec![true, false])]);
    let outcome = recorder(
        &spawner,
        &proc,
        dir.path(),
        outbox.path(),
        &PttConfig::default(),
    )
    .stop_recording()
    .await
    .expect("stop works");
    assert_eq!(
        outcome,
        StopOutcome::TooShort {
            notice: "Too short, dropped".to_string()
        }
    );
    assert!(!wav.exists(), "the short wav is dropped");
    assert!(!outbox.path().join("rec-1.wav").exists());
}

#[tokio::test]
async fn a_recording_that_ended_by_itself_is_ready_and_limited() {
    let dir = tempfile::tempdir().expect("tempdir");
    let outbox = tempfile::tempdir().expect("tempdir");
    let pid_path = pid_file(dir.path(), "rec-1.wav");
    let wav = dir.path().join("rec-1.wav");
    write_wav(&wav, 44 + 2 * 32_000); // 2.0 s
    let spawner = FakeSpawner::new(&[]);
    // The pid file names a recorder that is gone: no signals are sent.
    let proc = FakeProcfs::new(&[(100, &wav, vec![false])]);
    let ptt = PttConfig {
        min_seconds: 0.5,
        max_seconds: 2.0,
        notify: true,
    };
    let outcome = recorder(&spawner, &proc, dir.path(), outbox.path(), &ptt)
        .stop_recording()
        .await
        .expect("stop works");
    assert_eq!(
        outcome,
        StopOutcome::Ready {
            path: outbox.path().join("rec-1.wav"),
            seconds: 2.0,
            limited: true, // 2.0 ≥ 2.0 − 0.1: the sample cap was reached
        }
    );
    assert!(
        spawner.calls().is_empty(),
        "a recorder that ended by itself is not signalled"
    );
    assert!(!pid_path.exists(), "the pid file is removed");
    assert!(
        outbox.path().join("rec-1.wav").exists(),
        "the wav stays for the upload"
    );
    // With the default cap (300 s) a recording is not limited.
    pid_file(dir.path(), "rec-2.wav");
    write_wav(&dir.path().join("rec-2.wav"), 44 + 2 * 32_000);
    let outcome = recorder(
        &spawner,
        &proc,
        dir.path(),
        outbox.path(),
        &PttConfig::default(),
    )
    .stop_recording()
    .await
    .expect("stop works");
    assert!(matches!(outcome, StopOutcome::Ready { limited: false, .. }));
}

#[tokio::test]
async fn a_crashed_header_is_fixed_before_ready() {
    let dir = tempfile::tempdir().expect("tempdir");
    let outbox = tempfile::tempdir().expect("tempdir");
    pid_file(dir.path(), "rec-1.wav");
    // 1.0 s of data behind a header claiming zero data: a hard kill left it stale.
    let wav = dir.path().join("rec-1.wav");
    let mut bytes = wav_bytes(44 + 32_000);
    bytes[4..8].copy_from_slice(&0u32.to_le_bytes());
    bytes[40..44].copy_from_slice(&0u32.to_le_bytes());
    std::fs::write(&wav, &bytes).expect("write the crashed wav");
    let spawner = FakeSpawner::new(&[]);
    let proc = FakeProcfs::new(&[(100, &wav, vec![false])]);
    let outcome = recorder(
        &spawner,
        &proc,
        dir.path(),
        outbox.path(),
        &PttConfig::default(),
    )
    .stop_recording()
    .await
    .expect("stop works");
    let StopOutcome::Ready { path, .. } = outcome else {
        panic!("the recording is ready");
    };
    let kept = std::fs::read(&path).expect("read the kept recording");
    // The RIFF size (length − 8) and the data size (length − 44) are right now.
    assert_eq!(kept[4..8], 32_036u32.to_le_bytes());
    assert_eq!(kept[40..44], 32_000u32.to_le_bytes());
    assert_eq!(kept[0..4], *b"RIFF");
    assert_eq!(kept[36..40], *b"data");
    // A file without the RIFF/data markers is left exactly as it is.
    pid_file(dir.path(), "rec-2.wav");
    let plain = dir.path().join("rec-2.wav");
    let untouched = vec![7u8; 44 + 32_000];
    std::fs::write(&plain, &untouched).expect("write the plain file");
    let proc = FakeProcfs::new(&[(100, &plain, vec![false])]);
    let outcome = recorder(
        &spawner,
        &proc,
        dir.path(),
        outbox.path(),
        &PttConfig::default(),
    )
    .stop_recording()
    .await
    .expect("stop works");
    let StopOutcome::Ready { path, .. } = outcome else {
        panic!("the plain file is ready too");
    };
    assert_eq!(
        std::fs::read(&path).expect("read the kept file"),
        untouched,
        "no markers, no fix"
    );
}

#[tokio::test]
async fn an_empty_wav_is_nothing_recorded() {
    let dir = tempfile::tempdir().expect("tempdir");
    let outbox = tempfile::tempdir().expect("tempdir");
    pid_file(dir.path(), "rec-1.wav");
    // The file is made before the spawn: a recorder that cannot open the microphone
    // leaves it empty.
    std::fs::write(dir.path().join("rec-1.wav"), []).expect("write the empty wav");
    let spawner = FakeSpawner::new(&[]);
    let proc = FakeProcfs::new(&[(100, &dir.path().join("rec-1.wav"), vec![false])]);
    let error = recorder(
        &spawner,
        &proc,
        dir.path(),
        outbox.path(),
        &PttConfig::default(),
    )
    .stop_recording()
    .await
    .expect_err("an empty wav recorded nothing");
    assert!(matches!(error, PttError::NothingRecorded));
    assert_eq!(error.to_string(), "Nothing was recorded");
}

#[test]
fn wav_seconds_matches_16k_mono_16bit() {
    assert_eq!(wav_seconds(44), 0.0); // header only
    assert_eq!(wav_seconds(44 + 32_000), 1.0);
    assert_eq!(wav_seconds(40), 0.0); // shorter than the header: no audio
    assert!((wav_seconds(44 + 16_000) - 0.5).abs() < 1e-9);
}

#[tokio::test]
async fn a_quick_press_stop_ends_a_start_that_is_still_running() {
    let dir = tempfile::tempdir().expect("tempdir");
    let outbox = tempfile::tempdir().expect("tempdir");
    let spawner = Arc::new(FakeSpawner::with_audio(&[100]));
    // The recorder lives on whatever wav the start names: the test cannot know it.
    let proc = Arc::new(FakeProcfs::new_any(&[(100, vec![true, false])]));
    let ptt = Arc::new(PttConfig::default());
    // The real start() runs on another thread while stop is already waiting: it
    // sleeps first, so the stop really waits for the pid file.
    let handle = {
        let (dir, outbox) = (dir.path().to_path_buf(), outbox.path().to_path_buf());
        let (spawner, proc, ptt) = (Arc::clone(&spawner), Arc::clone(&proc), Arc::clone(&ptt));
        std::thread::spawn(move || {
            // Plain-thread staging of the race; tokio::time cannot sleep a thread
            // outside a runtime.
            #[allow(
                clippy::disallowed_methods,
                reason = "test stages the race on a plain thread"
            )]
            std::thread::sleep(Duration::from_millis(30));
            Recorder::new(&*spawner, &*proc, &dir, &outbox, &ptt)
                .start()
                .expect("start works");
        })
    };
    let recorder = recorder(&*spawner, &*proc, dir.path(), outbox.path(), &ptt).with_waits(Waits {
        poll: Duration::from_millis(1),
        graceful: Duration::from_millis(5),
        forceful: Duration::from_millis(5),
        repeat: Duration::from_millis(5),
        start_wait: Duration::from_millis(500),
    });
    let outcome = recorder.stop_recording().await.expect("stop works");
    handle.join().expect("the start ran");
    let StopOutcome::Ready { path, .. } = outcome else {
        panic!("the quick press ends the recording");
    };
    assert!(path.exists(), "the recording is in the outbox");
    assert!(!dir.path().join("ptt.pid").exists());
    // One spawn, then the INT that ends it: no TERM.
    let calls = spawner.calls();
    assert_eq!(calls.len(), 2, "one spawn, then the INT");
    assert!(matches!(&calls[0], Call::Spawn(program, _) if program == "pw-record"));
    assert_eq!(
        calls[1],
        Call::Run(
            "kill".to_string(),
            vec!["-INT".to_string(), "100".to_string()],
        )
    );
}

#[tokio::test]
async fn a_second_stop_answers_not_recording_and_returns_no_file() {
    let dir = tempfile::tempdir().expect("tempdir");
    let outbox = tempfile::tempdir().expect("tempdir");
    let spawner = FakeSpawner::with_audio(&[100]);
    let proc = FakeProcfs::new(&[]);
    let ptt = PttConfig::default();
    recorder(&spawner, &proc, dir.path(), outbox.path(), &ptt)
        .start()
        .expect("start works");
    let first = recorder(&spawner, &proc, dir.path(), outbox.path(), &ptt)
        .stop_recording()
        .await
        .expect("stop works");
    let StopOutcome::Ready { path, .. } = first else {
        panic!("the first recording is ready");
    };
    let kept = std::fs::read(&path).expect("read the kept recording");
    // The second stop finds no pid file: it waits, then answers NotRecording and
    // returns no file; the outbox is untouched.
    let second = recorder(&spawner, &proc, dir.path(), outbox.path(), &ptt)
        .stop_recording()
        .await
        .expect("stop works");
    assert_eq!(second, StopOutcome::NotRecording);
    assert_eq!(std::fs::read(&path).expect("read the kept recording"), kept);
}
