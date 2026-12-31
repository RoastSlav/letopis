//! Assembling which projects need a summary and what the model sees for each:
//! the open projects, their children, and the change log that says whether a child really
//! changed since the project's summary watermark. "changed since" is
//! read from the change log, not `updated_at` — tidy refiles and flag changes also bump
//! it — so only a new child, a child closed, or a change to a child's status, due or title
//! counts.

use crate::deps::Deps;
use crate::error::EngineError;
use jiff::{SignedDuration, Timestamp};
use letopis_core::change::{ChangeOp, ChangeRecord, ItemRef};
use letopis_core::error::StoreError;
use letopis_core::ids::ItemId;
use letopis_core::item::{Item, ItemKind, ItemStatus, Provenance, Sensitivity};
use letopis_core::ports::ItemQuery;
use letopis_core::proposal::{ProposalKind, ProposalState};

/// The kv key of a project's summary watermark: `summary:<project>:at`, set when a
/// summary for the project is applied.
const WATERMARK_PREFIX: &str = "summary:";
/// Most children fetched per project for the change scan. The scan is narrowed by
/// `updated_at` anyway — every qualifying change bumps it, so a child untouched since the
/// watermark has no qualifying row to find — so this only bites a project with more than
/// this many children changed at once.
const MAX_CHILDREN_SCAN: u32 = 200;
/// Most open children shown (titles + status + due).
const MAX_OPEN_CHILDREN: u32 = 30;
/// Most children closed in the last 30 days shown.
const MAX_CLOSED_CHILDREN: usize = 10;
/// The closed-children window (30 days).
const CLOSED_WINDOW: SignedDuration = SignedDuration::from_hours(24 * 30);
/// How many children the closed-window query fetches before filtering to the closed ones:
/// the window also holds live items, so more than [`MAX_CLOSED_CHILDREN`] are read.
const CLOSED_QUERY_LIMIT: u32 = 50;
/// Most projects proposed a night, most-changed first.
const MAX_PROJECTS_PER_NIGHT: usize = 3;
/// Most move rows a candidates pass reads. The read is over the change
/// log's Update rows whose before-image names a project, so unrelated touches never
/// crowd them out; this only bounds the work on a very move-heavy night.
const MAX_MOVES: u32 = 500;

/// One project that may need a summary tonight: the project, how many of its children
/// really changed since its summary watermark, and the watermark itself.
#[derive(Debug, Clone)]
pub struct Candidate {
    /// The open project.
    pub project: Item,
    /// Qualifying child changes since the watermark (the child's whole history without
    /// one): a new child, a child closed, or a change to a child's status, due or title.
    pub changes: usize,
    /// When its summary was last applied; `None` for a project's first summary.
    pub watermark: Option<Timestamp>,
}

/// The qualifying child changes since a watermark: how many rows (the ordering metric,
/// most-changed first).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct Changes {
    /// Qualifying change-log rows since the watermark.
    rows: usize,
}

/// What the model sees for one chosen project: its open children, its children closed in
/// the last 30 days, and the strictest sensitivity of everything shown.
#[derive(Debug, Clone)]
pub struct ProjectContext {
    /// The project itself.
    pub project: Item,
    /// Its open children, newest first, at most `MAX_OPEN_CHILDREN` (30).
    pub open_children: Vec<Item>,
    /// Its children closed in the last 30 days (removals excluded — deleted knowledge is
    /// not part of the story), newest first, at most `MAX_CLOSED_CHILDREN` (10).
    pub closed_children: Vec<Item>,
    /// The strictest sensitivity of the project and every shown child: the request and
    /// the proposal go out at this level, never above it.
    pub sensitivity: Sensitivity,
}

/// The kv key of a project's summary watermark: the time its summary was last
/// applied (`summary:<project>:at`).
#[must_use]
pub fn watermark_key(project: ItemId) -> String {
    format!("{WATERMARK_PREFIX}{project}:at")
}

