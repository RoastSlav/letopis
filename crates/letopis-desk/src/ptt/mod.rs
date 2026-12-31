//! The push-to-talk recorder: `pw-record` while a key is held, stopped and measured at
//! release. Every recording has its own file, `rec-<unix milliseconds>.wav`, created
//! empty and private (0600) in the 0700 runtime directory; `pw-record` keeps the mode
//! it finds. A finished recording goes to the **outbox** (`$XDG_STATE_HOME/…/unsent`,
//! 0700, survives a reboot) under the same name — deletes one only after the
//! hub took it. `pw-record` caps itself with `--sample-count` (a stuck key cannot fill
//! the runtime directory); [`Recorder::stop_recording`] ends it and measures the wav.

use std::io;
use std::path::{Path, PathBuf};
use std::time::Duration;

use thiserror::Error;

use crate::config::PttConfig;
use crate::proc::Procfs;
use crate::spawn::{KILL, PW_RECORD, Spawner};

mod files;

use files::{
    acquire_lock, create_recording, ensure_dir, fix_header, move_leftovers, move_to_outbox, now_ms,
    read_pid, record_args, remove_file, wav_len, write_pid,
};

/// The WAV header of `pw-record`'s output: 16 kHz, mono, 16-bit PCM.
pub const WAV_HEADER_BYTES: u64 = 44;
/// Bytes per second of 16 kHz mono s16 audio.
pub const BYTES_PER_SECOND: u64 = 32_000;

/// What [`Recorder::start`] ended with.
#[derive(Debug, PartialEq)]
pub enum StartOutcome {
    /// A recorder is running. `notice` is the text the helper owes ("Recording…");
    /// `kept_earlier` is true when unsent earlier recordings were moved to the
    /// outbox first (stops that never came); `problem` names why a leftover could
    /// not be kept — the recording started anyway, and the next start tries again.
    Started {
        /// The notice text the helper owes for a started recording.
        notice: String,
        /// Whether an unsent earlier recording was kept in the outbox.
        kept_earlier: bool,
        /// Why a leftover could not be kept, when one could not.
        problem: Option<String>,
    },
    /// A live recorder is already running; nothing was started.
    AlreadyRecording,
}

/// What [`Recorder::stop_recording`] ended with.
#[derive(Debug, PartialEq)]
pub enum StopOutcome {
    /// No pid file (and none appeared while it waited): nothing to stop, nothing to
    /// send.
    NotRecording,
    /// The recording was shorter than `min_seconds` or has no audio: dropped.
    TooShort {
        /// The notice text the helper owes for a dropped recording.
        notice: String,
    },
    /// The recording is in the outbox, ready for the upload. `limited` is
    /// true when it reached `pw-record`'s sample cap (seconds ≥ max_seconds − 0.1).
    Ready {
        /// The wav in the outbox.
        path: PathBuf,
        /// The recording's length in seconds.
        seconds: f64,
        /// Whether the recording reached the sample cap.
        limited: bool,
    },
}

/// Why a start or stop failed. Every text is safe to show in a notification.
#[derive(Debug, Error)]
pub enum PttError {
    /// The runtime directory or a file in it could not be used.
    #[error("cannot use the runtime directory: {source}")]
    Io {
        /// The underlying I/O error.
        #[from]
        source: io::Error,
    },
    /// `pw-record` could not be started: its own text, for the user.
    #[error("cannot start pw-record: {source} (is PipeWire installed?)")]
    SpawnPwRecord {
        /// The underlying spawn error.
        #[source]
        source: io::Error,
    },
    /// `kill` could not run: its own text, not the runtime directory's.
    #[error("cannot signal the recorder: {source}")]
    SignalKill {
        /// The underlying run error.
        #[source]
        source: io::Error,
    },
    /// A recording could not be kept in the outbox; it stays where the text says.
    #[error("cannot keep the recording {}: {source}", path.display())]
    MoveFailed {
        /// The recording that stays where it is.
        path: PathBuf,
        /// What went wrong.
        #[source]
        source: io::Error,
    },
    /// The recorder was signalled twice but did not stop.
    #[error("the recorder did not stop")]
    DidNotStop,
    /// A pid file was there, but the wav is missing or empty: the file is made
    /// before the spawn, and a recorder that cannot open the microphone leaves it
    /// empty.
    #[error("Nothing was recorded")]
    NothingRecorded,
}

