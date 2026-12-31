//! The grader's model output (rule R13): the JSON shape the `grader` role answers
//! with, parsed once at the boundary. Every grade is validated on its own: an unknown number, a score outside 1–5 or a blank reason drops
//! *that grade*; the reply is worth a repair only when it cannot be parsed or
//! nothing valid is left. The model refers to outputs only by their numbers (rule
//! R12); the numbers map back to the sampled outputs' `what` here.

use crate::dream::grader::sample::Sampled;
use crate::dream::grades::{Grade, MAX_SCORE};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use thiserror::Error;

/// Why a reply was refused; the step gives the model one repair attempt (R13).
#[derive(Debug, Error)]
#[error("{0}")]
pub struct GraderError(pub String);

/// One grade as the model wrote it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GradeJson {
    /// The output's number (rule R12), from 1.
    pub item: usize,
    /// The score, 1 to [`MAX_SCORE`].
    pub score: u32,
    /// The one-line reason, within [`REASON_CAP`].
    pub reason: String,
}

/// The model's whole reply.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GraderReply {
    /// The grades it gave, at most one per sampled output.
    #[serde(default)]
    pub grades: Vec<GradeJson>,
}

/// Parses the model's reply into a [`GraderReply`], tolerating code fences or a
/// sentence around the JSON (rule R13: the reply is data, parsed once and
/// validated).
///
/// # Errors
///
/// [`GraderError`] when the reply is not a JSON object of the grader shape.
pub fn parse(text: &str) -> Result<GraderReply, GraderError> {
    crate::reply_json::parse_json_lenient::<GraderReply>(text)
        .map_err(|e| GraderError(format!("the reply is not valid JSON: {e}")))
}

/// Validates every grade on its own against the sampled outputs: the good ones come back as [`Grade`]s — the number maps back to the
/// output's `what` — each bad one drops with its reason.
pub fn validate(reply: &GraderReply, sampled: &[Sampled]) -> (Vec<Grade>, Vec<String>) {
    let mut good = Vec::new();
    let mut dropped = Vec::new();
    let mut graded: BTreeSet<usize> = BTreeSet::new();
    for grade in &reply.grades {
        match validate_one(grade, sampled, &mut graded) {
            Ok(valid) => good.push(valid),
            Err(reason) => dropped.push(reason),
        }
    }
    (good, dropped)
}

