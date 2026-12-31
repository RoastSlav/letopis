//! Applying the check's reply: the one model call with its repair attempt (R13), the
//! fixes as change operations, and the `Check` run they go in as. keeps the
//! store's filing-undone refusal apart from any other conflict: the check answers it
//! by setting the capture `Checked` and sending nothing.

use super::reply::{self, CheckReply, FixJson};
use super::{CheckCapture, CheckKind, CheckNote, Shown, Tag};
use crate::error::EngineError;
use letopis_core::change::{AppliedRun, ChangeOp, ChangeSet, ItemPatch, RunKind};
use letopis_core::error::{ModelError, StoreError};
use letopis_core::ids::CaptureId;
use letopis_core::item::{Provenance, Sensitivity};
use letopis_core::model::{ModelRequest, Role};

/// What applying the check's fixes did.
pub(super) enum ApplyOutcome {
    /// The fixes went in as a `Check` run, with the notes to report.
    Run(AppliedRun, Vec<CheckNote>),
    /// No valid fix: no run, nothing to report.
    Nothing,
    /// The store refused the run because the filing was undone: the capture is
    /// `Checked` and nothing is sent — not even the question.
    FilingUndone,
    /// The store refused the run for another reason (a confirmed item slipped
    /// through): logged, skipped, the capture stays as the filing left it.
    Refused,
}

impl CheckCapture {
    /// One `check` call with the capture's sensitivity, reasoning on (the router
    /// applies the budget), and one repair attempt when the reply is not valid (R13).
    /// Returns the reply and the model id that produced it: the run records
    /// both, so the quality metrics can group by model.
    pub(super) async fn ask(
        &self,
        system: &str,
        user: &str,
        shown: &[Shown],
        sensitivity: Sensitivity,
    ) -> Result<(CheckReply, String), EngineError> {
        let shown_numbers: Vec<(usize, bool, bool)> = shown
            .iter()
            .map(|s| (s.number, s.is_new(), s.before.is_some()))
            .collect();
        let mut bad_reply = String::new();
        let mut last_error = String::new();
        for attempt in 0..2 {
            let message = crate::prompt::repair_message(user, &bad_reply, &last_error, attempt);
            let request = ModelRequest {
                role: Role::Check,
                system: system.to_string(),
                user: message,
                images: Vec::new(),
                json: true,
                reasoning: true,
                sensitivity,
            };
            let response = self.deps.models.complete(request).await?;
            let model = response.model;
            let reply = response.text;
            match reply::parse_check(&reply)
                .map(reply::capped)
                .and_then(|reply| reply::validate(&reply, &shown_numbers).map(|()| reply))
            {
                Ok(reply) => return Ok((reply, model)),
                Err(e) => {
                    bad_reply = reply;
                    last_error = e.to_string();
                }
            }
        }
        Err(EngineError::Model(ModelError::BadResponse(format!(
            "the check reply was not valid twice: {last_error}"
        ))))
    }

    /// The body a fix leaves the item with, or `None` when the body stays:
    /// - an item the filing **updated** is only ever restored to its earlier body (plus
    ///   the `add` line); a free `details` rewrite is refused, with a warning, so the
    ///   check can not drop what the filing kept;
    /// - a **new** item's `details` is a free rewrite;
    /// - a stored item the filing did not change keeps the replaced text as a dated
    ///   "earlier:" line, like `changes`.
    ///
    /// `add` goes in as its own line after the value text, whichever way.
    fn fixed_body(
        &self,
        fix: &FixJson,
        shown: &Shown,
        details: Option<&str>,
        add: Option<&str>,
    ) -> Option<String> {
        let current = shown.item.body.as_str();
        let base = match (&shown.before, shown.tag) {
            (Some(before), _) if fix.restore => before.body.clone(),
            (Some(_), _) => {
                if details.is_some() {
                    tracing::warn!(
                        item = %shown.item.id,
                        "the check's free rewrite of a changed item was refused; use restore"
                    );
                }
                current.to_string()
            }
            (None, Tag::New) => details.map_or_else(|| current.to_string(), str::to_string),
            (None, _) => match details {
                Some(details) if details != current => {
                    let stated = shown.item.updated_at;
                    let tz = self.deps.clock.time_zone();
                    crate::filing::body_with_earlier(current, details.to_string(), stated, &tz)
                }
                _ => current.to_string(),
            },
        };
        let body = match add {
            Some(add) => crate::filing::insert_line(&base, add).unwrap_or(base),
            None => base,
        };
        (body != current).then_some(body)
    }

