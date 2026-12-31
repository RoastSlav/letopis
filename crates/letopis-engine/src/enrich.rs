//! Enrichment: the first step of `process_capture`. Transcribes audio,
//! describes images and fetches the links in the text. A failure in one part is recorded
//! in the capture's `error` and never stops the others; retrying is the job's decision.

use crate::deps::Deps;
use crate::error::EngineError;
use crate::links::find_urls;
use jiff::SignedDuration;
use letopis_core::capture::{Capture, CaptureStatus, DocumentText, Enrichment, FileRef, ImageNote};
use letopis_core::error::StoreError;
use letopis_core::ids::{CaptureId, ItemId};
use letopis_core::item::{Item, ItemKind, Sensitivity};
use letopis_core::job::{CapturePayload, JobKind, NewJob};
use letopis_core::model::{ImageInput, ModelRequest, Role, TranscribeHint};
use letopis_core::ports::ItemQuery;
use letopis_core::prefs::VocabularyEntry;
use letopis_core::web_page::LinkPage;
use std::collections::HashMap;

/// The vision prompt (ARCHITECTURE.md §7).
const DESCRIBE_IMAGE: &str = include_str!("../prompts/describe_image.md");
/// At most this many links are fetched per capture.
const MAX_URLS: usize = 5;
/// At most this many vocabulary words go into the transcription hint.
const MAX_VOCABULARY: usize = 50;
/// At most this many item names are seeded into the transcription hint.
const MAX_NAME_HINTS: usize = 30;
/// How many project/person/intention items the hint scan reads, newest first:
/// a bounded read, not every live item, on every voice message.
const NAME_HINT_SCAN: u32 = 200;
/// The transcription hint's whole vocabulary, in characters: the
/// transcriber sends it as one prompt and Whisper keeps the end of it, so the user's
/// word fixes ride last and survive the cap.
const HINT_CAP: usize = 600;
/// Image descriptions are cut to this many characters.
const MAX_DESCRIPTION_CHARS: usize = 600;
/// Most characters kept from one attached text document, so a big README does
/// not flood the prompt (the gist is what matters).
const MAX_DOCUMENT_CHARS: usize = 12_000;
/// Most characters kept from all attached text documents of one capture together.
const MAX_DOCUMENT_TOTAL_CHARS: usize = 24_000;

/// Whether a file's mime type is textual and should be read as a document.
/// Structural: any `text/*`, plus a few application types that carry text.
fn is_text_document(mime: &str) -> bool {
    let base = mime
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    base.starts_with("text/")
        || matches!(
            base.as_str(),
            "application/json" | "application/xml" | "application/x-yaml"
        )
}

/// Fills the `Enrichment` of a saved capture: transcript, image descriptions, link pages.
pub struct Enricher {
    deps: Deps,
}

impl Enricher {
    /// An enricher over `deps`.
    pub fn new(deps: Deps) -> Self {
        Self { deps }
    }

    /// Enriches the capture with id `id`, stores the result and sets its status to
    /// `Enriched`. Returns the stored enrichment. A part that fails (transcription, an
    /// image description) is recorded in the capture's `error` and does not stop the
    /// others; a link that fails to fetch is data (`LinkPage::Failed`), not an error.
    ///
    /// # Errors
    ///
    /// [`EngineError::Store`] with `NotFound` when the capture does not exist, or any
    /// store failure while reading or writing.
    pub async fn enrich(&self, id: CaptureId) -> Result<Enrichment, EngineError> {
        let capture = self
            .deps
            .store
            .capture(id)
            .await?
            .ok_or_else(|| EngineError::Store(StoreError::NotFound(format!("capture {id}"))))?;
        let mut problems: Vec<String> = Vec::new();
        let mut enrichment = Enrichment::default();
        // An image whose description failed gets its own retry job, after
        // the enrichment is stored: the capture is filed without it, not dropped.
        let mut descriptions_failed = false;

        if let Some(audio) = capture.input.files.iter().find(|f| f.is_audio())
            && let Some(transcript) = self.transcribe(audio, &mut problems).await
        {
            enrichment.transcript = Some(transcript);
        }
        for image in capture.input.files.iter().filter(|f| f.is_image()) {
            match self.describe(&capture, image).await {
                Ok(note) => enrichment.images.push(note),
                Err(e) => {
                    problems.push(format!("image description failed: {e}"));
                    descriptions_failed = true;
                }
            }
        }

        enrichment.documents = self.read_documents(&capture, &mut problems).await;

        // Links in the typed text plus the transcript, in order, at most `MAX_URLS`.
        let mut text = capture.input.raw_text.clone();
        if let Some(transcript) = &enrichment.transcript {
            text.push('\n');
            text.push_str(transcript);
        }
        for url in find_urls(&text).into_iter().take(MAX_URLS) {
            enrichment
                .pages
                .push(match self.deps.fetcher.fetch(&url).await {
                    Ok(page) => LinkPage::Fetched(page),
                    Err(error) => LinkPage::Failed {
                        url: url.clone(),
                        error,
                    },
                });
        }

        self.deps.store.set_enrichment(id, &enrichment).await?;
        // The retry is queued right after the enrichment is stored, before the
        // status write: the job must exist as soon as the enrichment is, so a
        // failing `set_capture_status` must not lose it — without the job nothing
        // ever comes back for the image.
        if descriptions_failed {
            self.queue_image_retry(id).await;
        }
        let error = if problems.is_empty() {
            None
        } else {
            Some(problems.join("; "))
        };
        self.deps
            .store
            .set_capture_status(id, CaptureStatus::Enriched, error, self.deps.clock.now())
            .await?;
        Ok(enrichment)
    }

