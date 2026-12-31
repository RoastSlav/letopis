//! The status port: anything that wants a line or two in `/status` implements it.

use async_trait::async_trait;

/// A source of `/status` lines. The chat command awaits every source, in the order they were
/// added, and appends their lines. A source that has nothing to say returns no lines.
#[async_trait]
pub trait StatusSource: Send + Sync {
    /// The lines this source adds to `/status`.
    async fn status_lines(&self) -> Vec<String>;
    /// The lines this source adds to the web's status page: the same lines as [`status_lines`](Self::status_lines) unless
    /// the source says otherwise — the settings line names the restart, never
    /// a command the user would have to run.
    async fn web_status_lines(&self) -> Vec<String> {
        self.status_lines().await
    }
}
