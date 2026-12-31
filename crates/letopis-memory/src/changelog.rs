//! Reading the change log: [`ChangeLogRead`] over the memory store's log.

use async_trait::async_trait;
use jiff::{SignedDuration, Timestamp};
use letopis_core::change::{
    ChangeOp, ChangeRecord, LeftoverEvidence, RunKind, RunSummary, evidence_standing,
    latest_adding_run,
};
use letopis_core::error::StoreError;
use letopis_core::ids::{ItemId, RunId};
use letopis_core::item::{Item, Provenance};
use letopis_core::ports::ChangeLogRead;
use letopis_core::quality::CorrectionWeek;
use std::collections::BTreeMap;

use super::MemoryStore;

#[async_trait]
impl ChangeLogRead for MemoryStore {
    async fn run_changes(&self, run: RunId) -> Result<Vec<ChangeRecord>, StoreError> {
        Ok(self
            .lock()
            .log
            .iter()
            .filter(|row| row.run == run)
            .cloned()
            .collect())
    }

    /// The changes of every run in `runs`, grouped in the order the runs were asked,
    /// inside a run in log order as [`run_changes`](Self::run_changes). Mirrors the
    /// Postgres query. Unknown ids give nothing; an empty input gives nothing; a run
    /// asked twice comes back once, at its first position.
    async fn runs_changes(&self, runs: &[RunId]) -> Result<Vec<ChangeRecord>, StoreError> {
        let state = self.lock();
        let mut out: Vec<ChangeRecord> = Vec::new();
        let mut seen: Vec<RunId> = Vec::new();
        for run in runs {
            if seen.contains(run) {
                continue;
            }
            seen.push(*run);
            out.extend(state.log.iter().filter(|row| &row.run == run).cloned());
        }
        Ok(out)
    }

    async fn recent_runs(
        &self,
        kind: Option<RunKind>,
        limit: u32,
    ) -> Result<Vec<RunSummary>, StoreError> {
        let state = self.lock();
        let mut out: Vec<RunSummary> = state
            .runs
            .iter()
            .filter(|r| kind.is_none_or(|k| r.kind == k))
            .map(|r| {
                let rows: Vec<&ChangeRecord> =
                    state.log.iter().filter(|row| row.run == r.id).collect();
                let undone = !rows.is_empty() && rows.iter().all(|row| row.undone_at.is_some());
                RunSummary {
                    run: r.id,
                    kind: r.kind,
                    capture: r.capture,
                    changes: rows.len(),
                    at: r.at,
                    undone,
                }
            })
            .collect();
        out.sort_by(|a, b| b.at.cmp(&a.at).then_with(|| b.run.cmp(&a.run)));
        if limit > 0 {
            out.truncate(limit as usize);
        }
        Ok(out)
    }

    async fn item_history(&self, item: ItemId) -> Result<Vec<ChangeRecord>, StoreError> {
        Ok(self
            .lock()
            .log
            .iter()
            .filter(|row| row.item == Some(item))
            .cloned()
            .collect())
    }

    /// The leftover evidence links: attached pairs with an undone, non-undo
    /// row of that capture, kept when the log says every adding run is undone; each
    /// carries the latest adding run. Sorted by (item, capture). Mirrors the
    /// Postgres query.
    async fn leftover_evidence(&self) -> Result<Vec<LeftoverEvidence>, StoreError> {
        let state = self.lock();
        let mut out: Vec<LeftoverEvidence> = Vec::new();
        for (item, held) in &state.items {
            for capture in &held.captures {
                // Candidate: an undone, non-undo row of that capture on the item.
                let candidate = state.log.iter().any(|row| {
                    row.item == Some(*item)
                        && row.capture == Some(*capture)
                        && row.undone_at.is_some()
                        && row.run_kind != RunKind::Undo
                });
                if !candidate {
                    continue;
                }
                let history: Vec<ChangeRecord> = state
                    .log
                    .iter()
                    .filter(|row| row.item == Some(*item))
                    .cloned()
                    .collect();
                if matches!(evidence_standing(&history, *capture), Some(false))
                    && let Some(run) = latest_adding_run(&history, *capture)
                {
                    out.push(LeftoverEvidence {
                        item: *item,
                        capture: *capture,
                        run,
                    });
                }
            }
        }
        out.sort_by_key(|leftover| (leftover.item, leftover.capture));
        Ok(out)
    }

    /// Every change row for any of `items` at or after `since`, oldest first — one
    /// batched read for the nightly page scan. Mirrors the Postgres query.
    async fn item_changes(
        &self,
        items: &[ItemId],
        since: Timestamp,
    ) -> Result<Vec<ChangeRecord>, StoreError> {
        Ok(self
            .lock()
            .log
            .iter()
            .filter(|row| row.at >= since && row.item.is_some_and(|item| items.contains(&item)))
            .cloned()
            .collect())
    }

