//! Golden cases: corrections the user saved as tests.
//!
//! When a filing run corrects an earlier model-made item, its receipt offers **Add to
//! tests**: pressing it saves the original capture, the recent conversation it came
//! with and the corrected items as a golden case. The golden-set runner
//! replays a case and scores a `filing` case deterministically; an `answer` case is
//! left to the grader against the case's answer note.
//!
//! Cases are personal data, like the captures they came from: a `Sensitive` capture
//! makes a `Sensitive` case, and neither is ever sent anywhere.

use crate::error::DomainError;
use crate::ids::{GoldenCaseId, RunId};
use crate::item::{
    ItemKind, ItemStatus, MAX_TITLE_CHARS, Provenance, Sensitivity, Strength, Topic,
};
use crate::turn::Speaker;
use jiff::{Timestamp, civil::Date};
use serde::{Deserialize, Serialize};

/// Longest the original capture text of a case may be, in characters.
pub const MAX_CAPTURE_TEXT: usize = 4000;
/// Most recent conversation turns a case carries.
pub const MAX_CONVERSATION_TURNS: usize = 6;
/// Longest an answer note may be (a short fact, R13).
pub const MAX_ANSWER_NOTE: usize = 300;

/// What a case scores: a `filing` case is scored on the items produced or
/// updated; an `answer` case is graded against its answer note.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GoldenKind {
    /// Scored on the items the run produced or updated.
    Filing,
    /// Scored by the grader against the case's answer note.
    Answer,
}

impl GoldenKind {
    /// The name used in the database.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Filing => "filing",
            Self::Answer => "answer",
        }
    }

    /// Parses [`GoldenKind::as_str`] output.
    ///
    /// # Errors
    ///
    /// [`DomainError::Invalid`] for an unknown name.
    pub fn parse(s: &str) -> Result<Self, DomainError> {
        [Self::Filing, Self::Answer]
            .into_iter()
            .find(|v| v.as_str() == s)
            .ok_or_else(|| DomainError::invalid("golden_kind", format!("unknown kind {s:?}")))
    }
}

/// One turn of a case's recent conversation, raw as it was kept.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GoldenTurn {
    /// Who spoke.
    pub speaker: Speaker,
    /// What was said.
    pub text: String,
}

/// A snapshot of an item a case refers to: the context the replay needs, small on
/// purpose (kind, title, status and the key fields).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GoldenItem {
    /// What the item is.
    pub kind: ItemKind,
    /// Its title.
    pub title: String,
    /// Its details, when the case needs them for a recall query:
    /// seeded into the scratch store so the run can find what the question
    /// asks about. Cases saved from a run leave it `None` — the snapshot stays
    /// small on purpose.
    #[serde(default)]
    pub body: Option<String>,
    /// Its status.
    pub status: ItemStatus,
    /// When it is due, when it has one.
    pub due: Option<Date>,
    /// What it waits on, when it waits.
    pub waiting_on: Option<String>,
    /// Its price as shown, when it has one.
    pub price: Option<String>,
    /// How strongly the user means it, for an intention.
    pub strength: Option<Strength>,
    /// Its link, when it has one.
    pub url: Option<String>,
}

/// One expected item: the corrected result. Project and person are titles, never ids
/// (R12), so a case survives the items it points at.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GoldenExpected {
    /// What the item is; `None` means the field is not scored.
    #[serde(default)]
    pub kind: Option<ItemKind>,
    /// Its title.
    pub title: String,
    /// Its status; `None` means the field is not scored.
    #[serde(default)]
    pub status: Option<ItemStatus>,
    /// When it is due, when it has one. For a repeating item the anchor is the
    /// model's "next occurrence at run time", date-dependent — the scorer
    /// scores the [`repeat`](GoldenExpected::repeat) rule instead when the
    /// expectation names one.
    pub due: Option<Date>,
    /// How often its date comes back, when the case is about a date that
    /// returns. `None` does not pin the field.
    #[serde(default)]
    pub repeat: Option<crate::repeat::Repeat>,
    /// Its topics.
    pub topics: Vec<Topic>,
    /// The project it belongs to, by title, when it points at one.
    pub project: Option<String>,
    /// The person it is for or about, by title, when it points at one.
    pub person: Option<String>,
    /// Who says so.
    pub provenance: Provenance,
    /// How strongly the user means it, for an intention.
    pub strength: Option<Strength>,
    /// What it waits on, when it waits.
    pub waiting_on: Option<String>,
    /// The title of a seeded item this expectation must be an **update** of: the
    /// run may not satisfy it by filing a new item, and the update must be of that
    /// very item. `None` (the usual case) leaves the seeded gate to the title and
    /// kind; stored cases without the key still parse.
    #[serde(default)]
    pub update_of: Option<String>,
}

