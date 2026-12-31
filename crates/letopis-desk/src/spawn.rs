//! The process seam: every spawn the helper makes goes through [`Spawner`], so tests
//! inject a fake and never start `pw-record`, `kill` or `notify-send`. [`System`] is
//! the one place with `Command::new` (ARCHITECTURE.md R3); the program names are the
//! constants below and nowhere else.

use std::io;
use std::os::unix::process::CommandExt;
use std::process::{Command, ExitStatus, Stdio};

/// The recorder: PipeWire's `pw-record`.
pub const PW_RECORD: &str = "pw-record";
/// The signal sender: `kill`.
pub const KILL: &str = "kill";

/// Starts and runs the helper's fixed programs, argv only, never a shell.
pub trait Spawner: Send + Sync {
    /// Starts `program` detached — null stdio, its own process group — and returns its
    /// pid. The child is never waited on here; the recorder tracks it by pid file.
    fn spawn_detached(&self, program: &str, args: &[String]) -> io::Result<u32>;
    /// Runs `program` to completion with null stdio and returns its exit status.
    fn run(&self, program: &str, args: &[String]) -> io::Result<ExitStatus>;
}

/// The real spawner: the desktop helper's only `Command::new`.
#[derive(Debug, Default)]
pub struct System;

impl Spawner for System {
    #[allow(
        clippy::disallowed_methods,
        reason = "the desktop helper spawns its fixed programs (pw-record, kill, notify-send), argv only (ARCHITECTURE.md R3)"
    )]
    fn spawn_detached(&self, program: &str, args: &[String]) -> io::Result<u32> {
        // The child leads its own process group, apart from the helper's; the helper
        // exits right after, so the recorder is reparented and reaped by init.
        let child = Command::new(program)
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .process_group(0)
            .spawn()?;
        Ok(child.id())
    }

    #[allow(
        clippy::disallowed_methods,
        reason = "the desktop helper spawns its fixed programs (pw-record, kill, notify-send), argv only (ARCHITECTURE.md R3)"
    )]
    fn run(&self, program: &str, args: &[String]) -> io::Result<ExitStatus> {
        Command::new(program)
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
    }
}
