//! The Codex CLI provider: `codex exec` on the user's ChatGPT/Codex subscription, run
//! through the [`ProcessExecutor`] (rule R3, argv only).

use std::path::PathBuf;
use std::sync::Arc;

use async_trait::async_trait;
use letopis_core::{
    error::FileError,
    model::{Cost, ModelRequest, ModelResponse, Usage},
    ports::{ProcessExecutor, ProcessOutput, ProcessSpec},
};

use crate::provider::{Provider, ProviderError, ProviderKind, ReasoningBudget};
use crate::text::{extension_of, strip_think};

/// Features `codex exec` runs with switched off.
pub(crate) const DISABLED_FEATURES: [&str; 8] = [
    "shell_tool",
    "unified_exec",
    "apps",
    "daemon_auto_start",
    "view_image",
    "sleep_tool",
    "browser_use",
    "computer_use",
];

/// How much of the CLI's output is kept: a megabyte, so the real error at the end of a
/// long transcript survives.
pub(crate) const MAX_OUTPUT: usize = 1024 * 1024;

/// How many characters at the end of each stream the quota keywords are searched in:
/// `codex exec` echoes the whole transcript, so an early "quota" in the user's words is
/// not a quota failure.
const QUOTA_SCAN_CHARS: usize = 2000;

/// Removes a call folder when dropped, whatever happened to the call: the folder holds
/// the user's prompt and images, and must never stay behind — not even when the
/// `complete()` future is cancelled.
pub(crate) struct CallFolder(std::path::PathBuf);

impl CallFolder {
    /// The guard for the folder at `path`.
    pub(crate) fn new(path: std::path::PathBuf) -> Self {
        Self(path)
    }
}

impl Drop for CallFolder {
    fn drop(&mut self) {
        match std::fs::remove_dir_all(&self.0) {
            Ok(()) => {}
            // Never made, or already gone: nothing to clean, nothing to say.
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => {
                tracing::warn!(dir = %self.0.display(), error = %e, "codex call folder left behind")
            }
        }
    }
}

/// One `[providers.<name>]` block of `letopis.example.toml` with `kind = "codex"`.
#[derive(Debug, Clone)]
pub struct CodexSettings {
    /// The configured name, recorded with every call.
    pub name: String,
    /// The `codex` binary.
    pub binary: String,
    /// The model id, when the config names one.
    pub model: Option<String>,
    /// Whether `Sensitive` requests may reach it.
    pub trusted: bool,
    /// Request timeout when no reasoning budget is given.
    pub timeout_secs: u64,
    /// Where per-call folders are created and removed.
    pub work_dir: PathBuf,
}

/// The Codex CLI as a [`Provider`]: a subscription, so every call costs
/// [`Cost::Subscription`] and is never local.
#[derive(Clone)]
pub struct CodexProvider {
    settings: CodexSettings,
    executor: Arc<dyn ProcessExecutor>,
}

/// The settings say enough; the executor is not printable.
impl std::fmt::Debug for CodexProvider {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CodexProvider")
            .field("settings", &self.settings)
            .finish_non_exhaustive()
    }
}

impl CodexProvider {
    /// New provider from its settings and the process executor.
    pub fn new(settings: CodexSettings, executor: Arc<dyn ProcessExecutor>) -> Self {
        Self { settings, executor }
    }

    /// One turn: the call's folder, the argv, the user message on
    /// stdin, the answer read back from `last_message.txt`. The folder is always removed.
    async fn run_cli(
        &self,
        req: &ModelRequest,
        budget: Option<&ReasoningBudget>,
    ) -> Result<String, ProviderError> {
        let dir = self
            .settings
            .work_dir
            .join(uuid::Uuid::now_v7().simple().to_string());
        // The guard removes the folder on every path — a failed write, an error, even
        // a cancelled future — so the user's prompt never stays behind.
        let _folder = CallFolder::new(dir.clone());
        let work = dir.join("work");
        tokio::fs::create_dir_all(&work)
            .await
            .map_err(|e| ProviderError::Unreachable(format!("codex work dir: {e}")))?;
        let instructions = dir.join("instructions.txt");
        tokio::fs::write(&instructions, req.system.as_bytes())
            .await
            .map_err(|e| ProviderError::Unreachable(format!("codex instructions: {e}")))?;

        let mut images = Vec::with_capacity(req.images.len());
        for (n, image) in req.images.iter().enumerate() {
            let path = dir.join(format!("img-{n}.{}", extension_of(&image.mime)));
            tokio::fs::write(&path, &image.bytes)
                .await
                .map_err(|e| ProviderError::Unreachable(format!("codex image: {e}")))?;
            images.push(path);
        }
        let answer = dir.join("last_message.txt");

        let argv = self.argv(&work, &instructions, &images, &answer, req);
        let timeout_secs = if req.reasoning {
            budget.map_or(self.settings.timeout_secs, |b| b.timeout_secs)
        } else {
            self.settings.timeout_secs
        };
        let run = self
            .executor
            .run(ProcessSpec {
                argv,
                stdin: req.user.as_bytes().to_vec(),
                cwd: None,
                timeout_secs,
                max_output: MAX_OUTPUT,
            })
            .await;
        // Read the answer before the folder goes: it lives inside it. The guard removes
        // the folder when this function returns, on every path.
        self.read_answer(&run, &answer).await
    }

