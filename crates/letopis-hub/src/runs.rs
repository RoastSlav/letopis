//! The `letopis undo` and `letopis evidence repair` bridges: the
//! binary may not depend on the engine directly (R1), so both travel through here —
//! listing the latest runs and undoing one by its full id or a suffix of it, like
//! `/undo` does on the chat; and listing and removing the evidence an undo before
//! left behind.

use jiff::tz::TimeZone;
use letopis_core::{
    change::{ChangeOp, ChangeSet, RunKind, RunSummary, UndoTarget},
    error::StoreError,
    ids::{CaptureId, ItemId, RunId},
    item::Sensitivity,
};
use letopis_engine::deps::Deps;
use letopis_engine::undo::Undoer;

use crate::error::HubError;

/// The runs listed without an argument, newest first.
const LIST_LIMIT: u32 = 20;
/// The window a suffix is matched over.
const SUFFIX_WINDOW: u32 = 200;
/// The fewest characters a suffix may carry.
const MIN_SUFFIX_CHARS: usize = 6;

/// `letopis undo [<run>]`: without an argument, the latest runs, one per line — the last 8
/// hex of the id, the time in the config's zone, the kind, the change count and `(undone)`
/// when the run is undone. With one, that run is undone (a full id, or a suffix of at least
/// 6 characters of the no-dash id) and the undo's text is returned. A refused undo
/// is [`HubError::Undo`] with the undo's own sentence — which names the run to undo first —
/// so the CLI exits 1 on it.
///
/// # Errors
///
/// [`HubError::Undo`] when the run is unknown, the suffix is too short, ambiguous or matches
/// nothing, or the undo was refused; [`HubError::Database`] on a store failure;
/// [`HubError::Engine`] when the undo itself fails.
pub async fn undo(deps: &Deps, run: Option<&str>) -> Result<String, HubError> {
    match run {
        None => list(deps).await,
        Some(arg) => {
            let id = resolve(deps, arg).await?;
            let (text, refused) = Undoer::new(deps.clone())
                .reply(UndoTarget::Run(id))
                .await
                .map_err(HubError::Engine)?;
            if refused {
                return Err(HubError::Undo(text));
            }
            Ok(text)
        }
    }
}

/// `letopis evidence repair [--yes] [--show-sensitive]`: lists the evidence
/// an undo before left attached — one line per leftover, `<item title> <-
/// capture <last 8 hex> said <YYYY-MM-DD in the config's zone>, added by run <last 8
/// hex>`; a sensitive item's title prints as `(sensitive item <last 8 hex>)` unless
/// `show_sensitive` is set. Without `write` nothing is written and the line says how
/// many links there are and to run again with `--yes`; with it, every link is removed
/// as one logged, undoable user run — the undo hint only when a link went. No
/// jobs are queued.
///
/// # Errors
///
/// [`HubError::Database`] on a store failure.
pub async fn repair_evidence(
    deps: &Deps,
    write: bool,
    show_sensitive: bool,
) -> Result<String, HubError> {
    let leftovers = deps
        .store
        .leftover_evidence()
        .await
        .map_err(HubError::Database)?;
    if leftovers.is_empty() {
        return Ok("no leftover evidence".to_string());
    }
    let zone = deps.clock.time_zone();
    let mut out = String::new();
    for leftover in &leftovers {
        out.push_str(&format!(
            "{} <- capture {} said {}, added by run {}\n",
            title(deps, leftover.item, show_sensitive).await?,
            short(&leftover.capture),
            said(deps, leftover.capture, &zone).await?,
            short(&leftover.run),
        ));
    }
    if !write {
        out.push_str(&format!(
            "{} leftover evidence link(s); nothing written. Run again with --yes to remove them.\n",
            leftovers.len()
        ));
        return Ok(out);
    }
    let ops: Vec<ChangeOp> = leftovers
        .iter()
        .map(|leftover| ChangeOp::DropEvidence {
            item: leftover.item,
            capture: leftover.capture,
            reason: "leftover of an undone run".into(),
        })
        .collect();
    let set = ChangeSet {
        run: RunKind::User,
        capture: None,
        ops,
        role: None,
        model: None,
    };
    let applied = deps
        .store
        .apply(set, deps.clock.now())
        .await
        .map_err(HubError::Database)?;
    let removed = applied
        .changes
        .iter()
        .filter(|change| change.change.is_some())
        .count();
    Ok(removed_summary(removed, applied.run))
}

/// The `--yes` summary: the count and the run; the undo hint only when a link
/// went — a run that removed nothing has nothing to undo.
pub fn removed_summary(removed: usize, run: RunId) -> String {
    if removed == 0 {
        format!("removed {removed} leftover evidence link(s) in run {run}")
    } else {
        format!(
            "removed {removed} leftover evidence link(s) in run {run}; undo with: letopis undo {run}"
        )
    }
}

