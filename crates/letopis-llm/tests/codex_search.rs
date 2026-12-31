//! The Codex provider-search backend against a fake process executor:
//! no real `codex` binary. The argv carries the built-in web search, the reply is
//! parsed into results, and the call folder never stays behind.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "integration tests: clippy.toml's allow-unwrap-in-tests does not cover tests/ helpers"
)]

use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use letopis_core::error::{FileError, WebSearchError};
use letopis_core::ports::{
    ProcessExecutor, ProcessOutput, ProcessSpec, SearchBackendKind, WebSearch,
};
use letopis_llm::{CodexSearch, CodexSearchSettings};

/// What the fake saw during the one run.
#[derive(Debug, Clone)]
struct Recorded {
    argv: Vec<String>,
    stdin: String,
}

/// Stands in for `codex exec`: writes the configured answer to the `-o` path and
/// returns the configured outcome.
struct FakeCodex {
    answer: String,
    code: i32,
    stderr: Vec<u8>,
    recorded: Mutex<Option<Recorded>>,
}

#[async_trait]
impl ProcessExecutor for FakeCodex {
    async fn run(&self, spec: ProcessSpec) -> Result<ProcessOutput, FileError> {
        let answer_path = spec
            .argv
            .iter()
            .position(|arg| arg == "-o")
            .and_then(|i| spec.argv.get(i + 1))
            .cloned()
            .ok_or_else(|| FileError::Io("no -o".to_string()))?;
        std::fs::write(answer_path, self.answer.clone())
            .map_err(|e| FileError::Io(format!("answer: {e}")))?;
        *self.recorded.lock().unwrap() = Some(Recorded {
            argv: spec.argv.clone(),
            stdin: String::from_utf8_lossy(&spec.stdin).into_owned(),
        });
        Ok(ProcessOutput {
            code: Some(self.code),
            stdout: Vec::new(),
            stderr: self.stderr.clone(),
            timed_out: false,
        })
    }
}

/// A test work directory, removed at the end.
struct WorkDir(std::path::PathBuf);

impl WorkDir {
    fn new(tag: &str) -> Self {
        let dir = std::env::temp_dir().join(format!(
            "letopis-codex-search-{tag}-{}",
            uuid::Uuid::now_v7().simple()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }
}

impl Drop for WorkDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn settings(work_dir: std::path::PathBuf) -> CodexSearchSettings {
    CodexSearchSettings {
        name: "codex-search".into(),
        binary: "codex".into(),
        model: None,
        timeout_secs: 5,
        work_dir,
    }
}

/// The search runs `codex exec` with the built-in web search on, and the JSON array
/// answer becomes results. The call folder is gone afterwards.
#[tokio::test]
async fn the_builtin_search_runs_and_parses_its_results() {
    let work = WorkDir::new("ok");
    let fake = Arc::new(FakeCodex {
        answer: r#"[{"title": "GoPasta — closing time", "url": "https://gopasta.example/hours", "snippet": "Open until 22:00."}]"#.to_string(),
        code: 0,
        stderr: Vec::new(),
        recorded: Mutex::new(None),
    });
    let search = CodexSearch::new(settings(work.0.clone()), fake.clone());

    let results = search.search("GoPasta closing time").await.unwrap();

    assert_eq!(results.len(), 1);
    assert_eq!(results[0].url, "https://gopasta.example/hours");
    assert_eq!(search.backend(), SearchBackendKind::Provider);
    assert_eq!(search.name(), "codex-search");
    let recorded = fake.recorded.lock().unwrap().clone().expect("the run");
    assert!(
        recorded.argv.contains(&"web_search=\"live\"".to_string()),
        "the built-in web search is on: {:?}",
        recorded.argv
    );
    assert!(recorded.argv.contains(&"exec".to_string()));
    assert!(recorded.argv.contains(&"--ephemeral".to_string()));
    assert!(
        recorded.stdin.contains("GoPasta closing time"),
        "the query reaches the CLI: {}",
        recorded.stdin
    );
    // The call folder (and with it the query) never stays behind.
    let leftovers: Vec<_> = std::fs::read_dir(&work.0)
        .unwrap()
        .filter_map(|entry| entry.ok())
        .collect();
    assert!(
        leftovers.is_empty(),
        "the call folder was removed: {leftovers:?}"
    );
}

/// A failing CLI run is an unavailable error; a malformed answer is a bad response.
#[tokio::test]
async fn failures_are_typed() {
    let work = WorkDir::new("fail");
    let fake = Arc::new(FakeCodex {
        answer: String::new(),
        code: 1,
        stderr: b"quota exhausted".to_vec(),
        recorded: Mutex::new(None),
    });
    let search = CodexSearch::new(settings(work.0.clone()), fake);
    let err = search.search("anything").await.unwrap_err();
    assert!(matches!(err, WebSearchError::Unavailable(_)), "got {err:?}");

    let work2 = WorkDir::new("bad");
    let fake2 = Arc::new(FakeCodex {
        answer: "no array here".to_string(),
        code: 0,
        stderr: Vec::new(),
        recorded: Mutex::new(None),
    });
    let search2 = CodexSearch::new(settings(work2.0.clone()), fake2);
    assert!(matches!(
        search2.search("anything").await,
        Err(WebSearchError::BadResponse(_))
    ));
}
