//! What the quick pass learns from a message: the preference and word-fix caps, and the
//! two `QuickPass` methods that store them.

use crate::error::EngineError;
use crate::filing::FilingJson;
use crate::wordfix;
use jiff::Timestamp;
use letopis_core::capture::Capture;
use letopis_core::ids::CaptureId;
use letopis_core::prefs::VocabularyEntry;
use std::collections::BTreeSet;

use super::QuickPass;

/// Longest preference text stored; over the cap it is refused with a warning, since it
/// would go into every later prompt.
const PREF_CAP: usize = 300;
/// Longest side of a word fix stored; over the cap the fix is refused with a warning.
const WORD_FIX_CAP: usize = 60;

impl QuickPass {
    /// Stores the new preference texts, skipping ones already active; returns what was
    /// learned, in order.
    pub(super) async fn learn_preferences(
        &self,
        json: &FilingJson,
        capture: CaptureId,
        now: Timestamp,
    ) -> Result<Vec<String>, EngineError> {
        let mut known: BTreeSet<String> = self
            .deps
            .store
            .active_preferences()
            .await?
            .into_iter()
            .map(|pref| pref.text.to_lowercase())
            .collect();
        let mut learned = Vec::new();
        for text in &json.preferences {
            let text = text.trim();
            if text.is_empty() {
                continue;
            }
            if text.chars().count() > PREF_CAP {
                tracing::warn!(
                    chars = text.chars().count(),
                    "dropped a preference over the cap"
                );
                continue;
            }
            if !known.insert(text.to_lowercase()) {
                continue;
            }
            self.deps
                .store
                .add_preference(text, Some(capture), now)
                .await?;
            learned.push(text.to_string());
        }
        Ok(learned)
    }

    /// Stores word fixes the user corrected, skipping empty pairs. The cheap checks
    /// come first — empty, over the cap ([`WORD_FIX_CAP`]), trivial
    /// ([`wordfix::is_trivial`]), `right` in this capture's own text — so an over-cap
    /// fix reads no captures at all. Then the one scan of recent transcripts
    /// ([`wordfix::recent_scan`], loaded lazily, at most once per message): `heard`
    /// must occur (whole tokens) in the transcript of an **earlier** capture
    /// ([`wordfix::heard_before`]; this capture's own transcript does not count) and
    /// must not be common in the scan ([`wordfix::is_common_in`]). Returns them as
    /// ("heard", "right"). Applying them to past text is [`wordfix::apply_word_fix`],
    /// which `file` runs next.
    pub(super) async fn learn_word_fixes(
        &self,
        json: &FilingJson,
        capture: &Capture,
        now: Timestamp,
    ) -> Result<Vec<(String, String)>, EngineError> {
        let own_text = capture.text_for_search();
        let mut fixes = Vec::new();
        let mut scan: Option<Vec<Capture>> = None;
        for fix in &json.word_fixes {
            let (heard, right) = (fix.heard.trim(), fix.right.trim());
            if heard.is_empty() || right.is_empty() {
                continue;
            }
            if heard.chars().count() > WORD_FIX_CAP || right.chars().count() > WORD_FIX_CAP {
                tracing::warn!(
                    heard_chars = heard.chars().count(),
                    right_chars = right.chars().count(),
                    "dropped a word fix over the cap"
                );
                continue;
            }
            if wordfix::is_trivial(heard, right) {
                tracing::warn!(
                    heard_chars = heard.chars().count(),
                    right_chars = right.chars().count(),
                    "refused a trivial word fix"
                );
                continue;
            }
            if !wordfix::contains_heard(&own_text, right) {
                tracing::info!(
                    heard_chars = heard.chars().count(),
                    right_chars = right.chars().count(),
                    "refused a word fix: the right form is not in this message"
                );
                continue;
            }
            // The scan is loaded lazily — only a fix that passed the cheap checks
            // costs a read — and at most once for this message. The user's words
            // never go into a log line — only their character counts.
            if scan.is_none() {
                scan = Some(wordfix::recent_scan(&self.deps).await?);
            }
            let Some(captures) = scan.as_ref() else {
                // Unreachable: the line above set `scan`.
                continue;
            };
            if !wordfix::heard_before(captures, capture, heard) {
                tracing::info!(
                    heard_chars = heard.chars().count(),
                    right_chars = right.chars().count(),
                    "refused a word fix: no earlier capture's transcript contains the heard word"
                );
                continue;
            }
            if wordfix::is_common_in(captures, heard) {
                tracing::warn!(
                    heard_chars = heard.chars().count(),
                    right_chars = right.chars().count(),
                    "refused a word fix: the word is common in the user's transcripts"
                );
                continue;
            }
            self.deps
                .store
                .add_vocabulary(
                    &VocabularyEntry {
                        heard: heard.to_string(),
                        right: right.to_string(),
                    },
                    now,
                )
                .await?;
            fixes.push((heard.to_string(), right.to_string()));
        }
        Ok(fixes)
    }
}
