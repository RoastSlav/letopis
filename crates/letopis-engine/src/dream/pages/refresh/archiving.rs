//! The archive phase, by state and never by time: a non-built-in page
//! whose scope has no open items left goes to the archive; a person page whose person is
//! removed goes to the archive too (the person is gone — merged into another — and the
//! page is kept, not deleted); an archived page comes back by itself when a new
//! open item enters its scope, or when its person is no longer removed. The me page is
//! never archived automatically. The morning line names what went ("archived the 'X'
//! page"), undoable.

use super::context;
use crate::deps::Deps;
use crate::error::EngineError;
use jiff::Timestamp;
use letopis_core::change::{ChangeOp, ChangeSet, RunKind};
use letopis_core::error::StoreError;
use letopis_core::ids::ItemId;
use letopis_core::item::ItemStatus;
use letopis_core::pages::{ArchiveBy, BuiltIn, KnowledgePage, PageScope};

/// What the archive phase did tonight.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct ArchiveReport {
    /// Pages archived (a page whose scope went quiet, or a person page whose person is
    /// gone).
    pub archived: usize,
    /// The questions of the archived pages, for the morning line ("archived the 'X' page").
    pub archived_questions: Vec<String>,
    /// Pages unarchived (a new open item entered their scope, or their person is back).
    pub unarchived: usize,
    /// Pages that moved between the list and the write and were skipped rather than
    /// written stale.
    pub skipped: usize,
}

/// The archive phase, by state and never by time: a non-built-in page
/// whose scope has no open items left goes to the archive; a person page whose person is
/// removed goes to the archive too (the person is gone, the page is kept, not
/// deleted); an archived page comes back by itself when a new open item enters its scope,
/// or when its person is no longer removed. The me page is never archived automatically.
/// The morning line names what went ("archived the 'X' page"), undoable.
///
/// # Errors
///
/// [`EngineError::Store`] with any store failure.
pub async fn archive(deps: &Deps, now: Timestamp) -> Result<ArchiveReport, EngineError> {
    let mut report = ArchiveReport::default();
    // Archive: live pages whose state says the page goes quiet — a scope with no open
    // items left, or a person whose person is gone.
    for page in deps.store.list_pages(false).await? {
        let reason = match &page.scope {
            // The person rule: a person page whose person is removed is
            // archived by state — the person is gone, merged into another.
            PageScope::Person { item } if page.built_in == Some(BuiltIn::Person) => {
                if person_alive(deps, *item).await? {
                    continue;
                }
                "its person is gone (merged into another)".to_string()
            }
            // The me page (and anything else built-in): never archived automatically.
            _ if page.built_in.is_some() => continue,
            // A proposed page: quiet when its scope has no open items left.
            _ if context::has_open_items(deps, &page.scope).await? => continue,
            _ => "no open items are left in its scope".to_string(),
        };
        // The page may have moved since the list — the write
        // carries the sections as they were read, and a retraction landing between
        // read and write would be undone by it. What moved is skipped tonight.
        if moved_since(deps, &page).await? {
            report.skipped += 1;
            continue;
        }
        let set = ChangeSet {
            run: RunKind::Page,
            capture: None,
            ops: vec![ChangeOp::UpdatePage {
                id: page.id,
                question: None,
                sections: page.sections.clone(),
                sensitivity: page.sensitivity,
                archived: true,
                refreshed_at: page.refreshed_at,
                reason,
            }],
            role: None,
            model: None,
        };
        // the store checks the version this pass read while it writes, so a
        // page that moved between the list and the write is skipped, not overwritten.
        if !write_page(deps, set, &page, now).await? {
            report.skipped += 1;
            continue;
        }
        report.archived += 1;
        report.archived_questions.push(page.question);
    }
    // Unarchive: archived by the dream itself (the user's
    // archive stays until the user says otherwise), and its state says it comes back:
    // a new open item entered the scope, or its person is no longer removed.
    for page in deps
        .store
        .list_pages(true)
        .await?
        .into_iter()
        .filter(|page| page.archived && page.archived_by == Some(ArchiveBy::Dream))
        .collect::<Vec<_>>()
    {
        let reason = match &page.scope {
            PageScope::Person { item } if page.built_in == Some(BuiltIn::Person) => {
                if !person_alive(deps, *item).await? {
                    continue;
                }
                "its person is back".to_string()
            }
            _ if page.built_in.is_none() => {
                if !context::has_open_items(deps, &page.scope).await? {
                    continue;
                }
                "a new open item entered its scope".to_string()
            }
            // The me page and anything else built-in: never unarchived here.
            _ => continue,
        };
        // As above — the un-archive write carries the sections as
        // they were read; what moved since the list is skipped tonight.
        if moved_since(deps, &page).await? {
            report.skipped += 1;
            continue;
        }
        let set = ChangeSet {
            run: RunKind::Page,
            capture: None,
            ops: vec![ChangeOp::UpdatePage {
                id: page.id,
                question: None,
                sections: page.sections.clone(),
                sensitivity: page.sensitivity,
                archived: false,
                refreshed_at: page.refreshed_at,
                reason,
            }],
            role: None,
            model: None,
        };
        // as above — the store checks the version this pass read, so a page
        // that moved between the list and the write is skipped, not overwritten.
        if !write_page(deps, set, &page, now).await? {
            report.skipped += 1;
            continue;
        }
        report.unarchived += 1;
    }
    Ok(report)
}

/// Writes one page change, naming the version the pass read: `false` when the store
/// says the page moved under it (`Conflict`) and the caller skips it, an error
/// otherwise.
async fn write_page(
    deps: &Deps,
    set: ChangeSet,
    page: &KnowledgePage,
    now: Timestamp,
) -> Result<bool, EngineError> {
    match deps
        .store
        .apply_if_unchanged(set, &[(page.id, page.version)], now)
        .await
    {
        Err(StoreError::Conflict(_)) => Ok(false),
        Ok(_) => Ok(true),
        Err(e) => Err(EngineError::from(e)),
    }
}

/// Whether a person item is still there and not removed: a gone
/// or removed person is gone, whatever happened to the page.
async fn person_alive(deps: &Deps, item: ItemId) -> Result<bool, EngineError> {
    match deps.store.item(item).await? {
        None => Ok(false),
        Some(person) => Ok(person.status != ItemStatus::Removed),
    }
}

/// Whether the page moved since the list: re-read before writing —
/// a page gone or with a version that moved is skipped tonight rather than written stale.
async fn moved_since(deps: &Deps, page: &KnowledgePage) -> Result<bool, EngineError> {
    match deps.store.page(page.id).await? {
        None => Ok(true), // gone: nothing to write.
        Some(fresh) => Ok(fresh.version != page.version),
    }
}
