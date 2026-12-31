//! One plugin process: started with a cleared environment, initialized over its pipes and
//! stopped in a fixed order. Only this module spawns processes (rule R3).

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use jiff::Timestamp;
use letopis_plugin_sdk::protocol::{InitializeParams, PROTOCOL_VERSION};
use letopis_plugin_sdk::{Connection, HostHandler};
use serde_json::{Map, Value};
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, BufReader};
use tokio::process::{Child, Command};
use tokio::task::JoinHandle;
use tracing::info;

use super::discover::Found;

/// How long a plugin has to answer `initialize`.
pub const INIT_TIMEOUT: Duration = Duration::from_secs(30);
/// How long a plugin has to answer `shutdown`.
pub const SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(5);
/// How long a plugin that was told to shut down has to exit before it is killed.
const EXIT_GRACE: Duration = Duration::from_secs(2);
/// Longest stderr line kept, in bytes; the rest of a longer line is dropped.
const MAX_STDERR_LINE: usize = 2048;
/// `PATH` for a plugin when the hub has none.
const FALLBACK_PATH: &str = "/usr/bin:/bin";

/// Everything needed to start one plugin.
pub struct SpawnSpec {
    /// The plugin as discovered just now (its program is the canonical path).
    pub found: Found,
    /// The plugin's `[plugins.<name>] config` as JSON.
    pub config: Map<String, Value>,
    /// The declared secrets and their values.
    pub secrets: BTreeMap<String, String>,
    /// The plugin's private data directory; made `0700` if it does not exist.
    pub data_dir: PathBuf,
    /// The user's IANA zone, for `TZ` and `initialize`.
    pub time_zone: String,
    /// The host's current time, for `initialize`.
    pub now: Timestamp,
}

/// Why a plugin could not be started.
#[derive(Debug, thiserror::Error)]
pub enum SpawnError {
    /// The data directory could not be made.
    #[error("cannot make the data directory: {0}")]
    DataDir(std::io::ErrorKind),
    /// The program could not be started.
    #[error("cannot start the program: {0}")]
    Spawn(std::io::ErrorKind),
    /// The plugin did not answer `initialize` well.
    #[error("initialize failed: {0}")]
    Initialize(String),
}

/// A running plugin process and its connection.
pub struct Process {
    /// The connection to the plugin; clones talk to the same process.
    pub connection: Connection,
    child: Child,
    stderr: JoinHandle<()>,
}

/// Starts the plugin: data directory, process with `env_clear()` and only `PATH`, `HOME` (the
/// data directory) and `TZ`, stderr into `tracing`, then `initialize` within [`INIT_TIMEOUT`].
/// A plugin that fails to initialize is killed before this returns.
///
/// # Errors
///
/// [`SpawnError`] naming the step that failed.
#[allow(
    clippy::disallowed_methods,
    reason = "the plugin host spawns plugin programs: argv only, cleared environment (ARCHITECTURE.md R3)"
)]
pub async fn spawn_and_init(
    spec: SpawnSpec,
    handler: Arc<dyn HostHandler>,
) -> Result<Process, SpawnError> {
    make_private_dir(&spec.data_dir)
        .await
        .map_err(|e| SpawnError::DataDir(e.kind()))?;
    let name = spec.found.name.clone();
    let path = std::env::var_os("PATH").unwrap_or_else(|| FALLBACK_PATH.into());
    let mut child = Command::new(&spec.found.program)
        .args(&spec.found.manifest.command[1..])
        .env_clear()
        .env("PATH", path)
        .env("HOME", &spec.data_dir)
        .env("TZ", &spec.time_zone)
        .current_dir(&spec.data_dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .map_err(|e| SpawnError::Spawn(e.kind()))?;
    let (Some(stdin), Some(stdout), Some(stderr)) =
        (child.stdin.take(), child.stdout.take(), child.stderr.take())
    else {
        return Err(SpawnError::Spawn(std::io::ErrorKind::BrokenPipe));
    };
    let stderr = tokio::spawn(pump_stderr(name.clone(), stderr));
    let connection = Connection::new(stdout, stdin, handler);
    let init = InitializeParams {
        protocol: PROTOCOL_VERSION,
        plugin: name,
        config: spec.config,
        secrets: spec.secrets,
        data_dir: spec.data_dir.to_string_lossy().into_owned(),
        time_zone: spec.time_zone,
        now: spec.now,
    };
    let mut process = Process {
        connection,
        child,
        stderr,
    };
    if let Err(e) = process.connection.initialize(init, INIT_TIMEOUT).await {
        process.kill().await;
        return Err(SpawnError::Initialize(e.to_string()));
    }
    Ok(process)
}

impl Process {
    /// The operating-system id of the process, while it runs.
    pub fn id(&self) -> Option<u32> {
        self.child.id()
    }

    /// Waits until the process exits and says how, in one line.
    pub async fn exited(&mut self) -> String {
        match self.child.wait().await {
            Ok(status) => format!("exited with {status}"),
            Err(e) => format!("cannot wait for the process: {}", e.kind()),
        }
    }

    /// Stops the plugin: `shutdown` (5 s), then close the connection (which closes the
    /// plugin's stdin once the writer is done), a short wait for the exit, then kill and wait.
    /// A writer stalled on a full pipe is only freed by the kill.
    pub async fn stop(self) {
        self.stop_within(SHUTDOWN_TIMEOUT, EXIT_GRACE).await;
    }

    /// [`Process::stop`] with the two waits given: `shutdown_wait` for the answer to
    /// `shutdown`, `exit_wait` for the exit after the connection is closed.
    pub async fn stop_within(mut self, shutdown_wait: Duration, exit_wait: Duration) {
        let _ = self.connection.shutdown(shutdown_wait).await;
        self.connection.close();
        if tokio::time::timeout(exit_wait, self.child.wait())
            .await
            .is_err()
        {
            self.kill().await;
        }
        self.stderr.abort();
    }

    /// Closes the connection, kills the process and waits for its exit status.
    pub async fn kill(&mut self) {
        self.connection.close();
        let _ = self.child.kill().await;
        self.stderr.abort();
    }
}

/// Makes `dir` (and its parents) with mode `0700`; an existing directory is set to `0700`.
async fn make_private_dir(dir: &std::path::Path) -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    tokio::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)
        .await?;
    tokio::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700)).await
}

/// Logs the plugin's stderr line by line at info level, each line cut at
/// [`MAX_STDERR_LINE`] bytes; a longer line is never held in memory whole.
async fn pump_stderr<R: AsyncRead + Unpin>(name: String, stderr: R) {
    let mut reader = BufReader::new(stderr);
    loop {
        let mut line = Vec::new();
        let read = (&mut reader)
            .take(MAX_STDERR_LINE as u64 + 1)
            .read_until(b'\n', &mut line)
            .await;
        match read {
            Ok(0) | Err(_) => return,
            Ok(_) => {}
        }
        if line.last() != Some(&b'\n') && line.len() > MAX_STDERR_LINE {
            // Too long: drop the rest of the line, a bounded piece at a time.
            loop {
                let mut rest = Vec::new();
                match (&mut reader).take(4096).read_until(b'\n', &mut rest).await {
                    Ok(0) | Err(_) => break,
                    Ok(_) if rest.last() == Some(&b'\n') => break,
                    Ok(_) => {}
                }
            }
        }
        line.truncate(MAX_STDERR_LINE);
        let text = String::from_utf8_lossy(&line);
        info!(plugin = %name, "{}", text.trim_end_matches(['\n', '\r']));
    }
}
