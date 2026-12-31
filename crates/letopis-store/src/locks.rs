//! Write lock ordering: every transaction that changes items first locks
//! all the item rows it will touch or reference in one statement, ordered by id,
//! so two writers always take row locks in the same order and Postgres never has
//! to kill one side of a deadlock. The undo adds the change-log rows it acts on
//! before it reads their state (see [`crate::undo`]); the order everywhere is
//! capture, log, items.

use letopis_core::{
    change::{ChangeOp, ChangeSet},
    error::StoreError,
    ids::{ChangeId, ItemId, PageId},
    item::Topic,
    proposal::{Proposal, op_targets},
};
use sqlx::PgConnection;

use crate::error::{backend, db};

/// Locks every item row in `ids` in one statement, ordered by id. A transaction
/// that will write items calls this before it writes, with every row it will
/// touch or reference: duplicate ids lock once, an empty list locks nothing, and
/// the `ORDER BY` keeps the lock order defined (Rust `Uuid` and Postgres `uuid`
/// both order bytewise).
pub(crate) async fn lock_items(conn: &mut PgConnection, ids: &[ItemId]) -> Result<(), StoreError> {
    let mut wanted: Vec<uuid::Uuid> = ids.iter().map(|id| id.0).collect();
    wanted.sort_unstable();
    wanted.dedup();
    if wanted.is_empty() {
        return Ok(());
    }
    sqlx::query("SELECT id FROM items WHERE id = ANY($1) ORDER BY id FOR UPDATE")
        .bind(&wanted)
        .fetch_all(&mut *conn)
        .await
        .map_err(db)?;
    Ok(())
}

/// Locks the change-log rows in `ids` in one statement, ordered by id: an undo
/// calls this for the rows it selected and the change rows they stand for, before
/// it reads their `undone_at`, so a second undo of one run waits here and then
/// sees the marks the first undo committed.
pub(crate) async fn lock_log_rows(
    conn: &mut PgConnection,
    ids: &[ChangeId],
) -> Result<(), StoreError> {
    let mut wanted: Vec<uuid::Uuid> = ids.iter().map(|id| id.0).collect();
    wanted.sort_unstable();
    wanted.dedup();
    if wanted.is_empty() {
        return Ok(());
    }
    sqlx::query("SELECT id FROM change_log WHERE id = ANY($1) ORDER BY id FOR UPDATE")
        .bind(&wanted)
        .fetch_all(&mut *conn)
        .await
        .map_err(db)?;
    Ok(())
}

/// Locks every page row in one statement, in id order: a write that touches pages
/// takes all of them here, after the item locks, so no writer holds one page and
/// waits for another's. The retraction pass and an undo that writes pages call it.
pub(crate) async fn lock_all_pages(conn: &mut PgConnection) -> Result<(), StoreError> {
    sqlx::query("SELECT id FROM pages ORDER BY id FOR UPDATE")
        .fetch_all(&mut *conn)
        .await
        .map_err(db)?;
    Ok(())
}

/// Locks the pages a change set writes, in one ordered statement, and then checks
/// the versions the caller listed: the union of the listed pages and the pages the
/// set's `UpdatePage` ops name, or every page when the set can retract blocks (the
/// retraction writes pages of its own). An unknown listed page is a
/// [`StoreError::NotFound`], one whose version moved a [`StoreError::Conflict`].
/// Pages come after the item locks: the order everywhere is capture, items, pages.
pub(crate) async fn lock_pages_for_set(
    conn: &mut PgConnection,
    set: &ChangeSet,
    listed: &[(PageId, u32)],
) -> Result<(), StoreError> {
    let mut ids: Vec<uuid::Uuid> = listed.iter().map(|(id, _)| id.0).collect();
    for op in &set.ops {
        if let ChangeOp::UpdatePage { id, .. } = op {
            ids.push(id.0);
        }
    }
    ids.sort_unstable();
    ids.dedup();
    if crate::pages::may_retract(set) {
        lock_all_pages(conn).await?;
    } else if !ids.is_empty() {
        sqlx::query("SELECT id FROM pages WHERE id = ANY($1) ORDER BY id FOR UPDATE")
            .bind(&ids)
            .fetch_all(&mut *conn)
            .await
            .map_err(db)?;
    }
    check_versions(conn, listed).await
}

/// The listed pages' versions against the versions the caller read: their rows are
/// locked by now, so this read sees exactly what the write builds on.
async fn check_versions(
    conn: &mut PgConnection,
    listed: &[(PageId, u32)],
) -> Result<(), StoreError> {
    if listed.is_empty() {
        return Ok(());
    }
    let wanted: Vec<uuid::Uuid> = listed.iter().map(|(id, _)| id.0).collect();
    let rows: Vec<(uuid::Uuid, i32)> =
        sqlx::query_as("SELECT id, version FROM pages WHERE id = ANY($1)")
            .bind(&wanted)
            .fetch_all(&mut *conn)
            .await
            .map_err(db)?;
    for (page, version) in listed {
        let (_, found) = rows
            .iter()
            .find(|(id, _)| id == &page.0)
            .ok_or_else(|| StoreError::NotFound(format!("page {page}")))?;
        let found = u32::try_from(*found).map_err(backend)?;
        if found != *version {
            return Err(StoreError::Conflict(format!(
                "page {page} changed since it was read"
            )));
        }
    }
    Ok(())
}

/// The item rows a change set will touch or reference: the targets of every op
/// ([`op_targets`]) plus, for a `MergeTopics` op, the items tagged with one of
/// its `from` topics — the retag writes them.
pub(crate) async fn change_set_targets(
    conn: &mut PgConnection,
    set: &ChangeSet,
) -> Result<Vec<ItemId>, StoreError> {
    let mut ids: Vec<ItemId> = Vec::new();
    for op in &set.ops {
        ids.extend(op_targets(op));
        if let ChangeOp::MergeTopics { from, .. } = op {
            ids.extend(topic_items(conn, from).await?);
        }
    }
    Ok(ids)
}

/// The item rows an accept locks before its stale check, in one set: the
/// proposal's evidence, the ids its basis names, the items currently linked to a
/// removed person (selected here without a lock — the stale check reads them
/// under this one, and they are re-read after the lock), and the accepted
/// set's own targets.
pub(crate) async fn accept_targets(
    conn: &mut PgConnection,
    proposal: &Proposal,
    set: &ChangeSet,
) -> Result<Vec<ItemId>, StoreError> {
    let mut ids: Vec<ItemId> = proposal.evidence.clone();
    ids.extend(basis_ids(proposal));
    ids.extend(linked_items_now(conn, proposal).await?);
    // The accepted set's own targets — through [`change_set_targets`], so a
    // `MergeTopics` op's tagged items come with it: `op_targets` alone is
    // empty for a merge, and `apply_set` would then lock the tagged items after
    // the accept already holds higher ids.
    ids.extend(change_set_targets(conn, set).await?);
    Ok(ids)
}

/// The ids the proposal's basis names: every key that parses as an item.
fn basis_ids(proposal: &Proposal) -> Vec<ItemId> {
    let mut ids: Vec<ItemId> = Vec::new();
    if let Some(object) = proposal.basis.as_object() {
        for key in object.keys() {
            if let Ok(id) = key.parse::<ItemId>() {
                ids.push(id);
            }
        }
    }
    ids
}

/// The items currently linked to a removed person — the basis entries carrying a
/// `linked_items` field — selected **without** a lock: the accept locks them with
/// the rest of its one set, and re-reads them after the lock to catch an
/// item linked in between.
pub(crate) async fn linked_items_now(
    conn: &mut PgConnection,
    proposal: &Proposal,
) -> Result<Vec<ItemId>, StoreError> {
    let mut removed: Vec<uuid::Uuid> = Vec::new();
    if let Some(object) = proposal.basis.as_object() {
        for (key, entry) in object {
            if entry
                .get("fields")
                .and_then(|fields| fields.get("linked_items"))
                .is_some()
                && let Ok(id) = key.parse::<ItemId>()
            {
                removed.push(id.0);
            }
        }
    }
    if removed.is_empty() {
        return Ok(Vec::new());
    }
    let linked: Vec<uuid::Uuid> =
        sqlx::query_scalar("SELECT id FROM items WHERE person_id = ANY($1)")
            .bind(&removed)
            .fetch_all(&mut *conn)
            .await
            .map_err(db)?;
    Ok(linked.into_iter().map(ItemId).collect())
}

/// The items tagged with any of `topics`, ids sorted.
async fn topic_items(conn: &mut PgConnection, topics: &[Topic]) -> Result<Vec<ItemId>, StoreError> {
    let mut rows: Vec<uuid::Uuid> =
        sqlx::query_scalar("SELECT DISTINCT item_id FROM item_topics WHERE topic = ANY($1)")
            .bind(topics.iter().map(Topic::as_str).collect::<Vec<_>>())
            .fetch_all(&mut *conn)
            .await
            .map_err(db)?;
    rows.sort_unstable();
    rows.dedup();
    Ok(rows.into_iter().map(ItemId).collect())
}

/// Test support for the store's concurrency tests: proving a
/// statement really waits on a named holder's locks, never a sleep-and-guess.
#[cfg(test)]
pub(crate) mod lockwait {
    use crate::pool::PgStore;

