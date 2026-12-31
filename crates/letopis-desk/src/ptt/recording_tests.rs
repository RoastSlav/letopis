//! The recording-file tests: every recording has its own file and a finished one goes
//! to the outbox. The fakes come from `tests.rs`; no real process ever starts.

use std::path::Path;
use std::sync::{Arc, Mutex};

use super::tests::{FakeProcfs, FakeSpawner, mode_bits, recorder, wav_bytes, write_wav};
use super::*;

/// The wav name the pid file in `dir` names.
fn wav_name_in(dir: &Path) -> String {
    let text = std::fs::read_to_string(dir.join("ptt.pid")).expect("read the pid file");
    text.lines().nth(1).expect("the wav name").to_string()
}

#[test]
fn an_unsent_recording_is_kept_by_the_next_start() {
    let dir = tempfile::tempdir().expect("tempdir");
    let outbox = tempfile::tempdir().expect("tempdir");
    let leftover = dir.path().join("rec-1.wav");
    write_wav(&leftover, 44 + 32_000); // 1.0 s, at least the 0.5 s minimum: kept
    let spawner = FakeSpawner::new(&[200]);
    let proc = FakeProcfs::new(&[]);
    let outcome = recorder(
        &spawner,
        &proc,
        dir.path(),
        outbox.path(),
        &PttConfig::default(),
    )
    .start()
    .expect("start works");
    assert_eq!(
        outcome,
        StartOutcome::Started {
            notice: "Recording…".to_string(),
            kept_earlier: true,
            problem: None,
        }
    );
    let kept = outbox.path().join("rec-1.wav");
    assert!(kept.exists(), "the unsent recording is kept");
    assert!(
        !leftover.exists(),
        "the runtime file is free for the new recording"
    );
    assert_eq!(mode_bits(&kept), 0o600);
    assert_eq!(
        std::fs::read(&kept).expect("read the kept recording"),
        wav_bytes(44 + 32_000)
    );
}

#[test]
fn a_short_leftover_is_removed() {
    let dir = tempfile::tempdir().expect("tempdir");
    let outbox = tempfile::tempdir().expect("tempdir");
    let leftover = dir.path().join("rec-1.wav");
    write_wav(&leftover, 100); // 0.00175 s, under the minimum: dropped
    let spawner = FakeSpawner::new(&[200]);
    let proc = FakeProcfs::new(&[]);
    let outcome = recorder(
        &spawner,
        &proc,
        dir.path(),
        outbox.path(),
        &PttConfig::default(),
    )
    .start()
    .expect("start works");
    assert!(matches!(
        outcome,
        StartOutcome::Started {
            kept_earlier: false,
            ..
        }
    ));
    assert!(!leftover.exists(), "the short leftover is removed");
    assert!(!outbox.path().join("rec-1.wav").exists());
}

#[test]
fn a_header_only_leftover_is_removed() {
    let dir = tempfile::tempdir().expect("tempdir");
    let outbox = tempfile::tempdir().expect("tempdir");
    let leftover = dir.path().join("rec-1.wav");
    write_wav(&leftover, 44); // header only, no audio
    let ptt = PttConfig {
        min_seconds: 0.0,
        max_seconds: 300.0,
        notify: true,
    };
    let spawner = FakeSpawner::new(&[200]);
    let proc = FakeProcfs::new(&[]);
    let outcome = recorder(&spawner, &proc, dir.path(), outbox.path(), &ptt)
        .start()
        .expect("start works");
    assert!(matches!(
        outcome,
        StartOutcome::Started {
            kept_earlier: false,
            ..
        }
    ));
    // A header-only file is never kept, also with min_seconds = 0.
    assert!(!leftover.exists(), "the header-only leftover is removed");
    assert_eq!(
        std::fs::read_dir(outbox.path())
            .expect("read the outbox")
            .count(),
        0,
        "nothing reached the outbox"
    );
}

#[test]
fn a_crash_left_both_copies_and_start_goes_on() {
    let dir = tempfile::tempdir().expect("tempdir");
    let outbox = tempfile::tempdir().expect("tempdir");
    // The crash came between the rename and the removal: both hold the same bytes.
    let leftover = dir.path().join("rec-1.wav");
    write_wav(&leftover, 44 + 32_000);
    std::fs::write(
        outbox.path().join("rec-1.wav"),
        std::fs::read(&leftover).expect("read the leftover"),
    )
    .expect("write the copy");
    let spawner = FakeSpawner::new(&[200]);
    let proc = FakeProcfs::new(&[]);
    let outcome = recorder(
        &spawner,
        &proc,
        dir.path(),
        outbox.path(),
        &PttConfig::default(),
    )
    .start()
    .expect("start works");
    assert!(matches!(
        outcome,
        StartOutcome::Started {
            kept_earlier: true,
            problem: None,
            ..
        }
    ));
    // The outbox holds one copy and the source is gone — no second name.
    assert!(outbox.path().join("rec-1.wav").exists());
    assert!(!outbox.path().join("rec-1-2.wav").exists());
    assert!(!leftover.exists(), "the duplicate source is removed");
}

