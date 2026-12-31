//! The signals phase: what earns a page. The built-in pages — the me page and the
//! person pages — are created here without a proposal; every other page is proposed from
//! a signal: a cluster of open items sharing a scope (a condition they wait on, a topic,
//! a project) or a question the user keeps asking. The user decides through a card; a scope they rejected is never proposed again, and at most one page proposal
//! goes out a night. A scope the model declines (phrases nothing from it) is remembered
//! by scope key until its evidence grows, and the night tries the next candidate — at
//! most three phrasing calls. No page kind, name or word trigger
//! is fixed in code: the model phrases the question, the user accepts the page.

mod propose;
mod screen;

use super::context;
use crate::deps::Deps;
use crate::error::EngineError;
use jiff::Timestamp;
use letopis_core::change::{ChangeOp, ChangeSet, RunKind};
use letopis_core::ids::{ItemId, RunId};
use letopis_core::item::{Item, ItemKind};
use letopis_core::pages::{BuiltIn, MAX_QUESTION_CHARS, PageScope};
use letopis_core::ports::ItemQuery;
use std::collections::{BTreeMap, HashSet};

use propose::ProposalOutcome;
pub use screen::{DropReason, Dropped};
pub(super) use screen::{dropped_candidates, tonight_candidates};
use screen::{remember_decline, screen};

/// A person page is created once a person has this many items about them.
const PERSON_MIN_ITEMS: usize = 3;
/// The question a built-in person page starts with, the title cut to fit.
const PERSON_QUESTION_PREFIX: &str = "Who is ";
const PERSON_QUESTION_SUFFIX: &str = " to me?";
/// The question the built-in me page starts with.
const ME_QUESTION: &str = "Who am I?";

/// What the signals phase did tonight.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct SignalReport {
    /// The me page was created (the first night).
    pub me_page_created: bool,
    /// Person pages created without a proposal.
    pub persons_created: usize,
    /// A page proposal went out.
    pub proposed: bool,
    /// A proposal was already live for the best candidate (the dedupe refused it).
    pub already: usize,
}

/// The signals phase: the built-in pages, then at most one page proposal. `source_run`
/// is the night's run id, recorded on the page proposal.
///
/// # Errors
///
/// [`EngineError::Store`] with any store failure, [`EngineError::Model`] when a call
/// fails, [`EngineError::Invalid`] when a prompt template is broken. An invalid model
/// reply is not an error here — the proposal waits for the next night.
pub async fn signals(
    deps: &Deps,
    now: Timestamp,
    source_run: Option<RunId>,
) -> Result<SignalReport, EngineError> {
    let me_page_created = ensure_me_page(deps, now).await?;
    let persons_created = person_pages(deps, now).await?;
    // Backpressure: with a backlog of waiting proposals no page is proposed; the
    // built-in pages above still came, and the refresh and archive run after this phase.
    let backlog = crate::proposals::waiting_count(deps).await? >= crate::proposals::BACKLOG_STOP;
    // An accepted page the user undid counts as a no: its mark is written, backlog or not.
    let screening = screen(deps, now).await?;
    for (key, items) in &screening.undone {
        remember_decline(deps, key, *items).await?;
    }
    let candidates = if backlog {
        tracing::info!("pages: no page proposal, the proposals backlog is full");
        Vec::new()
    } else {
        screening.kept
    };
    let mut report = SignalReport {
        me_page_created,
        persons_created,
        proposed: false,
        already: 0,
    };
    // At most one proposal a night, at most MAX_SIGNAL_CALLS model calls: a declined
    // candidate is remembered by scope key and the night tries the next one. A candidate
    // the model could not phrase twice waits for the next
    // night and ends the night's trying — the model is failing, not deciding.
    let mut calls = 0u32;
    for candidate in &candidates {
        if calls >= MAX_SIGNAL_CALLS {
            tracing::info!("pages: the signals phase spent its calls; the rest wait");
            break;
        }
        match propose::propose(deps, candidate, now, &mut calls, source_run).await? {
            ProposalOutcome::Proposed => {
                report.proposed = true;
                break;
            }
            ProposalOutcome::Already => report.already += 1,
            ProposalOutcome::Declined => {
                remember_decline(deps, &candidate.scope.scope_key(), candidate.items.len()).await?;
            }
            ProposalOutcome::GaveUp => break,
            ProposalOutcome::Skipped => {}
        }
    }
    Ok(report)
}

