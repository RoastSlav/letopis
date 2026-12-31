//! The refresh and archive phases. A page refreshes only when something in its
//! scope changed since its last refresh — read from the change log —
//! at most [`MAX_REFRESH_PER_NIGHT`] pages a night, most-changed first, and not within
//! [`MIN_INTERVAL`] of its last refresh (a burst of changes folds into one). A refresh is
//! a **delta**: the model returns operations, the blocks it does not mention are copied
//! unchanged (no drift); a page whose last refresh is over [`REBUILD_AFTER`] old is
//! rebuilt from scratch (the weekly cycle clears any drift the deltas missed). Archive
//! comes by state, never by time: a non-built-in page whose scope has no open items left
//! goes to the archive and comes back by itself when a new open item enters its scope; a
//! person page whose person is removed goes to the archive too and comes back
//! when the person is not removed; the me page is never archived automatically.

mod archiving;

use super::context;
use super::prompt;
use super::reply::{self, DeltaOp};
use crate::deps::Deps;
use crate::dream::CALLS_WITH_REPAIR;
use crate::dream::run::Budget;
use crate::error::EngineError;
use jiff::{SignedDuration, Timestamp};
use letopis_core::change::{ChangeOp, ChangeSet, RunKind};
use letopis_core::error::StoreError;
use letopis_core::model::{ModelRequest, Role};
use letopis_core::pages::{KnowledgePage, PageSection};

pub use archiving::{ArchiveReport, archive};

/// At most this many pages refresh a night, most-changed first.
const MAX_REFRESH_PER_NIGHT: usize = 5;
/// The minimum interval between refreshes — about one night: a burst of changes folds
/// into one refresh, the next night's catches whatever is still open.
const MIN_INTERVAL: SignedDuration = SignedDuration::from_hours(20);
/// A page whose last refresh is this old is rebuilt from scratch.
const REBUILD_AFTER: SignedDuration = SignedDuration::from_hours(24 * 7);

/// What the refresh phase did tonight.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct RefreshReport {
    /// Pages refreshed (delta or rebuild).
    pub refreshed: usize,
    /// Pages already current: a valid reply with no ops moved the refresh time and
    /// changed nothing.
    pub unchanged: usize,
    /// Pages whose model reply was not valid twice; they wait for the next night.
    pub gave_up: usize,
    /// Pages whose refresh failed outright (a store or model failure): logged and
    /// counted, never holding the night — the other pages still run.
    pub failed: usize,
    /// Pages that moved under the model call (a retraction, an undo) and were skipped
    /// tonight rather than written stale.
    pub skipped: usize,
}

/// What one page's refresh ended as.
#[derive(Debug, PartialEq, Eq)]
enum Outcome {
    /// The page was refreshed.
    Refreshed,
    /// The page was already current: a valid reply with no ops moved the refresh time,
    /// and the night counts it apart from a refresh.
    Unchanged,
    /// The model's reply was not valid twice; the page waits for the next night.
    GaveUp,
    /// The page moved under the model call — a retraction, an undo, the user — and
    /// the refresh skipped it tonight rather than write stale content over it.
    Skipped,
}

/// The refresh phase: the changed pages, most-changed first, at most
/// [`MAX_REFRESH_PER_NIGHT`], each within the run's budget and window.
///
/// # Errors
///
/// [`EngineError::Store`] with any store failure, [`EngineError::Model`] when a call
/// fails, [`EngineError::Invalid`] when a prompt template is broken. An invalid model
/// reply is not an error here — the page waits for the next night.
pub async fn refresh(
    deps: &Deps,
    now: Timestamp,
    budget: &Budget,
    deadline: Timestamp,
) -> Result<RefreshReport, EngineError> {
    let mut report = RefreshReport::default();
    let mut candidates: Vec<(KnowledgePage, usize)> = Vec::new();
    for page in deps.store.list_pages(false).await? {
        // A burst folds into one refresh: not within MIN_INTERVAL of the last one.
        if let Some(at) = page.refreshed_at
            && let Some(next) = at.checked_add(MIN_INTERVAL).ok()
            && now < next
        {
            continue;
        }
        let changes = context::scope_changes(deps, &page).await?;
        if changes == 0 {
            // Nothing in the scope changed: no call.
            continue;
        }
        candidates.push((page, changes));
    }
    // Most-changed first; the page id breaks ties deterministically.
    candidates.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.id.cmp(&b.0.id)));
    candidates.truncate(MAX_REFRESH_PER_NIGHT);
    for (page, _changes) in candidates {
        let now = deps.clock.now();
        if now >= deadline {
            tracing::info!("pages: the window ended; the remaining pages wait");
            break;
        }
        // The room for the call plus its repair, checked before every page: a page never spends the run's last call on a repair it cannot finish.
        if budget.remaining() < CALLS_WITH_REPAIR {
            tracing::info!("pages: fewer than two calls left; the remaining pages wait");
            break;
        }
        match refresh_one(deps, &page, now).await {
            Ok(Outcome::Refreshed) => report.refreshed += 1,
            Ok(Outcome::Unchanged) => report.unchanged += 1,
            Ok(Outcome::GaveUp) => report.gave_up += 1,
            Ok(Outcome::Skipped) => report.skipped += 1,
            // One page's failure never stops the night: logged,
            // counted, and the next page still runs.
            Err(e) => {
                tracing::warn!(
                    page = %page.id,
                    error = %e,
                    "the page refresh failed; the night goes on"
                );
                report.failed += 1;
            }
        }
    }
    Ok(report)
}

