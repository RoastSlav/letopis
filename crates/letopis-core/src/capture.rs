//! Captures: messages as they arrived (Principles 1 and 2).

use crate::ids::CaptureId;
use crate::item::Sensitivity;
use crate::web_page::LinkPage;
use jiff::Timestamp;
use serde::{Deserialize, Serialize};

/// Where a capture came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CaptureSource {
    /// A Discord message.
    Discord,
    /// A Telegram message.
    Telegram,
    /// The command line.
    Cli,
    /// An import of old history (a channel).
    Import,
    /// The user's own words, sent by an assistant app over the API.
    Api,
    /// An assistant app's own note about the user (its conclusion, not the user's words).
    ApiNote,
    /// A plugin's capture (its manifest says how sensitive it is).
    Plugin,
    /// A message typed or spoken in the web chat or the desktop helper.
    App,
}

/// What a capture contains.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CaptureKind {
    /// Typed text (possibly with links).
    Text,
    /// A voice note.
    Voice,
    /// One or more images, maybe with text.
    Image,
}

/// Where processing stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CaptureStatus {
    /// Saved, not processed yet.
    Pending,
    /// Transcribed, images described, links fetched.
    Enriched,
    /// The quick pass filed it.
    Filed,
    /// The check step looked at the filing.
    Checked,
    /// Processing failed; `error` says why. Retried by the job queue.
    Failed,
}

/// A stored file (audio, image), addressed by the SHA-256 of its bytes.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FileRef {
    /// Lowercase hex SHA-256 of the bytes.
    pub sha256: String,
    /// MIME type, like `audio/ogg` or `image/png`.
    pub mime: String,
    /// The original file name, when there was one.
    pub name: Option<String>,
    /// Size in bytes.
    pub bytes: u64,
    /// Duration in seconds, when the source provides it (Discord voice notes).
    #[serde(default)]
    pub duration_secs: Option<f64>,
}

impl FileRef {
    /// Whether this is audio.
    pub fn is_audio(&self) -> bool {
        self.mime.starts_with("audio/")
    }

    /// Whether this is an image.
    pub fn is_image(&self) -> bool {
        self.mime.starts_with("image/")
    }
}

/// What the vision model saw in one image.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImageNote {
    /// The image.
    pub sha256: String,
    /// A short factual description (at most ~80 words).
    pub description: String,
}

/// Text read from an attached document (a text file the user sent).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DocumentText {
    /// The file name, when there was one.
    pub name: Option<String>,
    /// MIME type, like `text/markdown`.
    pub mime: String,
    /// The file's text, decoded as UTF-8 and capped.
    pub text: String,
    /// Lowercase hex SHA-256 of the source file bytes.
    #[serde(default)]
    pub sha256: String,
}

/// A capture to save. Everything here is kept exactly as it came.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NewCapture {
    /// Where it came from.
    pub source: CaptureSource,
    /// What it contains.
    pub kind: CaptureKind,
    /// Exactly what was typed. Empty for a bare voice note or image.
    pub raw_text: String,
    /// Attached audio and images, already in the file store.
    pub files: Vec<FileRef>,
    /// When it was said (for imports, the original time).
    pub said_at: Timestamp,
    /// The chat channel or conversation it belongs to, when there is one.
    pub channel: Option<String>,
    /// For imports: where it was imported from, in words ("Discord #home-lab").
    pub imported_from: Option<String>,
    /// May it leave local processing.
    pub sensitivity: Sensitivity,
}

/// What enrichment added to a capture. Raw text and files never change.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Enrichment {
    /// The voice note's transcript.
    pub transcript: Option<String>,
    /// Pages fetched for the links in the message.
    pub pages: Vec<LinkPage>,
    /// What each image shows.
    pub images: Vec<ImageNote>,
    /// Text read from attached documents (text files), capped per file and per capture.
    #[serde(default)]
    pub documents: Vec<DocumentText>,
}

/// A stored capture.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Capture {
    /// Its id.
    pub id: CaptureId,
    /// What was saved.
    pub input: NewCapture,
    /// What enrichment added.
    pub enrichment: Enrichment,
    /// Where processing stands.
    pub status: CaptureStatus,
    /// The last processing error, when status is `Failed`.
    pub error: Option<String>,
    /// When it was saved.
    pub saved_at: Timestamp,
    /// When processing last finished.
    pub processed_at: Option<Timestamp>,
}

