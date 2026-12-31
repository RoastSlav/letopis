//! The check step: a second, stronger look at what filing just did,
//! run after the reply so the user never waits. One `check` model call compares the
//! message against the exact changes (with before-images) and returns fixes, which are
//! applied as a `Check` run — logged and undoable. The step speaks only when it changed
//! something or has a question. The model sees item numbers, never ids (R12), and its
//! reply is validated data with one repair attempt (R13).

mod apply;
mod note;
mod prompt;
mod reply;
mod speak;

use apply::ApplyOutcome;
pub use note::{CheckKind, CheckNote};
pub use prompt::CheckPrompt;
use prompt::render_prompt;
pub use reply::{CheckError, CheckReply, FixJson, capped, parse_check, validate};

use crate::deps::Deps;
use crate::error::EngineError;
use crate::process::CheckPayload;
use letopis_core::capture::{Capture, CaptureStatus};
use letopis_core::change::ChangeOp;
use letopis_core::error::StoreError;
use letopis_core::ids::{CaptureId, ItemId, RunId};
use letopis_core::item::{Item, ItemStatus, Sensitivity};
use letopis_core::ports::SearchQuery;
use std::collections::{BTreeSet, HashMap};

/// The check prompt (ARCHITECTURE.md §7).
const TEMPLATE: &str = include_str!("../../prompts/check.md");
/// Most related stored items shown to the checker.
const STORED_LIMIT: u32 = 10;
/// How much of an item's body goes into its line.
const BODY_CHARS: usize = 150;

/// How an item got into the check prompt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Tag {
    /// Created by the filing being checked.
    New,
    /// Changed by the filing being checked; `Shown::before` is its earlier version.
    Updated,
    /// Related stored item the filing left alone.
    Stored,
}

/// One item in the check prompt, by its number (rule R12).
pub(super) struct Shown {
    /// Its number in the prompt, from 1.
    pub(super) number: usize,
    /// The item as it is now.
    pub(super) item: Item,
    /// Its version before the filing changed it, for updates.
    pub(super) before: Option<Item>,
    /// How it got into the prompt.
    pub(super) tag: Tag,
}

impl Shown {
    /// Whether the filing created this item (only those may be removed).
    pub(super) fn is_new(&self) -> bool {
        self.tag == Tag::New
    }
}

/// What the check step did, for a caller that reports it itself instead of through the
/// chat — `letopis capture --follow` prints it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CheckOutcome {
    /// The fixes applied, as kind and title; empty when nothing changed.
    pub changes: Vec<CheckNote>,
    /// The check's question, already filtered for rule R12, when it had one.
    pub question: Option<String>,
}

/// Takes a second look at a filed capture and fixes what the filing got wrong.
pub struct CheckCapture {
    deps: Deps,
}

impl CheckCapture {
    /// A check step over `deps`.
    pub fn new(deps: Deps) -> Self {
        Self { deps }
    }

