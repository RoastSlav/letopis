//! The recorder's tests: fakes for every seam, so no test starts `pw-record`, `kill`
//! or `notify-send` for real.

use std::collections::{HashMap, VecDeque};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::process::ExitStatusExt;
use std::process::ExitStatus;
use std::sync::{Arc, Mutex};

use super::files::acquire_lock;
use super::*;
use crate::proc::Procfs;
use crate::spawn::Spawner;

/// One recorded spawn or run call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Call {
    Spawn(String, Vec<String>),
    Run(String, Vec<String>),
}

/// The hook a fake runs with the argv before each spawn.
type SpawnHook = Box<dyn Fn(&[String]) + Send + Sync>;

/// One fake procfs verdict queue, keyed by pid and optional wav name.
type Verdicts = HashMap<(u32, Option<String>), VecDeque<bool>>;

/// The spawner fake: records every call, hands out pids from a queue; the optional
/// hook runs with the argv before each spawn, and spawn/run can fail with a canned error.
pub(crate) struct FakeSpawner {
    calls: Mutex<Vec<Call>>,
    pids: Mutex<VecDeque<u32>>,
    on_spawn: Option<SpawnHook>,
    spawn_error: Option<(io::ErrorKind, String)>,
    run_error: Option<(io::ErrorKind, String)>,
}

impl FakeSpawner {
    /// A fake with the given pids to hand out, in order.
    pub(crate) fn new(pids: &[u32]) -> Self {
        Self {
            calls: Mutex::new(Vec::new()),
            pids: Mutex::new(VecDeque::from(pids.to_vec())),
            on_spawn: None,
            spawn_error: None,
            run_error: None,
        }
    }

    /// A fake that writes 1.0 s of audio into the wav it spawns for, at spawn time.
    pub(crate) fn with_audio(pids: &[u32]) -> Self {
        Self {
            calls: Mutex::new(Vec::new()),
            pids: Mutex::new(VecDeque::from(pids.to_vec())),
            on_spawn: Some(Box::new(|args: &[String]| {
                let wav = Path::new(args.last().expect("the wav path is last"));
                write_wav(wav, 44 + 32_000);
            })),
            spawn_error: None,
            run_error: None,
        }
    }

    /// A fake with the given pids and a hook run before each spawn with the argv.
    pub(crate) fn with_hook(
        pids: &[u32],
        hook: impl Fn(&[String]) + Send + Sync + 'static,
    ) -> Self {
        Self {
            calls: Mutex::new(Vec::new()),
            pids: Mutex::new(VecDeque::from(pids.to_vec())),
            on_spawn: Some(Box::new(hook)),
            spawn_error: None,
            run_error: None,
        }
    }

    /// A fake whose spawn and/or run fails with the given canned error.
    pub(crate) fn with_errors(
        spawn_error: Option<(io::ErrorKind, String)>,
        run_error: Option<(io::ErrorKind, String)>,
    ) -> Self {
        Self {
            calls: Mutex::new(Vec::new()),
            pids: Mutex::new(VecDeque::new()),
            on_spawn: None,
            spawn_error,
            run_error,
        }
    }

    /// The calls recorded so far, in order.
    pub(crate) fn calls(&self) -> Vec<Call> {
        self.calls
            .lock()
            .expect("the fake's mutex is not poisoned")
            .clone()
    }
}

impl Spawner for FakeSpawner {
    fn spawn_detached(&self, program: &str, args: &[String]) -> io::Result<u32> {
        self.calls
            .lock()
            .expect("the fake's mutex is not poisoned")
            .push(Call::Spawn(program.to_string(), args.to_vec()));
        if let Some((kind, message)) = &self.spawn_error {
            return Err(io::Error::new(*kind, message.clone()));
        }
        if let Some(hook) = &self.on_spawn {
            hook(args);
        }
        self.pids
            .lock()
            .expect("the fake's mutex is not poisoned")
            .pop_front()
            .ok_or_else(|| io::Error::other("the fake has no pid left"))
    }

    fn run(&self, program: &str, args: &[String]) -> io::Result<ExitStatus> {
        self.calls
            .lock()
            .expect("the fake's mutex is not poisoned")
            .push(Call::Run(program.to_string(), args.to_vec()));
        if let Some((kind, message)) = &self.run_error {
            return Err(io::Error::new(*kind, message.clone()));
        }
        Ok(ExitStatus::from_raw(0))
    }
}