/// A golden case as the store holds it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GoldenCase {
    /// Its id.
    pub id: GoldenCaseId,
    /// What it scores.
    pub kind: GoldenKind,
    /// The original message, cut to [`MAX_CAPTURE_TEXT`] characters.
    pub capture_text: String,
    /// The recent conversation it came with, oldest first, at most
    /// [`MAX_CONVERSATION_TURNS`] turns.
    pub conversation: Vec<GoldenTurn>,
    /// The items the case refers to, as small snapshots.
    pub items: Vec<GoldenItem>,
    /// The corrected result: what a good filing produces or updates.
    pub expected: Vec<GoldenExpected>,
    /// The "a good answer…" note an `answer` case is graded against.
    pub answer_note: Option<String>,
    /// The strictest sensitivity of the capture and everything shown.
    pub sensitivity: Sensitivity,
    /// The run that made the correction, when the case came from a filing run:
    /// "already saved" is keyed on it and the store's unique key catches a
    /// concurrent second press. `None` for the seed fixtures.
    pub source_run: Option<RunId>,
    /// When it was saved.
    pub created_at: Timestamp,
}

/// A golden case as it goes into the store: everything but the id and the time, which
/// the store supplies.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NewGoldenCase {
    /// What it scores.
    pub kind: GoldenKind,
    /// The original message.
    pub capture_text: String,
    /// The recent conversation, oldest first.
    pub conversation: Vec<GoldenTurn>,
    /// The items the case refers to.
    pub items: Vec<GoldenItem>,
    /// The corrected result.
    pub expected: Vec<GoldenExpected>,
    /// The answer note, for an `answer` case.
    pub answer_note: Option<String>,
    /// The case's sensitivity.
    pub sensitivity: Sensitivity,
    /// The run that made the correction, when it came from a filing run; `None` for
    /// the seed fixtures. The store refuses a second case for the same run.
    pub source_run: Option<RunId>,
}

