//! Undo: reversing a run or a single change through the store, so a wrong filing
//! (or a wrong tidy) can be taken back.

use crate::deps::Deps;
use crate::error::EngineError;
use jiff::tz::TimeZone;
use letopis_core::change::{ChangeRecord, RunKind, UndoTarget};
use letopis_core::error::{LaterChange, StoreError};
use letopis_core::ids::ItemId;
use letopis_core::item::Sensitivity;

/// What an undo did, in structure: the rows it restored, that the store had
/// already undone the target, or that the undo would overwrite newer work.
/// The web reads this form — it needs the
/// structure, never the chat's text (whose titles may be sensitive).
#[derive(Debug)]
pub enum UndoOutcome {
    /// The change or the run was undone; the rows it restored, as the store
    /// returned them, and how many of their items the undo took off the
    /// sensitive mark — the mark is never dropped silently.
    Undone(Vec<ChangeRecord>, Lowered),
    /// The target was already undone: the store answered `Conflict`.
    AlreadyUndone,
    /// An undo the store refused: the item changed since the row, and writing
    /// it would overwrite newer work. The store answered `Changed`; nothing of
    /// the undo was written. The later change that blocks, when one names the
    /// block.
    Changed(Option<LaterChange>),
}

/// How many items an undo took off the sensitive mark: a count, or
/// that the store could not be read after the undo. Never a silent 0 — the undo
/// is committed whatever the read says (fix 1).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Lowered {
    /// This many items lost the mark.
    Count(usize),
    /// The read after the undo failed: the count is unknown.
    Unknown,
}

/// The sentence a refused undo says when nothing newer stands on it:
/// the item changed since the undo, and undoing it would overwrite newer work.
/// Fixed words only — the store's detail (which may name ids) is logged at info,
/// never shown.
pub const CHANGED: &str = "Not undone: it changed since, and undoing would overwrite newer work.";

/// The sentence a filing undo's text ends with when its rows include runs other than
/// the filing itself: Letopis's own follow-up fixes went back with the
/// filing. Fixed words only, like [`CHANGED`].
pub const FOLLOWUP_UNDONE: &str = " Its follow-up fixes were undone too.";

/// Whether `records` hold rows of runs other than the filing: a filing undo's
/// text ends with [`FOLLOWUP_UNDONE`] when they do.
#[must_use]
pub fn took_followups(records: &[ChangeRecord]) -> bool {
    records
        .iter()
        .any(|record| record.run_kind != RunKind::Filing)
}

/// The sentence a refused undo says: with a later change that blocks,
/// it names the run to undo first — its kind, the last 8 hex of its id and its
/// time in the config's zone — and nothing else. No titles, no field values.
/// `zone` is the config's zone, from the clock.
pub fn refusal(later: Option<&LaterChange>, zone: &TimeZone) -> String {
    match later {
        None => CHANGED.to_string(),
        Some(later) => format!(
            "Not undone: it was changed later ({} run {}, {}). Undo that change first.",
            later.kind.as_str(),
            short(&later.run),
            later
                .at
                .to_zoned_datetime(zone.clone())
                .strftime("%Y-%m-%d %H:%M"),
        ),
    }
}

/// The suffix every undo text ends with when the undo took items off the
/// sensitive mark: nothing when none did, and the fixed sentence of
/// [`Lowered::Unknown`] when the count could not be read. Fixed words and a
/// count only.
pub fn lowered(count: Lowered) -> String {
    match count {
        Lowered::Count(0) => String::new(),
        Lowered::Count(count) => format!(" No longer marked sensitive: {count} item(s)."),
        Lowered::Unknown => " Could not check whether an item lost its sensitive mark.".to_string(),
    }
}

/// The `&lowered=` the web reads back: exactly the word
/// `unknown`, or ASCII digits — nothing else, `+5` included, is accepted.
pub fn parse_lowered(value: &str) -> Option<Lowered> {
    if value == "unknown" {
        return Some(Lowered::Unknown);
    }
    if value.is_empty() || !value.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    value.parse::<usize>().ok().map(Lowered::Count)
}

/// The last 8 hex characters of an id — the short form the sentence shows.
fn short(id: &impl std::fmt::Display) -> String {
    let simple: String = id.to_string().chars().filter(|c| *c != '-').collect();
    let start = simple.chars().count().saturating_sub(8);
    simple.chars().skip(start).collect()
}

/// The log page's refusal: the fixed words around the link to
/// the run to undo first — the words before it, the link's words and the words
/// after it — so the wording has one home beside [`refusal`]. The chat, the
/// command line and the inbox say [`refusal`]'s sentence whole.
pub fn refusal_words() -> (&'static str, &'static str, &'static str) {
    (
        "Not undone: it was changed later. Undo ",
        "the later change",
        " first.",
    )
}