    /// The pid of a backend this holder is really blocking: polls
    /// `pg_stat_activity` until a backend in this database lists the holder among
    /// its `pg_blocking_pids`, bounded at 10 s. Only backends this holder blocks
    /// count — a lock waiter another test makes on the same server does not pass
    /// the proof.
    pub(crate) async fn blocked_pid(store: &PgStore, holder: i32) -> i32 {
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(10);
        loop {
            let pid: Option<i32> = sqlx::query_scalar(
                "SELECT pid FROM pg_stat_activity
                 WHERE datname = current_database() AND $1 = ANY(pg_blocking_pids(pid))
                 LIMIT 1",
            )
            .bind(holder)
            .fetch_optional(store.pool())
            .await
            .unwrap();
            if let Some(pid) = pid {
                return pid;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "the operation never waited on the holder's lock"
            );
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
    }

    /// Waits until some backend in this database blocks on `holder`.
    pub(crate) async fn assert_a_lock_waiter(store: &PgStore, holder: i32) {
        blocked_pid(store, holder).await;
    }
}

#[cfg(test)]
mod tests {
    use super::lockwait::{assert_a_lock_waiter, blocked_pid};
    use crate::pool::PgStore;
    use letopis_core::{
        capture::{CaptureKind, CaptureSource, NewCapture},
        change::{
            ChangeOp, ChangeSet, CollectionRef, ItemDraft, ItemPatch, ItemRef, RunKind, UndoTarget,
        },
        error::StoreError,
        ids::{ItemId, PageId},
        item::{ItemKind, ItemStatus, Sensitivity, Topic},
        pages::{PageBlock, PageScope, PageSection},
        ports::{
            CaptureRepo, ChangeLogRead, ItemRead, KnowledgeWrite, PageRead, ProposalRepo,
            ReviewRepo,
        },
        proposal::{AcceptOutcome, NewProposal, ProposalKind, ProposalState},
    };
    use sqlx::Acquire;

    /// apply locks its items in id order in one statement: with the lower
    /// row held by another transaction, the apply waits on it holding nothing, so
    /// a third connection still locks the higher row `NOWAIT` — the old per-op
    /// order locked the higher row first and held it while waiting.
    #[tokio::test]
    async fn apply_locks_its_items_in_id_order() {
        let Some(store) = PgStore::fresh_test_db().await else {
            eprintln!("skipped: no LETOPIS_TEST_DATABASE_URL");
            return;
        };
        // Two items, ids sorted: the lower one the holder keeps.
        let applied = store
            .apply(
                ChangeSet {
                    run: RunKind::User,
                    capture: None,
                    ops: vec![
                        ChangeOp::Create {
                            draft: ItemDraft::new(ItemKind::Note, "First"),
                            reason: "test".into(),
                        },
                        ChangeOp::Create {
                            draft: ItemDraft::new(ItemKind::Note, "Second"),
                            reason: "test".into(),
                        },
                    ],
                    role: None,
                    model: None,
                },
                "2026-12-08T10:00:00Z".parse().unwrap(),
            )
            .await
            .unwrap();
        let mut ids = [
            applied.created(0).expect("the first item"),
            applied.created(1).expect("the second item"),
        ];
        ids.sort_unstable();
        let (lower, higher) = (ids[0], ids[1]);
        // The holder keeps the lower row.
        let mut conn = store.pool().acquire().await.unwrap();
        let mut tx = conn.begin().await.unwrap();
        sqlx::query("SELECT id FROM items WHERE id = $1 FOR UPDATE")
            .bind(lower.0)
            .fetch_one(&mut *tx)
            .await
            .unwrap();
        let holder: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
            .fetch_one(&mut *tx)
            .await
            .unwrap();
        // The apply updates [higher, lower] — op order against id order.
        let waiter = store.clone();
        let handle = tokio::spawn(async move {
            waiter
                .apply(
                    ChangeSet {
                        run: RunKind::User,
                        capture: None,
                        ops: vec![
                            ChangeOp::Update {
                                id: higher,
                                patch: ItemPatch {
                                    title: Some("Higher updated".into()),
                                    ..ItemPatch::default()
                                },
                                reason: "test".into(),
                            },
                            ChangeOp::Update {
                                id: lower,
                                patch: ItemPatch {
                                    title: Some("Lower updated".into()),
                                    ..ItemPatch::default()
                                },
                                reason: "test".into(),
                            },
                        ],
                        role: None,
                        model: None,
                    },
                    "2026-12-08T11:00:00Z".parse().unwrap(),
                )
                .await
        });
        assert_a_lock_waiter(&store, holder).await;
        // The waiting apply holds nothing: the higher row still locks NOWAIT.
        let mut third = store.pool().acquire().await.unwrap();
        sqlx::query("SELECT id FROM items WHERE id = $1 FOR UPDATE NOWAIT")
            .bind(higher.0)
            .fetch_one(&mut *third)
            .await
            .expect("the higher row locks NOWAIT while the apply waits on the lower");
        tx.commit().await.unwrap();
        let applied = tokio::time::timeout(std::time::Duration::from_secs(10), handle)
            .await
            .expect("the apply finished after the release")
            .unwrap()
            .unwrap();
        assert!(
            applied.changes.iter().any(|c| c.change.is_some()),
            "the apply finished once the lock was free"
        );
        assert_eq!(
            store.item(higher).await.unwrap().unwrap().title,
            "Higher updated"
        );
        assert_eq!(
            store.item(lower).await.unwrap().unwrap().title,
            "Lower updated"
        );
    }

    /// accept locks evidence, basis and the accepted set's targets together
    /// in one ordered statement: with the lower row held, the accept waits on it
    /// holding nothing, so the higher row still locks `NOWAIT` — locking the
    /// evidence row first would hold it while the apply waited on the lower
    /// one. The basis names the evidence item only, so that order really
    /// would lock the higher row before it waits.
    #[tokio::test]
    async fn accept_locks_evidence_and_targets_together() {
        let Some(store) = PgStore::fresh_test_db().await else {
            eprintln!("skipped: no LETOPIS_TEST_DATABASE_URL");
            return;
        };
        // Two items; the proposal's evidence and basis name the higher one only.
        let applied = store
            .apply(
                ChangeSet {
                    run: RunKind::User,
                    capture: None,
                    ops: vec![
                        ChangeOp::Create {
                            draft: ItemDraft::new(ItemKind::Note, "First"),
                            reason: "test".into(),
                        },
                        ChangeOp::Create {
                            draft: ItemDraft::new(ItemKind::Note, "Second"),
                            reason: "test".into(),
                        },
                    ],
                    role: None,
                    model: None,
                },
                "2026-12-08T10:00:00Z".parse().unwrap(),
            )
            .await
            .unwrap();
        let mut ids = [
            applied.created(0).expect("the first item"),
            applied.created(1).expect("the second item"),
        ];
        ids.sort_unstable();
        let (lower, higher) = (ids[0], ids[1]);
        let proposal = store
            .add_proposal(
                NewProposal {
                    kind: ProposalKind::Link,
                    summary: "Update the higher item".into(),
                    evidence: vec![higher],
                    change: ChangeSet {
                        run: RunKind::Tidy,
                        capture: None,
                        ops: vec![ChangeOp::Update {
                            id: higher,
                            patch: ItemPatch {
                                title: Some("Proposal title".into()),
                                ..ItemPatch::default()
                            },
                            reason: "propose".into(),
                        }],
                        role: None,
                        model: None,
                    },
                    sensitivity: Sensitivity::Normal,
                    source_run: None,
                },
                "2026-12-08T10:30:00Z".parse().unwrap(),
            )
            .await
            .unwrap();
        // The holder keeps the lower row.
        let mut conn = store.pool().acquire().await.unwrap();
        let mut tx = conn.begin().await.unwrap();
        sqlx::query("SELECT id FROM items WHERE id = $1 FOR UPDATE")
            .bind(lower.0)
            .fetch_one(&mut *tx)
            .await
            .unwrap();
        let holder: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
            .fetch_one(&mut *tx)
            .await
            .unwrap();
        // The accepted set updates [higher, lower].
        let waiter = store.clone();
        let handle = tokio::spawn(async move {
            waiter
                .accept_proposal(
                    proposal.id,
                    ChangeSet {
                        run: RunKind::User,
                        capture: None,
                        ops: vec![
                            ChangeOp::Update {
                                id: higher,
                                patch: ItemPatch {
                                    title: Some("Higher updated".into()),
                                    ..ItemPatch::default()
                                },
                                reason: "accept".into(),
                            },
                            ChangeOp::Update {
                                id: lower,
                                patch: ItemPatch {
                                    title: Some("Lower updated".into()),
                                    ..ItemPatch::default()
                                },
                                reason: "accept".into(),
                            },
                        ],
                        role: None,
                        model: None,
                    },
                    "2026-12-08T11:00:00Z".parse().unwrap(),
                    "2026-12-08T11:00:00Z".parse().unwrap(),
                )
                .await
        });
        assert_a_lock_waiter(&store, holder).await;
        // The waiting accept holds nothing: the higher row still locks NOWAIT.
        let mut third = store.pool().acquire().await.unwrap();
        sqlx::query("SELECT id FROM items WHERE id = $1 FOR UPDATE NOWAIT")
            .bind(higher.0)
            .fetch_one(&mut *third)
            .await
            .expect("the higher row locks NOWAIT while the accept waits on the lower");
        tx.commit().await.unwrap();
        let outcome = tokio::time::timeout(std::time::Duration::from_secs(10), handle)
            .await
            .expect("the accept finished after the release")
            .unwrap()
            .unwrap();
        assert!(
            matches!(outcome, AcceptOutcome::Applied(_)),
            "the accept applied: {outcome:?}"
        );
        assert_eq!(
            store.item(higher).await.unwrap().unwrap().title,
            "Higher updated"
        );
        assert_eq!(
            store.item(lower).await.unwrap().unwrap().title,
            "Lower updated"
        );
    }