impl NewCapture {
    /// The chat channel a reply to this capture goes to. Only chat sources have one: every other
    /// source (command line, imports, API clients) gets no receipt, answer or check message,
    /// even when `channel` names a conversation. A new source must choose here.
    pub fn reply_channel(&self) -> Option<&str> {
        match self.source {
            CaptureSource::Discord | CaptureSource::Telegram | CaptureSource::App => {
                self.channel.as_deref()
            }
            CaptureSource::Cli
            | CaptureSource::Import
            | CaptureSource::Api
            | CaptureSource::ApiNote
            | CaptureSource::Plugin => None,
        }
    }
}

impl Capture {
    /// The chat channel a reply goes to, see [`NewCapture::reply_channel`].
    pub fn reply_channel(&self) -> Option<&str> {
        self.input.reply_channel()
    }

    /// The text the model should read: the transcript for voice notes, otherwise the typed text,
    /// followed by image descriptions and attached document text.
    pub fn text_for_model(&self) -> String {
        let mut out = match (&self.enrichment.transcript, self.input.raw_text.trim()) {
            (Some(t), "") => t.clone(),
            (Some(t), typed) => format!("{typed}\n{t}"),
            (None, typed) => typed.to_string(),
        };
        for (i, img) in self.enrichment.images.iter().enumerate() {
            if !out.is_empty() {
                out.push('\n');
            }
            out.push_str(&format!("[image {}: {}]", i + 1, img.description));
        }
        for doc in &self.enrichment.documents {
            if !out.is_empty() {
                out.push('\n');
            }
            let name = doc.name.as_deref().unwrap_or("document");
            out.push_str(&format!("[file {name}]\n{}", doc.text));
        }
        out
    }

    /// The text used for search and embedding: the typed text plus transcript only,
    /// without attached document contents or image descriptions.
    pub fn text_for_search(&self) -> String {
        match (&self.enrichment.transcript, self.input.raw_text.trim()) {
            (Some(t), "") => t.clone(),
            (Some(t), typed) => format!("{typed}\n{t}"),
            (None, typed) => typed.to_string(),
        }
    }
}

/// The unique key of the `process_capture` job queued for a capture:
/// `capture:<id>`. The queue's own key check only covers unfinished jobs;
/// [`crate::ports::JobQueue::seen`] covers every state, finished ones included.
pub fn capture_job_key(capture: CaptureId) -> String {
    format!("capture:{capture}")
}

/// The `kv` key of the note listing the source turns a capture was joined from
/// (an assistant session's owner messages): `api:session-turns:<id>`. A
/// sensitive filing raises those turns; the filing drops the note once done.
pub fn source_turns_key(capture: CaptureId) -> String {
    format!("api:session-turns:{capture}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ids::CaptureId;
    use jiff::Timestamp;

    fn capture_with_docs(docs: Vec<DocumentText>) -> Capture {
        Capture {
            id: CaptureId::new(),
            input: NewCapture {
                source: CaptureSource::Discord,
                kind: CaptureKind::Text,
                raw_text: "see attached".to_string(),
                files: Vec::new(),
                said_at: Timestamp::UNIX_EPOCH,
                channel: None,
                imported_from: None,
                sensitivity: Sensitivity::Normal,
            },
            enrichment: Enrichment {
                documents: docs,
                ..Enrichment::default()
            },
            status: CaptureStatus::Enriched,
            error: None,
            saved_at: Timestamp::UNIX_EPOCH,
            processed_at: None,
        }
    }

    /// The web chat is a chat source: its receipt and answer go back to its channel.
    #[test]
    fn an_app_capture_replies_to_its_channel() {
        let input = NewCapture {
            source: CaptureSource::App,
            kind: CaptureKind::Text,
            raw_text: "hi".to_string(),
            files: Vec::new(),
            said_at: Timestamp::UNIX_EPOCH,
            channel: Some("app:owner".to_string()),
            imported_from: None,
            sensitivity: Sensitivity::Normal,
        };
        assert_eq!(input.reply_channel(), Some("app:owner"));
    }

    #[test]
    fn text_for_model_includes_document_text() {
        let capture = capture_with_docs(vec![DocumentText {
            name: Some("README.md".to_string()),
            mime: "text/markdown".to_string(),
            text: "# kavl.zz\nA ferry finder.".to_string(),
            sha256: String::new(),
        }]);
        let text = capture.text_for_model();
        assert!(text.contains("[file README.md]"), "{text}");
        assert!(text.contains("# kavl.zz\nA ferry finder."), "{text}");
    }

    #[test]
    fn old_enrichment_json_without_documents_deserializes() {
        let json = r#"{"transcript":null,"pages":[],"images":[]}"#;
        let enrichment: Enrichment = serde_json::from_str(json).unwrap();
        assert!(enrichment.documents.is_empty());
        assert!(enrichment.transcript.is_none());
    }
}