    /// Queues the `describe_images` retry for `id`: at most one per capture
    /// (`describe:<id>`), an hour out, five attempts. A failure is logged, not
    /// fatal — the enrichment is stored either way. No owner text goes into the
    /// log line: the capture's id and the error are all there is.
    async fn queue_image_retry(&self, id: CaptureId) {
        let now = self.deps.clock.now();
        let run_at = now
            .checked_add(SignedDuration::from_hours(1))
            .unwrap_or(now);
        let payload = match serde_json::to_value(CapturePayload {
            capture: id,
            source: None,
        }) {
            Ok(value) => value,
            Err(e) => {
                tracing::warn!(error = %e, capture = %id, "could not build the image retry payload");
                return;
            }
        };
        if let Err(e) = self
            .deps
            .store
            .enqueue(NewJob {
                kind: JobKind::describe_images(),
                payload,
                run_at,
                unique_key: Some(format!("describe:{id}")),
                max_attempts: 5,
            })
            .await
        {
            tracing::warn!(error = %e, capture = %id, "could not queue the image description retry");
        }
    }

    /// The transcript of one audio file with the vocabulary applied, or `None` when the
    /// part failed; the failure goes into `problems`.
    async fn transcribe(&self, file: &FileRef, problems: &mut Vec<String>) -> Option<String> {
        let audio = match self.deps.files.get(&file.sha256).await {
            Ok(bytes) => bytes,
            Err(e) => {
                problems.push(format!("transcription failed: {e}"));
                return None;
            }
        };
        let vocabulary = match self.deps.store.vocabulary().await {
            Ok(entries) => entries,
            Err(e) => {
                problems.push(format!("vocabulary unavailable: {e}"));
                Vec::new()
            }
        };
        // The hint is seeded with the names of projects, people
        // and intentions from the items too — voice transcripts mishear names.
        // The user's word fixes ride last (Whisper keeps the end of the prompt) and
        // survive the whole-hint cap.
        let names = self.name_hints().await;
        let word_fixes: Vec<String> = vocabulary
            .iter()
            .take(MAX_VOCABULARY)
            .map(|entry| entry.right.clone())
            .collect();
        let hint = TranscribeHint {
            language: None,
            vocabulary: hint_vocabulary(names, word_fixes),
        };
        let transcript = match self
            .deps
            .transcriber
            .transcribe(&audio, &file.mime, &hint)
            .await
        {
            Ok(text) => text,
            Err(e) => {
                problems.push(format!("transcription failed: {e}"));
                return None;
            }
        };
        Some(apply_vocabulary(&transcript, &vocabulary))
    }

    /// Reads attached text documents (README, notes) as enrichment documents.
    /// Non-text mimes and unreadable files are skipped; failures are recorded.
    async fn read_documents(
        &self,
        capture: &Capture,
        problems: &mut Vec<String>,
    ) -> Vec<DocumentText> {
        let mut out = Vec::new();
        let mut total = 0usize;
        for file in &capture.input.files {
            if !is_text_document(&file.mime) {
                continue;
            }
            let bytes = match self.deps.files.get(&file.sha256).await {
                Ok(bytes) => bytes,
                Err(e) => {
                    problems.push(format!("document read failed: {e}"));
                    continue;
                }
            };
            let text = String::from_utf8_lossy(&bytes);
            let remaining = MAX_DOCUMENT_TOTAL_CHARS.saturating_sub(total);
            if remaining == 0 {
                break;
            }
            let cap = MAX_DOCUMENT_CHARS.min(remaining);
            let cut: String = text.chars().take(cap).collect();
            if cut.is_empty() {
                continue;
            }
            total += cut.chars().count();
            out.push(DocumentText {
                name: file.name.clone(),
                mime: file.mime.clone(),
                text: cut,
                sha256: file.sha256.clone(),
            });
        }
        out
    }

