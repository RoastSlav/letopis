//! The one place in the workspace that spawns processes (ARCHITECTURE.md R3): argv only,
//! never a shell. The Codex provider, the Codex search backend and the transcriber use it.

use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use letopis_core::{
    error::FileError,
    ports::{ProcessExecutor, ProcessOutput, ProcessSpec},
};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWriteExt},
    sync::Mutex,
    task::JoinSet,
};

/// After the deadline, the output readers get this long to reach EOF: the pipes usually
/// close with the child, but one held open by a surviving grandchild costs at most this.
const READER_GRACE: Duration = Duration::from_secs(2);

/// Runs processes with `tokio::process::Command`.
#[derive(Debug, Clone, Copy, Default)]
pub struct TokioProcessExecutor;

/// Runs the argv with stdin written and closed, both streams read concurrently and cut
/// at `max_output`, killed after `timeout_secs`.
#[async_trait]
impl ProcessExecutor for TokioProcessExecutor {
    #[allow(
        clippy::disallowed_methods,
        reason = "the one process spawner (ARCHITECTURE.md R3)"
    )]
    async fn run(&self, spec: ProcessSpec) -> Result<ProcessOutput, FileError> {
        let Some((program, args)) = spec.argv.split_first() else {
            return Err(FileError::Io("empty argv".to_string()));
        };
        let mut command = tokio::process::Command::new(program);
        command
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        if let Some(cwd) = &spec.cwd {
            command.current_dir(cwd);
        }
        // The child leads its own process group, apart from the hub's.
        command.process_group(0);
        let mut child = command.spawn().map_err(io)?;

        // stdin in its own task: a child that reads nothing must not deadlock the writer,
        // and a child that exits early just closes the pipe — the write error does not
        // matter next to the exit status we report.
        if let Some(mut stdin) = child.stdin.take() {
            let data = spec.stdin;
            tokio::spawn(async move {
                let _ = stdin.write_all(&data).await;
            });
        }
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| FileError::Io("no stdout pipe".to_string()))?;
        let stderr = child
            .stderr
            .take()
            .ok_or_else(|| FileError::Io("no stderr pipe".to_string()))?;
        // The readers fill shared buffers, so the caller can take what arrived even when
        // a read is still running at the deadline.
        let max = spec.max_output;
        let stdout_buf = Arc::new(Mutex::new(Vec::new()));
        let stderr_buf = Arc::new(Mutex::new(Vec::new()));
        let mut readers = JoinSet::new();
        readers.spawn(read_capped(stdout, stdout_buf.clone(), max));
        readers.spawn(read_capped(stderr, stderr_buf.clone(), max));

        // The deadline covers the child's exit: `wait` is cancel safe, so hitting it
        // abandons the wait, not the child.
        let mut timed_out = false;
        let status = match tokio::time::timeout(
            Duration::from_secs(spec.timeout_secs),
            child.wait(),
        )
        .await
        {
            Ok(result) => result.map_err(io)?,
            Err(_) => {
                timed_out = true;
                // The child may have just exited; a kill error does not matter, the
                // wait below reaps it either way.
                let _ = child.start_kill();
                child.wait().await.map_err(io)?
            }
        };
        // The readers get READER_GRACE to reach EOF: the pipes usually close with the
        // child, but one held open by a surviving grandchild (the Codex CLI can) costs
        // at most the grace — a child that exited is not a timeout.
        let _ = tokio::time::timeout(READER_GRACE, async {
            while let Some(joined) = readers.join_next().await {
                let _ = joined;
            }
        })
        .await;
        // Whatever the readers had by now; a still-running reader keeps filling its
        // buffer (cut at `max`) and ends when the pipes close.
        let stdout = {
            let mut buf = stdout_buf.lock().await;
            std::mem::take(&mut *buf)
        };
        let stderr = {
            let mut buf = stderr_buf.lock().await;
            std::mem::take(&mut *buf)
        };
        Ok(ProcessOutput {
            code: status.code(),
            stdout,
            stderr,
            timed_out,
        })
    }
}

/// Reads until EOF, keeping the first `max` bytes in the shared buffer; the rest is
/// drained (not kept) so a chatty child never blocks on a full pipe. A read error ends
/// the read: the exit status is what we report.
async fn read_capped<R>(mut reader: R, buf: Arc<Mutex<Vec<u8>>>, max: usize)
where
    R: AsyncRead + Unpin,
{
    let mut chunk = [0u8; 8192];
    // A read error (a broken pipe) ends the loop: the exit status is what we report.
    while let Ok(read) = reader.read(&mut chunk).await {
        if read == 0 {
            break; // EOF
        }
        let mut target = buf.lock().await;
        if target.len() < max {
            let take = read.min(max - target.len());
            target.extend_from_slice(&chunk[..take]);
        }
    }
}

fn io(err: std::io::Error) -> FileError {
    FileError::Io(err.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spec(argv: Vec<&str>, timeout_secs: u64) -> ProcessSpec {
        ProcessSpec {
            argv: argv.into_iter().map(str::to_string).collect(),
            stdin: Vec::new(),
            cwd: None,
            timeout_secs,
            max_output: 1024,
        }
    }

    #[tokio::test]
    async fn runs_echo() {
        let out = TokioProcessExecutor
            .run(spec(vec!["echo", "hi"], 10))
            .await
            .unwrap();
        assert_eq!(out.code, Some(0));
        assert_eq!(out.stdout, b"hi\n");
        assert!(out.stderr.is_empty());
        assert!(!out.timed_out);
    }

    #[tokio::test]
    async fn kills_after_the_timeout() {
        let started = std::time::Instant::now();
        let out = TokioProcessExecutor
            .run(spec(vec!["sleep", "5"], 1))
            .await
            .unwrap();
        assert!(out.timed_out);
        assert_eq!(out.code, None); // killed, not exited
        assert!(
            started.elapsed() < Duration::from_secs(4),
            "should be killed near the timeout, not after the child ends"
        );
    }

    /// A process that leaves a child behind holding the output pipes: the call returns
    /// after the reader grace — the child's own exit is not a timeout — even with a
    /// timeout with plenty of room.
    #[tokio::test]
    async fn a_grandchild_holding_the_pipes_does_not_hang() {
        let started = std::time::Instant::now();
        let out = TokioProcessExecutor
            .run(spec(
                vec![
                    "python3",
                    "-c",
                    "import subprocess; subprocess.Popen(['sleep', '8'])",
                ],
                30, // plenty of room: the grandchild must not stretch the call this far
            ))
            .await
            .unwrap();
        assert!(!out.timed_out);
        assert_eq!(out.code, Some(0));
        assert!(
            started.elapsed() < Duration::from_secs(4),
            "the child's exit plus the reader grace, not the grandchild's whole life"
        );
    }
}