/// The procfs fake: per-(pid, wav) verdict queues; the last verdict repeats, so
/// `[true, false]` means "alive once, then stopped"; a `None` wav answers for any.
pub(crate) struct FakeProcfs {
    verdicts: Mutex<Verdicts>,
}

impl FakeProcfs {
    /// A fake with the given verdict queues, keyed by pid and wav path.
    pub(crate) fn new(verdicts: &[(u32, &Path, Vec<bool>)]) -> Self {
        Self {
            verdicts: Mutex::new(
                verdicts
                    .iter()
                    .map(|(pid, wav, verdicts)| {
                        (
                            (*pid, Some(wav.to_string_lossy().into_owned())),
                            VecDeque::from(verdicts.clone()),
                        )
                    })
                    .collect(),
            ),
        }
    }

    /// A fake whose verdicts answer for **any** wav of the pid: for the wav a real
    /// `start` names, which the test cannot know in advance.
    pub(crate) fn new_any(verdicts: &[(u32, Vec<bool>)]) -> Self {
        Self {
            verdicts: Mutex::new(
                verdicts
                    .iter()
                    .map(|(pid, verdicts)| ((*pid, None), VecDeque::from(verdicts.clone())))
                    .collect(),
            ),
        }
    }
}

impl Procfs for FakeProcfs {
    fn is_recorder(&self, pid: u32, wav: &Path) -> bool {
        let mut verdicts = self
            .verdicts
            .lock()
            .expect("the fake's mutex is not poisoned");
        let exact = verdicts.get_mut(&(pid, Some(wav.to_string_lossy().into_owned())));
        let queue = match exact {
            Some(queue) => Some(queue),
            None => verdicts.get_mut(&(pid, None)),
        };
        match queue {
            Some(queue) if queue.len() > 1 => queue.pop_front().expect("the queue is not empty"),
            Some(queue) => *queue.front().expect("the queue is not empty"),
            // No verdict at all: not a recorder.
            None => false,
        }
    }
}

/// A recorder over `dir` and `outbox` with the test waits: 1 ms polls, 5 ms graces.
pub(crate) fn recorder<'a>(
    spawner: &'a dyn Spawner,
    proc: &'a dyn Procfs,
    dir: &'a Path,
    outbox: &'a Path,
    ptt: &'a PttConfig,
) -> Recorder<'a> {
    Recorder::new(spawner, proc, dir, outbox, ptt).with_waits(Waits {
        poll: Duration::from_millis(1),
        graceful: Duration::from_millis(5),
        forceful: Duration::from_millis(5),
        repeat: Duration::from_millis(5),
        start_wait: Duration::from_millis(5),
    })
}

/// The bytes of a wav of `bytes` bytes: a correct 44-byte header and silence.
pub(crate) fn wav_bytes(bytes: u64) -> Vec<u8> {
    let riff = u32::try_from(bytes - 8).expect("the size fits u32");
    let chunk = u32::try_from(bytes - 44).expect("the size fits u32");
    let mut data = vec![0u8; usize::try_from(bytes).expect("the sizes fit usize")];
    data[0..4].copy_from_slice(b"RIFF");
    data[4..8].copy_from_slice(&riff.to_le_bytes());
    data[8..12].copy_from_slice(b"WAVE");
    data[36..40].copy_from_slice(b"data");
    data[40..44].copy_from_slice(&chunk.to_le_bytes());
    data
}

/// Writes a wav of `bytes` bytes at `path`.
pub(crate) fn write_wav(path: &Path, bytes: u64) {
    std::fs::write(path, wav_bytes(bytes)).expect("write the wav");
}

/// The permission bits of `path`.
pub(crate) fn mode_bits(path: &Path) -> u32 {
    std::fs::metadata(path)
        .expect("stat the file")
        .permissions()
        .mode()
        & 0o777
}

/// The recording's file name: `rec-<milliseconds>.wav` inside `dir`, returned as a
/// `String`.
pub(crate) fn assert_rec_name(path: &str, dir: &Path) -> String {
    let path = Path::new(path);
    assert_eq!(path.parent(), Some(dir));
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .expect("a file name");
    assert!(name.starts_with("rec-") && name.ends_with(".wav"), "{name}");
    name.to_string()
}

