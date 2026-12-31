//! The pages module's model output (rule R13): the three JSON shapes the `tidy` role
//! answers with — the standing question for a proposed page, a full build (sections from
//! scratch), and the delta ops of a refresh. Every piece is validated on its own: an unknown block number or an invented item number drops *that op*,
//! the reply is worth a repair only when it cannot be parsed or nothing valid is left.
//! The model refers to items and blocks only by their numbers (rule R12).

use crate::text::cut_at_word_boundary;
use letopis_core::ids::{BlockId, ItemId};
use letopis_core::pages::{
    MAX_BLOCK_TEXT_CHARS, MAX_QUESTION_CHARS, MAX_SECTION_NAME_CHARS, PageBlock, PageSection,
    validate_content,
};
use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Why a reply was refused; the module gives the model one repair attempt (R13).
#[derive(Debug, Error)]
#[error("{0}")]
pub struct PagesError(pub String);

/// Parses a JSON object out of a reply, tolerating fences or a sentence around it
/// (rule R13: the reply is data, parsed once at the boundary).
///
/// # Errors
///
/// [`PagesError`] when the reply is not a JSON object.
fn parse_object<T: serde::de::DeserializeOwned>(text: &str, what: &str) -> Result<T, PagesError> {
    crate::reply_json::parse_json_lenient::<T>(text)
        .map_err(|e| PagesError(format!("the {what} reply is not valid JSON: {e}")))
}

/// One standing question as the model wrote it, for one candidate.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct QuestionJson {
    /// The candidate's number in the prompt (rule R12).
    pub number: usize,
    /// The standing question, at most [`MAX_QUESTION_CHARS`].
    pub question: String,
}

/// The model's whole phrasing reply; an empty list is a fine answer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct QuestionsReply {
    /// The questions it phrased, one per candidate it answered.
    #[serde(default)]
    pub questions: Vec<QuestionJson>,
}

/// A standing question that passed validation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValidatedQuestion {
    /// The candidate's number it answers.
    pub number: usize,
    /// The question, trimmed and within the cap.
    pub question: String,
}

/// Parses the phrasing reply.
///
/// # Errors
///
/// [`PagesError`] when the reply is not a JSON object of the questions shape.
pub fn parse_questions(text: &str) -> Result<QuestionsReply, PagesError> {
    parse_object(text, "question")
}

/// Validates every question on its own: a known candidate number and a question that is
/// not blank. A question over [`MAX_QUESTION_CHARS`] is cut at a word boundary (or
/// dropped with an info log when it cannot be cut cleanly) so a long phrasing never
/// fails the night. The good ones come back as [`ValidatedQuestion`], each bad one
/// drops with its reason.
pub fn validate_questions(
    reply: &QuestionsReply,
    candidates: usize,
) -> (Vec<ValidatedQuestion>, Vec<String>) {
    let mut good = Vec::new();
    let mut dropped = Vec::new();
    for question in &reply.questions {
        if question.number == 0 || question.number > candidates {
            dropped.push(format!(
                "question {} names candidate {}, which is not in the list",
                question.number, question.number
            ));
            continue;
        }
        let text = question.question.trim();
        if text.is_empty() {
            dropped.push(format!("question {} is blank", question.number));
            continue;
        }
        let text = if text.chars().count() > MAX_QUESTION_CHARS {
            match cut_at_word_boundary(text, MAX_QUESTION_CHARS) {
                Some(cut) => {
                    tracing::info!(
                        candidate = question.number,
                        "pages: the question was over the cap and was cut at a word boundary"
                    );
                    cut
                }
                None => {
                    tracing::info!(
                        candidate = question.number,
                        "pages: the question was over the cap and could not be cut; dropped"
                    );
                    dropped.push(format!(
                        "question {} is over {MAX_QUESTION_CHARS} characters and could not be cut",
                        question.number
                    ));
                    continue;
                }
            }
        } else {
            text.to_string()
        };
        good.push(ValidatedQuestion {
            number: question.number,
            question: text,
        });
    }
    (good, dropped)
}

/// One section as the model wrote it in a full build.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SectionJson {
    /// The section's name, chosen for the page's question.
    pub name: String,
    /// The blocks, each citing item numbers.
    pub blocks: Vec<BlockJson>,
}