    /// Checks the filing `payload` describes: loads the capture and the filing run,
    /// shows the checker the changes and the related stored items, applies the valid
    /// fixes as a `Check` run, sets the capture to `Checked`, and speaks only when it
    /// changed something or has a question. Returns what it changed and the question,
    /// for a caller that prints them itself (the CLI's `capture --follow`).
    ///
    /// # Errors
    ///
    /// [`EngineError::Store`] when the capture does not exist or a store write fails,
    /// [`EngineError::Model`] when the model call fails or the reply is still not valid
    /// after the repair attempt, [`EngineError::Invalid`] when the prompt template has
    /// no system/user separator.
    pub async fn check(&self, payload: CheckPayload) -> Result<CheckOutcome, EngineError> {
        let capture = self.load(payload.capture).await?;
        // Retries are idempotent: a capture already checked is done.
        if capture.status == CaptureStatus::Checked {
            return Ok(CheckOutcome::default());
        }
        let records = self.deps.store.run_changes(payload.run).await?;
        // the user undid the whole filing run — a check of it would edit
        // items the user cancelled. Set the capture `Checked` and stop, no model call.
        if !records.is_empty() && records.iter().all(|record| record.undone_at.is_some()) {
            self.set_checked(payload.capture).await?;
            return Ok(CheckOutcome::default());
        }
        // When the user already undid the filing run, the check step
        // does not fold its fixes into the receipt — the receipt's Undo is dead and
        // folding would re-highlight a filing the user cancelled.
        let filing_undone = records.iter().any(|record| record.undone_at.is_some());
        let changed = self.changed_items(&records).await?;
        if changed.is_empty() {
            return Ok(CheckOutcome::default());
        }
        let message = capture.text_for_model();
        let stored = self
            .stored_items(&message, &changed, capture.input.sensitivity)
            .await?;
        let shown = Self::number(changed, stored);
        // The request may only go out at the strictest sensitivity of the capture and
        // every shown item, changed and related alike.
        let sensitivity = shown.iter().fold(capture.input.sensitivity, |acc, s| {
            acc.stricter(s.item.sensitivity)
        });
        let (system, user) = render_prompt(&message, &shown)?;
        let (reply, model) = self.ask(&system, &user, &shown, sensitivity).await?;
        // the user may have undone the filing while the model was
        // called. Re-read: every row of the filing run now undone → `Checked`, send
        // nothing — with no fixes no Conflict comes from the store, so the question
        // would otherwise still fold into an undone receipt.
        if self.filing_fully_undone(payload.run).await? {
            self.set_checked(payload.capture).await?;
            return Ok(CheckOutcome::default());
        }
        let outcome = match self
            .apply(
                &reply,
                &shown,
                payload.capture,
                capture.input.sensitivity,
                &model,
            )
            .await?
        {
            ApplyOutcome::Run(run, notes) => Some((run, notes)),
            ApplyOutcome::Nothing => None,
            // the filing was undone while the check ran: the capture is
            // `Checked` and nothing is sent — not even the question.
            ApplyOutcome::FilingUndone => {
                self.set_checked(payload.capture).await?;
                return Ok(CheckOutcome::default());
            }
            ApplyOutcome::Refused => None,
        };
        self.set_checked(payload.capture).await?;
        // Rule R12: the question may only carry URLs the checker was
        // shown — the shown items' own URLs and the ones in the capture's text — and it
        // is capped so it cannot flood the message it rides in.
        let allowed_urls: Vec<String> = shown
            .iter()
            .filter_map(|shown| shown.item.url.clone())
            .chain(crate::links::find_urls(&message))
            .collect();
        let question = reply::filter_question(reply.question.as_deref(), &allowed_urls);
        self.speak(
            &capture,
            question.clone(),
            outcome.as_ref(),
            payload.receipt.as_ref(),
            filing_undone,
        )
        .await;
        // The vault catches up with what the check changed.
        crate::vault_export::enqueue_vault_now(&self.deps, self.deps.clock.now()).await;
        Ok(CheckOutcome {
            changes: outcome
                .as_ref()
                .map(|(_, notes)| notes.clone())
                .unwrap_or_default(),
            question,
        })
    }

    /// Loads a capture: a missing one is given up on, a store failure is retried.
    async fn load(&self, id: CaptureId) -> Result<Capture, EngineError> {
        self.deps
            .store
            .capture(id)
            .await?
            .ok_or_else(|| EngineError::Store(StoreError::NotFound(format!("capture {id}"))))
    }