    /// accept's one lock covers a `MergeTopics` set's tagged items
    /// too: with the tagged (lower) row held, the accept waits on it holding
    /// nothing, so the evidence (higher) row still locks `NOWAIT` — `op_targets`
    /// is empty for a merge, so the old accept held the evidence row while
    /// `apply_set` waited on the tagged one.
    #[tokio::test]
    async fn accept_locks_merge_topics_targets_together() {
        let Some(store) = PgStore::fresh_test_db().await else {
            eprintln!("skipped: no LETOPIS_TEST_DATABASE_URL");
            return;
        };
        // Two items; the lower one carries the topic the merge takes away.
        let applied = store
            .apply(
                ChangeSet {
                    run: RunKind::User,
                    capture: None,
                    ops: vec![
                        ChangeOp::Create {
                            draft: ItemDraft::new(ItemKind::Note, "First"),
                            reason: "test".into(),
                        },
                        ChangeOp::Create {
                            draft: ItemDraft::new(ItemKind::Note, "Second"),
                            reason: "test".into(),
                        },
                    ],
                    role: None,
                    model: None,
                },
                "2026-12-08T10:00:00Z".parse().unwrap(),
            )
            .await
            .unwrap();
        let mut ids = [
            applied.created(0).expect("the first item"),
            applied.created(1).expect("the second item"),
        ];
        ids.sort_unstable();
        let (lower, higher) = (ids[0], ids[1]);
        store
            .apply(
                ChangeSet {
                    run: RunKind::User,
                    capture: None,
                    ops: vec![ChangeOp::Update {
                        id: lower,
                        patch: ItemPatch {
                            topics: Some(vec![Topic::parse("old").unwrap()]),
                            ..ItemPatch::default()
                        },
                        reason: "tag".into(),
                    }],
                    role: None,
                    model: None,
                },
                "2026-12-08T10:30:00Z".parse().unwrap(),
            )
            .await
            .unwrap();
        // The proposal: evidence the higher item, its change touches it only.
        let proposal = store
            .add_proposal(
                NewProposal {
                    kind: ProposalKind::Link,
                    summary: "Merge the old topic".into(),
                    evidence: vec![higher],
                    change: ChangeSet {
                        run: RunKind::Tidy,
                        capture: None,
                        ops: vec![ChangeOp::Update {
                            id: higher,
                            patch: ItemPatch {
                                title: Some("Proposal title".into()),
                                ..ItemPatch::default()
                            },
                            reason: "propose".into(),
                        }],
                        role: None,
                        model: None,
                    },
                    sensitivity: Sensitivity::Normal,
                    source_run: None,
                },
                "2026-12-08T10:30:00Z".parse().unwrap(),
            )
            .await
            .unwrap();
        // The holder keeps the tagged (lower) row.
        let mut conn = store.pool().acquire().await.unwrap();
        let mut tx = conn.begin().await.unwrap();
        sqlx::query("SELECT id FROM items WHERE id = $1 FOR UPDATE")
            .bind(lower.0)
            .fetch_one(&mut *tx)
            .await
            .unwrap();
        let holder: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
            .fetch_one(&mut *tx)
            .await
            .unwrap();
        // The accepted set merges the topic: its only target is the tagged item.
        let waiter = store.clone();
        let handle = tokio::spawn(async move {
            waiter
                .accept_proposal(
                    proposal.id,
                    ChangeSet {
                        run: RunKind::User,
                        capture: None,
                        ops: vec![ChangeOp::MergeTopics {
                            from: vec![Topic::parse("old").unwrap()],
                            into: Topic::parse("new").unwrap(),
                            reason: "merge".into(),
                        }],
                        role: None,
                        model: None,
                    },
                    "2026-12-08T11:00:00Z".parse().unwrap(),
                    "2026-12-08T11:00:00Z".parse().unwrap(),
                )
                .await
        });
        assert_a_lock_waiter(&store, holder).await;
        // The waiting accept holds nothing: the higher row still locks NOWAIT.
        let mut third = store.pool().acquire().await.unwrap();
        sqlx::query("SELECT id FROM items WHERE id = $1 FOR UPDATE NOWAIT")
            .bind(higher.0)
            .fetch_one(&mut *third)
            .await
            .expect("the higher row locks NOWAIT while the accept waits on the tagged item");
        tx.commit().await.unwrap();
        let outcome = tokio::time::timeout(std::time::Duration::from_secs(10), handle)
            .await
            .expect("the accept finished after the release")
            .unwrap()
            .unwrap();
        assert!(
            matches!(outcome, AcceptOutcome::Applied(_)),
            "the accept applied: {outcome:?}"
        );
        let lower_item = store.item(lower).await.unwrap().unwrap();
        assert_eq!(
            lower_item.topics,
            vec![Topic::parse("new").unwrap()],
            "the tagged item took the new topic"
        );
    }

    /// two undos of one run undo it once: the first undo holds the log-row
    /// locks and waits on the held item; the second waits on the log rows, then
    /// reads the marks after its lock and finds nothing left — Conflict, and the
    /// log holds exactly one undo run.
    #[tokio::test]
    async fn two_undos_of_one_run_undo_it_once() {
        let Some(store) = PgStore::fresh_test_db().await else {
            eprintln!("skipped: no LETOPIS_TEST_DATABASE_URL");
            return;
        };
        // An item, then a run updating it.
        let applied = store
            .apply(
                ChangeSet {
                    run: RunKind::User,
                    capture: None,
                    ops: vec![ChangeOp::Create {
                        draft: ItemDraft::new(ItemKind::Note, "The item"),
                        reason: "test".into(),
                    }],
                    role: None,
                    model: None,
                },
                "2026-12-08T10:00:00Z".parse().unwrap(),
            )
            .await
            .unwrap();
        let item = applied.created(0).expect("the item");
        let changed = store
            .apply(
                ChangeSet {
                    run: RunKind::User,
                    capture: None,
                    ops: vec![ChangeOp::Update {
                        id: item,
                        patch: ItemPatch {
                            title: Some("Updated".into()),
                            ..ItemPatch::default()
                        },
                        reason: "test".into(),
                    }],
                    role: None,
                    model: None,
                },
                "2026-12-08T11:00:00Z".parse().unwrap(),
            )
            .await
            .unwrap();
        // The holder keeps the item's row.
        let mut conn = store.pool().acquire().await.unwrap();
        let mut tx = conn.begin().await.unwrap();
        sqlx::query("SELECT id FROM items WHERE id = $1 FOR UPDATE")
            .bind(item.0)
            .fetch_one(&mut *tx)
            .await
            .unwrap();
        let holder: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
            .fetch_one(&mut *tx)
            .await
            .unwrap();
        // Two undos of the update run.
        let first_store = store.clone();
        let first = tokio::spawn(async move {
            first_store
                .undo(
                    UndoTarget::Run(changed.run),
                    "2026-12-08T12:00:00Z".parse().unwrap(),
                )
                .await
        });
        let second_store = store.clone();
        let second = tokio::spawn(async move {
            second_store
                .undo(
                    UndoTarget::Run(changed.run),
                    "2026-12-08T12:00:00Z".parse().unwrap(),
                )
                .await
        });
        // The first undo waits on the holder's item lock; the second waits on the
        // first undo's log-row locks — two holder-specific proofs, no guessing.
        let first_pid = blocked_pid(&store, holder).await;
        blocked_pid(&store, first_pid).await;
        tx.commit().await.unwrap();
        let first_result = tokio::time::timeout(std::time::Duration::from_secs(10), first)
            .await
            .expect("the first undo finished after the release")
            .unwrap();
        let second_result = tokio::time::timeout(std::time::Duration::from_secs(10), second)
            .await
            .expect("the second undo finished after the release")
            .unwrap();
        let results = [first_result, second_result];
        assert_eq!(
            results.iter().filter(|r| r.is_ok()).count(),
            1,
            "exactly one undo acted: {results:?}"
        );
        assert_eq!(
            results
                .iter()
                .filter(|r| matches!(r, Err(StoreError::Conflict(_))))
                .count(),
            1,
            "the other found nothing left: {results:?}"
        );
        // The log holds exactly one undo run, with its one row.
        let undo_runs = store.recent_runs(Some(RunKind::Undo), 5).await.unwrap();
        assert_eq!(undo_runs.len(), 1, "exactly one undo run");
        assert_eq!(
            store.run_changes(undo_runs[0].run).await.unwrap().len(),
            1,
            "the undo run's one row"
        );
    }