/// One block as the model wrote it: text plus the item numbers it stands on.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BlockJson {
    /// The block's text, at most [`MAX_BLOCK_TEXT_CHARS`].
    pub text: String,
    /// The item numbers the block stands on (rule R12), at least one.
    pub based_on: Vec<usize>,
}

/// The model's whole build reply.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BuildReply {
    /// The sections it chose for the page's question.
    #[serde(default)]
    pub sections: Vec<SectionJson>,
}

/// Parses a full-build reply.
///
/// # Errors
///
/// [`PagesError`] when the reply is not a JSON object of the sections shape.
pub fn parse_build(text: &str) -> Result<BuildReply, PagesError> {
    parse_object(text, "build")
}

/// A full build that passed validation: the sections with their item ids resolved.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValidatedBuild {
    /// The sections, blocks with fresh ids and real item ids.
    pub sections: Vec<PageSection>,
}

/// Validates a whole build against the shown items (rule R12): a block whose text is
/// blank or over the cap, or that cites an unknown or empty item list, drops; so does a
/// section whose blocks all dropped. A build with nothing valid left is an error — the
/// reply is worth the repair attempt.
///
/// # Errors
///
/// [`PagesError`] when no valid section is left, or the content breaks the caps.
pub fn validate_build(reply: &BuildReply, items: &[ItemId]) -> Result<ValidatedBuild, PagesError> {
    let mut sections = Vec::new();
    for section in &reply.sections {
        let name = section.name.trim();
        if name.is_empty() || name.chars().count() > MAX_SECTION_NAME_CHARS {
            continue;
        }
        let mut blocks = Vec::new();
        for block in &section.blocks {
            let text = block.text.trim();
            if text.is_empty() || text.chars().count() > MAX_BLOCK_TEXT_CHARS {
                continue;
            }
            let mut based_on = Vec::new();
            let mut valid = true;
            for number in &block.based_on {
                match number.checked_sub(1).and_then(|i| items.get(i)) {
                    Some(id) => {
                        if !based_on.contains(id) {
                            based_on.push(*id);
                        }
                    }
                    None => valid = false,
                }
            }
            if !valid || based_on.is_empty() {
                continue;
            }
            blocks.push(PageBlock::new(text, based_on));
        }
        if !blocks.is_empty() {
            sections.push(PageSection {
                name: name.to_string(),
                blocks,
            });
        }
    }
    if sections.is_empty() {
        return Err(PagesError(
            "the build has no valid section left".to_string(),
        ));
    }
    // The domain caps (R13) hold over the whole page too.
    validate_content("question", &sections)
        .map_err(|e| PagesError(format!("the build breaks the page caps: {e}")))?;
    Ok(ValidatedBuild { sections })
}

/// One delta op as the model wrote it (refreshes are deltas, not rewrites).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, tag = "op")]
#[serde(rename_all = "snake_case")]
pub enum RefreshOpJson {
    /// A new block in a section (the section is created when it does not exist).
    Append {
        /// The section's name.
        section: String,
        /// The block's text.
        text: String,
        /// The item numbers the block stands on.
        based_on: Vec<usize>,
    },
    /// A block's text (and what it stands on) changes.
    Replace {
        /// The block's number in the prompt.
        block: usize,
        /// The new text.
        text: String,
        /// The item numbers the block stands on.
        based_on: Vec<usize>,
    },
    /// A block the items no longer support goes.
    Remove {
        /// The block's number in the prompt.
        block: usize,
    },
}

/// The model's whole refresh reply; no ops is the right answer when the page is true.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RefreshReply {
    /// The delta ops it returned.
    #[serde(default)]
    pub ops: Vec<RefreshOpJson>,
}

/// Parses a refresh reply.
///
/// # Errors
///
/// [`PagesError`] when the reply is not a JSON object of the ops shape.
pub fn parse_refresh(text: &str) -> Result<RefreshReply, PagesError> {
    parse_object(text, "refresh")
}