    /// The item names seeded into the transcription hint: the
    /// titles of the live `Normal` **projects, people and intentions** — the bounded
    /// scan reads at most [`NAME_HINT_SCAN`] of them, newest first, so a voice message
    /// never reads the whole store. Most used first (mentions, then newest), titles
    /// carrying an `@` or a URL dropped as noise, at most [`MAX_NAME_HINTS`]. The STT
    /// endpoint may be external, so a `Sensitive` item's name never leaves; a store
    /// failure is logged and seeds nothing.
    async fn name_hints(&self) -> Vec<String> {
        let items = match self
            .deps
            .store
            .list_items(&ItemQuery {
                kinds: vec![ItemKind::Project, ItemKind::Person, ItemKind::Intention],
                limit: NAME_HINT_SCAN,
                ..ItemQuery::default()
            })
            .await
        {
            Ok(items) => items,
            Err(e) => {
                tracing::warn!(error = %e, "could not read item names for the transcription hint");
                return Vec::new();
            }
        };
        let normal: Vec<&Item> = items
            .iter()
            .filter(|item| item.sensitivity == Sensitivity::Normal)
            .collect();
        if normal.is_empty() {
            return Vec::new();
        }
        let ids: Vec<ItemId> = normal.iter().map(|item| item.id).collect();
        let stats = match self.deps.store.mention_stats(&ids).await {
            Ok(stats) => stats,
            Err(e) => {
                tracing::warn!(error = %e, "could not read mention counts for the transcription hint");
                Vec::new()
            }
        };
        // The counts in a map: one lookup per item, not a scan per item.
        let counts: HashMap<ItemId, u32> = stats
            .into_iter()
            .map(|stat| (stat.item, stat.count))
            .collect();
        let mut ranked: Vec<(&Item, u32)> = normal
            .into_iter()
            .map(|item| (item, counts.get(&item.id).copied().unwrap_or(0)))
            .collect();
        // Most used first; ties by newest.
        ranked.sort_by(|a, b| {
            b.1.cmp(&a.1)
                .then_with(|| b.0.updated_at.cmp(&a.0.updated_at))
        });
        ranked
            .into_iter()
            .map(|(item, _)| item.title.clone())
            // A title carrying an @ or a URL is noise for an STT hint.
            .filter(|title| !is_hint_noise(title))
            .take(MAX_NAME_HINTS)
            .collect()
    }

    /// One `Role::Vision` call for one image file: the prompt, the capture's raw text
    /// (or "(no text)"), the image bytes at the capture's sensitivity. The
    /// `describe_images` retry calls it too, at the capture's current sensitivity.
    pub(crate) async fn describe(
        &self,
        capture: &Capture,
        file: &FileRef,
    ) -> Result<ImageNote, EngineError> {
        let bytes = self
            .deps
            .files
            .get(&file.sha256)
            .await
            .map_err(EngineError::File)?;
        let user = if capture.input.raw_text.trim().is_empty() {
            "(no text)".to_string()
        } else {
            capture.input.raw_text.clone()
        };
        let request = ModelRequest {
            role: Role::Vision,
            system: DESCRIBE_IMAGE.to_string(),
            user,
            images: vec![ImageInput {
                mime: file.mime.clone(),
                bytes,
            }],
            json: false,
            reasoning: false,
            sensitivity: capture.input.sensitivity,
        };
        let response = self
            .deps
            .models
            .complete(request)
            .await
            .map_err(EngineError::Model)?;
        Ok(ImageNote {
            sha256: file.sha256.clone(),
            description: trim_description(&response.text),
        })
    }
}

/// Every vocabulary entry applied in order, so later entries fix what earlier ones left.
fn apply_vocabulary(text: &str, vocabulary: &[VocabularyEntry]) -> String {
    let mut out = text.to_string();
    for entry in vocabulary {
        if let Some(fixed) = entry.apply(&out) {
            out = fixed;
        }
    }
    out
}

/// The description trimmed and cut to [`MAX_DESCRIPTION_CHARS`] characters (not bytes).
fn trim_description(text: &str) -> String {
    text.trim().chars().take(MAX_DESCRIPTION_CHARS).collect()
}

/// Whether a title is noise for an STT hint: it carries an `@` (a
/// handle or an e-mail) or a URL. A URL is `://` or `www.`,
/// not the bare substring "http" — "HTTP server" is a name the user says aloud and
/// stays, while a real link is mangled by Whisper and dropped.
fn is_hint_noise(title: &str) -> bool {
    title.contains('@') || title.contains("://") || title.contains("www.")
}

