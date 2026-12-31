//! Speech-to-text: a voice note becomes a real 16 kHz mono WAV file through the
//! [`ProcessExecutor`], then goes to an OpenAI-style `/audio/transcriptions` endpoint.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use letopis_core::{
    error::ModelError,
    model::TranscribeHint,
    ports::{ProcessExecutor, ProcessSpec, Transcriber},
};
use serde_json::Value;
use uuid::Uuid;

use crate::text::{extension_of, head};

/// How long ffmpeg may take to convert one voice note.
const CONVERT_TIMEOUT_SECS: u64 = 120;
/// How long the speech server may take to transcribe one file.
const TRANSCRIBE_TIMEOUT_SECS: u64 = 600;

/// Converts voice notes with ffmpeg, then posts them for transcription.
pub struct HttpTranscriber {
    url: String,
    model: String,
    api_key: Option<String>,
    executor: Arc<dyn ProcessExecutor>,
    work_dir: PathBuf,
    client: reqwest::Client,
}

impl HttpTranscriber {
    /// New transcriber. `url` is the full endpoint (the `[speech] url` of the config);
    /// `work_dir` holds the short-lived input and WAV files.
    pub fn new(
        url: String,
        model: String,
        api_key: Option<String>,
        executor: Arc<dyn ProcessExecutor>,
        work_dir: PathBuf,
    ) -> Result<Self, ModelError> {
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(TRANSCRIBE_TIMEOUT_SECS))
            .build()
            .map_err(|e| ModelError::Call(format!("http client: {e}")))?;
        Ok(Self {
            url,
            model,
            api_key,
            executor,
            work_dir,
            client,
        })
    }

    /// Runs ffmpeg to a real 16 kHz mono WAV file and reads it back — a piped WAV has no
    /// length in its header and the speech server rejects it. Whatever happens (a timeout,
    /// a failure, an answer), both temp files are removed before returning, so a failed
    /// conversion never leaves a voice note on disk.
    async fn convert_to_wav(&self, input: &Path, output: &Path) -> Result<Vec<u8>, ModelError> {
        let outcome: Result<Vec<u8>, ModelError> = async {
            let converted = self
                .executor
                .run(ProcessSpec {
                    argv: vec![
                        "ffmpeg".into(),
                        "-nostdin".into(),
                        "-loglevel".into(),
                        "error".into(),
                        "-i".into(),
                        input.to_string_lossy().into_owned(),
                        "-ar".into(),
                        "16000".into(),
                        "-ac".into(),
                        "1".into(),
                        output.to_string_lossy().into_owned(),
                    ],
                    stdin: Vec::new(),
                    cwd: None,
                    timeout_secs: CONVERT_TIMEOUT_SECS,
                    max_output: 64 * 1024,
                })
                .await
                .map_err(|e| ModelError::Call(format!("ffmpeg: {e}")))?;
            if converted.timed_out {
                return Err(ModelError::Call("ffmpeg timed out".to_string()));
            }
            if converted.code != Some(0) {
                let detail = String::from_utf8_lossy(&converted.stderr);
                return Err(ModelError::Call(format!(
                    "ffmpeg exited with {:?}: {}",
                    converted.code,
                    head(&detail)
                )));
            }
            tokio::fs::read(output)
                .await
                .map_err(|e| io(format!("read wav: {e}")))
        }
        .await;
        self.remove_temp(input, output).await;
        outcome
    }

    /// Removes both temp files. A file that was never made (ffmpeg failing means there
    /// is no WAV) is not a problem; anything else is worth a warning.
    async fn remove_temp(&self, input: &Path, output: &Path) {
        for path in [input, output] {
            match tokio::fs::remove_file(path).await {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => {
                    tracing::warn!(path = %path.display(), error = %e, "temp file left behind")
                }
            }
        }
    }
}

#[async_trait]
impl Transcriber for HttpTranscriber {
    /// Converts the audio to 16 kHz mono WAV and posts it; the transcript is trimmed.
    async fn transcribe(
        &self,
        audio: &[u8],
        mime: &str,
        hint: &TranscribeHint,
    ) -> Result<String, ModelError> {
        tokio::fs::create_dir_all(&self.work_dir)
            .await
            .map_err(|e| io(format!("work dir: {e}")))?;
        let id = Uuid::now_v7().simple().to_string();
        let input = self.work_dir.join(format!("{id}.{}", extension_of(mime)));
        // Its own name, so a WAV input does not collide with the output.
        let output = self.work_dir.join(format!("{id}.16k.wav"));
        if let Err(e) = tokio::fs::write(&input, audio).await {
            // A partially written input must not stay behind either.
            self.remove_temp(&input, &output).await;
            return Err(io(format!("write input: {e}")));
        }
        let wav = self.convert_to_wav(&input, &output).await?;

        let mut form = reqwest::multipart::Form::new()
            .text("model", self.model.clone())
            .part(
                "file",
                reqwest::multipart::Part::bytes(wav)
                    .file_name("note.wav")
                    .mime_str("audio/wav")
                    .map_err(|e| ModelError::Call(e.to_string()))?,
            );
        if let Some(language) = &hint.language {
            form = form.text("language", language.clone());
        }
        if !hint.vocabulary.is_empty() {
            // Names to spell right, so the model hears "Bayun" and not "bison".
            form = form.text("prompt", hint.vocabulary.join(", "));
        }

        let mut request = self.client.post(&self.url).multipart(form);
        if let Some(key) = &self.api_key {
            request = request.bearer_auth(key);
        }
        let response = request
            .send()
            .await
            .map_err(|e| ModelError::Call(e.to_string()))?;
        let status = response.status();
        if !status.is_success() {
            let detail = response.text().await.unwrap_or_default();
            return Err(ModelError::Call(format!(
                "transcription HTTP {status}: {}",
                head(&detail)
            )));
        }
        let value: Value = response
            .json()
            .await
            .map_err(|e| ModelError::BadResponse(format!("body: {e}")))?;
        let text = value["text"]
            .as_str()
            .ok_or_else(|| ModelError::BadResponse("no text in the response".to_string()))?;
        Ok(text.trim().to_string())
    }
}

fn io(message: String) -> ModelError {
    ModelError::Call(format!("file: {message}"))
}