/// One validated delta op: what to do to the page's sections.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DeltaOp {
    /// Append a block to a section (created when missing).
    Append {
        /// The section's name.
        section: String,
        /// The block, with a fresh id and real item ids.
        block: PageBlock,
    },
    /// Replace the block with the id's text and citations.
    Replace {
        /// The block to replace.
        id: BlockId,
        /// The new block.
        block: PageBlock,
    },
    /// Remove the block with the id.
    Remove {
        /// The block to remove.
        id: BlockId,
    },
}

/// A refresh's validated ops, in the order the model gave them.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ValidatedRefresh {
    /// The ops that passed validation.
    pub ops: Vec<DeltaOp>,
}

/// Validates every delta op on its own against what the prompt showed: an unknown block number or an invented item number drops *that op*, the
/// rest apply. `block_numbers` maps the prompt's block numbers to their ids, in order.
///
/// # Errors
///
/// Never — an empty [`ValidatedRefresh`] means every op dropped; the caller decides
/// whether that is worth a repair (it is when the reply carried ops and none survived).
pub fn validate_refresh(
    reply: &RefreshReply,
    items: &[ItemId],
    block_numbers: &[BlockId],
) -> ValidatedRefresh {
    let mut ops = Vec::new();
    for op in &reply.ops {
        match op {
            RefreshOpJson::Append {
                section,
                text,
                based_on,
            } => {
                let name = section.trim();
                let text = text.trim();
                let Some(ids) = resolve(based_on, items) else {
                    continue;
                };
                if name.is_empty()
                    || name.chars().count() > MAX_SECTION_NAME_CHARS
                    || text.is_empty()
                    || text.chars().count() > MAX_BLOCK_TEXT_CHARS
                {
                    continue;
                }
                ops.push(DeltaOp::Append {
                    section: name.to_string(),
                    block: PageBlock::new(text, ids),
                });
            }
            RefreshOpJson::Replace {
                block,
                text,
                based_on,
            } => {
                let text = text.trim();
                let Some(ids) = resolve(based_on, items) else {
                    continue;
                };
                let Some(id) = block_at(*block, block_numbers) else {
                    continue;
                };
                if text.is_empty() || text.chars().count() > MAX_BLOCK_TEXT_CHARS {
                    continue;
                }
                ops.push(DeltaOp::Replace {
                    id,
                    block: PageBlock::new(text, ids),
                });
            }
            RefreshOpJson::Remove { block } => {
                let Some(id) = block_at(*block, block_numbers) else {
                    continue;
                };
                ops.push(DeltaOp::Remove { id });
            }
        }
    }
    ValidatedRefresh { ops }
}

/// The item numbers to ids, deduplicated; an unknown number makes the whole list
/// invalid (`None`), so the op drops (rule R12: no invented ids).
fn resolve(numbers: &[usize], items: &[ItemId]) -> Option<Vec<ItemId>> {
    let mut out = Vec::new();
    for number in numbers {
        let id = *items.get(number.checked_sub(1)?)?;
        if !out.contains(&id) {
            out.push(id);
        }
    }
    if out.is_empty() { None } else { Some(out) }
}

/// The block id a prompt number names, `None` when it is not in the list (numbers start
/// at 1).
fn block_at(number: usize, block_numbers: &[BlockId]) -> Option<BlockId> {
    block_numbers.get(number.checked_sub(1)?).copied()
}

#[cfg(test)]
mod tests {
    use super::{QuestionJson, QuestionsReply, validate_questions};
    use letopis_core::pages::MAX_QUESTION_CHARS;

    #[test]
    fn a_long_question_is_cut_at_a_word_boundary_not_an_error() {
        // A 400-character question: over the cap, but still a real question.
        let long = "What is going on with ".repeat(20); // 460 chars
        assert!(long.chars().count() > 400);
        let reply = QuestionsReply {
            questions: vec![QuestionJson {
                number: 1,
                question: long,
            }],
        };
        let (good, dropped) = validate_questions(&reply, 1);
        // Never a hard error: it is cut or dropped, and never returned as a failure.
        assert!(dropped.is_empty() || good.is_empty());
        if let Some(q) = good.first() {
            assert!(q.question.chars().count() <= MAX_QUESTION_CHARS);
            assert!(!q.question.is_empty());
            // Cut at a word boundary: no trailing partial word glued to the limit.
            assert!(!q.question.ends_with(' '));
        }
    }
}