    /// One fix as a change operation, or `None` when it changes nothing (an empty patch,
    /// a `Confirmed` item the store protects, or a fix the model left empty).
    /// `capture_sensitivity` is the capture's own level: a title or a body the fix
    /// writes from a `Sensitive` capture raises the item with the text — the
    /// check shows the item with the message and files what the message says, so the
    /// item holds at least the capture's level. A removal raises nothing: the item is
    /// going away.
    fn fix_op(
        &self,
        fix: &FixJson,
        shown: &Shown,
        capture_sensitivity: Sensitivity,
    ) -> Option<(ChangeOp, CheckKind)> {
        if shown.item.provenance == Provenance::Confirmed {
            tracing::warn!(item = %shown.item.id, "the check skipped a fix for a confirmed item");
            return None;
        }
        let why = reply::why_text(&fix.why);
        if fix.remove {
            return Some((
                ChangeOp::Remove {
                    id: shown.item.id,
                    reason: why,
                },
                CheckKind::Removed,
            ));
        }
        let mut patch = ItemPatch::default();
        if let Some(title) = fix.title.as_deref().map(str::trim)
            && !title.is_empty()
            && title != shown.item.title
        {
            patch.title = Some(title.to_string());
        }
        let details = fix
            .details
            .as_deref()
            .map(str::trim)
            .filter(|d| !d.is_empty());
        let add = fix.add.as_deref().map(str::trim).filter(|a| !a.is_empty());
        if let Some(body) = self.fixed_body(fix, shown, details, add) {
            patch.body = Some(body);
        }
        if patch.is_empty() {
            return None;
        }
        // The text written from a `Sensitive` capture raises the item with itself: the check never lowers, and a title or a body is content, not a mark.
        if capture_sensitivity == Sensitivity::Sensitive
            && shown.item.sensitivity != Sensitivity::Sensitive
            && (patch.title.is_some() || patch.body.is_some())
        {
            patch.sensitivity = Some(Sensitivity::Sensitive);
        }
        let kind = if fix.restore && shown.before.is_some() {
            CheckKind::Restored
        } else if patch.title.is_some() || (details.is_some() && shown.before.is_none()) {
            CheckKind::Corrected
        } else {
            CheckKind::Added
        };
        Some((
            ChangeOp::Update {
                id: shown.item.id,
                patch,
                reason: why,
            },
            kind,
        ))
    }

    /// Applies the reply's fixes as a `Check` run and returns what went in and the
    /// titles and reasons to report. The run is attributed to the check role and the
    /// answering model. A store `Conflict` skips the run and is logged: the one the
    /// store answers for an undone filing comes back as [`ApplyOutcome::
    /// FilingUndone`], any other as [`ApplyOutcome::Refused`].
    pub(super) async fn apply(
        &self,
        reply: &CheckReply,
        shown: &[Shown],
        capture: CaptureId,
        capture_sensitivity: Sensitivity,
        model: &str,
    ) -> Result<ApplyOutcome, EngineError> {
        let mut set = ChangeSet::new(RunKind::Check, Some(capture));
        let mut notes: Vec<CheckNote> = Vec::new();
        for fix in &reply.fixes {
            let Some(target) = shown.iter().find(|s| s.number == fix.item) else {
                // Validated before the call; a number that vanished is a bug, not a retry.
                continue;
            };
            let Some((mut op, kind)) = self.fix_op(fix, target, capture_sensitivity) else {
                continue;
            };
            // The reasoning goes to the change log only, item numbers as titles.
            if let ChangeOp::Update { reason, .. } | ChangeOp::Remove { reason, .. } = &mut op {
                *reason = crate::text::resolve_numbered_item_refs(reason, &|n| {
                    shown
                        .iter()
                        .find(|s| s.number == n)
                        .map(|s| s.item.title.clone())
                });
            }
            let title = match &op {
                ChangeOp::Update { patch, .. } => patch
                    .title
                    .clone()
                    .unwrap_or_else(|| target.item.title.clone()),
                _ => target.item.title.clone(),
            };
            notes.push(CheckNote { kind, title });
            set.ops.push(op);
        }
        if set.ops.is_empty() {
            return Ok(ApplyOutcome::Nothing);
        }
        // a fix that closes an item (a removal) meets the wait of every
        // live item waiting for it, in the same run.
        for record in crate::waits::record_met(&self.deps, &mut set).await? {
            notes.push(CheckNote {
                kind: CheckKind::WaitMet,
                title: record.met.title.clone(),
            });
        }
        let set = set.attributed(Role::Check, model);
        match self.deps.store.apply(set, self.deps.clock.now()).await {
            Ok(run) => Ok(ApplyOutcome::Run(run, notes)),
            Err(StoreError::Conflict(e)) if e == letopis_core::change::FILING_UNDONE_CONFLICT => {
                tracing::warn!(error = %e, "the filing was undone; the check run was refused");
                Ok(ApplyOutcome::FilingUndone)
            }
            Err(StoreError::Conflict(e)) => {
                tracing::warn!(error = %e, "the check run was refused; nothing was applied");
                Ok(ApplyOutcome::Refused)
            }
            Err(e) => Err(EngineError::Store(e)),
        }
    }
}