#[test]
fn a_taken_name_with_different_content_moves_under_a_free_name() {
    let dir = tempfile::tempdir().expect("tempdir");
    let outbox = tempfile::tempdir().expect("tempdir");
    let leftover = dir.path().join("rec-1.wav");
    write_wav(&leftover, 44 + 32_000);
    // The outbox already holds rec-1.wav with different bytes: never overwritten.
    std::fs::write(outbox.path().join("rec-1.wav"), b"other").expect("write the other");
    let spawner = FakeSpawner::new(&[200]);
    let proc = FakeProcfs::new(&[]);
    let outcome = recorder(
        &spawner,
        &proc,
        dir.path(),
        outbox.path(),
        &PttConfig::default(),
    )
    .start()
    .expect("start works");
    assert!(matches!(
        outcome,
        StartOutcome::Started {
            kept_earlier: true,
            problem: None,
            ..
        }
    ));
    assert_eq!(
        std::fs::read(outbox.path().join("rec-1.wav")).expect("read the taken name"),
        b"other",
        "the outbox is never overwritten"
    );
    assert_eq!(
        std::fs::read(outbox.path().join("rec-1-2.wav")).expect("read the free name"),
        wav_bytes(44 + 32_000),
        "the leftover took a free name"
    );
    assert!(!leftover.exists());
}

#[test]
fn a_leftover_with_zeroed_sizes_arrives_fixed() {
    let dir = tempfile::tempdir().expect("tempdir");
    let outbox = tempfile::tempdir().expect("tempdir");
    // A hard kill can leave the leftover's sizes zeroed although the data is there.
    let leftover = dir.path().join("rec-1.wav");
    let mut bytes = wav_bytes(44 + 32_000);
    bytes[4..8].copy_from_slice(&0u32.to_le_bytes());
    bytes[40..44].copy_from_slice(&0u32.to_le_bytes());
    std::fs::write(&leftover, &bytes).expect("write the leftover");
    let spawner = FakeSpawner::new(&[200]);
    let proc = FakeProcfs::new(&[]);
    let outcome = recorder(
        &spawner,
        &proc,
        dir.path(),
        outbox.path(),
        &PttConfig::default(),
    )
    .start()
    .expect("start works");
    assert!(matches!(
        outcome,
        StartOutcome::Started {
            kept_earlier: true,
            ..
        }
    ));
    let kept = std::fs::read(outbox.path().join("rec-1.wav")).expect("read the kept file");
    // The RIFF size (length − 8) and the data size (length − 44) are right now.
    assert_eq!(kept[4..8], 32_036u32.to_le_bytes());
    assert_eq!(kept[40..44], 32_000u32.to_le_bytes());
    assert_eq!(kept[0..4], *b"RIFF");
    assert_eq!(kept[36..40], *b"data");
}

#[test]
fn an_unwritable_outbox_still_records_and_names_the_problem() {
    let dir = tempfile::tempdir().expect("tempdir");
    // The outbox path is a plain file: nothing can be moved into it.
    let blocker = dir.path().join("blocker");
    std::fs::write(&blocker, b"not a directory").expect("write the blocker");
    let leftover = dir.path().join("rec-1.wav");
    write_wav(&leftover, 44 + 32_000);
    let spawner = FakeSpawner::new(&[200]);
    let proc = FakeProcfs::new(&[]);
    let outcome = recorder(&spawner, &proc, dir.path(), &blocker, &PttConfig::default())
        .start()
        .expect("the recording starts anyway");
    let StartOutcome::Started {
        kept_earlier,
        problem,
        ..
    } = outcome
    else {
        panic!("the recording starts");
    };
    assert!(!kept_earlier);
    // The problem is named, the leftover stays, and the recorder was spawned.
    let problem = problem.expect("the problem is named");
    assert!(problem.contains("rec-1.wav"), "{problem}");
    assert!(leftover.exists(), "the leftover stays where it is");
    assert_eq!(spawner.calls().len(), 1);
}

