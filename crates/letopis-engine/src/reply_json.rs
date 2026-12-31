//! The one place a model's JSON reply is parsed (rule R13): every module reads its reply
//! out of the text the same way, so a fence style fixed here is fixed everywhere.
//!
//! The error stays each caller's own: [`parse_json_lenient`] returns the raw
//! [`serde_json::Error`] and the caller turns it into its own error type, with its exact
//! message.

use serde::de::DeserializeOwned;

/// The text between a leading ```` ``` ```` fence and a trailing one, when both are there.
pub(crate) fn strip_fences(text: &str) -> Option<&str> {
    let inner = text.strip_prefix("```")?;
    let inner = match inner.find('\n') {
        Some(newline) => &inner[newline + 1..],
        None => inner,
    };
    let inner = inner.trim_end();
    let inner = inner.strip_suffix("```")?;
    Some(inner.trim())
}

/// Parses `text` as JSON, tolerating fences and a sentence around the object (rule R13:
/// the reply is data, parsed once at the boundary). The whole trimmed text is tried
/// first; when that fails and the text carries braces, the slice from the first `{` to
/// the last `}` is tried once more.
///
/// # Errors
///
/// The [`serde_json::Error`] of the last attempt.
pub(crate) fn parse_json_lenient<T: DeserializeOwned>(text: &str) -> Result<T, serde_json::Error> {
    let trimmed = text.trim();
    let body = strip_fences(trimmed).unwrap_or(trimmed);
    serde_json::from_str::<T>(body).or_else(|first| {
        let (Some(start), Some(end)) = (body.find('{'), body.rfind('}')) else {
            return Err(first);
        };
        if end <= start {
            return Err(first);
        }
        serde_json::from_str::<T>(&body[start..=end])
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Debug, PartialEq, serde::Deserialize)]
    struct Shape {
        name: String,
    }

    #[test]
    fn fenced_json_parses() {
        let parsed = parse_json_lenient::<Shape>("```json\n{\"name\": \"lab\"}\n```").unwrap();
        assert_eq!(parsed.name, "lab");
    }

    #[test]
    fn a_sentence_around_the_object_parses() {
        let text = "Sure. Here it is: {\"name\": \"lab\"} — done.";
        let parsed = parse_json_lenient::<Shape>(text).unwrap();
        assert_eq!(parsed.name, "lab");
    }

    #[test]
    fn plain_json_parses() {
        let parsed = parse_json_lenient::<Shape>("{\"name\": \"lab\"}").unwrap();
        assert_eq!(parsed.name, "lab");
    }

    #[test]
    fn a_reply_that_is_not_json_fails() {
        assert!(parse_json_lenient::<Shape>("nothing here").is_err());
    }

    #[test]
    fn fences_without_a_closing_one_keep_the_text() {
        assert_eq!(strip_fences("```json\n{\"a\": 1}"), None);
    }

    #[test]
    fn fences_are_stripped_from_a_fenced_reply() {
        assert_eq!(strip_fences("```\n{\"a\": 1}\n```"), Some("{\"a\": 1}"));
    }
}
