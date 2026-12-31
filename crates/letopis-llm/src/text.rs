//! Small text helpers shared between the providers and the speech client: reasoning
//! blocks out of an answer, a MIME type as a file extension, the head of a text for
//! error details.

use std::sync::OnceLock;

use regex::Regex;

/// How many characters of a text travel in an error detail.
const HEAD_CHARS: usize = 300;

/// The text without `<think>…</think>` blocks — closed or an unclosed one running to
/// the end — trimmed.
pub(crate) fn strip_think(text: &str) -> String {
    // The pattern is fixed; if it somehow does not compile, the text passes through.
    static THINK: OnceLock<Option<Regex>> = OnceLock::new();
    let compiled = THINK.get_or_init(|| Regex::new(r"(?s)<think>.*?</think>|<think>.*$").ok());
    match compiled.as_ref() {
        Some(re) => re.replace_all(text, "").trim().to_string(),
        None => text.trim().to_string(),
    }
}

/// The file extension for a MIME type; the CLI and ffmpeg probe content, so this only
/// labels files.
pub(crate) fn extension_of(mime: &str) -> String {
    let subtype = mime.split('/').nth(1).unwrap_or(mime);
    let subtype = subtype.split([';', ',']).next().unwrap_or(subtype);
    let cleaned: String = subtype
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .collect();
    if cleaned.is_empty() {
        "bin".to_string()
    } else {
        cleaned
    }
}

/// The first 300 characters, for error details.
pub(crate) fn head(text: &str) -> String {
    text.chars().take(HEAD_CHARS).collect()
}