/// One page's refresh: a full rebuild when it has never been refreshed or the last one is
/// over [`REBUILD_AFTER`] old, a delta edit otherwise. [`Outcome::GaveUp`] when the model's
/// reply was not valid twice; [`Outcome::Skipped`] when the page moved under the model
/// call — never written stale.
async fn refresh_one(
    deps: &Deps,
    page: &KnowledgePage,
    now: Timestamp,
) -> Result<Outcome, EngineError> {
    let scope_items = context::scope_items(deps, &page.scope, false).await?;
    let items = scope_items.items;
    let ids = context::shown_ids(&items);
    // A full rebuild when the page has never been refreshed or the last one is over a
    // week old (the weekly cycle clears any drift the deltas missed).
    let rebuild = match page.refreshed_at {
        None => true,
        Some(at) => at.checked_add(REBUILD_AFTER).map_or(true, |due| now >= due),
    };
    let (sections, current) = if rebuild {
        match build_fresh(deps, page, &items, scope_items.cut).await? {
            Some(sections) => (sections, false),
            None => return Ok(Outcome::GaveUp),
        }
    } else {
        match edit_delta(deps, page, &items, &ids, scope_items.cut).await? {
            DeltaOutcome::Edited(sections) => (sections, false),
            // The page is already current — the sections stay
            // as they are, the refresh time moves so the same change does not
            // re-trigger every night, and the night counts it as unchanged.
            DeltaOutcome::Current => (page.sections.clone(), true),
            DeltaOutcome::GaveUp => return Ok(Outcome::GaveUp),
        }
    };
    // The page may have moved under the model call — a retraction,
    // an undo, the user — and writing the sections read at the start would undo that.
    // Re-read before writing: a page whose version moved is skipped tonight, never
    // written stale.
    let Some(fresh) = deps.store.page(page.id).await? else {
        return Ok(Outcome::Skipped); // gone: nothing to refresh.
    };
    if fresh.version != page.version {
        tracing::info!(
            page = %page.id,
            "the page changed under the refresh; it waits for the next night"
        );
        return Ok(Outcome::Skipped);
    }
    // The page takes the strictest sensitivity of everything it cites now: it never
    // reaches a looser request than its material.
    let cited: Vec<_> = sections
        .iter()
        .flat_map(|s| s.blocks.iter())
        .flat_map(|b| b.based_on.iter().copied())
        .collect();
    let cited_items = deps.store.items_by_id(&cited).await?;
    let sensitivity = page
        .sensitivity
        .stricter(crate::context::sensitivity_of(&cited_items));
    let set = ChangeSet {
        run: RunKind::Page,
        capture: None,
        ops: vec![ChangeOp::UpdatePage {
            id: page.id,
            question: None,
            sections: sections.clone(),
            sensitivity,
            archived: false,
            refreshed_at: Some(now),
            reason: if current {
                "the page was already current".to_string()
            } else if rebuild {
                "the weekly rebuild".to_string()
            } else {
                "the delta refresh".to_string()
            },
        }],
        role: None,
        model: None,
    };
    // the store checks the version this refresh read while it writes, so a
    // change that landed after the re-read is refused instead of overwritten.
    match deps
        .store
        .apply_if_unchanged(set, &[(page.id, fresh.version)], now)
        .await
    {
        Err(StoreError::Conflict(_)) => {
            tracing::info!(
                page = %page.id,
                "the page changed under the write; it waits for the next night"
            );
            return Ok(Outcome::Skipped);
        }
        result => result?,
    };
    Ok(if current {
        Outcome::Unchanged
    } else {
        Outcome::Refreshed
    })
}

/// The full rebuild: the model chooses the sections from scratch (the first build and the
/// weekly cycle). `None` when the reply was not valid twice. `cut` says the scope list
/// is cut to its newest slice.
async fn build_fresh(
    deps: &Deps,
    page: &KnowledgePage,
    items: &[letopis_core::item::Item],
    cut: bool,
) -> Result<Option<Vec<PageSection>>, EngineError> {
    let (system, user) = prompt::render_build(&page.question, items, cut)?;
    let sensitivity = page
        .sensitivity
        .stricter(crate::context::sensitivity_of(items));
    let mut bad_reply = String::new();
    let mut last_error = String::new();
    for attempt in 0..2 {
        let message = crate::prompt::repair_message(&user, &bad_reply, &last_error, attempt);
        let request = ModelRequest {
            role: Role::Tidy,
            system: system.clone(),
            user: message,
            images: Vec::new(),
            json: true,
            reasoning: true,
            sensitivity,
        };
        let text = deps.models.complete(request).await?.text;
        let parsed = match reply::parse_build(&text) {
            Ok(parsed) => parsed,
            Err(e) => {
                bad_reply = text;
                last_error = e.to_string();
                continue;
            }
        };
        match reply::validate_build(&parsed, &context::shown_ids(items)) {
            Ok(build) => return Ok(Some(build.sections)),
            Err(e) => {
                bad_reply = text;
                last_error = e.to_string();
            }
        }
    }
    tracing::warn!(
        page = %page.id,
        error = %last_error,
        "the page build was not valid twice; the page waits for the next night"
    );
    Ok(None)
}

