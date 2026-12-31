//! The summaries dream's model output (rule R13): one JSON object with the updated
//! summary of a project, parsed once at the boundary and validated on its own. The model
//! writes plain text only — no ids, no URLs (rule R12): it was shown titles, statuses and
//! dues, and the summary describes the project through those.

use super::build::{CLOSE_MARKER, OPEN_MARKER};
use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Longest a summary may be: 800 characters — one section of a project's body,
/// stricter than the 2000-character body cap because it is a single paragraph block).
pub const SUMMARY_CAP: usize = 800;

/// Why a reply was refused; the step gives the model one repair attempt (R13).
#[derive(Debug, Error)]
#[error("{0}")]
pub struct SummaryError(pub String);

/// The model's whole reply: the updated summary of where the project stands.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SummaryReply {
    /// The summary, plain text between the body's `<!-- summary -->` markers.
    pub summary: String,
}

/// Parses the model's reply into a [`SummaryReply`], tolerating code fences or a sentence
/// around the JSON (rule R13: the reply is data, parsed once and validated).
///
/// # Errors
///
/// [`SummaryError`] when the reply is not a JSON object of the summary shape.
pub fn parse(text: &str) -> Result<SummaryReply, SummaryError> {
    crate::reply_json::parse_json_lenient::<SummaryReply>(text)
        .map_err(|e| SummaryError(format!("the reply is not valid JSON: {e}")))
}

/// Validates the parsed reply: the summary is not blank, within [`SUMMARY_CAP`] characters
/// (counted char-safely, R13) and carries no body markers — the summary is plain text
/// *between* the markers, never part of them. Returns the trimmed summary.
///
/// # Errors
///
/// The reason the reply drops, in plain words (the caller turns it into one repair
/// attempt, R13).
pub fn validate(reply: &SummaryReply) -> Result<String, String> {
    let summary = reply.summary.trim();
    if summary.is_empty() {
        return Err("the summary is blank".to_string());
    }
    let chars = summary.chars().count();
    if chars > SUMMARY_CAP {
        return Err(format!(
            "the summary is {chars} characters; at most {SUMMARY_CAP}"
        ));
    }
    if summary.contains(OPEN_MARKER) || summary.contains(CLOSE_MARKER) {
        return Err(format!(
            "the summary contains a body marker ({OPEN_MARKER} … {CLOSE_MARKER}); \
             write plain text between the markers' section"
        ));
    }
    Ok(summary.to_string())
}

#[cfg(test)]
mod tests {
    use super::{SUMMARY_CAP, SummaryReply, parse, validate};
    use serde_json::json;

    /// Parses and validates in one step, as the service does.
    fn round_trip(text: &str) -> Result<String, String> {
        parse(text)
            .map_err(|e| e.to_string())
            .and_then(|reply| validate(&reply))
    }

    #[test]
    fn a_plain_reply_parses_and_validates() {
        let text = r#"{"summary": "The car is at the garage; brakes ordered."}"#;
        assert_eq!(
            round_trip(text).unwrap(),
            "The car is at the garage; brakes ordered."
        );
    }

    #[test]
    fn fences_and_around_sentences_are_tolerated() {
        let fenced = format!("```json\n{}\n```", r#"{"summary": "ok"}"#);
        assert_eq!(round_trip(&fenced).unwrap(), "ok");
        let with_sentence = format!(
            "Here is the summary you asked for: {} — hope it helps.",
            r#"{"summary": "ok"}"#
        );
        assert_eq!(round_trip(&with_sentence).unwrap(), "ok");
    }

    #[test]
    fn a_non_reply_is_refused() {
        assert!(parse("I am sorry, but I cannot help with that.").is_err());
        assert!(parse("").is_err());
        // A JSON object of the wrong shape (the knowledge reply's keys).
        let wrong = json!({"proposals": []}).to_string();
        assert!(parse(&wrong).is_err());
    }

    #[test]
    fn a_blank_summary_drops() {
        let reply = SummaryReply {
            summary: "   ".to_string(),
        };
        assert!(validate(&reply).is_err());
    }

    #[test]
    fn an_over_cap_summary_drops() {
        let reply = SummaryReply {
            summary: "x".repeat(SUMMARY_CAP + 1),
        };
        assert!(validate(&reply).is_err());
        // Exactly at the cap holds, counted in characters, not bytes.
        let at_cap = SummaryReply {
            summary: "š".repeat(SUMMARY_CAP),
        };
        assert_eq!(validate(&at_cap).unwrap().chars().count(), SUMMARY_CAP);
    }

    #[test]
    fn a_summary_carrying_a_marker_drops() {
        let reply = SummaryReply {
            summary: "The car is fine. <!-- summary -->".to_string(),
        };
        assert!(validate(&reply).is_err());
    }
}