/// The projects that may need a summary tonight, most-changed first, at most
/// `MAX_PROJECTS_PER_NIGHT` (3). A project is a candidate when at least one of its
/// children really changed since its summary watermark — read from the change log, not
/// `updated_at`; children moving in or out count too. Confirmed
/// projects are skipped before any call (a model run never changes one). Undecided
/// `ProjectSummary` proposals — no longer offered as cards — are marked `Stale` as the
/// scan reads them, so an old card never freezes its project.
///
/// # Errors
///
/// [`EngineError::Store`] with any store failure while reading.
pub async fn candidates(deps: &Deps) -> Result<Vec<Candidate>, EngineError> {
    let projects = deps
        .store
        .list_items(&ItemQuery {
            kinds: vec![ItemKind::Project],
            // Every open project — they are few: a cap ordered by the
            // project's own `updated_at` would miss an old quiet project whose children
            // changed, since child changes do not bump the project.
            limit: 0,
            ..ItemQuery::default()
        })
        .await?;
    // An old summary card freezes its project if it is only skipped: summaries
    // apply by themselves now, so every undecided `ProjectSummary` proposal is
    // marked `Stale` as the scan reads them — one pass here, not per project. A
    // decision that races the user (or a proposal that is gone) is not an error: it
    // is out of the undecided set either way.
    for proposal in deps
        .store
        .undecided_proposals(ProposalKind::ProjectSummary)
        .await?
    {
        match deps
            .store
            .decide_proposal(proposal.id, ProposalState::Stale, deps.clock.now())
            .await
        {
            Ok(_) => {}
            Err(StoreError::Conflict(_)) | Err(StoreError::NotFound(_)) => {}
            Err(e) => return Err(EngineError::Store(e)),
        }
    }
    // The watermarks first, then one bounded change-log read for the children that
    // moved out: a child that moved out is no longer in any project's
    // children list, so its move is read from the change log's before-image. A project
    // without a watermark uses its own creation time: the first summary
    // covers the project's whole life, but the read does not start at the epoch.
    let mut watermarks = Vec::with_capacity(projects.len());
    for project in &projects {
        watermarks.push(read_watermark(deps, project.id).await?);
    }
    let ids: Vec<ItemId> = projects.iter().map(|project| project.id).collect();
    let since = projects
        .iter()
        .zip(&watermarks)
        .map(|(project, watermark)| watermark.unwrap_or(project.created_at))
        .min()
        .unwrap_or(Timestamp::UNIX_EPOCH);
    let moves: Vec<MoveOut> = deps
        .store
        .moves_since(&ids, since, MAX_MOVES)
        .await?
        .iter()
        .filter_map(move_out)
        .collect();
    let mut out: Vec<Candidate> = Vec::new();
    for (project, watermark) in projects.into_iter().zip(watermarks) {
        // A confirmed project is never changed by a model run: skip it
        // before any scan or call — the night spends nothing on it.
        if project.provenance == Provenance::Confirmed {
            tracing::debug!(
                project = %project.id,
                "summaries: the project is confirmed; it is not changed without asking"
            );
            continue;
        }
        let mut changes = child_changes(deps, &project, watermark).await?;
        // Children that moved out of this project since its watermark; a
        // project without a watermark counts moves since its creation.
        let move_since = watermark.unwrap_or(project.created_at);
        for m in &moves {
            if m.project == project.id && m.at >= move_since {
                changes.rows += 1;
            }
        }
        if changes.rows > 0 {
            out.push(Candidate {
                project,
                changes: changes.rows,
                watermark,
            });
        }
    }
    // Most-changed first; the project id breaks ties deterministically.
    out.sort_by(|a, b| {
        b.changes
            .cmp(&a.changes)
            .then_with(|| a.project.id.cmp(&b.project.id))
    });
    out.truncate(MAX_PROJECTS_PER_NIGHT);
    Ok(out)
}

/// The project's summary watermark: when its summary was last applied, `None`
/// for a project's first summary. A corrupt value is logged and read as `None` — the
/// project is summarised over its whole history, the safe direction.
///
/// # Errors
///
/// [`EngineError::Store`] when the kv read fails.
async fn read_watermark(deps: &Deps, project: ItemId) -> Result<Option<Timestamp>, EngineError> {
    match deps.store.kv_get(&watermark_key(project)).await? {
        Some(value) => match value.as_str().and_then(|s| s.parse().ok()) {
            Some(at) => Ok(Some(at)),
            None => {
                tracing::warn!(
                    project = %project,
                    "a summary watermark is not a timestamp; reading it as a first summary"
                );
                Ok(None)
            }
        },
        None => Ok(None),
    }
}

