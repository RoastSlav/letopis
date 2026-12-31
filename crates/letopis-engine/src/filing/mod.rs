//! The quick pass's model output (rule R13): the JSON shape the model answers with, the
//! translation of it into a [`ChangeSet`], and the [`Summary`] the receipt and answer
//! steps use. All pure data: no ports, no ids from the model, only numbers that map back.
//!
//! The JSON types and their parsing live in [`json`], the translation's working state in
//! [`build`], the known-items index in [`known`], and the status/kind mapping in [`map`].

mod acquired;
mod adds;
mod build;
mod dates;
mod dedupe;
mod fetch_guard;
mod json;
mod known;
mod map;
mod numbered;
mod people;
mod self_facts;
mod verdicts;
mod waiting;

#[cfg(test)]
mod acquired_tests;
#[cfg(test)]
mod dedupe_tests;
#[cfg(test)]
mod due_tests;
#[cfg(test)]
mod provenance_tests;
#[cfg(test)]
mod rename_tests;
#[cfg(test)]
mod repeat_tests;
#[cfg(test)]
mod sensitivity_tests;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod waits_tests;

use crate::context::FilingContext;
pub(crate) use adds::insert_line;
use build::Builder;
use jiff::Timestamp;
use jiff::civil::Date;
use jiff::tz::TimeZone;
use letopis_core::capture::Capture;
use letopis_core::change::{ChangeSet, RunKind};
use letopis_core::ids::ItemId;
use letopis_core::item::{Item, ItemKind, MAX_TITLE_CHARS};
use letopis_core::ports::SearchHit;
use letopis_core::web_page::LinkPage;
use numbered::{items, updates};
use people::people_and_projects;
use self_facts::self_facts;
use std::collections::BTreeMap;
use thiserror::Error;
pub(crate) use verdicts::body_with_earlier;
use waiting::waiting;

pub use dates::Due;
pub use json::{
    FilingJson, Intent, NewItemJson, NewItemKind, PersonJson, ProjectJson, SelfJson, UpdateJson,
    UpdateRepeat, UpdateStatus, Verdict, VerdictJson, WordFixJson, parse_filing,
};
pub use known::Known;

/// Longest title kept from a model reply: core's [`MAX_TITLE_CHARS`].
pub(super) const TITLE_CAP: usize = MAX_TITLE_CHARS;
/// Longest details or body kept from a model reply. Shared with the check step's reply
/// caps (crate-internal).
pub(crate) const BODY_CAP: usize = 2000;
/// Longest single fact kept from a model reply.
pub(super) const FACT_CAP: usize = 300;

/// Why a filing reply was refused; the pass gives the model one repair attempt (R13).
#[derive(Debug, Error)]
pub enum FilingError {
    /// The reply names a number that is not in the numbered list.
    #[error("item number {0} is not in the numbered list")]
    UnknownNumber(usize),
    /// The reply names a number that is a listed item but not a waiting item.
    #[error("item number {0} is not a waiting item")]
    NotWaitingNumber(usize),
    /// The reply broke a rule of the filing.
    #[error("{0}")]
    Invalid(String),
}

/// A waiting item whose condition the message met, for the receipt: its title and
/// the condition it waited on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MetWaiting {
    /// The item's title.
    pub title: String,
    /// The condition it waited on.
    pub waiting_on: String,
}

/// What the filing understood, for the receipt and the answer step.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Summary {
    /// What the message meant.
    pub intent: Intent,
    /// The question to answer, when there is one.
    pub question: Option<String>,
    /// New items as (kind, title).
    pub created: Vec<(ItemKind, String)>,
    /// Items or names this filing updated.
    pub updated: Vec<String>,
    /// Items the message closed, as "title → status".
    pub closed: Vec<String>,
    /// Waiting items whose condition the message met.
    pub met: Vec<MetWaiting>,
    /// People the message mentioned or taught about.
    pub people: Vec<String>,
    /// Titles of stored items this filing raised to `Sensitive` (the receipt marks them
    /// with a lock). Items the filing created sensitive are marked from their drafts.
    pub raised: Vec<String>,
    /// Things the filing dropped or could not use, in words (a URL the model was not
    /// shown, …), for the receipt.
    pub warnings: Vec<String>,
    /// Internal notes (logged, not shown to the user): auto-filled verdicts and other
    /// bookkeeping the receipt must not surface.
    pub notes: Vec<String>,
    /// The search hits the filing's context made — ids and scores — carried out so a
    /// later step (the nudge) reuses them without a second search or embedding
    /// request for the same text. Empty when the filing ran without a search.
    pub search_hits: Vec<SearchHit>,
}

/// The trimmed, non-empty strings of `values`.
pub(super) fn trimmed(values: &[String]) -> impl Iterator<Item = &str> {
    values.iter().map(|v| v.trim()).filter(|v| !v.is_empty())
}