/// How many of the newest undo runs the count reads: this undo's
/// own rows are in one of them, and another undo at the same moment may have
/// landed in the newest.
const UNDO_RUNS: u32 = 5;

/// Reverses a run or a single change through the store.
pub struct Undoer {
    deps: Deps,
}

impl Undoer {
    /// An undoer over `deps`.
    pub fn new(deps: Deps) -> Self {
        Self { deps }
    }

    /// Undoes `target` through the store and reports the outcome in structure:
    /// [`UndoOutcome::Undone`] with the rows the store restored and how many of
    /// their items the undo took off the sensitive mark,
    /// [`UndoOutcome::AlreadyUndone`] when the store answered `Conflict` —
    /// the target (or all of it) is already undone — or [`UndoOutcome::Changed`]
    /// when the store answered `Changed`: the undo would overwrite newer work
    /// and nothing was written, with the later change that blocks when one
    /// names it. The conflict and changed mappings have
    /// one owner here; [`reply`](Self::reply) builds the user's text on top of it.
    ///
    /// # Errors
    ///
    /// [`EngineError::Store`] on any other store failure.
    pub async fn apply(&self, target: UndoTarget) -> Result<UndoOutcome, EngineError> {
        let now = self.deps.clock.now();
        match self.deps.store.undo(target, now).await {
            Ok(records) => {
                // the undo is committed. Nothing after this may turn
                // it into a failure — the embed job goes first, and its own failure
                // is logged there, not here.
                if records.iter().any(|record| record.item.is_some()) {
                    crate::process::enqueue_embed(&self.deps, now).await;
                }
                let lowered = self.lowered_marks(&records).await;
                Ok(UndoOutcome::Undone(records, lowered))
            }
            Err(StoreError::Conflict(_)) => Ok(UndoOutcome::AlreadyUndone),
            Err(StoreError::Changed { detail, later }) => {
                // The detail may name ids; it goes to the log only, never to a page.
                tracing::info!(detail = %detail, "undo refused: the world changed since");
                Ok(UndoOutcome::Changed(later))
            }
            Err(error) => Err(EngineError::Store(error)),
        }
    }

    /// The user's answer to an undo of `target`: the text to show and whether
    /// the buttons may stay (`true` only when the undo was refused:
    /// the user can undo the later change and press again). The refused undo
    /// names the run to undo first; an undo that lowered the sensitive mark of
    /// an item says so.
    ///
    /// # Errors
    ///
    /// [`EngineError::Store`] on any store failure.
    pub async fn reply(&self, target: UndoTarget) -> Result<(String, bool), EngineError> {
        let zone = self.deps.clock.time_zone();
        Ok(match self.apply(target).await? {
            UndoOutcome::AlreadyUndone => ("That was already undone.".to_string(), false),
            UndoOutcome::Changed(later) => (refusal(later.as_ref(), &zone), true),
            UndoOutcome::Undone(records, count) => {
                let mut text = format!("Undone: {} change(s)", records.len());
                let titles = self.titles(&records).await;
                if !titles.is_empty() {
                    text.push_str(": ");
                    let quoted: Vec<String> =
                        titles.into_iter().map(|t| format!("\"{t}\"")).collect();
                    text.push_str(&quoted.join(", "));
                }
                text.push_str(&lowered(count));
                // only the filing undo says it — a `Run` or `Change` undo of
                // any run keeps the text whole.
                if matches!(target, UndoTarget::Filing(_)) && took_followups(&records) {
                    text.push_str(FOLLOWUP_UNDONE);
                }
                (text, false)
            }
        })
    }

    /// The user's target for `target`: `Run(r)` becomes `Filing(r)` when the
    /// run is a filing run with a capture — the receipt's Undo button then takes the
    /// capture's automatic follow-up runs with it. An unknown run and a run without
    /// rows stay as named. A store that cannot be read is an error, never a silent
    /// fallback: a `Run` would undo only the filing, leave the follow-up fixes and
    /// spend the buttons.
    ///
    /// # Errors
    ///
    /// [`EngineError::Store`] when the run's rows cannot be read.
    pub async fn owner_target(&self, target: UndoTarget) -> Result<UndoTarget, EngineError> {
        let UndoTarget::Run(run) = target else {
            return Ok(target);
        };
        let rows = self
            .deps
            .store
            .run_changes(run)
            .await
            .map_err(EngineError::Store)?;
        Ok(
            if rows
                .first()
                .is_some_and(|row| row.run_kind == RunKind::Filing && row.capture.is_some())
            {
                UndoTarget::Filing(run)
            } else {
                target
            },
        )
    }

