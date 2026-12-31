//! The lock-blocked wait tests: time a `stop` spends behind another process's lock
//! must not eat its wait for the pid file.

use std::sync::Arc;

use super::files::acquire_lock;
use super::tests::{FakeProcfs, FakeSpawner, recorder};
use super::*;

#[tokio::test]
async fn time_blocked_behind_another_lock_does_not_count_against_start_wait() {
    let dir = tempfile::tempdir().expect("tempdir");
    let outbox = tempfile::tempdir().expect("tempdir");
    let spawner = Arc::new(FakeSpawner::with_audio(&[100]));
    let proc = Arc::new(FakeProcfs::new_any(&[(100, vec![true, false])]));
    let ptt = Arc::new(PttConfig::default());
    // Another process holds the lock longer than start_wait.
    let (tx, rx) = std::sync::mpsc::channel();
    let dir_c = dir.path().to_path_buf();
    let holder = std::thread::spawn(move || {
        let lock = acquire_lock(&dir_c).expect("take the lock");
        tx.send(()).expect("the holder signals");
        // Plain-thread staging of the race; tokio::time cannot sleep a thread
        // outside a runtime.
        #[allow(
            clippy::disallowed_methods,
            reason = "test stages the race on a plain thread"
        )]
        std::thread::sleep(Duration::from_millis(300));
        drop(lock);
    });
    rx.recv().expect("the holder holds the lock");
    // start runs a little later, once the lock is free.
    let (dir_c, outbox_c) = (dir.path().to_path_buf(), outbox.path().to_path_buf());
    let (spawner_c, proc_c, ptt_c) = (Arc::clone(&spawner), Arc::clone(&proc), Arc::clone(&ptt));
    let starter = std::thread::spawn(move || {
        #[allow(
            clippy::disallowed_methods,
            reason = "test stages the race on a plain thread"
        )]
        std::thread::sleep(Duration::from_millis(330));
        Recorder::new(&*spawner_c, &*proc_c, &dir_c, &outbox_c, &ptt_c)
            .start()
            .expect("start works")
    });
    let recorder = recorder(&*spawner, &*proc, dir.path(), outbox.path(), &ptt).with_waits(Waits {
        poll: Duration::from_millis(1),
        graceful: Duration::from_millis(5),
        forceful: Duration::from_millis(5),
        repeat: Duration::from_millis(5),
        start_wait: Duration::from_millis(200),
    });
    let outcome = recorder.stop_recording().await.expect("stop works");
    holder.join().expect("the holder ran");
    starter.join().expect("start ran");
    let StopOutcome::Ready { path, .. } = outcome else {
        panic!("the queued start's recording is ended");
    };
    assert!(path.exists());
    assert!(!dir.path().join("ptt.pid").exists());
}