    /// the redo of a created collection locks its members — the
    /// before-image names them: with the lower member held, the redo waits on it
    /// holding nothing, so the higher member still locks `NOWAIT`. The collection
    /// is created empty in one run and its members added in a separate run, so
    /// the undo run holds the create row alone: only `before.members` names the
    /// items. `restore_collection` re-inserts the members one by one, each taking
    /// a foreign-key lock on the item row.
    #[tokio::test]
    async fn redo_of_a_collection_undo_locks_its_members() {
        let Some(store) = PgStore::fresh_test_db().await else {
            eprintln!("skipped: no LETOPIS_TEST_DATABASE_URL");
            return;
        };
        // Two items, ids sorted.
        let applied = store
            .apply(
                ChangeSet {
                    run: RunKind::User,
                    capture: None,
                    ops: vec![
                        ChangeOp::Create {
                            draft: ItemDraft::new(ItemKind::Note, "First"),
                            reason: "test".into(),
                        },
                        ChangeOp::Create {
                            draft: ItemDraft::new(ItemKind::Note, "Second"),
                            reason: "test".into(),
                        },
                    ],
                    role: None,
                    model: None,
                },
                "2026-12-08T10:00:00Z".parse().unwrap(),
            )
            .await
            .unwrap();
        let mut ids = [
            applied.created(0).expect("the first item"),
            applied.created(1).expect("the second item"),
        ];
        ids.sort_unstable();
        let (lower, higher) = (ids[0], ids[1]);
        // Run A creates the collection empty.
        let created = store
            .apply(
                ChangeSet {
                    run: RunKind::User,
                    capture: None,
                    ops: vec![ChangeOp::CreateCollection {
                        name: "Home lab".into(),
                        sensitivity: Sensitivity::Normal,
                        reason: "test".into(),
                    }],
                    role: None,
                    model: None,
                },
                "2026-12-08T10:30:00Z".parse().unwrap(),
            )
            .await
            .unwrap();
        let collection = store
            .run_changes(created.run)
            .await
            .unwrap()
            .remove(0)
            .collection
            .expect("the row names its collection");
        // Run B adds the members, the higher one first: the before-image's member
        // order is the order added, so the redo inserts the higher one first.
        store
            .apply(
                ChangeSet {
                    run: RunKind::User,
                    capture: None,
                    ops: vec![
                        ChangeOp::AddToCollection {
                            collection: CollectionRef::Existing(collection),
                            item: ItemRef::Existing(higher),
                            sensitivity: Sensitivity::Normal,
                            reason: "test".into(),
                        },
                        ChangeOp::AddToCollection {
                            collection: CollectionRef::Existing(collection),
                            item: ItemRef::Existing(lower),
                            sensitivity: Sensitivity::Normal,
                            reason: "test".into(),
                        },
                    ],
                    role: None,
                    model: None,
                },
                "2026-12-08T10:45:00Z".parse().unwrap(),
            )
            .await
            .unwrap();
        // Undo run A: the undo run holds the create row alone, its before-image
        // naming the members.
        store
            .undo(
                UndoTarget::Run(created.run),
                "2026-12-08T11:00:00Z".parse().unwrap(),
            )
            .await
            .unwrap();
        let undo_run = store
            .recent_runs(Some(RunKind::Undo), 5)
            .await
            .unwrap()
            .remove(0)
            .run;
        // The holder keeps the lower member.
        let mut conn = store.pool().acquire().await.unwrap();
        let mut tx = conn.begin().await.unwrap();
        sqlx::query("SELECT id FROM items WHERE id = $1 FOR UPDATE")
            .bind(lower.0)
            .fetch_one(&mut *tx)
            .await
            .unwrap();
        let holder: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
            .fetch_one(&mut *tx)
            .await
            .unwrap();
        // The redo: undoing the undo run brings the collection and its members back.
        let waiter = store.clone();
        let handle = tokio::spawn(async move {
            waiter
                .undo(
                    UndoTarget::Run(undo_run),
                    "2026-12-08T12:00:00Z".parse().unwrap(),
                )
                .await
        });
        assert_a_lock_waiter(&store, holder).await;
        // The waiting redo holds nothing: the higher member still locks NOWAIT.
        let mut third = store.pool().acquire().await.unwrap();
        sqlx::query("SELECT id FROM items WHERE id = $1 FOR UPDATE NOWAIT")
            .bind(higher.0)
            .fetch_one(&mut *third)
            .await
            .expect("the higher member locks NOWAIT while the redo waits on the lower one");
        tx.commit().await.unwrap();
        let undone = tokio::time::timeout(std::time::Duration::from_secs(10), handle)
            .await
            .expect("the redo finished after the release")
            .unwrap()
            .unwrap();
        assert!(!undone.is_empty(), "the redo acted");
        let listed = store.collections().await.unwrap();
        assert_eq!(listed.len(), 1, "the collection is back");
        assert_eq!(listed[0].1, 2, "with both members");
    }

    /// The same shape for a plain undo of a two-item run: the run
    /// updates the lower item first, so the undo acts on the higher row first —
    /// without the upfront lock it holds the higher item while waiting on the
    /// held lower one. With it, the undo waits holding nothing and the higher
    /// item still locks `NOWAIT`.
    #[tokio::test]
    async fn undo_of_a_two_item_run_locks_its_items_together() {
        let Some(store) = PgStore::fresh_test_db().await else {
            eprintln!("skipped: no LETOPIS_TEST_DATABASE_URL");
            return;
        };
        // Two items, ids sorted.
        let applied = store
            .apply(
                ChangeSet {
                    run: RunKind::User,
                    capture: None,
                    ops: vec![
                        ChangeOp::Create {
                            draft: ItemDraft::new(ItemKind::Note, "First"),
                            reason: "test".into(),
                        },
                        ChangeOp::Create {
                            draft: ItemDraft::new(ItemKind::Note, "Second"),
                            reason: "test".into(),
                        },
                    ],
                    role: None,
                    model: None,
                },
                "2026-12-08T10:00:00Z".parse().unwrap(),
            )
            .await
            .unwrap();
        let mut ids = [
            applied.created(0).expect("the first item"),
            applied.created(1).expect("the second item"),
        ];
        ids.sort_unstable();
        let (lower, higher) = (ids[0], ids[1]);
        // The run updates the lower item first, the higher one second.
        let run = store
            .apply(
                ChangeSet {
                    run: RunKind::User,
                    capture: None,
                    ops: vec![
                        ChangeOp::Update {
                            id: lower,
                            patch: ItemPatch {
                                title: Some("Lower set".into()),
                                ..ItemPatch::default()
                            },
                            reason: "test".into(),
                        },
                        ChangeOp::Update {
                            id: higher,
                            patch: ItemPatch {
                                title: Some("Higher set".into()),
                                ..ItemPatch::default()
                            },
                            reason: "test".into(),
                        },
                    ],
                    role: None,
                    model: None,
                },
                "2026-12-08T10:30:00Z".parse().unwrap(),
            )
            .await
            .unwrap();
        // The holder keeps the lower item.
        let mut conn = store.pool().acquire().await.unwrap();
        let mut tx = conn.begin().await.unwrap();
        sqlx::query("SELECT id FROM items WHERE id = $1 FOR UPDATE")
            .bind(lower.0)
            .fetch_one(&mut *tx)
            .await
            .unwrap();
        let holder: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
            .fetch_one(&mut *tx)
            .await
            .unwrap();
        // The undo acts newest row first: the higher item first, the lower second.
        let waiter = store.clone();
        let handle = tokio::spawn(async move {
            waiter
                .undo(
                    UndoTarget::Run(run.run),
                    "2026-12-08T11:00:00Z".parse().unwrap(),
                )
                .await
        });
        assert_a_lock_waiter(&store, holder).await;
        // The waiting undo holds nothing: the higher item still locks NOWAIT.
        let mut third = store.pool().acquire().await.unwrap();
        sqlx::query("SELECT id FROM items WHERE id = $1 FOR UPDATE NOWAIT")
            .bind(higher.0)
            .fetch_one(&mut *third)
            .await
            .expect("the higher item locks NOWAIT while the undo waits on the lower one");
        tx.commit().await.unwrap();
        let undone = tokio::time::timeout(std::time::Duration::from_secs(10), handle)
            .await
            .expect("the undo finished after the release")
            .unwrap()
            .unwrap();
        assert_eq!(undone.len(), 2, "both rows undone");
        assert_eq!(
            store.item(lower).await.unwrap().unwrap().title,
            "First",
            "the lower title is back"
        );
        assert_eq!(
            store.item(higher).await.unwrap().unwrap().title,
            "Second",
            "the higher title is back"
        );
    }

