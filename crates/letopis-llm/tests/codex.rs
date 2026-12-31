//! The Codex provider against a fake process executor (no real `codex` binary).
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "integration tests: clippy.toml's allow-unwrap-in-tests does not cover tests/ helpers"
)]

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use letopis_core::{
    error::FileError,
    model::{Cost, ImageInput, ModelRequest, Role},
    ports::{ProcessExecutor, ProcessOutput, ProcessSpec},
};
use letopis_llm::{CodexProvider, CodexSettings, Provider, ProviderError, ReasoningBudget};

/// What the fake saw during the one run.
#[derive(Debug, Clone)]
struct Recorded {
    spec: ProcessSpec,
    instructions: String,
}

/// Stands in for `codex exec`: checks the call folder, writes the configured answer to
/// the `-o` path and returns the configured outcome.
struct FakeCodex {
    answer: String,
    code: i32,
    stderr: Vec<u8>,
    timed_out: bool,
    recorded: Mutex<Option<Recorded>>,
}

#[async_trait]
impl ProcessExecutor for FakeCodex {
    async fn run(&self, spec: ProcessSpec) -> Result<ProcessOutput, FileError> {
        let mut instructions = String::new();
        let mut answer_path: Option<&str> = None;
        let mut work_path: Option<&str> = None;
        for (i, arg) in spec.argv.iter().enumerate() {
            if let Some(rest) = arg.strip_prefix("model_instructions_file=") {
                let path: String = serde_json::from_str(rest)
                    .map_err(|e| FileError::Io(format!("instructions path: {e}")))?;
                instructions = std::fs::read_to_string(&path)
                    .map_err(|e| FileError::Io(format!("instructions: {e}")))?;
            }
            if arg == "-o" {
                answer_path = spec.argv.get(i + 1).map(String::as_str);
            }
            if arg == "-C" {
                work_path = spec.argv.get(i + 1).map(String::as_str);
            }
        }
        // The call folder must exist with an empty work/ folder before the CLI runs.
        let work = work_path.ok_or_else(|| FileError::Io("no -C".to_string()))?;
        let entries = std::fs::read_dir(work).map_err(|e| FileError::Io(e.to_string()))?;
        if entries.count() != 0 {
            return Err(FileError::Io("the work folder is not empty".to_string()));
        }
        let answer = answer_path.ok_or_else(|| FileError::Io("no -o".to_string()))?;
        std::fs::write(answer, self.answer.clone()).map_err(|e| FileError::Io(e.to_string()))?;
        *self.recorded.lock().unwrap() = Some(Recorded {
            spec: spec.clone(),
            instructions,
        });
        Ok(ProcessOutput {
            code: Some(self.code),
            stdout: Vec::new(),
            stderr: self.stderr.clone(),
            timed_out: self.timed_out,
        })
    }
}

fn settings(work_dir: PathBuf) -> CodexSettings {
    CodexSettings {
        name: "codex".into(),
        binary: "codex".into(),
        model: Some("gpt-6-luna".into()),
        trusted: false,
        timeout_secs: 180,
        work_dir,
    }
}

