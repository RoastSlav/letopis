//! The grades the Dreaming sample grader stores: weak evidence.
//! A stronger cloud model grades a sample of last night's Dreaming outputs 1–5
//! with a one-line reason; the grades flag doubt for the morning notes and never
//! approve or undo anything. They travel in the night's report under `grades`.

use serde::{Deserialize, Serialize};

/// Longest a grade's reason may be (a one-line reason ≤ 200, R13).
pub const REASON_CAP: usize = 200;
/// Longest a grade's `what` may be (a short fact, R13).
pub const WHAT_CAP: usize = 300;
/// The highest score a grade carries.
pub const MAX_SCORE: u32 = 5;
/// The score that separates good from doubtful: a score below this is doubtful,
/// and the morning shows the grader's line only when the average is below it.
pub const DOUBTFUL_BELOW: u32 = 3;

/// One graded Dreaming output: the report's `grades` entry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Grade {
    /// What was graded, one line (the output's description, within [`WHAT_CAP`]).
    pub what: String,
    /// The score, 1 to [`MAX_SCORE`].
    pub score: u32,
    /// The one-line reason, within [`REASON_CAP`].
    pub reason: String,
}

impl Grade {
    /// A grade with its strings cut char-safely to their caps (R13).
    #[must_use]
    pub fn capped(what: impl Into<String>, score: u32, reason: impl Into<String>) -> Self {
        Self {
            what: crate::text::cut(&what.into(), WHAT_CAP),
            score: score.clamp(1, MAX_SCORE),
            reason: crate::text::cut(&reason.into(), REASON_CAP),
        }
    }

    /// Whether the score is doubtful (below [`DOUBTFUL_BELOW`]).
    #[must_use]
    pub fn is_doubtful(&self) -> bool {
        self.score < DOUBTFUL_BELOW
    }
}

/// How many grades are doubtful (their score below [`DOUBTFUL_BELOW`]).
#[must_use]
pub fn doubtful(grades: &[Grade]) -> usize {
    grades.iter().filter(|grade| grade.is_doubtful()).count()
}

/// Whether the grades' average is below [`DOUBTFUL_BELOW`] — integer arithmetic,
/// no float: the average is below the mark when the sum is below three times
/// the count. Empty grades are not below it (there is nothing to say).
#[must_use]
pub fn average_below_doubtful(grades: &[Grade]) -> bool {
    if grades.is_empty() {
        return false;
    }
    let sum: u64 = grades.iter().map(|grade| u64::from(grade.score)).sum();
    let count = u64::try_from(grades.len()).unwrap_or(u64::MAX);
    sum < DOUBTFUL_BELOW as u64 * count
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The caps hold, char-safely: a long `what` and reason are cut, and the
    /// score is clamped into 1..=MAX_SCORE.
    #[test]
    fn the_caps_hold() {
        let grade = Grade::capped("w".repeat(400), 9, "r".repeat(400));
        assert_eq!(grade.what.chars().count(), WHAT_CAP);
        assert_eq!(grade.reason.chars().count(), REASON_CAP);
        assert_eq!(grade.score, MAX_SCORE);
        let low = Grade::capped("x", 0, "y");
        assert_eq!(low.score, 1, "a score below 1 is clamped up");
    }

    /// The average rule: below 3 when the sum is below three times the count,
    /// and never for empty grades.
    #[test]
    fn the_average_rule() {
        let good = |score: u32| Grade::capped("x", score, "y");
        assert!(!average_below_doubtful(&[]), "empty grades say nothing");
        assert!(
            !average_below_doubtful(&[good(2), good(5), good(5), good(5), good(5)]),
            "an average of 4.4 is not below 3"
        );
        assert!(
            average_below_doubtful(&[good(2), good(3), good(3), good(3), good(3)]),
            "an average of 2.8 is below 3"
        );
        assert!(
            average_below_doubtful(&[good(1), good(2)]),
            "an average of 1.5 is below 3"
        );
        assert!(
            !average_below_doubtful(&[good(3), good(3), good(3)]),
            "an average of exactly 3 is not below 3"
        );
    }

    /// Doubtful counts the scores below the mark.
    #[test]
    fn doubtful_counts_the_low_scores() {
        let grades = [
            Grade::capped("a", 1, "r"),
            Grade::capped("b", 2, "r"),
            Grade::capped("c", 3, "r"),
            Grade::capped("d", 5, "r"),
        ];
        assert_eq!(doubtful(&grades), 2);
        assert_eq!(doubtful(&[]), 0);
    }
}