    /// rows seen after the lock may not be locked — a commit landing
    /// while the undo waits brings a new row into the next select (here: a copy
    /// of the filing's row in the same run). The undo locks what it sees and
    /// selects again, acts only on locked rows, and the log ends consistent: one
    /// undo row per source row, nothing undone twice.
    #[tokio::test]
    async fn a_row_committed_while_the_undo_waits_is_locked_before_it_acts() {
        let Some(store) = PgStore::fresh_test_db().await else {
            eprintln!("skipped: no LETOPIS_TEST_DATABASE_URL");
            return;
        };
        // A capture and a filing run creating one item.
        let saved = store
            .save_capture(
                NewCapture {
                    source: CaptureSource::Cli,
                    kind: CaptureKind::Text,
                    raw_text: "a filing a row lands beside".into(),
                    files: Vec::new(),
                    said_at: "2026-12-08T10:00:00Z".parse().unwrap(),
                    channel: None,
                    imported_from: None,
                    sensitivity: Sensitivity::Normal,
                },
                "2026-12-08T10:00:00Z".parse().unwrap(),
            )
            .await
            .unwrap();
        let applied = store
            .apply(
                ChangeSet {
                    run: RunKind::Filing,
                    capture: Some(saved.id),
                    ops: vec![ChangeOp::Create {
                        draft: ItemDraft::new(ItemKind::Note, "A filed note"),
                        reason: "test".into(),
                    }],
                    role: None,
                    model: None,
                },
                "2026-12-08T10:00:00Z".parse().unwrap(),
            )
            .await
            .unwrap();
        let item = applied.created(0).expect("the item");
        let filing = applied.run;
        let row: uuid::Uuid = sqlx::query_scalar("SELECT id FROM change_log WHERE run_id = $1")
            .bind(filing.0)
            .fetch_one(store.pool())
            .await
            .unwrap();
        // Two holders: one keeps the filing row's log lock, one keeps the item.
        let mut log_conn = store.pool().acquire().await.unwrap();
        let mut log_tx = log_conn.begin().await.unwrap();
        sqlx::query("SELECT id FROM change_log WHERE id = $1 FOR UPDATE")
            .bind(row)
            .fetch_one(&mut *log_tx)
            .await
            .unwrap();
        let log_holder: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
            .fetch_one(&mut *log_tx)
            .await
            .unwrap();
        // The undo of the filing waits on the log-row lock.
        let waiter = store.clone();
        let handle = tokio::spawn(async move {
            waiter
                .undo(
                    UndoTarget::Filing(filing),
                    "2026-12-08T12:00:00Z".parse().unwrap(),
                )
                .await
        });
        assert_a_lock_waiter(&store, log_holder).await;
        // A commit lands while it waits: a new row in the same filing run — a copy
        // of the filing's row. (Before the item is held: the row's item foreign key
        // would otherwise wait on it.)
        let fresh_row = uuid::Uuid::now_v7();
        sqlx::query(
            "INSERT INTO change_log (id, run_id, op_index, item_id, op, before, at)
             SELECT $1, run_id, 5, item_id, op, before, at FROM change_log WHERE id = $2",
        )
        .bind(fresh_row)
        .bind(row)
        .execute(store.pool())
        .await
        .unwrap();
        // The second holder keeps the item: the undo waits on it once it locks the
        // rows it sees.
        let mut item_conn = store.pool().acquire().await.unwrap();
        let mut item_tx = item_conn.begin().await.unwrap();
        sqlx::query("SELECT id FROM items WHERE id = $1 FOR UPDATE")
            .bind(item.0)
            .fetch_one(&mut *item_tx)
            .await
            .unwrap();
        let item_holder: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
            .fetch_one(&mut *item_tx)
            .await
            .unwrap();
        // Release the log lock; the undo locks the row it now sees and waits on the item.
        log_tx.commit().await.unwrap();
        assert_a_lock_waiter(&store, item_holder).await;
        // The undo holds the new row's log lock: it locks what it sees.
        let mut third = store.pool().acquire().await.unwrap();
        let nowait = sqlx::query("SELECT id FROM change_log WHERE id = $1 FOR UPDATE NOWAIT")
            .bind(fresh_row)
            .fetch_one(&mut *third)
            .await;
        assert!(
            nowait.is_err(),
            "the undo holds the row it sees: a row seen after the lock must be locked"
        );
        item_tx.commit().await.unwrap();
        let undone = tokio::time::timeout(std::time::Duration::from_secs(10), handle)
            .await
            .expect("the undo finished after the release")
            .unwrap()
            .unwrap();
        assert_eq!(undone.len(), 2, "both rows undone once");
        // The log ends consistent: one undo row per source row.
        let undo_rows: i64 =
            sqlx::query_scalar("SELECT count(*) FROM change_log WHERE undoes_change = ANY($1)")
                .bind(vec![row, fresh_row])
                .fetch_one(store.pool())
                .await
                .unwrap();
        assert_eq!(
            undo_rows, 2,
            "one undo row per source row, nothing undone twice"
        );
        let status: String = sqlx::query_scalar("SELECT status FROM items WHERE id = $1")
            .bind(item.0)
            .fetch_one(store.pool())
            .await
            .unwrap();
        assert_eq!(
            status, "removed",
            "the created item is removed by its undo rows"
        );
    }

    /// an item linked between the unlocked select and the lock is
    /// not locked after higher ids are held — the accept re-reads the linked ids
    /// after the lock and answers the proposal out of date without locking it:
    /// the accept finishes while the new link's row is held by another
    /// transaction, which locking it would have waited on.
    #[tokio::test]
    async fn an_item_linked_after_the_select_is_not_locked() {
        let Some(store) = PgStore::fresh_test_db().await else {
            eprintln!("skipped: no LETOPIS_TEST_DATABASE_URL");
            return;
        };
        // A person and an item for them; then an item with no person yet.
        let applied = store
            .apply(
                ChangeSet {
                    run: RunKind::User,
                    capture: None,
                    ops: vec![
                        ChangeOp::Create {
                            draft: ItemDraft::new(ItemKind::Person, "Ivan"),
                            reason: "test".into(),
                        },
                        ChangeOp::Create {
                            draft: ItemDraft {
                                person: Some(ItemRef::New(0)),
                                ..ItemDraft::new(ItemKind::Note, "For Ivan")
                            },
                            reason: "test".into(),
                        },
                    ],
                    role: None,
                    model: None,
                },
                "2026-12-08T10:00:00Z".parse().unwrap(),
            )
            .await
            .unwrap();
        let ivan = applied.created(0).expect("the person");
        let late = store
            .apply(
                ChangeSet {
                    run: RunKind::User,
                    capture: None,
                    ops: vec![ChangeOp::Create {
                        draft: ItemDraft::new(ItemKind::Note, "No person yet"),
                        reason: "test".into(),
                    }],
                    role: None,
                    model: None,
                },
                "2026-12-08T10:30:00Z".parse().unwrap(),
            )
            .await
            .unwrap();
        let late = late.created(0).expect("the late item");
        // The proposal removes the person; its basis records the linked item.
        let proposal = store
            .add_proposal(
                NewProposal {
                    kind: ProposalKind::Link,
                    summary: "Remove the person".into(),
                    evidence: vec![ivan],
                    change: ChangeSet {
                        run: RunKind::Tidy,
                        capture: None,
                        ops: vec![ChangeOp::Remove {
                            id: ivan,
                            reason: "merge".into(),
                        }],
                        role: None,
                        model: None,
                    },
                    sensitivity: Sensitivity::Normal,
                    source_run: None,
                },
                "2026-12-08T10:30:00Z".parse().unwrap(),
            )
            .await
            .unwrap();
        // The holder keeps the person `FOR NO KEY UPDATE` — compatible with the
        // foreign-key lock the link below takes, and still blocking the accept's
        // `FOR UPDATE` on it.
        let mut conn = store.pool().acquire().await.unwrap();
        let mut tx = conn.begin().await.unwrap();
        sqlx::query("SELECT id FROM items WHERE id = $1 FOR NO KEY UPDATE")
            .bind(ivan.0)
            .fetch_one(&mut *tx)
            .await
            .unwrap();
        let holder: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
            .fetch_one(&mut *tx)
            .await
            .unwrap();
        // The accept waits: the person's removal is the set.
        let waiter = store.clone();
        let handle = tokio::spawn(async move {
            waiter
                .accept_proposal(
                    proposal.id,
                    ChangeSet {
                        run: RunKind::User,
                        capture: None,
                        ops: vec![ChangeOp::Remove {
                            id: ivan,
                            reason: "merge".into(),
                        }],
                        role: None,
                        model: None,
                    },
                    "2026-12-08T11:00:00Z".parse().unwrap(),
                    "2026-12-08T11:00:00Z".parse().unwrap(),
                )
                .await
        });
        assert_a_lock_waiter(&store, holder).await;
        // The link lands while the accept waits: the late item points at the person.
        sqlx::query("UPDATE items SET person_id = $1 WHERE id = $2")
            .bind(ivan.0)
            .bind(late.0)
            .execute(store.pool())
            .await
            .unwrap();
        // A second holder keeps the late item's row: locking it would wait here.
        let mut conn2 = store.pool().acquire().await.unwrap();
        let mut tx2 = conn2.begin().await.unwrap();
        sqlx::query("SELECT id FROM items WHERE id = $1 FOR UPDATE")
            .bind(late.0)
            .fetch_one(&mut *tx2)
            .await
            .unwrap();
        // Release the first holder; the accept answers out of date without locking it.
        tx.commit().await.unwrap();
        let outcome = tokio::time::timeout(std::time::Duration::from_secs(5), handle)
            .await
            .expect("the accept answered without locking the new link")
            .unwrap()
            .unwrap();
        assert!(
            matches!(outcome, AcceptOutcome::Stale),
            "the new link makes the proposal out of date: {outcome:?}"
        );
        let stored = store
            .get_proposal(proposal.id)
            .await
            .unwrap()
            .expect("the proposal");
        assert!(
            matches!(stored.state, ProposalState::Stale),
            "the proposal is stale: {:?}",
            stored.state
        );
        assert_ne!(
            store.item(ivan).await.unwrap().unwrap().status,
            ItemStatus::Removed,
            "nothing was applied"
        );
        tx2.commit().await.unwrap();
    }

