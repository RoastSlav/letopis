//! The named steps of `QuickPass::file` ([`super`]), split out so the file stays
//! readable: the context preparation ([`QuickPass::prepare`]), the two model
//! attempts ([`QuickPass::run_attempts`]), the never-fail fallback
//! ([`QuickPass::resolve_reply`]), the waits and the raised items of the change set
//! ([`QuickPass::record_waits_and_raised`]), the `repeats` verdicts' mentions
//! ([`QuickPass::record_repeats`]) and the word fixes ([`QuickPass::apply_word_fixes`]).
//! The behaviour is exactly what `file` ran before the split: same texts, same logs,
//! same order of writes, same error values.

use super::QuickPass;
use super::verdicts;
use crate::context::{self, FilingContext};
use crate::dream::pages::owner_item;
use crate::error::EngineError;
use crate::filing::{self, FilingError, FilingJson, Known, Summary};
use crate::wordfix;
use jiff::Timestamp;
use jiff::tz::TimeZone;
use letopis_core::capture::Capture;
use letopis_core::change::{ChangeOp, ChangeSet};
use letopis_core::error::{ModelError, StoreError};
use letopis_core::ids::{CaptureId, ItemId};
use letopis_core::item::{Item, Sensitivity};
use letopis_core::model::{ModelRequest, Role};
use letopis_core::ports::SearchHit;
use std::collections::BTreeMap;

/// The prepared filing: the capture, the search hits it produced, the assembled
/// context and the lookups the reply's translation reads.
pub(super) struct Prepared {
    /// The capture as it arrived.
    pub(super) capture: Capture,
    /// The search hits the numbered items come from, carried into the summary so the
    /// nudge reuses them instead of searching — and embedding — again.
    pub(super) hits: Vec<SearchHit>,
    /// The assembled filing context.
    pub(super) ctx: FilingContext,
    /// The known Person and Project items.
    pub(super) known: Known,
    /// The user Person item the kv marks, for the reply's `"self"` facts.
    pub(super) owner: Option<ItemId>,
    /// The numbered items as the store holds them.
    pub(super) candidates: Vec<Item>,
    /// The newest time each candidate was stated.
    pub(super) stated_at: BTreeMap<ItemId, Timestamp>,
    /// The user's time zone.
    pub(super) tz: TimeZone,
}

impl Prepared {
    /// The one translation of a parsed reply: the same eight arguments every time,
    /// for both the live attempt and the never-fail fallback.
    fn to_change_set(&self, json: &FilingJson) -> Result<(ChangeSet, Summary), FilingError> {
        filing::to_change_set_with(
            json,
            &self.ctx,
            &self.capture,
            &self.known,
            self.owner,
            &self.candidates,
            &self.stated_at,
            &self.tz,
        )
    }
}

impl QuickPass {
    /// Loads the capture, makes the one search (and the mention extraction) and
    /// assembles the filing context; the numbered items as the store holds them and
    /// the translation's lookups come with it.
    ///
    /// # Errors
    ///
    /// [`EngineError::Store`] when the capture does not exist or a store read fails,
    /// [`EngineError::Model`] when the search fails.
    pub(super) async fn prepare(&self, id: CaptureId) -> Result<Prepared, EngineError> {
        let capture = self
            .deps
            .store
            .capture(id)
            .await?
            .ok_or_else(|| EngineError::Store(StoreError::NotFound(format!("capture {id}"))))?;
        // The search the numbered items come from, made once here and carried in the
        // summary: the nudge reuses those hits instead of searching — and
        // embedding — again. Search uses the message and transcript only (no document
        // bodies) so attached READMEs do not swamp the query.
        let search_text = capture.text_for_search();
        let (hits, mention_texts) = tokio::join!(
            context::search_hits(&self.deps, &search_text, capture.input.sensitivity),
            async {
                if search_text.trim().is_empty() {
                    Vec::new()
                } else {
                    crate::mentions::extract(&self.deps, &search_text, capture.input.sensitivity)
                        .await
                }
            }
        );
        let hits = hits?;
        // Resolve the mention names. Any failure falls back to no mentions.
        let resolved = crate::mentions::resolve_all(
            &self.deps,
            &mention_texts,
            capture.input.sensitivity,
            self.deps.clock.now(),
        )
        .await
        .unwrap_or_else(|err| {
            tracing::warn!(error = %err, "mention resolution failed; filing continues without it");
            Vec::new()
        });
        let ctx = context::assemble_with_hits(&self.deps, &capture, &hits, &resolved).await?;
        let known = self.known().await?;
        // The user Person item the kv marks, for the reply's `"self"` facts —
        // the first name makes it when the store does not know one yet.
        let owner = owner_item(&self.deps).await?;
        // The numbered items as the store holds them: the verdicts work
        // on their dates and bodies, so the code can decide order by comparing dates.
        let candidate_ids: Vec<ItemId> = ctx.items.iter().map(|item| item.id).collect();
        let candidates = self.deps.store.items_by_id(&candidate_ids).await?;
        let stated_at = verdicts::stated_at(&self.deps, &candidates).await?;
        Ok(Prepared {
            capture,
            hits,
            ctx,
            known,
            owner,
            candidates,
            stated_at,
            tz: self.deps.clock.time_zone(),
        })
    }