/// The qualifying child changes since `watermark` (the children's whole history without
/// one): the rows (the ordering metric). The children list is
/// narrowed by `updated_at` — every qualifying change bumps it, so a child untouched
/// since the watermark cannot hold a qualifying row — but the change log decides, never
/// the timestamp (tidy refiles and flag changes also bump
/// `updated_at`, and must not re-summarise the project).
///
/// # Errors
///
/// [`EngineError::Store`] with any store failure while reading.
async fn child_changes(
    deps: &Deps,
    project: &Item,
    watermark: Option<Timestamp>,
) -> Result<Changes, EngineError> {
    let children = deps
        .store
        .list_items(&ItemQuery {
            project: Some(project.id),
            include_closed: true,
            updated_since: watermark,
            limit: MAX_CHILDREN_SCAN,
            ..ItemQuery::default()
        })
        .await?;
    let mut changes = Changes::default();
    // One batched read — every change row for the children at or after the
    // watermark, oldest first.
    // Without a watermark the read starts at the epoch (the whole history).
    let child_ids: Vec<ItemId> = children.iter().map(|child| child.id).collect();
    let records = deps
        .store
        .item_changes(&child_ids, watermark.unwrap_or(Timestamp::UNIX_EPOCH))
        .await?;
    for record in &records {
        // An undone change is as if it never happened.
        if record.undone_at.is_some() {
            continue;
        }
        if qualifies(&record.op) && record.item.is_some() {
            changes.rows += 1;
        }
    }
    Ok(changes)
}

/// Whether a change-log operation is a real project change: a new
/// child, a removal, or a change to the child's status, due, due_time, title or project. A body
/// edit, a retag or a new link is not — those must not re-summarise the project every
/// night. A project change counts in both directions: a child moving in
/// is found here (it is in the project's children list), a child moving out through the
/// change-log rows `moves_since` reads.
fn qualifies(op: &ChangeOp) -> bool {
    match op {
        ChangeOp::Create { .. } | ChangeOp::Remove { .. } => true,
        ChangeOp::Update { patch, .. } => {
            patch.status.is_some()
                || patch.due.is_some()
                || patch.due_time.is_some()
                || patch.title.is_some()
                || patch.project.is_some()
        }
        ChangeOp::Link { .. }
        | ChangeOp::MergeTopics { .. }
        | ChangeOp::CreateCollection { .. }
        | ChangeOp::AddToCollection { .. }
        | ChangeOp::RemoveFromCollection { .. } => false,
        // Pages are derived views, not project changes: a page refresh must not
        // re-summarise the project every night. The user marker is no project change
        // either, and dropping a leftover source is not one.
        ChangeOp::CreatePage { .. }
        | ChangeOp::UpdatePage { .. }
        | ChangeOp::SetOwner { .. }
        | ChangeOp::DropEvidence { .. } => false,
    }
}

/// A child that left a project: the item that moved, the project it
/// left, and when.
#[derive(Debug, Clone, PartialEq, Eq)]
struct MoveOut {
    /// The item that left.
    item: ItemId,
    /// The project it left.
    project: ItemId,
    /// When it left.
    at: Timestamp,
}

/// Parses one change-log row into a move: an `Update` whose patch set
/// the project field, and whose before-image names the project the item was in — the
/// log's before-image is the "old project". `None` for rows that are not moves. The
/// rows come from [`moves_since`](letopis_core::ports::ChangeLogRead::moves_since),
/// which already excludes undone ones and rows before `since`.
fn move_out(record: &ChangeRecord) -> Option<MoveOut> {
    let item = record.item?;
    // Only membership moves: an Update that set the project field. A stored row's refs
    // are resolved, so `New` cannot appear.
    let ChangeOp::Update { patch, .. } = &record.op else {
        return None;
    };
    let new_project = match patch.project {
        Some(Some(ItemRef::Existing(id))) => Some(id),
        Some(None) => None,
        // Not a project change, or a `New` ref — either way, nothing to attribute.
        None | Some(Some(ItemRef::New(_))) => return None,
    };
    // The before-image names the project the item was in; without it the move cannot
    // be attributed (an Update always carries one).
    let before = record.before.as_ref()?;
    let before: Item = serde_json::from_value(before.clone()).ok()?;
    let old = before.project?;
    (Some(old) != new_project).then_some(MoveOut {
        item,
        project: old,
        at: record.at,
    })
}