/// How long the stop waits: the poll interval, the `kill -INT` grace, the `kill -TERM`
/// grace, how often the `kill -INT` is sent again, and the wait for a pid file that
/// has not appeared yet. Tests shorten the defaults through
/// [`Recorder::with_waits`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Waits {
    /// Time between two `is_recorder` polls.
    pub poll: Duration,
    /// How long after `kill -INT` before `kill -TERM`.
    pub graceful: Duration,
    /// How long after `kill -TERM` before giving up.
    pub forceful: Duration,
    /// How often `kill -INT` is sent again while the recorder lives: pw-record's
    /// main loop may not have run yet when the first arrives (a quick tap loses
    /// it), and a second INT does no harm.
    pub repeat: Duration,
    /// How long a `stop` with no pid file waits for one to appear before answering
    /// `NotRecording`: on a very quick press it can run before `start` has the lock.
    pub start_wait: Duration,
}

impl Default for Waits {
    /// The default waits: 50 ms polls, 3 s graceful, 1 s forceful, an INT every
    /// 200 ms, 500 ms for the pid file.
    fn default() -> Self {
        Self {
            poll: Duration::from_millis(50),
            graceful: Duration::from_secs(3),
            forceful: Duration::from_secs(1),
            repeat: Duration::from_millis(200),
            start_wait: Duration::from_millis(500),
        }
    }
}

/// The recorder for one runtime directory, one outbox and one `[ptt]` config.
pub struct Recorder<'a> {
    spawner: &'a dyn Spawner,
    proc: &'a dyn Procfs,
    dir: &'a Path,
    outbox: &'a Path,
    ptt: &'a PttConfig,
    waits: Waits,
}

impl<'a> Recorder<'a> {
    /// A recorder over the runtime `dir` and the `outbox`, recording per `ptt`, with
    /// the default waits.
    pub fn new(
        spawner: &'a dyn Spawner,
        proc: &'a dyn Procfs,
        dir: &'a Path,
        outbox: &'a Path,
        ptt: &'a PttConfig,
    ) -> Self {
        Self {
            spawner,
            proc,
            dir,
            outbox,
            ptt,
            waits: Waits::default(),
        }
    }

    /// Sets the stop waits (tests); the production path keeps [`Waits::default`].
    pub fn with_waits(mut self, waits: Waits) -> Self {
        self.waits = waits;
        self
    }