    /// `mark_shown` takes its item locks in sorted id order, not the
    /// caller's: with the lower item held, the call waits on it holding nothing,
    /// so the higher item still locks `NOWAIT` — the caller's order would have
    /// held the higher item while waiting on the lower one.
    #[tokio::test]
    async fn mark_shown_takes_item_locks_in_sorted_order() {
        let Some(store) = PgStore::fresh_test_db().await else {
            eprintln!("skipped: no LETOPIS_TEST_DATABASE_URL");
            return;
        };
        // Two items, ids sorted.
        let applied = store
            .apply(
                ChangeSet {
                    run: RunKind::User,
                    capture: None,
                    ops: vec![
                        ChangeOp::Create {
                            draft: ItemDraft::new(ItemKind::Note, "First"),
                            reason: "test".into(),
                        },
                        ChangeOp::Create {
                            draft: ItemDraft::new(ItemKind::Note, "Second"),
                            reason: "test".into(),
                        },
                    ],
                    role: None,
                    model: None,
                },
                "2026-12-08T10:00:00Z".parse().unwrap(),
            )
            .await
            .unwrap();
        let mut ids = [
            applied.created(0).expect("the first item"),
            applied.created(1).expect("the second item"),
        ];
        ids.sort_unstable();
        let (lower, higher) = (ids[0], ids[1]);
        // The holder keeps the lower item.
        let mut conn = store.pool().acquire().await.unwrap();
        let mut tx = conn.begin().await.unwrap();
        sqlx::query("SELECT id FROM items WHERE id = $1 FOR UPDATE")
            .bind(lower.0)
            .fetch_one(&mut *tx)
            .await
            .unwrap();
        let holder: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
            .fetch_one(&mut *tx)
            .await
            .unwrap();
        // mark_shown in the caller's reverse order: the higher item first.
        let waiter = store.clone();
        let handle = tokio::spawn(async move {
            waiter
                .mark_shown(&[higher, lower], "2026-12-08T12:00:00Z".parse().unwrap())
                .await
        });
        assert_a_lock_waiter(&store, holder).await;
        // The waiting call holds nothing: the higher item still locks NOWAIT.
        let mut third = store.pool().acquire().await.unwrap();
        sqlx::query("SELECT id FROM items WHERE id = $1 FOR UPDATE NOWAIT")
            .bind(higher.0)
            .fetch_one(&mut *third)
            .await
            .expect("the higher item locks NOWAIT while mark_shown waits on the lower");
        tx.commit().await.unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(10), handle)
            .await
            .expect("mark_shown finished after the release")
            .unwrap()
            .unwrap();
        // Both items counted one showing.
        let states = store.review_states(&[lower, higher]).await.unwrap();
        assert_eq!(states[0].shown, 1, "the lower item counted");
        assert_eq!(states[1].shown, 1, "the higher item counted");
    }

    /// A page create op on a topic scope.
    fn page_create(topic: &str) -> ChangeOp {
        ChangeOp::CreatePage {
            question: format!("What is going on with {topic}?"),
            scope: PageScope::Topic {
                topic: Topic::parse(topic).unwrap(),
            },
            built_in: None,
            sensitivity: Sensitivity::Normal,
            reason: "test".into(),
        }
    }

    /// A live note for a page block to cite.
    async fn seed_note(store: &PgStore) -> ItemId {
        store
            .apply(
                one_op(
                    RunKind::Filing,
                    ChangeOp::Create {
                        draft: ItemDraft::new(ItemKind::Note, "A note"),
                        reason: "test".into(),
                    },
                ),
                "2026-12-08T09:00:00Z".parse().unwrap(),
            )
            .await
            .unwrap()
            .created(0)
            .expect("the note")
    }

    /// A page update op over `id`, one section of one block citing `item`, so the
    /// write really writes the page.
    fn page_update(id: PageId, item: ItemId) -> ChangeOp {
        ChangeOp::UpdatePage {
            id,
            question: None,
            sections: vec![PageSection {
                name: "Notes".to_string(),
                blocks: vec![PageBlock::new("a note", vec![item])],
            }],
            sensitivity: Sensitivity::Normal,
            archived: false,
            refreshed_at: None,
            reason: "test".into(),
        }
    }

    /// A one-op change set of run `run`.
    fn one_op(run: RunKind, op: ChangeOp) -> ChangeSet {
        let mut set = ChangeSet::new(run, None);
        set.ops.push(op);
        set
    }

    /// the version check reads a page only once it holds its row: a checked
    /// write names the version the caller read, waits on the page the first writer
    /// holds, and when that writer commits a new version it refuses instead of
    /// writing over it.
    #[tokio::test]
    async fn a_checked_write_waits_on_the_held_page_and_then_refuses() {
        let Some(store) = PgStore::fresh_test_db().await else {
            eprintln!("skipped: no LETOPIS_TEST_DATABASE_URL");
            return;
        };
        store
            .apply(
                one_op(RunKind::Page, page_create("home-lab")),
                "2026-12-08T10:00:00Z".parse().unwrap(),
            )
            .await
            .unwrap();
        let scope = PageScope::Topic {
            topic: Topic::parse("home-lab").unwrap(),
        };
        let note = seed_note(&store).await;
        let page = store
            .page_by_scope(&scope)
            .await
            .unwrap()
            .expect("the page");
        let page_id = page.id;
        assert_eq!(page.version, 1);
        // The holder keeps the page row and moves its version.
        let mut conn = store.pool().acquire().await.unwrap();
        let mut tx = conn.begin().await.unwrap();
        sqlx::query("SELECT id FROM pages WHERE id = $1 FOR UPDATE")
            .bind(page_id.0)
            .fetch_one(&mut *tx)
            .await
            .unwrap();
        sqlx::query("UPDATE pages SET version = version + 1 WHERE id = $1")
            .bind(page_id.0)
            .execute(&mut *tx)
            .await
            .unwrap();
        let holder: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
            .fetch_one(&mut *tx)
            .await
            .unwrap();
        // The checked write names version 1: it waits on the held row.
        let waiter = store.clone();
        let handle = tokio::spawn(async move {
            waiter
                .apply_if_unchanged(
                    one_op(RunKind::Page, page_update(page_id, note)),
                    &[(page_id, 1)],
                    "2026-12-08T11:00:00Z".parse().unwrap(),
                )
                .await
        });
        assert_a_lock_waiter(&store, holder).await;
        tx.commit().await.unwrap();
        let error = tokio::time::timeout(std::time::Duration::from_secs(10), handle)
            .await
            .expect("the checked write answered after the release")
            .unwrap()
            .unwrap_err();
        assert!(
            matches!(error, StoreError::Conflict(_)),
            "the page moved under it: {error:?}"
        );
        assert_eq!(
            store
                .page(page_id)
                .await
                .unwrap()
                .expect("the page")
                .version,
            2,
            "the refused write wrote nothing"
        );
    }

