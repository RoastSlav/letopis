//! The knowledge dream's model output (rule R13): the JSON shape the `tidy` role answers
//! with, parsed once at the boundary. Every proposal is validated on its own: an unknown number, a bad kind or an over-cap field drops
//! *that proposal*; the reply is worth a repair only when it cannot be parsed or nothing
//! valid is left. The model refers to items only by their numbers (rule R12).

use letopis_core::item::Item;
use letopis_core::proposal::ProposalKind;
use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Most proposals one night may store.
pub const MAX_PROPOSALS: usize = 3;
/// Most evidence items one proposal may carry: the kinds of this module
/// name exactly two, the cap is the belt to the JSON shape's braces.
pub const MAX_EVIDENCE: usize = 5;
/// Longest a proposal's summary may be (short reasons and facts, R13; the same cap the
/// stored proposal enforces).
pub const SUMMARY_CAP: usize = 300;

/// Why a reply was refused; the step gives the model one repair attempt (R13).
#[derive(Debug, Error)]
#[error("{0}")]
pub struct KnowledgeError(pub String);

/// One proposed finding as the model wrote it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProposalJson {
    /// `"link"`, `"contradiction"` or `"stale"`.
    pub kind: String,
    /// The two item numbers (rule R12): the subject first, the other second. For a stale
    /// proposal the subject is the older item and the other is the newer one.
    pub items: Vec<usize>,
    /// One short line naming what belongs together, contradicts or is stale.
    pub summary: String,
}

/// The model's whole reply; an empty list is the normal answer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct KnowledgeReply {
    /// The proposals it made.
    #[serde(default)]
    pub proposals: Vec<ProposalJson>,
}

/// One proposal that passed validation: the kind, the two numbers and the summary.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Validated {
    /// What it is about.
    pub kind: ProposalKind,
    /// The two shown item numbers, subject first.
    pub numbers: [usize; 2],
    /// The summary, trimmed and within [`SUMMARY_CAP`].
    pub summary: String,
}

/// Parses the model's reply into a [`KnowledgeReply`], tolerating code fences or a
/// sentence around the JSON (rule R13: the reply is data, parsed once and validated).
///
/// # Errors
///
/// [`KnowledgeError`] when the reply is not a JSON object of the knowledge shape.
pub fn parse(text: &str) -> Result<KnowledgeReply, KnowledgeError> {
    crate::reply_json::parse_json_lenient::<KnowledgeReply>(text)
        .map_err(|e| KnowledgeError(format!("the reply is not valid JSON: {e}")))
}

/// Validates every proposal on its own against what the prompt showed: the good ones come back as [`Validated`], each bad one drops with its reason.
/// The reply's proposals past [`MAX_PROPOSALS`] are over the cap and drop.
pub fn validate(reply: &KnowledgeReply, shown: &[Item]) -> (Vec<Validated>, Vec<String>) {
    let mut good = Vec::new();
    let mut dropped = Vec::new();
    for (index, proposal) in reply.proposals.iter().enumerate() {
        if index >= MAX_PROPOSALS {
            dropped.push(format!(
                "proposal {} is over the cap of {MAX_PROPOSALS} a night",
                index + 1
            ));
            continue;
        }
        match validate_one(proposal, shown) {
            Ok(valid) => good.push(valid),
            Err(reason) => dropped.push(reason),
        }
    }
    (good, dropped)
}

/// One proposal's rules: a known kind, exactly two known and distinct item numbers, and
/// a summary that is not blank and within [`SUMMARY_CAP`].
///
/// # Errors
///
/// The reason the proposal drops, in plain words.
fn validate_one(proposal: &ProposalJson, shown: &[Item]) -> Result<Validated, String> {
    let kind = match proposal.kind.as_str() {
        "link" => ProposalKind::Link,
        "contradiction" => ProposalKind::Contradiction,
        "stale" => ProposalKind::Stale,
        other => {
            return Err(format!(
                "unknown kind {other:?}; the kinds are link, contradiction, stale"
            ));
        }
    };
    if proposal.items.len() != 2 {
        return Err(format!(
            "the {} proposal has {} item numbers; exactly two are needed",
            kind.as_str(),
            proposal.items.len()
        ));
    }
    let [first, second] = [proposal.items[0], proposal.items[1]];
    if first == second {
        return Err(format!(
            "the {} proposal names item {first} twice",
            kind.as_str()
        ));
    }
    for number in [first, second] {
        if crate::prompt::item_at(shown, number).is_none() {
            return Err(format!(
                "the {} proposal names item number {number}, which is not in the list",
                kind.as_str()
            ));
        }
    }
    let summary = proposal.summary.trim();
    if summary.is_empty() {
        return Err(format!("the {} proposal has no summary", kind.as_str()));
    }
    let chars = summary.chars().count();
    if chars > SUMMARY_CAP {
        return Err(format!(
            "the {} proposal's summary is {chars} characters; at most {SUMMARY_CAP}",
            kind.as_str()
        ));
    }
    Ok(Validated {
        kind,
        numbers: [first, second],
        summary: summary.to_string(),
    })
}