/// The trimmed string when it is non-empty, else `None`.
pub(super) fn text(value: Option<&str>) -> Option<String> {
    value
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

/// Whether a person's body already carries `fact` as a line (ignoring case and edges).
pub(super) fn body_has_line(body: &str, fact: &str) -> bool {
    body.lines().any(|l| l.trim().eq_ignore_ascii_case(fact))
}

/// Whether the model's URL was shown to it (R12): exactly in the capture's raw text or
/// transcript, or one of the fetched pages' URLs. A trailing `/` does not matter.
pub(super) fn url_was_shown(url: &str, capture: &Capture) -> bool {
    let bare = url.trim_end_matches('/');
    let texts = [
        capture.input.raw_text.as_str(),
        capture.enrichment.transcript.as_deref().unwrap_or(""),
    ];
    if texts.iter().any(|text| text.contains(bare)) {
        return true;
    }
    capture.enrichment.pages.iter().any(|page| match page {
        LinkPage::Fetched(page) => {
            page.url.trim_end_matches('/') == bare || page.final_url.trim_end_matches('/') == bare
        }
        LinkPage::Failed { url: failed, .. } => failed.trim_end_matches('/') == bare,
    })
}

/// Resolves a due shape to a date: the calendar math against the capture's
/// own time in the user's zone. Every shape resolves;
/// warning and `None` only when the math overflows — a bad shape never reaches here,
/// it was refused at the parse boundary (R13).
fn parse_due(due: &Due, what: &str, said_at: Timestamp, tz: &TimeZone) -> Option<Date> {
    match dates::resolve(due, said_at, tz) {
        Some(due) => Some(due),
        None => {
            tracing::warn!(what, "dropped a due date whose math overflowed");
            None
        }
    }
}

/// Translates the model's reply into a change set and a summary. Pure data (rule R13):
/// item numbers map through `ctx.items`, names through `known`; a number that is not in
/// the list is an error, so the pass can ask for a repair.
///
/// # Errors
///
/// [`FilingError::UnknownNumber`] for a number the list does not have,
/// [`FilingError::NotWaitingNumber`] for a "met" number that is not a waiting item,
/// [`FilingError::Invalid`] for a reply that breaks a filing rule (an empty title, a
/// status the kind cannot have, an invalid change set).
pub fn to_change_set(
    json: &FilingJson,
    ctx: &FilingContext,
    capture: &Capture,
    known: &Known,
) -> Result<(ChangeSet, Summary), FilingError> {
    // Without the stored candidates there is nothing for a verdict to work on (dates,
    // bodies); the quick pass uses [`to_change_set_with`], which carries them. The time
    // zone only matters for relative dates, which the given callers do not use. The
    // owner is unknown here, so self facts wait for a name.
    to_change_set_with(
        json,
        ctx,
        capture,
        known,
        None,
        &[],
        &BTreeMap::new(),
        &TimeZone::UTC,
    )
}

/// [`to_change_set`] with the numbered items as the store holds them (`candidates`), so
/// the verdicts can work on the items' dates and bodies: the code decides
/// order by comparing the message's date with each item's newest **stated** time
/// (`stated_at`: the max `said_at` over the item's captures, the apply time only when
/// there are none), and a `changes` verdict
/// keeps the old value as a dated line. `owner` is the kv-marked owner: self
/// facts become notes about it. `tz` is the user's zone: relative due dates ("next
/// Friday") resolve from the capture's own time in it.
///
/// # Errors
///
/// As [`to_change_set`].
#[allow(
    clippy::too_many_arguments,
    reason = "one argument per fact the translation reads, plus the owner"
)]
pub fn to_change_set_with(
    json: &FilingJson,
    ctx: &FilingContext,
    capture: &Capture,
    known: &Known,
    owner: Option<ItemId>,
    candidates: &[Item],
    stated_at: &BTreeMap<ItemId, Timestamp>,
    tz: &TimeZone,
) -> Result<(ChangeSet, Summary), FilingError> {
    let mut b = Builder::new(capture.input.sensitivity, capture.input.source);
    let mut summary = Summary {
        intent: json.intent,
        question: text(json.question.as_deref()),
        ..Summary::default()
    };
    people_and_projects(json, &mut b, &mut summary, known)?;
    self_facts(json, owner, known, &mut b)?;
    items(json, ctx, &mut b, known, capture, candidates, tz)?;
    updates(
        json,
        ctx,
        capture,
        candidates,
        known,
        &mut b,
        &mut summary,
        tz,
    )?;
    waiting(json, ctx, &mut b, &mut summary)?;
    verdicts::verdicts(
        json,
        ctx,
        capture,
        candidates,
        stated_at,
        tz,
        &mut b,
        &mut summary,
    )?;
    // Duplicates are resolved last — a stored item an `updates` entry
    // or a verdict already changed keeps that change and the new item is dropped;
    // an untouched one takes the new item's fields as an update. An `unrelated`
    // verdict changes nothing, so it leaves the item untouched and the new item
    // still becomes the update.
    dedupe::resolve(&mut b, json, capture, candidates, tz, &mut summary);
    // A failed fetch stays the link's status, never an item's details —
    // drop any proposed body/details carrying one of the capture's recorded fetch errors.
    fetch_guard::scrub(&mut b.ops, capture, &mut b.warnings);
    summary.created = std::mem::take(&mut b.created);
    summary.people = std::mem::take(&mut b.people);
    summary.warnings = std::mem::take(&mut b.warnings);
    summary.raised = std::mem::take(&mut b.raised);
    let set = ChangeSet {
        run: RunKind::Filing,
        capture: Some(capture.id),
        ops: b.ops,
        role: None,
        model: None,
    };
    set.validate()
        .map_err(|e| FilingError::Invalid(e.to_string()))?;
    Ok((set, summary))
}
