//! Time, files, the web, processes and the vault.

use crate::capture::FileRef;
use crate::error::{FetchError, FileError};
use crate::web_page::Page;
use async_trait::async_trait;
use jiff::Timestamp;
use jiff::civil::Date;
use jiff::tz::TimeZone;

/// The current time (rule R14).
pub trait Clock: Send + Sync {
    /// Now.
    fn now(&self) -> Timestamp;
    /// The user's time zone.
    fn time_zone(&self) -> TimeZone;
    /// Today's date in the user's time zone.
    fn today(&self) -> Date {
        self.now().to_zoned_datetime(self.time_zone()).date()
    }
}

/// Content-addressed file storage for audio and images.
#[async_trait]
pub trait FileStore: Send + Sync {
    /// Stores bytes (idempotent: the same bytes give the same ref).
    async fn put(&self, bytes: &[u8], mime: &str, name: Option<&str>)
    -> Result<FileRef, FileError>;
    /// Reads a file by SHA-256.
    async fn get(&self, sha256: &str) -> Result<Vec<u8>, FileError>;
}

/// Fetching web pages. Only http and https; never private network addresses.
#[async_trait]
pub trait PageFetcher: Send + Sync {
    /// Fetches and extracts one page.
    async fn fetch(&self, url: &str) -> Result<Page, FetchError>;
}

/// A process to run: an argv (never a shell, rule R3) with stdin and limits.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProcessSpec {
    /// Program and arguments.
    pub argv: Vec<String>,
    /// Written to stdin, then closed.
    pub stdin: Vec<u8>,
    /// Working directory.
    pub cwd: Option<String>,
    /// Killed after this many seconds.
    pub timeout_secs: u64,
    /// Output beyond this many bytes per stream is cut.
    pub max_output: usize,
}

/// What a process did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProcessOutput {
    /// Exit code (`None` when killed).
    pub code: Option<i32>,
    /// Stdout, possibly cut.
    pub stdout: Vec<u8>,
    /// Stderr, possibly cut.
    pub stderr: Vec<u8>,
    /// Whether it was killed for taking too long.
    pub timed_out: bool,
}

/// Running processes (only `letopis-llm` uses this, rule R3).
#[async_trait]
pub trait ProcessExecutor: Send + Sync {
    /// Runs one process to completion.
    async fn run(&self, spec: ProcessSpec) -> Result<ProcessOutput, FileError>;
}

/// Writing the Obsidian vault. Paths are relative, with `/`, and end in `.md`.
#[async_trait]
pub trait VaultWriter: Send + Sync {
    /// Writes a file if its contents changed.
    async fn write(&self, path: &str, contents: &str) -> Result<(), FileError>;
    /// Reads a file's text; `None` when it does not exist. The export uses it to tell a
    /// file Letopis wrote (its frontmatter carries the item's `id`) from a hand-written
    /// one, which is never removed.
    async fn read(&self, path: &str) -> Result<Option<String>, FileError>;
    /// Removes a file (missing is fine).
    async fn remove(&self, path: &str) -> Result<(), FileError>;
    /// Every `.md` file Letopis manages, relative.
    async fn list(&self) -> Result<Vec<String>, FileError>;
}