    /// The one `quick_pass` model call: one attempt, and a repair attempt when the
    /// reply is not valid. Ends with a complete reply, or with the best incomplete
    /// one (when any) and the last error, for the never-fail fallback.
    ///
    /// # Errors
    ///
    /// [`EngineError::Model`] when a model call fails and there is nothing to fall
    /// back to (a failed repair call with an incomplete reply to fall back to is a
    /// warning, and the error is swallowed into the last error).
    pub(super) async fn run_attempts(
        &self,
        prepared: &Prepared,
        system: &str,
        user: &str,
    ) -> Result<Attempts, EngineError> {
        let mut bad_reply = String::new();
        let mut last_error = String::new();
        let mut good: Option<(FilingJson, ChangeSet, Summary)> = None;
        // A reply that parsed and translated but left a shown candidate without a
        // verdict, with the model that produced it: kept for the
        // never-fail fallback — when the repair attempt cannot produce a complete
        // reply, the missing verdicts are filled as `unrelated` instead of the filing
        // failing.
        let mut incomplete: Option<(FilingJson, String)> = None;
        // The model id of the attempt that produced the good reply: the run
        // records it, so the quality metrics can group by model.
        let mut model = String::new();
        for attempt in 0..2 {
            let message = crate::prompt::repair_message(user, &bad_reply, &last_error, attempt);
            let request = ModelRequest {
                role: Role::QuickPass,
                system: system.to_string(),
                user: message,
                images: Vec::new(),
                json: true,
                reasoning: false,
                // The strictest of the capture's and every shown item's sensitivity.
                sensitivity: prepared.ctx.sensitivity,
            };
            let response = match self.deps.models.complete(request).await {
                Ok(response) => response,
                Err(e) if attempt > 0 => {
                    // The repair call failed — warn, it is easy to
                    // miss. With a reply to fall back to, the filing goes on with it
                    // (missing verdicts never fail a filing) and the
                    // error is swallowed into `last_error`; otherwise it stands.
                    tracing::warn!(error = %e, "the quick pass repair call failed");
                    if incomplete.is_some() {
                        last_error = e.to_string();
                        break;
                    }
                    return Err(e.into());
                }
                Err(e) => return Err(e.into()),
            };
            let reply = response.text;
            let model_id = response.model.clone();
            match filing::parse_filing(&reply).and_then(|mut json| {
                // The reply's own data errors come first (R13): a bad number is
                // repaired on its own merits, before the verdict completeness.
                let (set, mut summary) = prepared.to_change_set(&json)?;
                // Every shown candidate needs a verdict. A reply that
                // translates but leaves one out gets the repair attempt; a repair
                // that still leaves it out is filled as `unrelated` with a warning —
                // the filing never fails on missing verdicts.
                let shown = verdicts::candidate_numbers(&prepared.hits, &prepared.ctx);
                let missing = verdicts::missing_verdicts(&json, &shown);
                if !missing.is_empty() {
                    if attempt == 0 {
                        incomplete = Some((json, model_id.clone()));
                        return Err(filing::FilingError::Invalid(format!(
                            "every shown candidate needs a verdict; missing {missing:?}"
                        )));
                    }
                    let notes = verdicts::fill_missing_verdicts(&mut json, &missing);
                    for note in &notes {
                        tracing::warn!(note, "quick pass auto-filled a missing verdict");
                    }
                    summary.notes.extend(notes);
                }
                Ok((json, set, summary))
            }) {
                Ok(parsed) => {
                    model = model_id;
                    good = Some(parsed);
                    break;
                }
                Err(e) => {
                    bad_reply = reply;
                    last_error = e.to_string();
                }
            }
        }
        Ok(Attempts {
            good,
            model,
            incomplete,
            last_error,
        })
    }

    /// The one translation of the attempts: the good reply, or the never-fail
    /// fallback — a reply that parsed but left candidates without verdicts is filed
    /// with the missing ones filled as `unrelated`, each with a warning. No reply at
    /// all: the BadResponse error.
    ///
    /// # Errors
    ///
    /// [`EngineError::Model`] when no reply at all was produced, [`EngineError::Invalid`]
    /// never in practice (the fallback reply translated once already).
    pub(super) fn resolve_reply(
        &self,
        prepared: &Prepared,
        attempts: Attempts,
    ) -> Result<(FilingJson, ChangeSet, Summary, String), EngineError> {
        let Attempts {
            good,
            model,
            incomplete,
            last_error,
        } = attempts;
        if let Some((json, set, summary)) = good {
            return Ok((json, set, summary, model));
        }
        // The never-fail fallback — a reply that parsed but left
        // candidates without verdicts is filed with the missing ones filled as
        // `unrelated`, each with a warning. No reply at all: the BadResponse
        // error.
        let (mut json, fallback_model) = incomplete.ok_or_else(|| {
            EngineError::Model(ModelError::BadResponse(format!(
                "the quick pass reply was not valid twice: {last_error}"
            )))
        })?;
        let shown = verdicts::candidate_numbers(&prepared.hits, &prepared.ctx);
        let missing = verdicts::missing_verdicts(&json, &shown);
        let notes = verdicts::fill_missing_verdicts(&mut json, &missing);
        for note in &notes {
            tracing::warn!(note, "quick pass auto-filled a missing verdict");
        }
        // This reply translated once already (the loop got here because only
        // the verdicts were missing), so this cannot fail; the map_err is the
        // compiler's proof, not a path.
        let (set, mut summary) = prepared
            .to_change_set(&json)
            .map_err(|e| EngineError::Invalid(e.to_string()))?;
        summary.notes.extend(notes);
        Ok((json, set, summary, fallback_model))
    }