/// The item's title, or `(sensitive item <last 8 hex>)` for a sensitive one unless
/// `show_sensitive` is set; "an item" when the store no longer knows it.
async fn title(deps: &Deps, item: ItemId, show_sensitive: bool) -> Result<String, HubError> {
    Ok(
        match deps.store.item(item).await.map_err(HubError::Database)? {
            Some(item) if item.sensitivity == Sensitivity::Sensitive && !show_sensitive => {
                format!("(sensitive item {})", short(&item.id))
            }
            Some(item) => item.title,
            None => "an item".to_string(),
        },
    )
}

/// When the capture was said, `YYYY-MM-DD` in the config's zone. The link's capture
/// always exists (the table's foreign key), so a miss is a store error.
async fn said(deps: &Deps, capture: CaptureId, zone: &TimeZone) -> Result<String, HubError> {
    let capture = deps
        .store
        .capture(capture)
        .await
        .map_err(HubError::Database)?
        .ok_or_else(|| HubError::Database(StoreError::NotFound(format!("capture {capture}"))))?;
    Ok(capture
        .input
        .said_at
        .to_zoned_datetime(zone.clone())
        .strftime("%Y-%m-%d")
        .to_string())
}

/// The latest runs, one per line; `no runs yet` when there are none.
async fn list(deps: &Deps) -> Result<String, HubError> {
    let runs = deps
        .store
        .recent_runs(None, LIST_LIMIT)
        .await
        .map_err(HubError::Database)?;
    if runs.is_empty() {
        return Ok("no runs yet".to_string());
    }
    let zone = deps.clock.time_zone();
    let mut out = String::new();
    for run in &runs {
        out.push_str(&format!(
            "{:<8}  {}  {}  {} change(s){}\n",
            short(&run.run),
            run.at
                .to_zoned_datetime(zone.clone())
                .strftime("%Y-%m-%d %H:%M"),
            run.kind.as_str(),
            run.changes,
            if run.undone { "  (undone)" } else { "" },
        ));
    }
    Ok(out)
}

/// The run an argument names: a full id when it parses and the log knows it, otherwise a
/// suffix of at least 6 characters of the no-dash id over the latest runs.
async fn resolve(deps: &Deps, arg: &str) -> Result<RunId, HubError> {
    if let Ok(id) = arg.parse::<RunId>() {
        let recent = deps
            .store
            .recent_runs(None, SUFFIX_WINDOW)
            .await
            .map_err(HubError::Database)?;
        let known = recent.iter().any(|run| run.run == id)
            || !deps
                .store
                .run_changes(id)
                .await
                .map_err(HubError::Database)?
                .is_empty();
        if known {
            return Ok(id);
        }
        return Err(HubError::Undo(format!("no run {id}")));
    }
    let arg = arg.to_lowercase().replace('-', "");
    if arg.chars().count() < MIN_SUFFIX_CHARS {
        return Err(HubError::Undo(
            "give at least 6 characters of the run id".to_string(),
        ));
    }
    let runs = deps
        .store
        .recent_runs(None, SUFFIX_WINDOW)
        .await
        .map_err(HubError::Database)?;
    match match_suffix(&arg, &runs) {
        SuffixMatch::Found(id) => Ok(id),
        SuffixMatch::None => Err(HubError::Undo(format!(
            "no run ends in {arg} (letopis undo lists the latest)"
        ))),
        SuffixMatch::Many(count) => Err(HubError::Undo(format!(
            "{count} runs end in {arg}; give more characters"
        ))),
    }
}

/// Which run of `runs` has a no-dash id ending in `arg` — the pure matching step, so a test
/// can feed it two equal suffixes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SuffixMatch {
    /// Exactly one run matches.
    Found(RunId),
    /// No run matches.
    None,
    /// Several runs match.
    Many(usize),
}

/// The runs whose no-dash id ends in `arg`, by count.
pub fn match_suffix(arg: &str, runs: &[RunSummary]) -> SuffixMatch {
    let hits: Vec<RunId> = runs
        .iter()
        .filter(|run| plain(&run.run).ends_with(arg))
        .map(|run| run.run)
        .collect();
    match hits.len() {
        0 => SuffixMatch::None,
        1 => SuffixMatch::Found(hits[0]),
        count => SuffixMatch::Many(count),
    }
}

/// The id without dashes, lowercased — the form a suffix matches against.
fn plain(run: &RunId) -> String {
    run.to_string()
        .chars()
        .filter(|c| *c != '-')
        .collect::<String>()
        .to_lowercase()
}

/// The last 8 hex characters of the id — the short form the listing shows.
fn short(id: &impl std::fmt::Display) -> String {
    let simple = id
        .to_string()
        .chars()
        .filter(|c| *c != '-')
        .collect::<String>();
    let start = simple.chars().count().saturating_sub(8);
    simple.chars().skip(start).collect()
}