fn temp_work() -> PathBuf {
    let dir = std::env::temp_dir().join(format!("letopis-codex-test-{}", uuid::Uuid::now_v7()));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn recorded_of(fake: &FakeCodex) -> Recorded {
    fake.recorded.lock().unwrap().clone().unwrap()
}

/// 1. The argv, the user message on stdin, the instructions file, the trimmed answer
/// without `<think>`, and the call folder gone afterwards.
#[tokio::test]
async fn argv_stdin_and_answer() {
    let work = temp_work();
    let fake = Arc::new(FakeCodex {
        answer: "  <think>x</think> Hello there \n".into(),
        code: 0,
        stderr: Vec::new(),
        timed_out: false,
        recorded: Mutex::new(None),
    });
    let provider = CodexProvider::new(settings(work.clone()), fake.clone());
    let request = ModelRequest::new(Role::Chat, "the system prompt", "the user message");
    let response = provider.complete(&request, None).await.unwrap();

    assert_eq!(response.text, "Hello there");
    assert_eq!(response.provider, "codex");
    assert_eq!(response.model, "gpt-6-luna");
    assert_eq!(response.usage.cost, Cost::Subscription);
    assert_eq!(response.usage.input_tokens, None);
    assert_eq!(response.usage.output_tokens, None);

    let recorded = recorded_of(&fake);
    let argv = recorded.spec.argv;
    assert!(argv.contains(&"exec".to_string()));
    assert!(argv.windows(2).any(|w| w[0] == "-s" && w[1] == "read-only"));
    for feature in [
        "shell_tool",
        "unified_exec",
        "apps",
        "daemon_auto_start",
        "view_image",
        "sleep_tool",
        "browser_use",
        "computer_use",
    ] {
        assert!(
            argv.windows(2)
                .any(|w| w[0] == "--disable" && w[1] == feature),
            "--disable {feature} is missing"
        );
    }
    assert!(
        argv.windows(2)
            .any(|w| w[0] == "-m" && w[1] == "gpt-6-luna")
    );
    assert!(argv.iter().any(|a| a == r#"model_reasoning_effort="low""#));
    assert_eq!(argv.last().unwrap(), "-");
    assert_eq!(recorded.spec.stdin, b"the user message");
    assert_eq!(recorded.instructions, "the system prompt");
    assert_eq!(std::fs::read_dir(&work).unwrap().count(), 0);
    std::fs::remove_dir(&work).unwrap();
}

/// 2. Reasoning asks for `high` effort and the budget's timeout.
#[tokio::test]
async fn reasoning_effort_and_budget_timeout() {
    let work = temp_work();
    let fake = Arc::new(FakeCodex {
        answer: "ok".into(),
        code: 0,
        stderr: Vec::new(),
        timed_out: false,
        recorded: Mutex::new(None),
    });
    let provider = CodexProvider::new(settings(work.clone()), fake.clone());
    let mut request = ModelRequest::new(Role::Check, "sys", "user");
    request.reasoning = true;
    let budget = ReasoningBudget {
        max_output_tokens: 6000,
        timeout_secs: 300,
    };
    provider.complete(&request, Some(&budget)).await.unwrap();

    let recorded = recorded_of(&fake);
    assert!(
        recorded
            .spec
            .argv
            .iter()
            .any(|a| a == r#"model_reasoning_effort="high""#)
    );
    assert_eq!(recorded.spec.timeout_secs, 300);
    std::fs::remove_dir(&work).unwrap();
}

/// 3. The error mapping: quota text, any other failure, and a timeout.
#[tokio::test]
async fn quota_failure_and_timeout_errors() {
    // Usage limit in stderr → OutOfQuota.
    let work = temp_work();
    let fake = Arc::new(FakeCodex {
        answer: String::new(),
        code: 1,
        stderr: b"You've hit your usage limit".to_vec(),
        timed_out: false,
        recorded: Mutex::new(None),
    });
    let provider = CodexProvider::new(settings(work.clone()), fake);
    let error = provider
        .complete(&ModelRequest::new(Role::Chat, "s", "u"), None)
        .await
        .unwrap_err();
    assert_eq!(
        error,
        ProviderError::OutOfQuota {
            retry_after_secs: None
        }
    );
    std::fs::remove_dir(&work).unwrap();

    // Any other non-zero exit → Unreachable with the last characters of stderr.
    let work = temp_work();
    let fake = Arc::new(FakeCodex {
        answer: String::new(),
        code: 1,
        stderr: b"something else went wrong".to_vec(),
        timed_out: false,
        recorded: Mutex::new(None),
    });
    let provider = CodexProvider::new(settings(work.clone()), fake);
    let error = provider
        .complete(&ModelRequest::new(Role::Chat, "s", "u"), None)
        .await
        .unwrap_err();
    assert_eq!(
        error,
        ProviderError::Unreachable("something else went wrong".into())
    );
    std::fs::remove_dir(&work).unwrap();

    // Killed for taking too long → Timeout.
    let work = temp_work();
    let fake = Arc::new(FakeCodex {
        answer: String::new(),
        code: 0,
        stderr: Vec::new(),
        timed_out: true,
        recorded: Mutex::new(None),
    });
    let provider = CodexProvider::new(settings(work.clone()), fake);
    let error = provider
        .complete(&ModelRequest::new(Role::Chat, "s", "u"), None)
        .await
        .unwrap_err();
    assert_eq!(error, ProviderError::Timeout);
    std::fs::remove_dir(&work).unwrap();
}

/// Images become `img-<n>.<ext>` files and `-i` arguments.
#[tokio::test]
async fn images_become_dash_i_files() {
    let work = temp_work();
    let fake = Arc::new(FakeCodex {
        answer: "ok".into(),
        code: 0,
        stderr: Vec::new(),
        timed_out: false,
        recorded: Mutex::new(None),
    });
    let provider = CodexProvider::new(settings(work.clone()), fake.clone());
    let mut request = ModelRequest::new(Role::Vision, "sys", "look");
    request.images = vec![ImageInput {
        mime: "image/png".into(),
        bytes: vec![1, 2, 3],
    }];
    provider.complete(&request, None).await.unwrap();

    let recorded = recorded_of(&fake);
    assert!(
        recorded
            .spec
            .argv
            .windows(2)
            .any(|w| w[0] == "-i" && w[1].ends_with("img-0.png"))
    );
    std::fs::remove_dir(&work).unwrap();
}

/// The directories directly under `work`: the call folders.
fn call_folders(work: &std::path::Path) -> Vec<PathBuf> {
    std::fs::read_dir(work)
        .unwrap()
        .filter_map(Result::ok)
        .filter(|entry| entry.path().is_dir())
        .map(|entry| entry.path())
        .collect()
}

/// Stands in for `codex exec` that never returns: the test cancels the call.
struct HangingExecutor;

#[async_trait]
impl ProcessExecutor for HangingExecutor {
    async fn run(&self, _spec: ProcessSpec) -> Result<ProcessOutput, FileError> {
        std::future::pending::<()>().await;
        Ok(ProcessOutput {
            code: Some(0),
            stdout: Vec::new(),
            stderr: Vec::new(),
            timed_out: false,
        })
    }
}

/// A cancelled call removes its folder: it holds the user's prompt, and it must not
/// survive a dropped future.
#[tokio::test]
async fn a_cancelled_call_removes_the_folder() {
    let work = temp_work();
    let provider = CodexProvider::new(settings(work.clone()), Arc::new(HangingExecutor));
    let request = ModelRequest::new(Role::Chat, "sys", "the user message");
    let handle = tokio::spawn(async move { provider.complete(&request, None).await });

    // Wait until the call folder appears: the provider is inside the CLI call.
    let mut appeared = false;
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
    while std::time::Instant::now() < deadline {
        if !call_folders(&work).is_empty() {
            appeared = true;
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    assert!(appeared, "the call never reached the CLI");

    handle.abort();
    // Once the cancelled call is dropped, the folder must be gone.
    let mut gone = false;
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
    while std::time::Instant::now() < deadline {
        if call_folders(&work).is_empty() {
            gone = true;
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    assert!(gone, "the call folder must not survive a cancelled call");
    std::fs::remove_dir(&work).unwrap();
}

/// A call that cannot even start fails cleanly and leaves nothing behind.
#[tokio::test]
#[cfg(unix)] // read-only permissions are a unix thing
async fn a_call_that_cannot_start_leaves_nothing_behind() {
    use std::os::unix::fs::PermissionsExt as _;

    let work = temp_work();
    // Read-only: the provider cannot create its call folder inside it.
    std::fs::set_permissions(&work, std::fs::Permissions::from_mode(0o555)).unwrap();
    let provider = CodexProvider::new(
        settings(work.clone()),
        Arc::new(FakeCodex {
            answer: String::new(),
            code: 0,
            stderr: Vec::new(),
            timed_out: false,
            recorded: Mutex::new(None),
        }),
    );
    let error = provider
        .complete(&ModelRequest::new(Role::Chat, "sys", "u"), None)
        .await
        .unwrap_err();
    assert!(matches!(error, ProviderError::Unreachable(_)));

    std::fs::set_permissions(&work, std::fs::Permissions::from_mode(0o755)).unwrap();
    assert!(
        call_folders(&work).is_empty(),
        "nothing should be left behind"
    );
    std::fs::remove_dir(&work).unwrap();
}

/// A quota word early in the echoed transcript is not a quota failure: only the end of
/// each stream is searched, and the real error there wins.
#[tokio::test]
async fn quota_words_in_the_transcript_are_not_a_quota_failure() {
    let work = temp_work();
    let mut stderr = b"user: my API quota notes\n".to_vec();
    stderr.extend(std::iter::repeat_n(b'x', 3000));
    stderr.extend(b"\nerror: connection reset");
    let fake = Arc::new(FakeCodex {
        answer: String::new(),
        code: 1,
        stderr,
        timed_out: false,
        recorded: Mutex::new(None),
    });
    let provider = CodexProvider::new(settings(work.clone()), fake);
    let error = provider
        .complete(&ModelRequest::new(Role::Chat, "s", "u"), None)
        .await
        .unwrap_err();
    match error {
        ProviderError::Unreachable(detail) => {
            assert!(detail.ends_with("error: connection reset"), "{detail:?}");
        }
        other => panic!("expected Unreachable, got {other:?}"),
    }
    std::fs::remove_dir(&work).unwrap();
}

/// Exits 1 with the detail on stdout and nothing on stderr.
struct StdoutFailure;

#[async_trait]
impl ProcessExecutor for StdoutFailure {
    async fn run(&self, _spec: ProcessSpec) -> Result<ProcessOutput, FileError> {
        Ok(ProcessOutput {
            code: Some(1),
            stdout: b"connection refused".to_vec(),
            stderr: Vec::new(),
            timed_out: false,
        })
    }
}

/// With empty stderr, the `Unreachable` detail falls back to stdout.
#[tokio::test]
async fn unreachable_detail_falls_back_to_stdout() {
    let work = temp_work();
    let provider = CodexProvider::new(settings(work.clone()), Arc::new(StdoutFailure));
    let error = provider
        .complete(&ModelRequest::new(Role::Chat, "s", "u"), None)
        .await
        .unwrap_err();
    assert_eq!(
        error,
        ProviderError::Unreachable("connection refused".into())
    );
    std::fs::remove_dir(&work).unwrap();
}