#[test]
fn start_spawns_pw_record_with_the_fixed_argv() {
    let dir = tempfile::tempdir().expect("tempdir");
    let outbox = tempfile::tempdir().expect("tempdir");
    let spawner = FakeSpawner::new(&[100]);
    let proc = FakeProcfs::new(&[]);
    let ptt = PttConfig::default(); // max 300 s
    let outcome = recorder(&spawner, &proc, dir.path(), outbox.path(), &ptt)
        .start()
        .expect("start works");
    assert_eq!(
        outcome,
        StartOutcome::Started {
            notice: "Recording…".to_string(),
            kept_earlier: false,
            problem: None,
        }
    );
    let Call::Spawn(program, args) = &spawner.calls()[0] else {
        panic!("one spawn, no run");
    };
    assert_eq!(program, "pw-record");
    assert_eq!(
        &args[..6],
        ["--rate", "16000", "--channels", "1", "--format", "s16"]
    );
    assert_eq!(args[6], "--sample-count");
    assert_eq!(args[7], "4800000");
    assert_rec_name(&args[8], dir.path());
}

#[test]
fn the_recorder_limits_itself() {
    let dir = tempfile::tempdir().expect("tempdir");
    let outbox = tempfile::tempdir().expect("tempdir");
    let spawner = FakeSpawner::new(&[100]);
    let proc = FakeProcfs::new(&[]);
    let ptt = PttConfig {
        min_seconds: 0.5,
        max_seconds: 7.0,
        notify: true,
    };
    recorder(&spawner, &proc, dir.path(), outbox.path(), &ptt)
        .start()
        .expect("start works");
    let Call::Spawn(program, args) = &spawner.calls()[0] else {
        panic!("one spawn, no run");
    };
    assert_eq!(program, "pw-record");
    // The cap is max_seconds × 16000, right before the wav path.
    assert_eq!(args[6], "--sample-count");
    assert_eq!(args[7], "112000");
    assert_rec_name(&args[8], dir.path());
}

#[test]
fn start_writes_the_pid_file() {
    let dir = tempfile::tempdir().expect("tempdir");
    let outbox = tempfile::tempdir().expect("tempdir");
    let spawner = FakeSpawner::new(&[100]);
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
    let Call::Spawn(_, args) = &spawner.calls()[0] else {
        panic!("one spawn, no run");
    };
    let name = assert_rec_name(args.last().expect("the wav path is last"), dir.path());
    let pid_path = dir.path().join("ptt.pid");
    let text = std::fs::read_to_string(&pid_path).expect("read the pid file");
    let mut lines = text.lines();
    assert_eq!(lines.next(), Some("100"));
    assert_eq!(lines.next(), Some(name.as_str()));
    assert_eq!(lines.next(), None);
}

#[test]
fn start_while_recording_does_nothing() {
    let dir = tempfile::tempdir().expect("tempdir");
    let outbox = tempfile::tempdir().expect("tempdir");
    let pid_path = dir.path().join("ptt.pid");
    std::fs::write(&pid_path, "100\nrec-1.wav\n").expect("write the pid file");
    let spawner = FakeSpawner::new(&[200]);
    let proc = FakeProcfs::new(&[(100, &dir.path().join("rec-1.wav"), vec![true])]);
    let outcome = recorder(
        &spawner,
        &proc,
        dir.path(),
        outbox.path(),
        &PttConfig::default(),
    )
    .start()
    .expect("start works");
    assert_eq!(outcome, StartOutcome::AlreadyRecording);
    assert!(spawner.calls().is_empty(), "no second process");
    assert_eq!(
        std::fs::read_to_string(&pid_path).expect("read the pid file"),
        "100\nrec-1.wav\n"
    );
}