impl NewGoldenCase {
    /// Checks what can be checked without the store: the capture text is not blank and
    /// not over [`MAX_CAPTURE_TEXT`], the conversation is not over
    /// [`MAX_CONVERSATION_TURNS`] turns, every title is not over [`MAX_TITLE_CHARS`],
    /// every item keeps to [`crate::item::MAX_TOPICS`] topics, and the answer note is
    /// not over [`MAX_ANSWER_NOTE`].
    ///
    /// # Errors
    ///
    /// [`DomainError::Invalid`] when a rule is broken.
    pub fn validate(&self) -> Result<(), DomainError> {
        if self.capture_text.trim().is_empty() {
            return Err(DomainError::invalid(
                "capture_text",
                "a golden case needs its capture text",
            ));
        }
        if self.capture_text.chars().count() > MAX_CAPTURE_TEXT {
            return Err(DomainError::invalid(
                "capture_text",
                format!("capture text is over {MAX_CAPTURE_TEXT} characters"),
            ));
        }
        if self.conversation.len() > MAX_CONVERSATION_TURNS {
            return Err(DomainError::invalid(
                "conversation",
                format!("conversation carries {} turns", self.conversation.len()),
            ));
        }
        for turn in &self.conversation {
            if turn.text.trim().is_empty() {
                return Err(DomainError::invalid(
                    "conversation",
                    "a conversation turn cannot be empty",
                ));
            }
        }
        for item in &self.items {
            if item.title.chars().count() > MAX_TITLE_CHARS {
                return Err(DomainError::invalid(
                    "items",
                    format!("an item title is over {MAX_TITLE_CHARS} characters"),
                ));
            }
        }
        for expected in &self.expected {
            if expected.title.chars().count() > MAX_TITLE_CHARS {
                return Err(DomainError::invalid(
                    "expected",
                    format!("an expected title is over {MAX_TITLE_CHARS} characters"),
                ));
            }
            if expected.topics.len() > crate::item::MAX_TOPICS {
                return Err(DomainError::invalid(
                    "expected",
                    format!("an expected item has {} topics", expected.topics.len()),
                ));
            }
            if let Some(update_of) = &expected.update_of
                && !self.items.iter().any(|item| item.title == *update_of)
            {
                return Err(DomainError::invalid(
                    "expected",
                    "update_of names no item of the case",
                ));
            }
        }
        if let Some(note) = &self.answer_note
            && note.chars().count() > MAX_ANSWER_NOTE
        {
            return Err(DomainError::invalid(
                "answer_note",
                format!("answer note is over {MAX_ANSWER_NOTE} characters"),
            ));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A minimal valid case.
    fn case() -> NewGoldenCase {
        NewGoldenCase {
            kind: GoldenKind::Filing,
            capture_text: "no, it's a task".into(),
            conversation: Vec::new(),
            items: Vec::new(),
            expected: vec![GoldenExpected {
                kind: Some(ItemKind::Task),
                title: "Fix the welder pump".into(),
                status: Some(ItemStatus::Open),
                due: None,
                repeat: None,
                topics: Vec::new(),
                project: None,
                person: None,
                provenance: Provenance::Extracted,
                strength: None,
                waiting_on: None,
                update_of: None,
            }],
            answer_note: None,
            sensitivity: Sensitivity::Normal,
            source_run: None,
        }
    }

    #[test]
    fn kinds_round_trip_through_names() {
        for kind in [GoldenKind::Filing, GoldenKind::Answer] {
            assert_eq!(GoldenKind::parse(kind.as_str()).unwrap(), kind);
        }
        assert!(GoldenKind::parse("nope").is_err());
    }

    #[test]
    fn the_caps_hold() {
        assert!(case().validate().is_ok());
        let mut blank = case();
        blank.capture_text = " ".into();
        assert!(blank.validate().is_err(), "a blank capture is refused");
        let mut long = case();
        long.capture_text = "x".repeat(MAX_CAPTURE_TEXT + 1);
        assert!(long.validate().is_err(), "an over-long capture is refused");
        let mut many_turns = case();
        many_turns.conversation = (0..=MAX_CONVERSATION_TURNS)
            .map(|i| GoldenTurn {
                speaker: Speaker::User,
                text: format!("turn {i}"),
            })
            .collect();
        assert!(
            many_turns.validate().is_err(),
            "one turn too many is refused"
        );
        let mut long_note = case();
        long_note.answer_note = Some("x".repeat(MAX_ANSWER_NOTE + 1));
        assert!(
            long_note.validate().is_err(),
            "an over-long note is refused"
        );
        let mut long_title = case();
        long_title.expected[0].title = "x".repeat(MAX_TITLE_CHARS + 1);
        assert!(
            long_title.validate().is_err(),
            "an over-long title is refused"
        );
    }

    /// An `update_of` must name one of the case's items: an unknown title is
    /// refused, a named one passes.
    #[test]
    fn update_of_must_name_a_case_item() {
        let mut unknown = case();
        unknown.expected[0].update_of = Some("No such item".to_string());
        let error = unknown.validate().unwrap_err();
        let DomainError::Invalid { field, reason } = error;
        assert_eq!(field, "expected", "the field that refused");
        assert_eq!(
            reason, "update_of names no item of the case",
            "the reason it names"
        );
        let mut named = case();
        named.items.push(GoldenItem {
            kind: ItemKind::Task,
            title: "Fix the welder pump".to_string(),
            body: None,
            status: ItemStatus::Open,
            due: None,
            waiting_on: None,
            price: None,
            strength: None,
            url: None,
        });
        named.expected[0].update_of = Some("Fix the welder pump".to_string());
        assert!(
            named.validate().is_ok(),
            "an update_of naming a case item passes"
        );
    }
}