    /// an undo that writes pages takes every page row in id order before it
    /// writes any. Its rows act newest first, so the higher page comes first here;
    /// with the lower one held the undo waits there holding nothing, and the higher
    /// page still locks `NOWAIT` — an undo that locked as it wrote would hold the
    /// higher page while waiting on the lower one.
    #[tokio::test]
    async fn an_undo_of_two_pages_locks_them_in_id_order() {
        let Some(store) = PgStore::fresh_test_db().await else {
            eprintln!("skipped: no LETOPIS_TEST_DATABASE_URL");
            return;
        };
        let at = "2026-12-08T10:00:00Z".parse().unwrap();
        for topic in ["low", "high"] {
            store
                .apply(one_op(RunKind::Page, page_create(topic)), at)
                .await
                .unwrap();
        }
        let mut ids: Vec<PageId> = Vec::new();
        for topic in ["low", "high"] {
            let scope = PageScope::Topic {
                topic: Topic::parse(topic).unwrap(),
            };
            ids.push(
                store
                    .page_by_scope(&scope)
                    .await
                    .unwrap()
                    .expect("the page")
                    .id,
            );
        }
        ids.sort_unstable();
        let (low, high) = (ids[0], ids[1]);
        // One run, two page rows: the higher page's row is the newer, so the undo
        // acts on it first (newest first).
        let mut set = ChangeSet::new(RunKind::Page, None);
        let note = seed_note(&store).await;
        set.ops.push(page_update(low, note));
        set.ops.push(page_update(high, note));
        let run = store.apply(set, at).await.unwrap().run;
        // The holder keeps the lower page.
        let mut conn = store.pool().acquire().await.unwrap();
        let mut tx = conn.begin().await.unwrap();
        sqlx::query("SELECT id FROM pages WHERE id = $1 FOR UPDATE")
            .bind(low.0)
            .fetch_one(&mut *tx)
            .await
            .unwrap();
        let holder: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
            .fetch_one(&mut *tx)
            .await
            .unwrap();
        let waiter = store.clone();
        let handle = tokio::spawn(async move {
            waiter
                .undo(
                    UndoTarget::Run(run),
                    "2026-12-08T11:00:00Z".parse().unwrap(),
                )
                .await
        });
        assert_a_lock_waiter(&store, holder).await;
        // The waiting undo holds no page: the higher page still locks NOWAIT.
        let mut third = store.pool().acquire().await.unwrap();
        sqlx::query("SELECT id FROM pages WHERE id = $1 FOR UPDATE NOWAIT")
            .bind(high.0)
            .fetch_one(&mut *third)
            .await
            .expect("the higher page locks NOWAIT while the undo waits on the lower");
        tx.commit().await.unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(10), handle)
            .await
            .expect("the undo finished after the release")
            .unwrap()
            .unwrap();
        for id in [low, high] {
            assert!(
                store.page(id).await.unwrap().is_some(),
                "the undo left the page in place"
            );
        }
    }

    /// A capture saved as text and returned with its id.
    async fn seed_capture(
        store: &PgStore,
        text: &str,
        at: jiff::Timestamp,
    ) -> letopis_core::capture::Capture {
        store
            .save_capture(
                NewCapture {
                    source: CaptureSource::Cli,
                    kind: CaptureKind::Text,
                    raw_text: text.to_string(),
                    files: Vec::new(),
                    said_at: at,
                    channel: None,
                    imported_from: None,
                    sensitivity: Sensitivity::Normal,
                },
                at,
            )
            .await
            .unwrap()
    }

    /// one place locks, in the settled order — capture, items, pages.
    /// A checked `Check` set waits on the capture row a writer holds while holding
    /// no item and no page, so both of those still lock `NOWAIT`.
    #[tokio::test]
    async fn a_checked_check_set_waits_on_the_held_capture_holding_nothing() {
        let Some(store) = PgStore::fresh_test_db().await else {
            eprintln!("skipped: no LETOPIS_TEST_DATABASE_URL");
            return;
        };
        let at = "2026-12-08T10:00:00Z".parse().unwrap();
        let saved = seed_capture(&store, "a check lands on a held capture", at).await;
        let filed = store
            .apply(
                ChangeSet {
                    run: RunKind::Filing,
                    capture: Some(saved.id),
                    ops: vec![ChangeOp::Create {
                        draft: ItemDraft::new(ItemKind::Note, "A filed note"),
                        reason: "test".into(),
                    }],
                    role: None,
                    model: None,
                },
                at,
            )
            .await
            .unwrap();
        let item = filed.created(0).expect("the item");
        store
            .apply(one_op(RunKind::Page, page_create("home-lab")), at)
            .await
            .unwrap();
        let scope = PageScope::Topic {
            topic: Topic::parse("home-lab").unwrap(),
        };
        let page = store
            .page_by_scope(&scope)
            .await
            .unwrap()
            .expect("the page");
        // The holder keeps the capture row.
        let mut conn = store.pool().acquire().await.unwrap();
        let mut tx = conn.begin().await.unwrap();
        sqlx::query("SELECT id FROM captures WHERE id = $1 FOR UPDATE")
            .bind(saved.id.0)
            .fetch_one(&mut *tx)
            .await
            .unwrap();
        let holder: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
            .fetch_one(&mut *tx)
            .await
            .unwrap();
        // The checked set names the item and the page; it waits on the capture.
        let waiter = store.clone();
        let handle = tokio::spawn(async move {
            waiter
                .apply_if_unchanged(
                    ChangeSet {
                        run: RunKind::Check,
                        capture: Some(saved.id),
                        ops: vec![ChangeOp::Update {
                            id: item,
                            patch: ItemPatch {
                                title: Some("Checked".into()),
                                ..ItemPatch::default()
                            },
                            reason: "the check".into(),
                        }],
                        role: None,
                        model: None,
                    },
                    &[(page.id, page.version)],
                    "2026-12-08T11:00:00Z".parse().unwrap(),
                )
                .await
        });
        assert_a_lock_waiter(&store, holder).await;
        // The waiting set holds nothing: the item and the page both lock NOWAIT.
        let mut third = store.pool().acquire().await.unwrap();
        sqlx::query("SELECT id FROM items WHERE id = $1 FOR UPDATE NOWAIT")
            .bind(item.0)
            .fetch_one(&mut *third)
            .await
            .expect("the item locks NOWAIT while the check waits on the capture");
        sqlx::query("SELECT id FROM pages WHERE id = $1 FOR UPDATE NOWAIT")
            .bind(page.id.0)
            .fetch_one(&mut *third)
            .await
            .expect("the page locks NOWAIT while the check waits on the capture");
        tx.commit().await.unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(10), handle)
            .await
            .expect("the check finished after the release")
            .unwrap()
            .unwrap();
        assert_eq!(
            store.item(item).await.unwrap().unwrap().title,
            "Checked",
            "the check landed once the capture was free"
        );
    }

    /// the pages of a set are locked in id order, not in op order. A
    /// plain `apply` with two `UpdatePage` ops, the higher page first, waits on the
    /// held lower page while the higher one still locks `NOWAIT` — op order would
    /// hold the higher page while waiting on the lower one.
    #[tokio::test]
    async fn an_apply_of_two_page_updates_locks_them_in_id_order() {
        let Some(store) = PgStore::fresh_test_db().await else {
            eprintln!("skipped: no LETOPIS_TEST_DATABASE_URL");
            return;
        };
        let at = "2026-12-08T10:00:00Z".parse().unwrap();
        let note = seed_note(&store).await;
        let mut ids: Vec<PageId> = Vec::new();
        for topic in ["low", "high"] {
            store
                .apply(one_op(RunKind::Page, page_create(topic)), at)
                .await
                .unwrap();
            let scope = PageScope::Topic {
                topic: Topic::parse(topic).unwrap(),
            };
            ids.push(
                store
                    .page_by_scope(&scope)
                    .await
                    .unwrap()
                    .expect("the page")
                    .id,
            );
        }
        ids.sort_unstable();
        let (low, high) = (ids[0], ids[1]);
        // One set, two page ops: the higher page's op comes first.
        let mut set = ChangeSet::new(RunKind::Page, None);
        set.ops.push(page_update(high, note));
        set.ops.push(page_update(low, note));
        // The holder keeps the lower page.
        let mut conn = store.pool().acquire().await.unwrap();
        let mut tx = conn.begin().await.unwrap();
        sqlx::query("SELECT id FROM pages WHERE id = $1 FOR UPDATE")
            .bind(low.0)
            .fetch_one(&mut *tx)
            .await
            .unwrap();
        let holder: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
            .fetch_one(&mut *tx)
            .await
            .unwrap();
        let waiter = store.clone();
        let handle = tokio::spawn(async move {
            waiter
                .apply(set, "2026-12-08T11:00:00Z".parse().unwrap())
                .await
        });
        assert_a_lock_waiter(&store, holder).await;
        // The waiting apply holds no page: the higher one still locks NOWAIT.
        let mut third = store.pool().acquire().await.unwrap();
        sqlx::query("SELECT id FROM pages WHERE id = $1 FOR UPDATE NOWAIT")
            .bind(high.0)
            .fetch_one(&mut *third)
            .await
            .expect("the higher page locks NOWAIT while the apply waits on the lower");
        tx.commit().await.unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(10), handle)
            .await
            .expect("the apply finished after the release")
            .unwrap()
            .unwrap();
    }

    /// an `UpdatePage` builds on the page as it stands when it holds
    /// the row — the holder moves the page's version, the apply waits, and what it
    /// writes after the release carries the version the holder left as its
    /// before-image (version 3 written, version 2 in the log).
    #[tokio::test]
    async fn a_page_update_builds_on_the_version_it_holds() {
        let Some(store) = PgStore::fresh_test_db().await else {
            eprintln!("skipped: no LETOPIS_TEST_DATABASE_URL");
            return;
        };
        let at = "2026-12-08T10:00:00Z".parse().unwrap();
        let note = seed_note(&store).await;
        store
            .apply(one_op(RunKind::Page, page_create("home-lab")), at)
            .await
            .unwrap();
        let scope = PageScope::Topic {
            topic: Topic::parse("home-lab").unwrap(),
        };
        let page = store
            .page_by_scope(&scope)
            .await
            .unwrap()
            .expect("the page");
        assert_eq!(page.version, 1);
        // The holder keeps the page and moves its version on.
        let mut conn = store.pool().acquire().await.unwrap();
        let mut tx = conn.begin().await.unwrap();
        sqlx::query("SELECT id FROM pages WHERE id = $1 FOR UPDATE")
            .bind(page.id.0)
            .fetch_one(&mut *tx)
            .await
            .unwrap();
        sqlx::query("UPDATE pages SET version = version + 1 WHERE id = $1")
            .bind(page.id.0)
            .execute(&mut *tx)
            .await
            .unwrap();
        let holder: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
            .fetch_one(&mut *tx)
            .await
            .unwrap();
        let waiter = store.clone();
        let handle = tokio::spawn(async move {
            waiter
                .apply(one_op(RunKind::Page, page_update(page.id, note)), at)
                .await
        });
        assert_a_lock_waiter(&store, holder).await;
        tx.commit().await.unwrap();
        let applied = tokio::time::timeout(std::time::Duration::from_secs(10), handle)
            .await
            .expect("the apply finished after the release")
            .unwrap()
            .unwrap();
        assert_eq!(
            store
                .page(page.id)
                .await
                .unwrap()
                .expect("the page")
                .version,
            3,
            "the write landed on the version the holder left"
        );
        let rows = store.run_changes(applied.run).await.unwrap();
        assert_eq!(rows.len(), 1);
        let before: serde_json::Value = rows[0].before.clone().expect("the before-image");
        assert_eq!(
            before["version"],
            serde_json::json!(2),
            "the before-image is the version the apply held"
        );
    }

    /// the retraction takes every page row before it writes one, in id
    /// order. Two pages cite one item and the higher was updated last, so the
    /// retraction would write it first; with the lower page held, the apply waits
    /// there while the higher page still locks `NOWAIT`.
    #[tokio::test]
    async fn a_retraction_locks_every_page_before_it_writes_one() {
        let Some(store) = PgStore::fresh_test_db().await else {
            eprintln!("skipped: no LETOPIS_TEST_DATABASE_URL");
            return;
        };
        let at = "2026-12-08T10:00:00Z".parse().unwrap();
        let note = seed_note(&store).await;
        let mut ids: Vec<PageId> = Vec::new();
        for topic in ["low", "high"] {
            store
                .apply(one_op(RunKind::Page, page_create(topic)), at)
                .await
                .unwrap();
            let scope = PageScope::Topic {
                topic: Topic::parse(topic).unwrap(),
            };
            ids.push(
                store
                    .page_by_scope(&scope)
                    .await
                    .unwrap()
                    .expect("the page")
                    .id,
            );
        }
        ids.sort_unstable();
        let (low, high) = (ids[0], ids[1]);
        // Both pages cite the item; the higher one is updated last, so the
        // retraction's own order (newest update first) writes it first.
        let mut set = ChangeSet::new(RunKind::Page, None);
        set.ops.push(page_update(low, note));
        set.ops.push(page_update(high, note));
        store.apply(set, at).await.unwrap();
        // The holder keeps the lower page.
        let mut conn = store.pool().acquire().await.unwrap();
        let mut tx = conn.begin().await.unwrap();
        sqlx::query("SELECT id FROM pages WHERE id = $1 FOR UPDATE")
            .bind(low.0)
            .fetch_one(&mut *tx)
            .await
            .unwrap();
        let holder: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
            .fetch_one(&mut *tx)
            .await
            .unwrap();
        // The apply removes the item: the retraction writes both pages.
        let waiter = store.clone();
        let handle = tokio::spawn(async move {
            waiter
                .apply(
                    ChangeSet {
                        run: RunKind::User,
                        capture: None,
                        ops: vec![ChangeOp::Remove {
                            id: note,
                            reason: "gone".into(),
                        }],
                        role: None,
                        model: None,
                    },
                    "2026-12-08T11:00:00Z".parse().unwrap(),
                )
                .await
        });
        assert_a_lock_waiter(&store, holder).await;
        // The waiting apply holds no page: the higher one still locks NOWAIT.
        let mut third = store.pool().acquire().await.unwrap();
        sqlx::query("SELECT id FROM pages WHERE id = $1 FOR UPDATE NOWAIT")
            .bind(high.0)
            .fetch_one(&mut *third)
            .await
            .expect("the higher page locks NOWAIT while the retraction waits on the lower");
        tx.commit().await.unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(10), handle)
            .await
            .expect("the apply finished after the release")
            .unwrap()
            .unwrap();
        for id in [low, high] {
            let page = store.page(id).await.unwrap().expect("the page");
            assert!(
                page.sections
                    .iter()
                    .all(|s| s.blocks.iter().all(|b| !b.based_on.contains(&note))),
                "the dead citation is retracted from {:?}",
                page.sections
            );
        }
    }

    /// a set that can retract takes every page row, not only the ones
    /// its `UpdatePage` ops name — the retraction writes pages of its own. The op
    /// names the higher page and removes an item the lower page cites: the apply
    /// waits on the held lower page while the higher one still locks `NOWAIT`.
    #[tokio::test]
    async fn a_set_that_can_retract_locks_every_page() {
        let Some(store) = PgStore::fresh_test_db().await else {
            eprintln!("skipped: no LETOPIS_TEST_DATABASE_URL");
            return;
        };
        let at = "2026-12-08T10:00:00Z".parse().unwrap();
        let doomed = seed_note(&store).await;
        let other = seed_note(&store).await;
        let mut ids: Vec<PageId> = Vec::new();
        for topic in ["low", "high"] {
            store
                .apply(one_op(RunKind::Page, page_create(topic)), at)
                .await
                .unwrap();
            let scope = PageScope::Topic {
                topic: Topic::parse(topic).unwrap(),
            };
            ids.push(
                store
                    .page_by_scope(&scope)
                    .await
                    .unwrap()
                    .expect("the page")
                    .id,
            );
        }
        ids.sort_unstable();
        let (low, high) = (ids[0], ids[1]);
        // The lower page cites the item the set removes; the higher page is the one
        // the op names, over an item that stays.
        store
            .apply(one_op(RunKind::Page, page_update(low, doomed)), at)
            .await
            .unwrap();
        let mut set = ChangeSet::new(RunKind::Page, None);
        set.ops.push(page_update(high, other));
        set.ops.push(ChangeOp::Remove {
            id: doomed,
            reason: "gone".into(),
        });
        // The holder keeps the lower page.
        let mut conn = store.pool().acquire().await.unwrap();
        let mut tx = conn.begin().await.unwrap();
        sqlx::query("SELECT id FROM pages WHERE id = $1 FOR UPDATE")
            .bind(low.0)
            .fetch_one(&mut *tx)
            .await
            .unwrap();
        let holder: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
            .fetch_one(&mut *tx)
            .await
            .unwrap();
        let waiter = store.clone();
        let handle = tokio::spawn(async move {
            waiter
                .apply(set, "2026-12-08T11:00:00Z".parse().unwrap())
                .await
        });
        assert_a_lock_waiter(&store, holder).await;
        // The waiting apply holds no page: the higher one still locks NOWAIT — a set
        // that locked only its own ops' pages would hold it while it waited.
        let mut third = store.pool().acquire().await.unwrap();
        sqlx::query("SELECT id FROM pages WHERE id = $1 FOR UPDATE NOWAIT")
            .bind(high.0)
            .fetch_one(&mut *third)
            .await
            .expect("the higher page locks NOWAIT while the retraction waits on the lower");
        tx.commit().await.unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(10), handle)
            .await
            .expect("the apply finished after the release")
            .unwrap()
            .unwrap();
        let lower = store.page(low).await.unwrap().expect("the page");
        assert!(
            lower
                .sections
                .iter()
                .all(|s| s.blocks.iter().all(|b| !b.based_on.contains(&doomed))),
            "the retraction took the dead citation: {:?}",
            lower.sections
        );
    }

    /// Old rows with gaps: a run's retraction rows can hold op
    /// indices the current numbering never produces — a gap after the set's own ops.
    /// Undo must still replay every row (both pages' blocks back, the item live), and
    /// undoing that undo run must retract them again. Only Postgres can hold such rows:
    /// `ChangeRecord` carries no op index, so the test shifts them with one UPDATE.
    #[tokio::test]
    async fn a_run_with_gapped_retraction_rows_undoes_and_redoes() {
        let Some(store) = PgStore::fresh_test_db().await else {
            eprintln!("skipped: no LETOPIS_TEST_DATABASE_URL");
            return;
        };
        let at = "2026-12-08T10:00:00Z".parse().unwrap();
        let doomed = seed_note(&store).await;
        let other = seed_note(&store).await;
        let mut ids: Vec<PageId> = Vec::new();
        for topic in ["alpha", "beta"] {
            store
                .apply(one_op(RunKind::Page, page_create(topic)), at)
                .await
                .unwrap();
            let scope = PageScope::Topic {
                topic: Topic::parse(topic).unwrap(),
            };
            ids.push(
                store
                    .page_by_scope(&scope)
                    .await
                    .unwrap()
                    .expect("the page")
                    .id,
            );
        }
        ids.sort_unstable();
        let (low, high) = (ids[0], ids[1]);
        // Both pages cite the doomed item.
        let mut fill = ChangeSet::new(RunKind::Page, None);
        fill.ops.push(page_update(low, doomed));
        fill.ops.push(page_update(high, doomed));
        store.apply(fill, at).await.unwrap();
        // The killing run: two ops — a rename of the kept item, then the removal.
        let mut kill = ChangeSet::new(RunKind::User, None);
        kill.ops.push(ChangeOp::Update {
            id: other,
            patch: ItemPatch {
                title: Some("A note, renamed".to_string()),
                ..ItemPatch::default()
            },
            reason: "renamed".into(),
        });
        kill.ops.push(ChangeOp::Remove {
            id: doomed,
            reason: "gone".into(),
        });
        let applied = store
            .apply(kill, "2026-12-08T11:00:00Z".parse().unwrap())
            .await
            .unwrap();
        for id in [low, high] {
            let page = store.page(id).await.unwrap().expect("the page");
            assert!(
                page.sections.iter().all(|s| s.blocks.is_empty()),
                "the dead citation is retracted from {id:?}"
            );
        }
        // Make the numbers look like the old ones: the retraction rows (the page rows)
        // shift by five, leaving a gap after the set's own ops.
        let shifted = sqlx::query(
            "UPDATE change_log SET op_index = op_index + 5 \
             WHERE run_id = $1 AND page_id IS NOT NULL",
        )
        .bind(applied.run.0)
        .execute(store.pool())
        .await
        .unwrap();
        assert_eq!(shifted.rows_affected(), 2, "both retraction rows shifted");
        // The rows really have a gap before the undo reads them.
        let indices: Vec<i32> = sqlx::query_scalar(
            "SELECT op_index FROM change_log WHERE run_id = $1 ORDER BY op_index",
        )
        .bind(applied.run.0)
        .fetch_all(store.pool())
        .await
        .unwrap();
        assert!(
            indices.windows(2).any(|pair| pair[1] - pair[0] > 1),
            "the run's op indices have a gap: {indices:?}"
        );
        // Undo: both pages' blocks back and the item live.
        store
            .undo(
                UndoTarget::Run(applied.run),
                "2026-12-08T12:00:00Z".parse().unwrap(),
            )
            .await
            .unwrap();
        for id in [low, high] {
            let page = store.page(id).await.unwrap().expect("the page");
            assert_eq!(
                page.sections[0].blocks.len(),
                1,
                "the undo restored the block on {id:?}"
            );
            assert_eq!(page.sections[0].blocks[0].based_on, vec![doomed]);
        }
        assert_ne!(
            store.item(doomed).await.unwrap().expect("the item").status,
            ItemStatus::Removed,
            "the undo brought the item back"
        );
        // Undo that undo run: the blocks are gone again.
        let undo_runs = store.recent_runs(Some(RunKind::Undo), 5).await.unwrap();
        assert_eq!(undo_runs.len(), 1, "the undo run");
        store
            .undo(
                UndoTarget::Run(undo_runs[0].run),
                "2026-12-08T13:00:00Z".parse().unwrap(),
            )
            .await
            .unwrap();
        for id in [low, high] {
            let page = store.page(id).await.unwrap().expect("the page");
            assert!(
                page.sections.iter().all(|s| s.blocks.is_empty()),
                "the redo retracted the block again on {id:?}"
            );
        }
    }
}