/// The built-in me page: it always exists, so the first night creates it. The question is
/// the built-in one; the first refresh fills the sections the model chooses. Returns
/// whether this night created it: the morning line says "the me
/// page" only on the creation night, not every night the page exists.
async fn ensure_me_page(deps: &Deps, now: Timestamp) -> Result<bool, EngineError> {
    if deps.store.page_by_scope(&PageScope::Me).await?.is_some() {
        return Ok(false);
    }
    let set = ChangeSet {
        run: RunKind::Page,
        capture: None,
        ops: vec![ChangeOp::CreatePage {
            question: ME_QUESTION.to_string(),
            scope: PageScope::Me,
            built_in: Some(BuiltIn::Me),
            sensitivity: letopis_core::item::Sensitivity::Normal,
            reason: "the built-in me page".to_string(),
        }],
        role: None,
        model: None,
    };
    deps.store.apply(set, now).await?;
    Ok(true)
}

/// The person pages: one is created without a proposal once a person has at least
/// [`PERSON_MIN_ITEMS`] items about them and no page yet. The user's own item is skipped
/// — the me page is theirs. Returns how many were created. Only the people who have no
/// page yet and are not the user are asked about, in one batched query: an empty list
/// asks nothing, so the read never touches the whole table.
async fn person_pages(deps: &Deps, now: Timestamp) -> Result<usize, EngineError> {
    let owner = context::owner_item(deps).await?;
    let persons = deps
        .store
        .list_items(&ItemQuery {
            kinds: vec![ItemKind::Person],
            limit: 0,
            ..ItemQuery::default()
        })
        .await?;
    let held: HashSet<String> = deps
        .store
        .list_pages(true)
        .await?
        .iter()
        .map(|page| page.scope.scope_key())
        .collect();
    // One query over the ids of the people without a page yet — the user and the held
    // ones are skipped before the read, not after it.
    let mut asked: Vec<ItemId> = Vec::new();
    for person in &persons {
        let scope = PageScope::Person { item: person.id };
        if owner == Some(person.id) || held.contains(&scope.scope_key()) {
            continue;
        }
        asked.push(person.id);
    }
    let mut by_person: BTreeMap<ItemId, Vec<Item>> = BTreeMap::new();
    if !asked.is_empty() {
        for item in deps
            .store
            .list_items(&ItemQuery {
                persons: asked,
                limit: 0,
                ..ItemQuery::default()
            })
            .await?
        {
            if let Some(person) = item.person {
                by_person.entry(person).or_default().push(item);
            }
        }
    }
    let mut created = 0;
    for person in persons {
        if owner == Some(person.id) {
            continue;
        }
        let scope = PageScope::Person { item: person.id };
        if held.contains(&scope.scope_key()) {
            continue;
        }
        let Some(items) = by_person.get(&person.id) else {
            continue;
        };
        if items.len() < PERSON_MIN_ITEMS {
            continue;
        }
        let question = person_question(&person.title);
        // The question holds the person's title, so the page takes their level too:
        // it is right from the start, and the build request goes out with it.
        let sensitivity = crate::context::sensitivity_of(items).stricter(person.sensitivity);
        let set = ChangeSet {
            run: RunKind::Page,
            capture: None,
            ops: vec![ChangeOp::CreatePage {
                question,
                scope,
                built_in: Some(BuiltIn::Person),
                sensitivity,
                reason: format!("{} items about them", items.len()),
            }],
            role: None,
            model: None,
        };
        deps.store.apply(set, now).await?;
        created += 1;
    }
    Ok(created)
}

/// The built-in person page's starting question: the title in plain words, cut
/// char-safely so the question stays within the cap. Nothing refines it later — it is
/// the built-in page's fixed starting point.
#[must_use]
pub fn person_question(title: &str) -> String {
    let room = MAX_QUESTION_CHARS
        .saturating_sub(PERSON_QUESTION_PREFIX.chars().count())
        .saturating_sub(PERSON_QUESTION_SUFFIX.chars().count());
    let cut: String = title.chars().take(room).collect();
    format!("{PERSON_QUESTION_PREFIX}{cut}{PERSON_QUESTION_SUFFIX}")
}

/// The model-call cap of the signals phase for one night: a
/// declined candidate lets the next one through, but the night spends at most three
/// calls phrasing between them.
pub(super) const MAX_SIGNAL_CALLS: u32 = 3;