    /// closing an item in this run — an update, an `ends` or an
    /// `acquired` verdict — meets the wait of every live item waiting for it, in
    /// the same run: one shared helper, the same record the "met" numbers write.
    /// Then: the lock is for an item raised above the message's own
    /// level — a Sensitive message raises items to its own level, not above it, so
    /// the block runs only when the capture itself is not Sensitive. (Round 3 added
    /// it for the waits rule's raise: a Normal message whose item waits for a
    /// Sensitive target raises the item above the message — the lock.)
    ///
    /// # Errors
    ///
    /// [`EngineError::Store`] when a store read fails.
    pub(super) async fn record_waits_and_raised(
        &self,
        capture: &Capture,
        set: &mut ChangeSet,
        summary: &mut Summary,
    ) -> Result<(), EngineError> {
        for record in crate::waits::record_met(&self.deps, set).await? {
            summary.met.push(record.met);
        }
        if capture.input.sensitivity != Sensitivity::Sensitive {
            let raised_ids: Vec<ItemId> = set
                .ops
                .iter()
                .filter_map(|op| match op {
                    ChangeOp::Update { id, patch, .. }
                        if patch.sensitivity == Some(Sensitivity::Sensitive) =>
                    {
                        Some(*id)
                    }
                    _ => None,
                })
                .collect();
            if !raised_ids.is_empty() {
                let items = self.deps.store.items_by_id(&raised_ids).await?;
                for item in items {
                    if !summary.raised.contains(&item.title) {
                        summary.raised.push(item.title);
                    }
                }
            }
        }
        Ok(())
    }

    /// `repeats` verdicts are evidence — one mention each, the
    /// "mentioned 4 times" signal the recall boosts read. The `item_captures` row
    /// and the change-log row come from the repeats' self-patch update above. The
    /// mention is at the time the message was **said**, not the
    /// apply time: the recency boost reads the latest mention, and an import filed
    /// today must not look fresh forever.
    ///
    /// # Errors
    ///
    /// [`EngineError::Store`] when the store write fails.
    pub(super) async fn record_repeats(
        &self,
        ctx: &FilingContext,
        capture: &Capture,
        json: &FilingJson,
        id: CaptureId,
    ) -> Result<(), EngineError> {
        for verdict in json.verdicts.as_deref().unwrap_or_default() {
            if verdict.verdict != filing::Verdict::Repeats {
                continue;
            }
            if let Some(index) = verdict.item.checked_sub(1)
                && let Some(entry) = ctx.items.get(index)
            {
                self.deps
                    .store
                    .add_mention(entry.id, Some(id), capture.input.said_at)
                    .await?;
            }
        }
        Ok(())
    }

    /// Applies each stored word fix to live items and recent transcripts; returns
    /// where each was applied, as ("heard", "right", places).
    ///
    /// # Errors
    ///
    /// [`EngineError::Store`] when a store read or write fails.
    pub(super) async fn apply_word_fixes(
        &self,
        word_fixes: &[(String, String)],
    ) -> Result<Vec<(String, String, usize)>, EngineError> {
        let mut word_fix_counts = Vec::new();
        for (heard, right) in word_fixes {
            let report = wordfix::apply_word_fix(&self.deps, heard, right).await?;
            word_fix_counts.push((
                heard.clone(),
                right.clone(),
                report.items + report.transcripts,
            ));
        }
        Ok(word_fix_counts)
    }
}

/// What the two model attempts ended with: a complete reply (with the model that
/// produced it), or the best incomplete one (when any) and the last error, for the
/// never-fail fallback.
pub(super) struct Attempts {
    /// The reply that parsed and translated completely.
    good: Option<(FilingJson, ChangeSet, Summary)>,
    /// The model id of the attempt that produced the good reply: the run
    /// records it, so the quality metrics can group by model.
    model: String,
    /// A reply that parsed and translated but left a shown candidate without a
    /// verdict, with the model that produced it: kept for the
    /// never-fail fallback — when the repair attempt cannot produce a complete
    /// reply, the missing verdicts are filled as `unrelated` instead of the filing
    /// failing.
    incomplete: Option<(FilingJson, String)>,
    /// The last error, for the BadResponse message.
    last_error: String,
}