#[test]
fn a_racing_second_start_stops_its_own_recorder() {
    let dir = tempfile::tempdir().expect("tempdir");
    let outbox = tempfile::tempdir().expect("tempdir");
    let pid_path = dir.path().join("ptt.pid");
    // The rival start writes its pid file (100, live on rec-1.wav) while ours spawns
    // (pid 200).
    let spawner = FakeSpawner {
        calls: Mutex::new(Vec::new()),
        pids: Mutex::new(VecDeque::from([200u32])),
        on_spawn: Some(Box::new({
            let pid_path = pid_path.clone();
            move |_| {
                std::fs::write(&pid_path, "100\nrec-1.wav\n").expect("plant the rival's pid file");
            }
        })),
        spawn_error: None,
        run_error: None,
    };
    let proc = FakeProcfs::new(&[(100, &dir.path().join("rec-1.wav"), vec![true])]);
    let outcome = recorder(
        &spawner,
        &proc,
        dir.path(),
        outbox.path(),
        &PttConfig::default(),
    )
    .start()
    .expect("start works");
    assert_eq!(outcome, StartOutcome::AlreadyRecording);
    // Ours (200) was spawned, then got the TERM; the rival's pid file stands.
    let calls = spawner.calls();
    assert_eq!(calls.len(), 2);
    assert!(matches!(&calls[0], Call::Spawn(program, _) if program == "pw-record"));
    assert_eq!(
        calls[1],
        Call::Run(
            "kill".to_string(),
            vec!["-TERM".to_string(), "200".to_string()],
        )
    );
    assert_eq!(
        std::fs::read_to_string(&pid_path).expect("read the pid file"),
        "100\nrec-1.wav\n"
    );
}

#[test]
fn the_runtime_dir_and_files_are_private() {
    let dir = tempfile::tempdir().expect("tempdir");
    let outbox = tempfile::tempdir().expect("tempdir");
    let runtime = dir.path().join("runtime");
    let spawner = FakeSpawner::new(&[100, 200]);
    let proc = FakeProcfs::new(&[]);
    recorder(
        &spawner,
        &proc,
        &runtime,
        outbox.path(),
        &PttConfig::default(),
    )
    .start()
    .expect("start works");
    assert_eq!(mode_bits(&runtime), 0o700);
    assert_eq!(mode_bits(&runtime.join("ptt.pid")), 0o600);
    // A directory that already exists is made private too.
    std::fs::set_permissions(&runtime, std::fs::Permissions::from_mode(0o755))
        .expect("loosen the mode");
    recorder(
        &spawner,
        &proc,
        &runtime,
        outbox.path(),
        &PttConfig::default(),
    )
    .start()
    .expect("start works again");
    assert_eq!(mode_bits(&runtime), 0o700);
}

#[test]
fn a_stale_pid_file_is_replaced() {
    let dir = tempfile::tempdir().expect("tempdir");
    let outbox = tempfile::tempdir().expect("tempdir");
    let pid_path = dir.path().join("ptt.pid");
    std::fs::write(&pid_path, "100\nrec-1.wav\n").expect("write the pid file");
    // The fake says nothing about 100: not a recorder. A pid alive but not pw-record
    // gets the same answer — proc.rs decides the name, the fake decides liveness.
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
    let text = std::fs::read_to_string(&pid_path).expect("read the pid file");
    let mut lines = text.lines();
    assert_eq!(lines.next(), Some("200"));
    let name = lines.next().expect("the wav name");
    assert!(name.starts_with("rec-") && name.ends_with(".wav"), "{name}");
    assert_eq!(lines.next(), None);
    assert_eq!(spawner.calls().len(), 1);
}

#[tokio::test]
async fn a_start_cannot_pass_while_a_stop_holds_the_lock() {
    let dir = tempfile::tempdir().expect("tempdir");
    let outbox = tempfile::tempdir().expect("tempdir");
    let spawner = Arc::new(FakeSpawner::with_audio(&[100]));
    let proc = Arc::new(FakeProcfs::new(&[]));
    let ptt = Arc::new(PttConfig::default());
    // Hold the lock, as a stop does while it works on the recording.
    let lock = acquire_lock(dir.path()).expect("take the lock");
    let (dir_c, outbox_c) = (dir.path().to_path_buf(), outbox.path().to_path_buf());
    let (spawner_c, proc_c, ptt_c) = (Arc::clone(&spawner), Arc::clone(&proc), Arc::clone(&ptt));
    let handle = std::thread::spawn(move || {
        Recorder::new(&*spawner_c, &*proc_c, &dir_c, &outbox_c, &ptt_c)
            .start()
            .expect("start works")
    });
    // The start cannot pass while the lock is held: give it a chance, nothing.
    for _ in 0..10 {
        tokio::time::sleep(Duration::from_millis(5)).await;
        assert!(
            spawner.calls().is_empty(),
            "start passed under the held lock"
        );
    }
    drop(lock);
    handle.join().expect("the start ran");
    assert_eq!(
        spawner.calls().len(),
        1,
        "the start ran once the lock was free"
    );
}