/// What the model sees for one chosen project: its open children, its children closed in
/// the last 30 days, and the strictest sensitivity of everything shown (a
/// `Sensitive` child or project pins the request to the local model). The closed window
/// is read by `updated_at`: an approximation of the closing time (a later tidy touch
/// keeps the child in the window) — enough for context, where the change log decides
/// detection alone.
///
/// # Errors
///
/// [`EngineError::Store`] with any store failure while reading.
pub async fn assemble(
    deps: &Deps,
    project: &Item,
    now: Timestamp,
) -> Result<ProjectContext, EngineError> {
    let open_children = deps
        .store
        .list_items(&ItemQuery {
            project: Some(project.id),
            limit: MAX_OPEN_CHILDREN,
            ..ItemQuery::default()
        })
        .await?;
    let since = now.saturating_sub(CLOSED_WINDOW).unwrap_or(now);
    let recent = deps
        .store
        .list_items(&ItemQuery {
            project: Some(project.id),
            include_closed: true,
            updated_since: Some(since),
            limit: CLOSED_QUERY_LIMIT,
            ..ItemQuery::default()
        })
        .await?;
    let closed_children: Vec<Item> = recent
        .into_iter()
        .filter(|item| !item.status.is_live() && item.status != ItemStatus::Removed)
        .take(MAX_CLOSED_CHILDREN)
        .collect();
    let sensitivity = project
        .sensitivity
        .stricter(crate::context::sensitivity_of(&open_children))
        .stricter(crate::context::sensitivity_of(&closed_children));
    Ok(ProjectContext {
        project: project.clone(),
        open_children,
        closed_children,
        sensitivity,
    })
}

#[cfg(test)]
mod tests {
    use super::{qualifies, watermark_key};
    use letopis_core::change::{ChangeOp, ItemDraft, ItemPatch, ItemRef};
    use letopis_core::ids::ItemId;
    use letopis_core::item::{ItemKind, ItemStatus};

    /// The watermark key is `summary:<project>:at`.
    #[test]
    fn the_watermark_key_is_the_units_spelling() {
        let id = ItemId::new();
        assert_eq!(watermark_key(id), format!("summary:{id}:at"));
    }

    /// Only a new child, a removal, or a status, due or title change
    /// counts — a body edit, a retag or a link does not.
    #[test]
    fn only_real_changes_qualify() {
        let id = ItemId::new();
        assert!(qualifies(&ChangeOp::Create {
            draft: ItemDraft::new(ItemKind::Task, "New child"),
            reason: "said".into(),
        }));
        assert!(qualifies(&ChangeOp::Remove {
            id,
            reason: "duplicate".into(),
        }));
        assert!(qualifies(&ChangeOp::Update {
            id,
            patch: ItemPatch {
                status: Some(ItemStatus::Done),
                ..ItemPatch::default()
            },
            reason: "finished".into(),
        }));
        assert!(qualifies(&ChangeOp::Update {
            id,
            patch: ItemPatch {
                due: Some(Some("2026-12-15".parse().unwrap())),
                ..ItemPatch::default()
            },
            reason: "moved".into(),
        }));
        // A time-only move ("it's at 3 pm instead") counts like a new date.
        assert!(qualifies(&ChangeOp::Update {
            id,
            patch: ItemPatch {
                due_time: Some(Some("15:00".parse().unwrap())),
                ..ItemPatch::default()
            },
            reason: "moved to the afternoon".into(),
        }));
        assert!(qualifies(&ChangeOp::Update {
            id,
            patch: ItemPatch {
                title: Some("Renamed child".into()),
                ..ItemPatch::default()
            },
            reason: "renamed".into(),
        }));
        // A child moving in or out.
        assert!(qualifies(&ChangeOp::Update {
            id,
            patch: ItemPatch {
                project: Some(Some(ItemRef::Existing(ItemId::new()))),
                ..ItemPatch::default()
            },
            reason: "moved in".into(),
        }));
        assert!(qualifies(&ChangeOp::Update {
            id,
            patch: ItemPatch {
                project: Some(None),
                ..ItemPatch::default()
            },
            reason: "moved out".into(),
        }));
        // A tidy-only touch: body, topics, links — not a change.
        assert!(!qualifies(&ChangeOp::Update {
            id,
            patch: ItemPatch {
                body: Some("reworded".into()),
                ..ItemPatch::default()
            },
            reason: "tidy".into(),
        }));
        assert!(!qualifies(&ChangeOp::Update {
            id,
            patch: ItemPatch {
                topics: Some(vec![]),
                ..ItemPatch::default()
            },
            reason: "retagged".into(),
        }));
        assert!(!qualifies(&ChangeOp::Link {
            from: letopis_core::change::ItemRef::Existing(id),
            to: letopis_core::change::ItemRef::Existing(ItemId::new()),
            relation: letopis_core::change::Relation::About,
            reason: "related".into(),
        }));
    }
}