/// The transcription hint's vocabulary, capped whole: the item names
/// first (most used first), the user's word fixes last — Whisper keeps the end of the
/// prompt, and the user's own corrections are the names most worth spelling right.
/// Past [`HINT_CAP`] characters the least-used names are dropped from the end of the
/// names, so the word fixes always survive the cap. The joined length is computed
/// once and adjusted per dropped name: the name's characters, plus the ", " that
/// goes with it while any name or word fix remains after it.
fn hint_vocabulary(mut names: Vec<String>, word_fixes: Vec<String>) -> Vec<String> {
    let mut total = hint_chars(&names, &word_fixes);
    while total > HINT_CAP
        && let Some(name) = names.pop()
    {
        total = total.saturating_sub(name.chars().count());
        if !(names.is_empty() && word_fixes.is_empty()) {
            total = total.saturating_sub(2);
        }
    }
    let mut out = names;
    out.extend(word_fixes);
    out
}

/// The joined length of the hint — names then word fixes, ", "-separated, as the
/// transcriber sends it — in characters.
fn hint_chars(names: &[String], word_fixes: &[String]) -> usize {
    let parts: Vec<&str> = names
        .iter()
        .map(String::as_str)
        .chain(word_fixes.iter().map(String::as_str))
        .collect();
    parts.join(", ").chars().count()
}

#[cfg(test)]
mod tests {
    use super::{HINT_CAP, hint_vocabulary};

    /// The cap drops names from the end and keeps the word fixes; the exact
    /// boundary at [`HINT_CAP`] characters is pinned.
    #[test]
    fn the_hint_cap_drops_names_from_the_end_and_keeps_word_fixes() {
        // Two names and a fix, exactly at the cap: nothing is dropped.
        let fix_len = 6;
        let name_len = (HINT_CAP - fix_len - 4) / 2;
        let names = vec!["n".repeat(name_len), "o".repeat(name_len)];
        let fixes = vec!["w".repeat(fix_len)];
        let mut expected = names.clone();
        expected.extend(fixes.clone());
        assert_eq!(
            hint_vocabulary(names.clone(), fixes.clone()),
            expected,
            "exactly at the cap keeps everything"
        );
        // One character over: the last name goes, the fix stays.
        let fixes = vec!["w".repeat(fix_len + 1)];
        assert_eq!(
            hint_vocabulary(names, fixes.clone()),
            vec!["n".repeat(name_len), fixes[0].clone()],
            "one over drops the last name only"
        );
        // The fixes survive even when every name is dropped.
        assert_eq!(
            hint_vocabulary(
                vec!["a".repeat(HINT_CAP + 1)],
                vec!["Kubernetes".to_string()]
            ),
            vec!["Kubernetes".to_string()],
            "the fix survives every name dropped"
        );
        // Nothing remains: an over-cap name with no fixes drops to empty.
        assert_eq!(
            hint_vocabulary(vec!["a".repeat(HINT_CAP + 1)], Vec::new()),
            Vec::<String>::new(),
            "an over-cap name alone drops to empty"
        );
        // Exactly HINT_CAP after one pop, with a fix: 592 + 2 + 10 + 2 + 6 = 612;
        // dropping the 10 leaves 600 exactly, so the first name stays. Without the
        // ", " subtraction the 602 would pop the first name too.
        let first = "n".repeat(592);
        let fix = "w".repeat(6);
        assert_eq!(
            hint_vocabulary(vec![first.clone(), "ю".repeat(10)], vec![fix.clone()]),
            vec![first, fix],
            "exactly at the cap after one pop keeps the first name"
        );
        // The same boundary with no word fixes: 600 + 2 + 10 = 612; dropping the
        // 10 leaves 600 exactly — the last name's separator is what keeps it.
        assert_eq!(
            hint_vocabulary(vec!["n".repeat(600), "ю".repeat(10)], Vec::new()),
            vec!["n".repeat(600)],
            "exactly at the cap after one pop keeps the first name, no fixes"
        );
        // Characters, not bytes: 601 + 2 + 10 = 613; the Cyrillic name goes (10
        // characters, 20 bytes), then the 601-ASCII name — nothing remains.
        // Subtracting `name.len()` would stop at the 593 bytes and keep the first.
        assert_eq!(
            hint_vocabulary(vec!["a".repeat(601), "ю".repeat(10)], Vec::new()),
            Vec::<String>::new(),
            "the cut counts characters, not bytes"
        );
    }
}