#[tokio::test]
async fn a_start_after_ready_leaves_the_recording_untouched() {
    let dir = tempfile::tempdir().expect("tempdir");
    let outbox = tempfile::tempdir().expect("tempdir");
    // The spawn writes 1.0 s of audio into the wav, so the recording is real.
    let spawner = FakeSpawner::with_audio(&[100, 200]);
    let proc = FakeProcfs::new(&[]);
    let ptt = PttConfig::default();
    recorder(&spawner, &proc, dir.path(), outbox.path(), &ptt)
        .start()
        .expect("start works");
    let outcome = recorder(&spawner, &proc, dir.path(), outbox.path(), &ptt)
        .stop_recording()
        .await
        .expect("stop works");
    let StopOutcome::Ready { path, .. } = outcome else {
        panic!("the recording is ready");
    };
    let kept = std::fs::read(&path).expect("read the kept recording");
    // A later start finds no leftover in the runtime dir: the outbox is untouched.
    recorder(&spawner, &proc, dir.path(), outbox.path(), &ptt)
        .start()
        .expect("start works again");
    assert_eq!(std::fs::read(&path).expect("read the kept recording"), kept);
    assert_eq!(mode_bits(&path), 0o600);
}

#[tokio::test]
async fn two_recordings_get_two_files() {
    let dir = tempfile::tempdir().expect("tempdir");
    let outbox = tempfile::tempdir().expect("tempdir");
    let spawner = FakeSpawner::with_audio(&[100, 200]);
    let proc = FakeProcfs::new(&[]);
    let ptt = PttConfig::default();
    recorder(&spawner, &proc, dir.path(), outbox.path(), &ptt)
        .start()
        .expect("first start");
    let first = wav_name_in(dir.path());
    let outcome = recorder(&spawner, &proc, dir.path(), outbox.path(), &ptt)
        .stop_recording()
        .await
        .expect("stop works");
    let StopOutcome::Ready { path, .. } = outcome else {
        panic!("the first recording is ready");
    };
    assert_eq!(
        path.file_name().and_then(|name| name.to_str()),
        Some(first.as_str()),
        "the first recording waits under its own name"
    );
    // A second press a little later: its own file, under a different name.
    tokio::time::sleep(Duration::from_millis(2)).await;
    recorder(&spawner, &proc, dir.path(), outbox.path(), &ptt)
        .start()
        .expect("second start");
    let second = wav_name_in(dir.path());
    assert_ne!(first, second, "two recordings get two files");
    assert!(
        outbox.path().join(&first).exists(),
        "the first is in the outbox"
    );
    assert!(dir.path().join(&second).exists(), "the second is recording");
}

#[test]
fn the_wav_is_private_at_spawn_time() {
    let dir = tempfile::tempdir().expect("tempdir");
    let outbox = tempfile::tempdir().expect("tempdir");
    // The fake sees the wav the moment pw-record would: created, empty, 0600.
    let seen = Arc::new(Mutex::new(None));
    let recorder_seen = Arc::clone(&seen);
    let spawner = FakeSpawner::with_hook(&[100], move |args: &[String]| {
        let wav = Path::new(args.last().expect("the wav path is last"));
        let len = std::fs::metadata(wav).expect("stat the wav").len();
        *recorder_seen.lock().expect("the seen mutex") = Some((mode_bits(wav), len));
    });
    let proc = FakeProcfs::new(&[]);
    recorder(
        &spawner,
        &proc,
        dir.path(),
        outbox.path(),
        &PttConfig::default(),
    )
    .start()
    .expect("start works");
    let (mode, len) = seen
        .lock()
        .expect("the seen mutex")
        .expect("the hook saw the wav");
    assert_eq!(mode, 0o600, "the wav is private at spawn time");
    assert_eq!(len, 0, "the wav is empty at spawn time");
}

#[test]
fn the_outbox_is_private() {
    let dir = tempfile::tempdir().expect("tempdir");
    let base = tempfile::tempdir().expect("tempdir");
    // The outbox does not exist yet: the move that keeps the leftover makes it.
    let outbox = base.path().join("unsent");
    let leftover = dir.path().join("rec-1.wav");
    write_wav(&leftover, 44 + 32_000);
    let spawner = FakeSpawner::new(&[200]);
    let proc = FakeProcfs::new(&[]);
    recorder(&spawner, &proc, dir.path(), &outbox, &PttConfig::default())
        .start()
        .expect("start works");
    assert!(outbox.exists());
    assert_eq!(mode_bits(&outbox), 0o700, "the outbox is private");
}

#[test]
fn a_stale_part_file_is_removed_at_the_next_move() {
    let dir = tempfile::tempdir().expect("tempdir");
    let outbox = tempfile::tempdir().expect("tempdir");
    // A crash mid-copy left half-written scratch behind.
    std::fs::write(outbox.path().join("rec-1.wav.part"), b"half").expect("write the scratch");
    let spawner = FakeSpawner::new(&[200]);
    let proc = FakeProcfs::new(&[]);
    recorder(
        &spawner,
        &proc,
        dir.path(),
        outbox.path(),
        &PttConfig::default(),
    )
    .start()
    .expect("start works");
    assert!(
        !outbox.path().join("rec-1.wav.part").exists(),
        "the scratch is gone"
    );
}
