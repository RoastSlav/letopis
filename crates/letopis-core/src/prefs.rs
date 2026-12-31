//! Learned preferences and the personal vocabulary.

use crate::ids::{CaptureId, PreferenceId};
use jiff::Timestamp;
use serde::{Deserialize, Serialize};

/// A rule the user taught in conversation ("trip ideas are intentions in the project Trips").
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Preference {
    /// Its id.
    pub id: PreferenceId,
    /// The rule, as one general sentence.
    pub text: String,
    /// The message that taught it.
    pub capture: Option<CaptureId>,
    /// When it was learned.
    pub created_at: Timestamp,
    /// Whether it still applies (`/forget` turns it off).
    pub active: bool,
}

/// A word or name that gets misheard or misspelled, and its right form.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct VocabularyEntry {
    /// The wrong form, exactly as it appeared ("Kubernetis").
    pub heard: String,
    /// The right form ("Kubernetes").
    pub right: String,
}

impl VocabularyEntry {
    /// Replaces whole-word occurrences of `heard` with `right` in `text`, matching case
    /// insensitively. A word boundary is any character that is not a letter or digit, so
    /// "Kubernetis's" changes and "Kubernetisov" does not. Returns `None` when nothing changed.
    pub fn apply(&self, text: &str) -> Option<String> {
        let heard: Vec<char> = self.heard.chars().collect();
        if heard.is_empty() {
            return None;
        }
        let chars: Vec<char> = text.chars().collect();
        let mut out = String::with_capacity(text.len());
        let mut i = 0;
        let mut changed = false;
        while i < chars.len() {
            let end = i + heard.len();
            let matches = end <= chars.len()
                && chars[i..end]
                    .iter()
                    .zip(&heard)
                    .all(|(a, b)| a.to_lowercase().eq(b.to_lowercase()));
            let left_ok = i == 0 || !chars[i - 1].is_alphanumeric();
            let right_ok = end >= chars.len() || !chars[end].is_alphanumeric();
            if matches && left_ok && right_ok {
                out.push_str(&self.right);
                i = end;
                changed = true;
            } else {
                out.push(chars[i]);
                i += 1;
            }
        }
        changed.then_some(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fix(h: &str, r: &str) -> VocabularyEntry {
        VocabularyEntry {
            heard: h.into(),
            right: r.into(),
        }
    }

    #[test]
    fn replaces_whole_words_only() {
        let f = fix("kubernetis", "Kubernetes");
        assert_eq!(
            f.apply("Move it to Kubernetis's rack").as_deref(),
            Some("Move it to Kubernetes's rack")
        );
        assert_eq!(f.apply("Kubernetisov is a name"), None);
        assert_eq!(
            fix("QN4", "Qwen 4").apply("use QN4, not qn4x").as_deref(),
            Some("use Qwen 4, not qn4x")
        );
    }
}