    /// Change rows for items that moved out of one of `projects` since `since`: the
    /// not-undone `Update` rows whose before-image names one of the projects and whose
    /// item's current project differs from it — only real moves —
    /// newest first, at most `limit`. Mirrors the Postgres query: the caller parses
    /// the op and checks the patch set the project field.
    async fn moves_since(
        &self,
        projects: &[ItemId],
        since: Timestamp,
        limit: u32,
    ) -> Result<Vec<ChangeRecord>, StoreError> {
        let state = self.lock();
        Ok(state
            .log
            .iter()
            .rev()
            .filter(|row| {
                row.undone_at.is_none()
                    && row.at >= since
                    && matches!(row.op, ChangeOp::Update { .. })
                    && row.before.as_ref().is_some_and(|before| {
                        let before_project = before
                            .get("project")
                            .and_then(serde_json::Value::as_str)
                            .map(str::to_string);
                        // The before-image names one of the projects…
                        let named = before_project.as_ref().is_some_and(|project| {
                            projects.iter().any(|wanted| wanted.to_string() == *project)
                        });
                        // …and the item's current project differs from it: a real move,
                        // not an ordinary edit on a child still in
                        // the project.
                        let current = row
                            .item
                            .and_then(|item| state.items.get(&item))
                            .and_then(|item| item.project)
                            .map(|project| project.to_string());
                        named && current != before_project
                    })
            })
            .take(limit as usize)
            .cloned()
            .collect())
    }

    /// Correction metrics: mirrors the Postgres query — see the port's doc
    /// comment for the rules. The `"review answer: "` prefix is the engine's
    /// `REVIEW_ANSWER_REASON`; the testkit may not depend on the engine, and the
    /// Postgres query carries the same literal.
    async fn correction_metrics(
        &self,
        since: Timestamp,
    ) -> Result<Vec<CorrectionWeek>, StoreError> {
        let state = self.lock();
        // The window a correction has to land in (7 days after the item was created).
        let window = SignedDuration::from_secs(7 * 24 * 60 * 60);
        // The attributed model runs' creates, in log order.
        struct Create {
            item: ItemId,
            run: RunId,
            at: Timestamp,
            undone_at: Option<Timestamp>,
            role: String,
            model: String,
            week: jiff::civil::Date,
        }
        let mut creates: Vec<Create> = Vec::new();
        for row in &state.log {
            if !matches!(row.op, ChangeOp::Create { .. }) || row.at < since {
                continue;
            }
            let Some(item) = row.item else { continue };
            let Some(run) = state.runs.iter().find(|r| r.id == row.run) else {
                continue;
            };
            let (Some(role), Some(model)) = (run.role.clone(), run.model.clone()) else {
                continue;
            };
            creates.push(Create {
                item,
                run: row.run,
                at: row.at,
                undone_at: row.undone_at,
                role,
                model,
                week: monday_utc(row.at),
            });
        }
        // Per create: the edited, removed and undone flags, then the weekly totals.
        // Keyed (week, role, model) so the order matches the SQL's.
        let mut weeks: BTreeMap<(jiff::civil::Date, String, String), (u32, u32, u32)> =
            BTreeMap::new();
        for create in &creates {
            let end = create.at.saturating_add(window).unwrap_or(create.at);
            let mut edited = false;
            let mut removed = false;
            for row in &state.log {
                if row.item != Some(create.item)
                    || row.run == create.run
                    || row.undone_at.is_some()
                    || row.at < create.at
                    || row.at > end
                {
                    continue;
                }
                let Some(run) = state.runs.iter().find(|r| r.id == row.run) else {
                    continue;
                };
                if !matches!(run.kind, RunKind::Filing | RunKind::User) {
                    continue;
                }
                match &row.op {
                    ChangeOp::Update { reason, .. } => {
                        if reason.starts_with(REVIEW_ANSWER_PREFIX) {
                            continue;
                        }
                        // An edit of an item that was still model-made.
                        edited |= row.before.as_ref().is_some_and(|before| {
                            serde_json::from_value::<Item>(before.clone())
                                .is_ok_and(|item| item.provenance == Provenance::Extracted)
                        });
                    }
                    ChangeOp::Remove { .. } => removed = true,
                    _ => {}
                }
            }
            let undone = create.undone_at.is_some_and(|at| at <= end) || removed;
            let totals = weeks
                .entry((create.week, create.role.clone(), create.model.clone()))
                .or_default();
            totals.0 += 1;
            // The categories are exclusive: an edited-then-removed item counts as
            // undone only, never as an edit as well.
            totals.1 += u32::from(edited && !undone);
            totals.2 += u32::from(undone);
        }
        Ok(weeks
            .into_iter()
            .map(
                |((week, role, model), (created, edited, undone))| CorrectionWeek {
                    role,
                    model,
                    week,
                    created,
                    edited,
                    undone,
                },
            )
            .collect())
    }
}

/// The reason prefix every evening review answer carries (the engine's
/// `REVIEW_ANSWER_REASON`, duplicated here as a literal — see `correction_metrics`).
const REVIEW_ANSWER_PREFIX: &str = "review answer: ";

/// The Monday (UTC) of the ISO week `t` falls in — the week label both stores use
/// (Postgres' `date_trunc('week', …)` is the same Monday).
fn monday_utc(t: Timestamp) -> jiff::civil::Date {
    let date = t.to_zoned_datetime(jiff::tz::TimeZone::UTC).date();
    let offset = i64::from(date.weekday().to_monday_zero_offset());
    date.saturating_sub(SignedDuration::from_secs(offset * 24 * 60 * 60))
}