/// The delta edit: the model returns operations over the shown blocks; the ones it does
/// not mention are copied unchanged. [`DeltaOutcome::GaveUp`] when the reply was not
/// valid twice; [`DeltaOutcome::Current`] when a valid reply carried no ops. `cut` says
/// the scope list is cut to its newest slice.
async fn edit_delta(
    deps: &Deps,
    page: &KnowledgePage,
    items: &[letopis_core::item::Item],
    ids: &[letopis_core::ids::ItemId],
    cut: bool,
) -> Result<DeltaOutcome, EngineError> {
    let (section_lines, block_numbers) = context::section_lines(page);
    let (system, user) = prompt::render_refresh(&page.question, &section_lines, items, cut)?;
    let sensitivity = page
        .sensitivity
        .stricter(crate::context::sensitivity_of(items));
    let mut bad_reply = String::new();
    let mut last_error = String::new();
    for attempt in 0..2 {
        let message = crate::prompt::repair_message(&user, &bad_reply, &last_error, attempt);
        let request = ModelRequest {
            role: Role::Tidy,
            system: system.clone(),
            user: message,
            images: Vec::new(),
            json: true,
            reasoning: true,
            sensitivity,
        };
        let text = deps.models.complete(request).await?.text;
        let parsed = match reply::parse_refresh(&text) {
            Ok(parsed) => parsed,
            Err(e) => {
                bad_reply = text;
                last_error = e.to_string();
                continue;
            }
        };
        let validated = reply::validate_refresh(&parsed, ids, &block_numbers);
        if !parsed.ops.is_empty() && validated.ops.is_empty() {
            // Every op dropped: the reply is worth the repair attempt.
            bad_reply = text;
            last_error = "no op survived validation".to_string();
            continue;
        }
        if validated.ops.is_empty() {
            // No ops at all: a valid reply with nothing to
            // change means the page is current — the refresh time moves so the same
            // change does not re-trigger every night, and the night counts it as
            // unchanged, not given up on.
            return Ok(DeltaOutcome::Current);
        }
        let sections = apply_ops(&page.sections, &validated.ops);
        // The caps hold over the result, not op by op: an append past
        // the section's limit is an invalid reply — repaired once, then given up on
        // that page only — never a store failure that holds the night.
        if let Err(e) = letopis_core::pages::validate_content(&page.question, &sections) {
            bad_reply = text;
            last_error = format!("the result breaks the page caps: {e}");
            continue;
        }
        return Ok(DeltaOutcome::Edited(sections));
    }
    tracing::warn!(
        page = %page.id,
        error = %last_error,
        "the page refresh was not valid twice; the page waits for the next night"
    );
    Ok(DeltaOutcome::GaveUp)
}

/// What a delta edit ended as.
enum DeltaOutcome {
    /// The model's reply was not valid twice; the page waits for the next night.
    GaveUp,
    /// The reply carried ops: the sections after them.
    Edited(Vec<PageSection>),
    /// The reply was valid and carried no ops: the page is already current.
    Current,
}

/// The delta ops applied to the page's sections: append adds to a section (created when
/// missing), replace swaps a block's text and citations, remove drops a block. Blocks the
/// ops do not mention are copied unchanged (no drift); a section whose blocks all went is
/// dropped (an `UpdatePage` never holds an empty section).
#[must_use]
pub fn apply_ops(sections: &[PageSection], ops: &[DeltaOp]) -> Vec<PageSection> {
    let mut out: Vec<PageSection> = sections.to_vec();
    for op in ops {
        match op {
            DeltaOp::Append { section, block } => {
                match out.iter_mut().find(|s| s.name == *section) {
                    Some(s) => s.blocks.push(block.clone()),
                    None => out.push(PageSection {
                        name: section.clone(),
                        blocks: vec![block.clone()],
                    }),
                }
            }
            DeltaOp::Replace { id, block } => {
                for s in &mut out {
                    if let Some(pos) = s.blocks.iter().position(|b| b.id == *id) {
                        s.blocks[pos] = block.clone();
                    }
                }
            }
            DeltaOp::Remove { id } => {
                for s in &mut out {
                    s.blocks.retain(|b| b.id != *id);
                }
            }
        }
    }
    out.retain(|s| !s.blocks.is_empty());
    out
}