/// One grade's rules: a known output number, graded at most once, a score within
/// 1..=[`MAX_SCORE`], and a reason that is not blank. The stored grade's `what`
/// is the sampled output's line (the engine keeps the data next to the numbers,
/// so nothing is re-parsed from the rendered text).
///
/// # Errors
///
/// The reason the grade drops, in plain words.
fn validate_one(
    grade: &GradeJson,
    sampled: &[Sampled],
    graded: &mut BTreeSet<usize>,
) -> Result<Grade, String> {
    let number = grade.item;
    if number == 0 || number > sampled.len() {
        return Err(format!(
            "the grade names output {number}, which is not in the list"
        ));
    }
    if !graded.insert(number) {
        return Err(format!("output {number} is graded twice"));
    }
    if grade.score == 0 || grade.score > MAX_SCORE {
        return Err(format!(
            "output {number} is scored {}, outside 1..={MAX_SCORE}",
            grade.score
        ));
    }
    let reason = grade.reason.trim();
    if reason.is_empty() {
        return Err(format!("output {number} has no reason"));
    }
    Ok(Grade::capped(
        sampled[number - 1].what.clone(),
        grade.score,
        reason,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dream::grades::REASON_CAP;

    /// The sampled outputs the tests grade against.
    fn sampled() -> Vec<Sampled> {
        vec![
            Sampled {
                number: 1,
                what: "updated \"Car noise\" — it is a step".to_string(),
            },
            Sampled {
                number: 2,
                what: "proposal (link): Link A to B".to_string(),
            },
        ]
    }

    /// A valid reply: every grade passes, the number maps to the output's `what`.
    #[test]
    fn a_valid_reply_maps_numbers_to_whats() {
        let reply = GraderReply {
            grades: vec![
                GradeJson {
                    item: 1,
                    score: 4,
                    reason: "  a reasonable refile ".to_string(),
                },
                GradeJson {
                    item: 2,
                    score: 2,
                    reason: "the link looks weak".to_string(),
                },
            ],
        };
        let (good, dropped) = validate(&reply, &sampled());
        assert!(dropped.is_empty(), "{dropped:?}");
        assert_eq!(good.len(), 2);
        assert_eq!(good[0].what, "updated \"Car noise\" — it is a step");
        assert_eq!(good[0].score, 4);
        assert_eq!(good[0].reason, "a reasonable refile", "trimmed");
        assert_eq!(good[1].what, "proposal (link): Link A to B");
        assert_eq!(good[1].score, 2);
    }

    /// The bad grades drop on their own: an unknown number, a duplicate, a score
    /// outside 1–5, a blank reason. The good one stays.
    #[test]
    fn the_bad_grades_drop_on_their_own() {
        let reply = GraderReply {
            grades: vec![
                GradeJson {
                    item: 9,
                    score: 3,
                    reason: "not in the list".to_string(),
                },
                GradeJson {
                    item: 1,
                    score: 3,
                    reason: "ok".to_string(),
                },
                GradeJson {
                    item: 1,
                    score: 5,
                    reason: "graded twice".to_string(),
                },
                GradeJson {
                    item: 2,
                    score: 6,
                    reason: "over the top".to_string(),
                },
                GradeJson {
                    item: 2,
                    score: 1,
                    reason: "   ".to_string(),
                },
            ],
        };
        let (good, dropped) = validate(&reply, &sampled());
        assert_eq!(good.len(), 1);
        assert_eq!(good[0].what, "updated \"Car noise\" — it is a step");
        assert_eq!(dropped.len(), 4, "{dropped:?}");
    }

    /// A fenced reply parses (the model wraps JSON in code fences sometimes).
    #[test]
    fn a_fenced_reply_parses() {
        let text = "```json\n{\"grades\": [{\"item\": 1, \"score\": 3, \"reason\": \"ok\"}]}\n```";
        let reply = parse(text).unwrap();
        assert_eq!(reply.grades.len(), 1);
        assert_eq!(reply.grades[0].item, 1);
    }

    /// A reply with a sentence around the JSON parses (the braces are found).
    #[test]
    fn a_reply_with_a_sentence_parses() {
        let text = "Here are the grades: {\"grades\": [{\"item\": 2, \"score\": 5, \"reason\": \"solid\"}]} done.";
        let reply = parse(text).unwrap();
        assert_eq!(reply.grades.len(), 1);
        assert_eq!(reply.grades[0].score, 5);
    }

    /// Not JSON at all is an error.
    #[test]
    fn a_non_json_reply_is_an_error() {
        assert!(parse("I cannot grade this").is_err());
    }

    /// A score of 0 is dropped, not clamped to 1: the model grades
    /// 1–5, so 0 is not a grade at all.
    #[test]
    fn a_score_of_zero_is_dropped() {
        let reply = GraderReply {
            grades: vec![GradeJson {
                item: 1,
                score: 0,
                reason: "zero is not a grade".to_string(),
            }],
        };
        let (good, dropped) = validate(&reply, &sampled());
        assert!(good.is_empty(), "a score of 0 is dropped: {good:?}");
        assert_eq!(dropped.len(), 1, "{dropped:?}");
    }

    /// The stored reason is capped at [`REASON_CAP`], char-safely.
    #[test]
    fn the_reason_is_capped() {
        let reply = GraderReply {
            grades: vec![GradeJson {
                item: 1,
                score: 3,
                reason: "r".repeat(REASON_CAP + 50),
            }],
        };
        let (good, _) = validate(&reply, &sampled());
        assert_eq!(good[0].reason.chars().count(), REASON_CAP);
    }
}