    /// The items the filing run touched, in change order, each with its current state
    /// and (for updates) its before-image. Items the store no longer knows or that are
    /// removed are skipped; an item touched twice is shown once.
    async fn changed_items(
        &self,
        records: &[letopis_core::change::ChangeRecord],
    ) -> Result<Vec<Shown>, EngineError> {
        let mut ids: Vec<ItemId> = Vec::new();
        for record in records {
            let touched = match &record.op {
                ChangeOp::Create { .. } | ChangeOp::Update { .. } => record.item,
                _ => None,
            };
            if let Some(id) = touched
                && !ids.contains(&id)
            {
                ids.push(id);
            }
        }
        let current: HashMap<ItemId, Item> = self
            .deps
            .store
            .items_by_id(&ids)
            .await?
            .into_iter()
            .map(|item| (item.id, item))
            .collect();
        let mut shown: Vec<Shown> = Vec::new();
        for record in records {
            let Some(id) = record.item else { continue };
            if shown.iter().any(|s| s.item.id == id) {
                continue;
            }
            let Some(item) = current.get(&id) else {
                continue;
            };
            if item.status == ItemStatus::Removed {
                continue;
            }
            let (tag, before) = match &record.op {
                ChangeOp::Create { .. } => (Tag::New, None),
                ChangeOp::Update { .. } => (
                    Tag::Updated,
                    record
                        .before
                        .as_ref()
                        .and_then(|value| serde_json::from_value(value.clone()).ok()),
                ),
                _ => continue,
            };
            shown.push(Shown {
                number: shown.len() + 1,
                item: item.clone(),
                before,
                tag,
            });
        }
        Ok(shown)
    }

    /// Related stored items the filing left alone: a search on the message, excluding
    /// the changed items, cut to [`STORED_LIMIT`] and to items that are not removed. The
    /// query vector is made only at `sensitivity`: `Sensitive` searches by words.
    async fn stored_items(
        &self,
        message: &str,
        changed: &[Shown],
        sensitivity: Sensitivity,
    ) -> Result<Vec<Item>, EngineError> {
        let excluded: BTreeSet<ItemId> = changed.iter().map(|s| s.item.id).collect();
        let hits = self
            .deps
            .store
            .search_items(&SearchQuery {
                text: message.to_string(),
                // The query vector when an embedder is configured and the text may leave.
                embedding: crate::embed::query_vector(&self.deps, message, sensitivity).await,
                limit: STORED_LIMIT,
                ..SearchQuery::default()
            })
            .await?;
        let ids: Vec<ItemId> = hits
            .into_iter()
            .map(|hit| hit.item)
            .filter(|id| !excluded.contains(id))
            .take(STORED_LIMIT as usize)
            .collect();
        let items: Vec<Item> = self
            .deps
            .store
            .items_by_id(&ids)
            .await?
            .into_iter()
            .filter(|item| item.status != ItemStatus::Removed)
            .collect();
        Ok(items)
    }

    /// Numbers everything the prompt shows: the changed items `[1]`–`[k]` (marked NEW
    /// or UPDATED), then the stored ones `[k+1]`….
    fn number(mut changed: Vec<Shown>, stored: Vec<Item>) -> Vec<Shown> {
        let stored: Vec<Shown> = stored
            .into_iter()
            .enumerate()
            .map(|(index, item)| Shown {
                number: changed.len() + index + 1,
                item,
                before: None,
                tag: Tag::Stored,
            })
            .collect();
        changed.extend(stored);
        changed
    }

    /// Sets the capture `Checked` at the clock's time.
    async fn set_checked(&self, capture: CaptureId) -> Result<(), EngineError> {
        self.deps
            .store
            .set_capture_status(capture, CaptureStatus::Checked, None, self.deps.clock.now())
            .await?;
        Ok(())
    }

    /// whether every row of `run` is now undone — re-read after the
    /// model call, so an undo that landed during it is caught even when the check has
    /// no fixes and so no Conflict comes from the store.
    async fn filing_fully_undone(&self, run: RunId) -> Result<bool, EngineError> {
        let records = self.deps.store.run_changes(run).await?;
        Ok(!records.is_empty() && records.iter().all(|record| record.undone_at.is_some()))
    }
}

mod job;