    /// The CLI's answer, or the error that maps to a [`ProviderError`].
    async fn read_answer(
        &self,
        run: &Result<ProcessOutput, FileError>,
        answer: &std::path::Path,
    ) -> Result<String, ProviderError> {
        let output = run
            .as_ref()
            .map_err(|e| ProviderError::Unreachable(format!("codex: {e}")))?;
        if output.timed_out {
            return Err(ProviderError::Timeout);
        }
        if output.code != Some(0) {
            // `codex exec` echoes the whole transcript, so the quota keywords are
            // searched only near the end, where the real error is.
            let stdout = String::from_utf8_lossy(&output.stdout);
            let stderr = String::from_utf8_lossy(&output.stderr);
            let ends = format!(
                "{}{}",
                tail(&stdout, QUOTA_SCAN_CHARS),
                tail(&stderr, QUOTA_SCAN_CHARS)
            );
            let lower = ends.to_lowercase();
            if ["usage limit", "rate limit", "quota"]
                .iter()
                .any(|needle| lower.contains(needle))
            {
                return Err(ProviderError::OutOfQuota {
                    retry_after_secs: None,
                });
            }
            // When stderr is empty the detail comes from stdout.
            return Err(ProviderError::Unreachable(tail(
                &failure_detail(&stderr, &stdout),
                300,
            )));
        }
        tokio::fs::read_to_string(answer)
            .await
            .map_err(|_| ProviderError::BadResponse("no last_message.txt".to_string()))
    }

    /// The `codex exec` argv.
    fn argv(
        &self,
        work: &std::path::Path,
        instructions: &std::path::Path,
        images: &[PathBuf],
        answer: &std::path::Path,
        req: &ModelRequest,
    ) -> Vec<String> {
        let effort = if req.reasoning { "high" } else { "low" };
        let mut argv = base_argv(&self.settings.binary, work);
        argv.extend([
            "-c".into(),
            "approval_policy=\"never\"".into(),
            "-c".into(),
            "check_for_update_on_startup=false".into(),
            "-c".into(),
            format!(
                "model_instructions_file={}",
                serde_json::to_string(instructions.to_string_lossy().as_ref()).unwrap_or_default()
            ),
            "-c".into(),
            format!(
                "model_reasoning_effort={}",
                serde_json::to_string(effort).unwrap_or_default()
            ),
        ]);
        for feature in DISABLED_FEATURES {
            argv.push("--disable".into());
            argv.push((*feature).into());
        }
        if let Some(model) = &self.settings.model {
            argv.push("-m".into());
            argv.push(model.clone());
        }
        for image in images {
            argv.push("-i".into());
            argv.push(image.to_string_lossy().into_owned());
        }
        argv.push("-o".into());
        argv.push(answer.to_string_lossy().into_owned());
        argv.push("-".into());
        argv
    }
}

#[async_trait]
impl Provider for CodexProvider {
    fn name(&self) -> &str {
        &self.settings.name
    }

    fn model(&self) -> &str {
        self.settings.model.as_deref().unwrap_or("")
    }

    fn kind(&self) -> ProviderKind {
        ProviderKind::Codex
    }

    fn is_local(&self) -> bool {
        false // a subscription, never local
    }

    fn trusted(&self) -> bool {
        self.settings.trusted
    }

    /// Every call is reported as covered by the subscription (`Cost::Subscription`),
    /// so the provider is always priced.
    fn reports_cost(&self) -> bool {
        true
    }

    fn supports_images(&self) -> bool {
        true
    }

    async fn complete(
        &self,
        req: &ModelRequest,
        budget: Option<&ReasoningBudget>,
    ) -> Result<ModelResponse, ProviderError> {
        let text = self.run_cli(req, budget).await?;
        let text = strip_think(&text);
        if text.is_empty() {
            return Err(ProviderError::BadResponse("empty text".to_string()));
        }
        Ok(ModelResponse {
            text,
            provider: self.settings.name.clone(),
            model: self.settings.model.clone().unwrap_or_default(),
            usage: Usage {
                input_tokens: None,
                output_tokens: None,
                cost: Cost::Subscription,
            },
        })
    }
}

/// The `codex exec` argv prefix the provider and the search backend share: the binary,
/// the exec subcommand, the hardening flags and the work directory. Each caller adds
/// its own `-c` entries and tail, in today's order.
pub(crate) fn base_argv(binary: &str, work: &std::path::Path) -> Vec<String> {
    vec![
        binary.into(),
        "exec".into(),
        "--ephemeral".into(),
        "--skip-git-repo-check".into(),
        "--ignore-user-config".into(),
        "--ignore-rules".into(),
        "-C".into(),
        work.to_string_lossy().into_owned(),
        "-s".into(),
        "read-only".into(),
    ]
}

/// The error detail of a failed run: stderr, or stdout when stderr is blank (as the
/// old data). The caller applies [`tail`] to the result; the lossy strings of both
/// streams are computed once, by the caller.
pub(crate) fn failure_detail(stderr: &str, stdout: &str) -> String {
    if stderr.trim().is_empty() {
        stdout.to_string()
    } else {
        stderr.to_string()
    }
}

/// The last `n` characters of `text`, for error details: a byte slice from the start
/// of the last `n` chars, so no `Vec<char>` copy of the whole text.
pub(crate) fn tail(text: &str, n: usize) -> String {
    if n == 0 {
        return String::new();
    }
    let start = text
        .char_indices()
        .rev()
        .nth(n - 1)
        .map_or(0, |(index, _)| index);
    text[start..].to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `tail` counts characters, not bytes, keeps everything when `n` exceeds the
    /// length, and is empty at `n == 0`.
    #[test]
    fn tail_keeps_the_last_n_chars() {
        assert_eq!(tail("абвгд", 2), "гд");
        assert_eq!(tail("ab", 5), "ab");
        assert_eq!(tail("ab", 0), "");
    }
}
