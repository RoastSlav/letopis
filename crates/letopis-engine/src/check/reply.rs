//! The checker's model output (rule R13): the JSON shape the `check` role answers with,
//! parsed once at the boundary and validated against the items the prompt showed. The
//! model refers to items only by their numbers (rule R12); code maps them back. Plus the
//! reply's post-processing: the fix's reason and the question filter.

use crate::filing::BODY_CAP;
use letopis_core::item::MAX_TITLE_CHARS;
use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Most words a corrected title may have (the prompt says so; this is the hard cap).
const TITLE_WORDS_CAP: usize = 12;
/// Longest reason kept from a fix (it goes into the change log).
const WHY_CAP: usize = 200;
/// The reason used when a fix has none.
const DEFAULT_WHY: &str = "checked against the message";
/// Longest the check question may be: it is "one short question", and
/// the cap keeps a long one from flooding the message it rides in.
const QUESTION_CAP: usize = 500;

/// Why a check reply was refused; the step gives the model one repair attempt (R13).
#[derive(Debug, Error)]
pub enum CheckError {
    /// The reply names a number that is not in the list.
    #[error("item number {0} is not in the list")]
    UnknownNumber(usize),
    /// The reply broke a rule of the check.
    #[error("{0}")]
    Invalid(String),
}

/// One correction the checker decided to make.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FixJson {
    /// The item's number in the prompt.
    pub item: usize,
    /// A corrected title, when the title is wrong.
    pub title: Option<String>,
    /// The full corrected details, when the details are wrong.
    pub details: Option<String>,
    /// Whether the item should not exist at all (only NEW items may be removed).
    #[serde(default)]
    pub remove: bool,
    /// Put an UPDATED item's body back to its earlier version exactly (then `add` goes
    /// in as its own line). Only valid on an item with an earlier version.
    #[serde(default)]
    pub restore: bool,
    /// A new fact to append as its own line, after the item's value text.
    #[serde(default)]
    pub add: Option<String>,
    /// Why, in at most a dozen words.
    pub why: String,
}

/// The checker's whole reply.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CheckReply {
    /// The corrections it decided to make; empty is the normal answer.
    pub fixes: Vec<FixJson>,
    /// One short question, when the message truly can't settle something.
    pub question: Option<String>,
}

/// Parses the model's reply into a [`CheckReply`], tolerating code fences or a sentence
/// around the JSON (rule R13: the reply is data, parsed once and validated).
///
/// # Errors
///
/// [`CheckError::Invalid`] when the reply is not a JSON object of the check shape.
pub fn parse_check(text: &str) -> Result<CheckReply, CheckError> {
    crate::reply_json::parse_json_lenient::<CheckReply>(text)
        .map_err(|e| CheckError::Invalid(format!("the reply is not valid JSON: {e}")))
}

/// A copy of `reply` with every fix's `details` cut to [`BODY_CAP`] characters
/// (char-safe), the same cap as the quick pass, so an over-long detail can't bloat the
/// change log. The `why` is cut by the handler before it goes into the chat message.
#[must_use]
pub fn capped(reply: CheckReply) -> CheckReply {
    let mut out = reply;
    for fix in &mut out.fixes {
        if let Some(details) = &fix.details {
            fix.details = Some(details.chars().take(BODY_CAP).collect());
        }
        if let Some(add) = &fix.add {
            fix.add = Some(add.chars().take(BODY_CAP).collect());
        }
    }
    out
}

/// Validates a reply against what the prompt showed: every number is one of the shown
/// numbers, `remove` only on items marked NEW, `restore` only on items with an earlier
/// version, and every corrected title is at most
/// [`MAX_TITLE_CHARS`] characters and at most [`TITLE_WORDS_CAP`] words. `shown` lists,
/// for each shown item, its number, whether the filing created it and whether it has an
/// earlier version (the filing changed it).
///
/// # Errors
///
/// [`CheckError`] with the first broken rule it finds.
pub fn validate(reply: &CheckReply, shown: &[(usize, bool, bool)]) -> Result<(), CheckError> {
    for fix in &reply.fixes {
        let Some((_, is_new, has_before)) = shown.iter().find(|(number, ..)| *number == fix.item)
        else {
            return Err(CheckError::UnknownNumber(fix.item));
        };
        if fix.remove && !is_new {
            return Err(CheckError::Invalid(format!(
                "item number {} was not created by the filing; only NEW items can be removed",
                fix.item
            )));
        }
        if fix.restore && !has_before {
            return Err(CheckError::Invalid(format!(
                "item number {} has no earlier version; \"restore\" works only on an UPDATED item",
                fix.item
            )));
        }
        if let Some(title) = &fix.title {
            let chars = title.chars().count();
            let words = title.split_whitespace().count();
            if chars > MAX_TITLE_CHARS || words > TITLE_WORDS_CAP {
                return Err(CheckError::Invalid(format!(
                    "the title for item {} is too long ({chars} chars, {words} words; at most \
                     {MAX_TITLE_CHARS} chars and {TITLE_WORDS_CAP} words)",
                    fix.item
                )));
            }
        }
    }
    Ok(())
}

/// The fix's reason, trimmed and capped; the default when the model gave none.
pub(super) fn why_text(why: &str) -> String {
    let trimmed = why.trim();
    if trimmed.is_empty() {
        return DEFAULT_WHY.to_string();
    }
    trimmed.chars().take(WHY_CAP).collect()
}

/// The check question, filtered for rule R12 and capped: the cap runs first, with the
/// answer's char-safe cut, because cutting can make a URL that was never shown — the
/// filter below then removes the cut fragment. Every URL it carries must be one the
/// checker was shown (`allowed` — the shown items' own URLs and the ones in the capture's
/// text), so an invented URL never reaches the user. `None`, an empty question, or one
/// left empty by the filter stays `None`. The few spaces the filter adds may pass the cap
/// by some characters; the question rides in a channel message split at the channel's own
/// limit, so there is room.
pub(super) fn filter_question(question: Option<&str>, allowed: &[String]) -> Option<String> {
    let question = question?.trim();
    if question.is_empty() {
        return None;
    }
    let capped = crate::answer::cut_to(question, QUESTION_CAP);
    let filtered = crate::answer::keep_shown_urls(&capped, allowed);
    let filtered = filtered.trim();
    if filtered.is_empty() {
        return None;
    }
    Some(filtered.to_string())
}
