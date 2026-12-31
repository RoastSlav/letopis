//! The transcriber: a fake executor "converts" the audio, a mock server transcribes it.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "integration tests: clippy.toml's allow-unwrap-in-tests does not cover tests/ helpers"
)]

use std::path::PathBuf;
use std::sync::Arc;

use async_trait::async_trait;
use letopis_core::error::{FileError, ModelError};
use letopis_core::model::TranscribeHint;
use letopis_core::ports::{ProcessExecutor, ProcessOutput, ProcessSpec, Transcriber};
use letopis_llm::{HttpTranscriber, ring_provider};
use serde_json::json;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

/// Stands in for ffmpeg: writes a few bytes to the output path (the last argv) and
/// reports success.
struct FakeExecutor;

#[async_trait]
impl ProcessExecutor for FakeExecutor {
    async fn run(&self, spec: ProcessSpec) -> Result<ProcessOutput, FileError> {
        let output = spec
            .argv
            .last()
            .cloned()
            .ok_or_else(|| FileError::Io("no argv".to_string()))?;
        std::fs::write(PathBuf::from(output), b"RIFFfakeWAVEnoise")
            .map_err(|e| FileError::Io(e.to_string()))?;
        Ok(ProcessOutput {
            code: Some(0),
            stdout: Vec::new(),
            stderr: Vec::new(),
            timed_out: false,
        })
    }
}

/// The multipart request carries model, language and vocabulary prompt; the transcript
/// comes back trimmed; both temp files are cleaned up.
#[tokio::test]
async fn transcribes_with_hints_and_trims() {
    ring_provider();

    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v3/audio/transcriptions"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "text": "  Здравей, bayun \n"
        })))
        .mount(&server)
        .await;

    let work = std::env::temp_dir().join(format!("letopis-test-{}", uuid::Uuid::now_v7()));
    let transcriber = HttpTranscriber::new(
        format!("{}/v3/audio/transcriptions", server.uri()),
        "whisper-large-v3-turbo".into(),
        None,
        Arc::new(FakeExecutor),
        work.clone(),
    )
    .unwrap();
    let hint = TranscribeHint {
        language: Some("bg".into()),
        vocabulary: vec!["Ivo".into(), "Bayun".into()],
    };
    let result = transcriber
        .transcribe(b"fake-ogg-bytes", "audio/ogg", &hint)
        .await;
    // The requests are taken and the server dropped before the result's own
    // unwrap and the asserts can panic.
    let requests = server.received_requests().await.unwrap();
    drop(server);
    let text = result.unwrap();
    assert_eq!(text, "Здравей, bayun");

    assert_eq!(requests.len(), 1);
    let body = String::from_utf8_lossy(&requests[0].body).to_string();
    assert!(body.contains(r#"name="model""#));
    assert!(body.contains("whisper-large-v3-turbo"));
    assert!(body.contains(r#"name="language""#));
    assert!(body.contains("bg"));
    assert!(body.contains(r#"name="prompt""#));
    assert!(body.contains("Ivo, Bayun"));
    assert!(body.contains(r#"filename="note.wav""#));

    // Both the input and the converted WAV are gone.
    let left = std::fs::read_dir(&work).unwrap().count();
    assert_eq!(left, 0, "temp files should be cleaned up");
    std::fs::remove_dir(&work).unwrap();
}

/// Stands in for ffmpeg failing: exits non-zero with a message, writes nothing.
struct FailingExecutor;

#[async_trait]
impl ProcessExecutor for FailingExecutor {
    async fn run(&self, _spec: ProcessSpec) -> Result<ProcessOutput, FileError> {
        Ok(ProcessOutput {
            code: Some(1),
            stdout: Vec::new(),
            stderr: b"Invalid data found when processing input".to_vec(),
            timed_out: false,
        })
    }
}

/// Stands in for ffmpeg hanging: the executor reports a timeout, writes nothing.
struct TimingOutExecutor;

#[async_trait]
impl ProcessExecutor for TimingOutExecutor {
    async fn run(&self, _spec: ProcessSpec) -> Result<ProcessOutput, FileError> {
        Ok(ProcessOutput {
            code: None,
            stdout: Vec::new(),
            stderr: Vec::new(),
            timed_out: true,
        })
    }
}

/// A failed or timed-out conversion still removes the voice note: nothing piles up on
/// disk, and the error says what happened.
#[tokio::test]
async fn a_failed_conversion_leaves_nothing_behind() {
    ring_provider();

    let executors: Vec<Arc<dyn ProcessExecutor>> =
        vec![Arc::new(FailingExecutor), Arc::new(TimingOutExecutor)];
    for executor in executors {
        let work = std::env::temp_dir().join(format!("letopis-test-{}", uuid::Uuid::now_v7()));
        let transcriber = HttpTranscriber::new(
            "http://127.0.0.1:9/transcriptions".into(),
            "whisper".into(),
            None,
            executor,
            work.clone(),
        )
        .unwrap();
        let error = transcriber
            .transcribe(b"fake-ogg-bytes", "audio/ogg", &TranscribeHint::default())
            .await
            .unwrap_err();
        assert!(matches!(error, ModelError::Call(_)));
        assert_eq!(
            std::fs::read_dir(&work).unwrap().count(),
            0,
            "a failed conversion must not leave the voice note behind"
        );
        std::fs::remove_dir(&work).unwrap();
    }
}

/// Without a language hint or vocabulary, those fields are simply absent.
#[tokio::test]
async fn without_hints_the_request_is_smaller() {
    ring_provider();

    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v3/audio/transcriptions"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "text": "hi" })))
        .mount(&server)
        .await;

    let work = std::env::temp_dir().join(format!("letopis-test-{}", uuid::Uuid::now_v7()));
    let transcriber = HttpTranscriber::new(
        format!("{}/v3/audio/transcriptions", server.uri()),
        "whisper".into(),
        None,
        Arc::new(FakeExecutor),
        work.clone(),
    )
    .unwrap();
    let result = transcriber
        .transcribe(b"fake", "audio/wav", &TranscribeHint::default())
        .await;
    // The requests are taken and the server dropped before the result's own
    // unwrap and the asserts can panic.
    let requests = server.received_requests().await.unwrap();
    drop(server);
    let text = result.unwrap();
    assert_eq!(text, "hi");

    let body = String::from_utf8_lossy(&requests[0].body).to_string();
    assert!(!body.contains(r#"name="language""#));
    assert!(!body.contains(r#"name="prompt""#));
    std::fs::remove_dir(&work).unwrap();
}