    /// Undoes `target`: created items become removed, updated and retagged items get
    /// their before-image back, links the run added are removed. Returns a short
    /// confirmation: how many changes were undone and which items were involved. A
    /// refused undo names the run to undo first; the text of
    /// [`reply`](Self::reply) is the same, minus the buttons.
    ///
    /// # Errors
    ///
    /// [`EngineError::Store`] on any store failure. Undoing something already undone is a
    /// store `Conflict`, which becomes `Ok("That was already undone.")`.
    pub async fn undo(&self, target: UndoTarget) -> Result<String, EngineError> {
        Ok(self.reply(target).await?.0)
    }

    /// How many of `records`' items this undo took off the sensitive mark: this undo's own rows — of the newest [`UNDO_RUNS`] undo runs, only
    /// the first one that holds a row whose `undoes_change` names one of `records`,
    /// not all of them — keep the item as it was before the undo touched it in their
    /// before-images, so an item whose image marks it `Sensitive` and whose item now
    /// says `Normal` is one. Counted once per item, whatever the row. Another undo at
    /// the same moment lands in a run of its own and is left out (fix 2). An
    /// unreadable store, or no row of this undo at all, answers [`Lowered::Unknown`]
    /// and says so in the log — the undo is committed either way (fix 1), so no read
    /// here fails the undo.
    async fn lowered_marks(&self, records: &[ChangeRecord]) -> Lowered {
        let ids: Vec<ItemId> = records.iter().filter_map(|r| r.item).collect();
        if ids.is_empty() {
            return Lowered::Count(0);
        }
        let runs = match self
            .deps
            .store
            .recent_runs(Some(RunKind::Undo), UNDO_RUNS)
            .await
        {
            Ok(runs) => runs,
            Err(error) => {
                tracing::warn!(error = %error, "the undo's rows could not be read");
                return Lowered::Unknown;
            }
        };
        // This undo's rows only: the newest run that holds one. Another undo at
        // the same moment lands in a run of its own and is left out (fix 2), and
        // an earlier undo of the same change is older than this one, so the first
        // run with a matching row is this undo's and the scan stops there (fix 2,
        // round 2) — its rows, not the earlier undo's, carry the state before it.
        let mut ours: Vec<ChangeRecord> = Vec::new();
        for summary in &runs {
            let rows = match self.deps.store.run_changes(summary.run).await {
                Ok(rows) => rows,
                Err(error) => {
                    tracing::warn!(error = %error, "the undo's rows could not be read");
                    return Lowered::Unknown;
                }
            };
            let matching: Vec<ChangeRecord> = rows
                .into_iter()
                .filter(|row| {
                    row.undoes_change
                        .is_some_and(|undone| records.iter().any(|record| record.id == undone))
                })
                .collect();
            if !matching.is_empty() {
                ours = matching;
                break;
            }
        }
        if ours.is_empty() {
            return Lowered::Unknown;
        }
        let mut was: Vec<ItemId> = Vec::new();
        for row in &ours {
            let marked = row.before.as_ref().is_some_and(image_is_sensitive);
            let Some(item) = row.item else {
                continue;
            };
            if marked && ids.contains(&item) && !was.contains(&item) {
                was.push(item);
            }
        }
        if was.is_empty() {
            return Lowered::Count(0);
        }
        let items = match self.deps.store.items_by_id(&was).await {
            Ok(items) => items,
            Err(error) => {
                tracing::warn!(error = %error, "the undone items could not be read");
                return Lowered::Unknown;
            }
        };
        Lowered::Count(
            items
                .iter()
                .filter(|item| item.sensitivity == Sensitivity::Normal)
                .count(),
        )
    }

    /// The titles of the items the undone changes touched, in order, without
    /// duplicates and skipping items the store no longer knows. An unreadable
    /// store leaves them out and says so in the log: the undo is
    /// committed either way.
    async fn titles(&self, records: &[ChangeRecord]) -> Vec<String> {
        let ids: Vec<ItemId> = records.iter().filter_map(|r| r.item).collect();
        if ids.is_empty() {
            return Vec::new();
        }
        let mut titles: Vec<String> = Vec::new();
        match self.deps.store.items_by_id(&ids).await {
            Ok(items) => {
                for item in items {
                    if !titles.contains(&item.title) {
                        titles.push(item.title);
                    }
                }
            }
            Err(error) => {
                tracing::warn!(error = %error, "the undone items' titles could not be read");
            }
        }
        titles
    }
}

/// Whether a row's before-image — the item as it was before the undo touched it —
/// marks the item sensitive. The alias `local_only` is the old JSON's spelling.
fn image_is_sensitive(before: &serde_json::Value) -> bool {
    before
        .get("sensitivity")
        .and_then(|level| serde_json::from_value::<Sensitivity>(level.clone()).ok())
        .is_some_and(|level| level == Sensitivity::Sensitive)
}