    /// `ptt start`: makes the runtime directory, removes a stale pid file, moves every
    /// leftover `rec-*.wav` to the outbox (dropping the header-only and the too
    /// short; one that cannot be moved stays and is named in `problem`), then creates
    /// this recording's own file empty and private (0600), spawns `pw-record` with the
    /// sample cap and puts the pid file — the pid and the wav's file name — in place
    /// atomically. No recorder without a pid file: every error after the spawn sends
    /// ours a `kill -TERM` before it returns. A racing start that beat us to the pid
    /// file keeps its recorder; ours is stopped and the answer is `AlreadyRecording`.
    ///
    /// # Errors
    ///
    /// [`PttError::Io`] when the directory or a file could not be used,
    /// [`PttError::SpawnPwRecord`] when `pw-record` could not be started and
    /// [`PttError::SignalKill`] when `kill` could not run.
    pub fn start(&self) -> Result<StartOutcome, PttError> {
        ensure_dir(self.dir)?;
        // Start holds the lock until the pid file stands: stop and start run one
        // after the other, never at the same time.
        let _lock = acquire_lock(self.dir)?;
        let pid_path = self.dir.join("ptt.pid");
        // A live recorder writing its wav: nothing to do, and no second process.
        if let Some((pid, named)) = read_pid(&pid_path)? {
            if self.proc.is_recorder(pid, &self.dir.join(&named)) {
                return Ok(StartOutcome::AlreadyRecording);
            }
            // Stale: the process is gone or is not pw-record on its wav.
            remove_file(&pid_path)?;
        }
        // Unsent recordings from stops that never came: no live recorder writes them
        // (the check above says so) — keep or drop each. A leftover that cannot be
        // moved never prevents the recording: it stays, and `problem` says so.
        let (kept_earlier, problem) = move_leftovers(self.dir, self.outbox, self.ptt.min_seconds)?;
        // Every recording has its own file, created empty and private before the
        // spawn: pw-record keeps the mode it finds (0600).
        let wav_name = format!("rec-{}.wav", now_ms());
        let wav_path = self.dir.join(&wav_name);
        create_recording(&wav_path)?;
        // The recorder caps itself: max_seconds × RATE samples, so a stuck key
        // cannot fill the runtime directory.
        let pid = self
            .spawner
            .spawn_detached(PW_RECORD, &record_args(self.ptt.max_seconds, &wav_path))
            .map_err(|source| PttError::SpawnPwRecord { source })?;
        // The pid file names its recording and is put in place atomically. No
        // recorder without a pid file: every error after the spawn — a full runtime
        // dir, a failing link — sends ours a kill -TERM before it returns, so the
        // microphone never stays open for a failed start. A rival that beat us here
        // keeps its recorder; ours is stopped and the answer is AlreadyRecording.
        match write_pid(&pid_path, pid, &wav_name) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                let rival = read_pid(&pid_path)?;
                if rival.is_some_and(|(rival_pid, named)| {
                    self.proc.is_recorder(rival_pid, &self.dir.join(&named))
                }) {
                    self.signal(pid, "-TERM")?;
                    return Ok(StartOutcome::AlreadyRecording);
                }
                // Garbage a rival left: drop it and write once more; a failure
                // here stops ours too.
                let retry = remove_file(&pid_path)
                    .and_then(|()| write_pid(&pid_path, pid, &wav_name).map_err(Into::into));
                if let Err(error) = retry {
                    self.signal(pid, "-TERM")?;
                    return Err(error);
                }
            }
            Err(error) => {
                self.signal(pid, "-TERM")?;
                return Err(error.into());
            }
        }
        Ok(StartOutcome::Started {
            notice: "Recording…".to_string(),
            kept_earlier,
            problem,
        })
    }

    /// `ptt stop` up to the outbox: works on the wav the pid file names. A very
    /// quick press can reach it before `start` wrote the pid file: it waits up to
    /// [`Waits::start_wait`] for one — **without** holding the runtime lock, so a
    /// `start` waiting for the lock can pass and write it — checking in a loop: take
    /// the lock and read the pid file; there, go on while holding it until the wav is
    /// in the outbox and the pid file is gone; not there, drop the lock, sleep
    /// [`Waits::poll`], and look again until `start_wait` has passed. A live recorder
    /// gets `kill -INT` — sent again every [`Waits::repeat`] while it lives, since
    /// pw-record's main loop may not have run yet when the first arrives — polled by
    /// [`Procfs::is_recorder`] for [`Waits::graceful`], then `kill -TERM` for
    /// [`Waits::forceful`]; a recorder that ended by itself is not signalled. The pid
    /// file goes, then the wav is measured: missing or empty → [`PttError::NothingRecorded`], too short →
    /// [`StopOutcome::TooShort`] (dropped), else its header sizes are fixed from the
    /// file's length (a hard kill can leave them stale) and the wav moves to the
    /// outbox, where [`StopOutcome::Ready`] holds its path, its seconds and whether
    /// the sample cap was reached.
    ///
    /// # Errors
    ///
    /// [`PttError::DidNotStop`] when the recorder survives both signals,
    /// [`PttError::NothingRecorded`] when a pid file was there but no wav came of it,
    /// [`PttError::SignalKill`] when `kill` could not run, [`PttError::MoveFailed`]
    /// when the recording could not reach the outbox (it stays where the text says)
    /// and [`PttError::Io`] when a file could not be used.
    pub async fn stop_recording(&self) -> Result<StopOutcome, PttError> {
        ensure_dir(self.dir)?;
        let pid_path = self.dir.join("ptt.pid");
        // A quick press: stop can run before start has the lock. Wait WITHOUT
        // holding it, so the waiting start can pass: in the loop, take the lock and
        // read the pid file; there, go on while holding it; not there, drop the
        // lock, sleep, and look again. The wait starts when the lock was held and
        // the pid file was missing for the first time — time spent blocked behind
        // another process's lock does not count against start_wait.
        let mut deadline: Option<tokio::time::Instant> = None;
        loop {
            let lock = acquire_lock(self.dir)?;
            if let Some((pid, wav_name)) = read_pid(&pid_path)? {
                // There: go on while holding the lock until the wav is in the
                // outbox and the pid file is gone.
                let outcome = self.stop_recording_inner(pid, &wav_name).await;
                drop(lock);
                return outcome;
            }
            // Not there: drop the lock so a waiting start can pass, then wait.
            drop(lock);
            let deadline =
                deadline.get_or_insert_with(|| tokio::time::Instant::now() + self.waits.start_wait);
            if tokio::time::Instant::now() >= *deadline {
                return Ok(StopOutcome::NotRecording);
            }
            tokio::time::sleep(self.waits.poll).await;
        }
    }

    /// The stop itself, under the lock with the pid file's entry in hand: INT repeated
    /// every [`Waits::repeat`] while the recorder lives, then TERM, then the wav
    /// measured, header fixed and moved to the outbox.
    async fn stop_recording_inner(
        &self,
        pid: u32,
        wav_name: &str,
    ) -> Result<StopOutcome, PttError> {
        let pid_path = self.dir.join("ptt.pid");
        // Stop works on the wav the pid file names, never on another one.
        let wav_path = self.dir.join(wav_name);
        if self.proc.is_recorder(pid, &wav_path) {
            self.signal(pid, "-INT")?;
            // A quick tap can lose the first INT: pw-record's main loop may not
            // have run yet. Send it again every `Waits::repeat` while the recorder
            // lives, up to `Waits::graceful`; then TERM as now. A second INT does
            // no harm.
            let mut waited = Duration::ZERO;
            while !self.await_exit(pid, &wav_path, self.waits.repeat).await? {
                waited += self.waits.repeat;
                if waited >= self.waits.graceful {
                    break;
                }
                self.signal(pid, "-INT")?;
            }
            if self.proc.is_recorder(pid, &wav_path) {
                self.signal(pid, "-TERM")?;
                if !self.await_exit(pid, &wav_path, self.waits.forceful).await? {
                    return Err(PttError::DidNotStop);
                }
            }
        }
        // Live or ended by itself: the pid file is done with.
        remove_file(&pid_path)?;
        let Some(bytes) = wav_len(&wav_path)? else {
            // No wav: with a pid file there, something should have been recorded.
            return Err(PttError::NothingRecorded);
        };
        if bytes == 0 {
            // The file is made before the spawn: a recorder that cannot open the
            // microphone leaves it empty — nothing was recorded, not "too short".
            return Err(PttError::NothingRecorded);
        }
        let seconds = wav_seconds(bytes);
        if bytes <= WAV_HEADER_BYTES || seconds < self.ptt.min_seconds {
            remove_file(&wav_path)?;
            return Ok(StopOutcome::TooShort {
                notice: "Too short, dropped".to_string(),
            });
        }
        let limited = seconds >= self.ptt.max_seconds - 0.1;
        // A hard kill can leave the header's sizes stale although the data is
        // there: fix them from the file's length before the recording is kept.
        fix_header(&wav_path, bytes)?;
        // A finished recording goes to the outbox under the same name.
        let path = move_to_outbox(&wav_path, self.outbox)?;
        Ok(StopOutcome::Ready {
            path,
            seconds,
            limited,
        })
    }

    /// `kill <signal> <pid>`, argv only.
    fn signal(&self, pid: u32, signal: &str) -> Result<(), PttError> {
        self.spawner
            .run(KILL, &[signal.to_string(), pid.to_string()])
            .map_err(|source| PttError::SignalKill { source })?;
        Ok(())
    }

    /// Polls [`Procfs::is_recorder`] every [`Waits::poll`] until the pid stops being a
    /// recorder on `wav` or `limit` passes; `Ok(false)` when it is still there.
    async fn await_exit(&self, pid: u32, wav: &Path, limit: Duration) -> Result<bool, PttError> {
        let mut waited = Duration::ZERO;
        while self.proc.is_recorder(pid, wav) {
            if waited >= limit {
                return Ok(false);
            }
            tokio::time::sleep(self.waits.poll).await;
            waited += self.waits.poll;
        }
        Ok(true)
    }
}

/// The seconds of audio a wav of `len` bytes holds: 16 kHz mono s16, the header is
/// [`WAV_HEADER_BYTES`], so `(len − 44) / 32000`; a shorter file holds none.
pub fn wav_seconds(len: u64) -> f64 {
    len.saturating_sub(WAV_HEADER_BYTES) as f64 / BYTES_PER_SECOND as f64
}

#[cfg(test)]
mod error_tests;
#[cfg(test)]
mod lock_tests;
#[cfg(test)]
mod recording_tests;
#[cfg(test)]
mod stop_tests;
#[cfg(test)]
pub(crate) mod tests;
