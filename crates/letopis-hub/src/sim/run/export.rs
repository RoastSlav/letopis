//! The sim's vault export skip: a copy run has no use for the notes-folder export,
//! so the sim never runs the real `export_vault` handler. A sim-only no-op handler
//! takes its place on the lanes: every `export_vault` job — the scheduler's
//! quarter-hourly one or the on-demand `vault:now` tidy, check and summaries queue —
//! is completed at once, so the queue stays clean and nothing is written.
//! `--export-vault` keeps the real handler for a run that wants the export.

use std::sync::Arc;

use async_trait::async_trait;
use letopis_core::job::{Job, JobKind};
use letopis_engine::worker::{JobFailure, JobHandler};

/// A lane's registered handlers: kinds to their handlers.
type Handlers = Vec<(JobKind, Arc<dyn JobHandler>)>;

/// The sim's `export_vault` handler: marks the job done without writing anything.
pub struct SkipVaultExport;

#[async_trait]
impl JobHandler for SkipVaultExport {
    /// Completes at once: the sim writes no vault notes.
    async fn run(&self, _job: &Job) -> Result<(), JobFailure> {
        Ok(())
    }
}

/// The lane lists with the real vault export taken out: every `export_vault` handler
/// is replaced by [`SkipVaultExport`], and when neither lane carries one, the no-op
/// goes on the main lane — so an export job queued by the scheduler or on demand is
/// completed at once instead of waiting for a handler that never comes.
pub fn without_export(main: Handlers, dream: Handlers) -> (Handlers, Handlers) {
    let swap = |list: Handlers| -> Handlers {
        list.into_iter()
            .map(|(kind, handler)| {
                if kind == JobKind::export_vault() {
                    (kind, Arc::new(SkipVaultExport) as Arc<dyn JobHandler>)
                } else {
                    (kind, handler)
                }
            })
            .collect()
    };
    let mut main = swap(main);
    let dream = swap(dream);
    let carried = main
        .iter()
        .chain(dream.iter())
        .any(|(kind, _)| *kind == JobKind::export_vault());
    if !carried {
        main.push((JobKind::export_vault(), Arc::new(SkipVaultExport)));
    }
    (main, dream)
}
