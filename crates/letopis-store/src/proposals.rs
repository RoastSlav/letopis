//! Proposals: the dreaming findings the user decides through a Discord
//! card. Bookkeeping, not knowledge: never in the change log, never undone. Accepting a
//! proposal applies its change set as a user run in the same transaction as the
//! decision, so nothing is half-done.

use async_trait::async_trait;
use jiff::Timestamp;
use letopis_core::change::{ChangeOp, ChangeSet};
use letopis_core::error::StoreError;
use letopis_core::ids::{ItemId, ProposalId, RunId};
use letopis_core::item::Item;
use letopis_core::pages::PageScope;
use letopis_core::ports::ProposalRepo;
use letopis_core::proposal::{
    AcceptOutcome, DEFERRED_AGAIN, NewProposal, Proposal, ProposalKind, ProposalRate,
    ProposalState, basis_is_stale, build_basis, evidence_key, stale_check_ids,
};
use sqlx::PgConnection;
use std::collections::{BTreeMap, HashSet};

use crate::captures::{sensitivity_from_str, sensitivity_to_str};
use crate::error::{backend, db};
use crate::pool::PgStore;
use crate::time::{from_db, to_db};

/// A `proposals` row as sqlx reads it.
#[derive(sqlx::FromRow)]
struct ProposalRow {
    id: uuid::Uuid,
    kind: String,
    summary: String,
    evidence: serde_json::Value,
    change: serde_json::Value,
    basis: serde_json::Value,
    sensitivity: String,
    state: String,
    created_at: chrono::DateTime<chrono::Utc>,
    decided_at: Option<chrono::DateTime<chrono::Utc>>,
    source_run: Option<uuid::Uuid>,
}

impl ProposalRow {
    /// The domain type.
    fn into_proposal(self) -> Result<Proposal, StoreError> {
        Ok(Proposal {
            id: ProposalId(self.id),
            kind: ProposalKind::parse(&self.kind)?,
            summary: self.summary,
            evidence: serde_json::from_value(self.evidence).map_err(backend)?,
            change: serde_json::from_value(self.change).map_err(backend)?,
            basis: self.basis,
            sensitivity: sensitivity_from_str(&self.sensitivity)?,
            state: ProposalState::parse(&self.state)?,
            created_at: from_db(self.created_at)?,
            decided_at: self.decided_at.map(from_db).transpose()?,
            source_run: self.source_run.map(RunId),
        })
    }
}

/// The columns every proposal read selects, in the order [`ProposalRow`] declares them.
const PROPOSAL_COLUMNS: &str = "id, kind, summary, evidence, change, basis, sensitivity, state, \
     created_at, decided_at, source_run";

#[async_trait]
impl ProposalRepo for PgStore {
    /// Adds a proposal in state `Open`. The dedupe index refuses a second live
    /// proposal with the same kind and evidence set (SQLSTATE 23505 becomes
    /// [`StoreError::Conflict`]). The stale-check basis is recorded
    /// here: the current values of exactly the fields the change set will change.
    async fn add_proposal(
        &self,
        proposal: NewProposal,
        at: Timestamp,
    ) -> Result<Proposal, StoreError> {
        proposal.validate()?;
        let id = ProposalId::new();
        // The basis reads the change set's target items as they are now — one batched read.
        let ids = stale_check_ids(&[], &proposal.change.ops);
        let mut tx = self.pool.begin().await.map_err(db)?;
        let mut items: BTreeMap<ItemId, Item> = BTreeMap::new();
        for item in crate::items::load_items(&mut tx, &ids, false).await? {
            items.insert(item.id, item);
        }
        // A Remove records the set of items pointing at
        // the removed id (`linked_items` in the basis), and those items are not
        // change set targets. The memory store sees every item when it builds the
        // basis, so Postgres loads the pointing rows too — otherwise the recorded
        // set is empty and the proposal goes stale at every Accept. No row lock:
        // the basis is a snapshot, and a concurrent move is what the stale check is
        // for (the accept loads the current set under its lock).
        let mut removed: Vec<uuid::Uuid> = Vec::new();
        for op in &proposal.change.ops {
            if let ChangeOp::Remove { id, .. } = op {
                removed.push(id.0);
            }
        }
        removed.sort_unstable();
        removed.dedup();
        if !removed.is_empty() {
            let rows = sqlx::query_scalar::<_, uuid::Uuid>(
                "SELECT id FROM items WHERE person_id = ANY($1) ORDER BY id",
            )
            .bind(&removed)
            .fetch_all(&mut *tx)
            .await
            .map_err(db)?;
            // The ids already loaded are skipped, then one batched read for
            // the rest.
            let missing: Vec<ItemId> = rows
                .into_iter()
                .map(ItemId)
                .filter(|id| !items.contains_key(id))
                .collect();
            for item in crate::items::load_items(&mut tx, &missing, false).await? {
                items.insert(item.id, item);
            }
        }
        let basis = build_basis(&proposal.change.ops, &items);
        let sql = sqlx::AssertSqlSafe(format!(
            "INSERT INTO proposals (id, kind, summary, evidence, evidence_key, change, \
             basis, sensitivity, state, created_at, source_run) \
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, 'open', $9, $10) \
             RETURNING {PROPOSAL_COLUMNS}"
        ));
        let row = sqlx::query_as::<_, ProposalRow>(sql)
            .bind(id.0)
            .bind(proposal.kind.as_str())
            .bind(&proposal.summary)
            .bind(serde_json::to_value(&proposal.evidence).map_err(backend)?)
            .bind(evidence_key(&proposal.evidence))
            .bind(serde_json::to_value(&proposal.change).map_err(backend)?)
            .bind(basis)
            .bind(sensitivity_to_str(proposal.sensitivity))
            .bind(to_db(at))
            .bind(proposal.source_run.map(|run| run.0))
            .fetch_one(&mut *tx)
            .await
            .map_err(db)?;
        tx.commit().await.map_err(db)?;
        row.into_proposal()
    }

    /// The proposals to offer at `now`: every `Open` one, plus the `Deferred` ones whose
    /// deferral is at least [`DEFERRED_AGAIN`] old, oldest first.
    async fn open_proposals(
        &self,
        limit: u32,
        now: Timestamp,
    ) -> Result<Vec<Proposal>, StoreError> {
        let reoffer = now - DEFERRED_AGAIN;
        let sql = sqlx::AssertSqlSafe(format!(
            "SELECT {PROPOSAL_COLUMNS} FROM proposals \
             WHERE state = 'open' \
                OR (state = 'deferred' AND decided_at IS NOT NULL AND decided_at <= $1) \
             ORDER BY created_at \
             LIMIT $2"
        ));
        let rows = sqlx::query_as::<_, ProposalRow>(sql)
            .bind(to_db(reoffer))
            .bind(i64::from(limit))
            .fetch_all(&self.pool)
            .await
            .map_err(db)?;
        let mut out: Vec<Proposal> = Vec::with_capacity(rows.len());
        for row in rows {
            out.push(row.into_proposal()?);
        }
        Ok(out)
    }

    /// The undecided proposals of one kind: every `Open` and every
    /// `Deferred` one, whether its re-offer wait is due or not, oldest first. A
    /// bookkeeping read — the dreaming modules use it to skip projects that already
    /// carry a card.
    async fn undecided_proposals(&self, kind: ProposalKind) -> Result<Vec<Proposal>, StoreError> {
        let sql = sqlx::AssertSqlSafe(format!(
            "SELECT {PROPOSAL_COLUMNS} FROM proposals \
             WHERE kind = $1 AND state IN ('open', 'deferred') \
             ORDER BY created_at"
        ));
        let rows = sqlx::query_as::<_, ProposalRow>(sql)
            .bind(kind.as_str())
            .fetch_all(&self.pool)
            .await
            .map_err(db)?;
        rows.into_iter().map(ProposalRow::into_proposal).collect()
    }

    /// The proposals of one kind and state that are about the given scopes or items:
    /// a `CreatePage` op whose scope JSON-equals one asked (the same equality as
    /// `scope_key`), or evidence holding one asked id. Oldest first; both inputs empty
    /// asks nothing. The bounded read the nightly screening uses.
    async fn proposals_about(
        &self,
        kind: ProposalKind,
        state: ProposalState,
        scopes: &[PageScope],
        items: &[ItemId],
    ) -> Result<Vec<Proposal>, StoreError> {
        if scopes.is_empty() && items.is_empty() {
            return Ok(Vec::new());
        }
        let ids: Vec<String> = items.iter().map(|item| item.to_string()).collect();
        let scope_json = serde_json::to_value(scopes).map_err(backend)?;
        let sql = sqlx::AssertSqlSafe(format!(
            "SELECT {PROPOSAL_COLUMNS} FROM proposals \
             WHERE kind = $1 AND state = $2 \
               AND (evidence ?| $3 \
                    OR EXISTS (SELECT 1 FROM jsonb_array_elements(change->'ops') o \
                               WHERE o->>'op' = 'create_page' \
                                 AND o->'scope' IN (SELECT jsonb_array_elements($4)))) \
             ORDER BY created_at"
        ));
        let rows = sqlx::query_as::<_, ProposalRow>(sql)
            .bind(kind.as_str())
            .bind(state.as_str())
            .bind(&ids)
            .bind(scope_json)
            .fetch_all(&self.pool)
            .await
            .map_err(db)?;
        rows.into_iter().map(ProposalRow::into_proposal).collect()
    }

    /// One proposal, `None` when the id is unknown.
    async fn get_proposal(&self, id: ProposalId) -> Result<Option<Proposal>, StoreError> {
        let sql = sqlx::AssertSqlSafe(format!(
            "SELECT {PROPOSAL_COLUMNS} FROM proposals WHERE id = $1"
        ));
        let row = sqlx::query_as::<_, ProposalRow>(sql)
            .bind(id.0)
            .fetch_optional(&self.pool)
            .await
            .map_err(db)?;
        row.map(ProposalRow::into_proposal).transpose()
    }

    /// Decides a decidable proposal (`Open`, or `Deferred` past its 7-day wait — fix
    /// 1); a `Deferred` one goes `Stale` whatever its wait — the nightly scan must be
    /// able to close an old card. A proposal that is no longer decidable is
    /// [`StoreError::Conflict`] (a second press, an old card); an unknown id is
    /// [`StoreError::NotFound`].
    async fn decide_proposal(
        &self,
        id: ProposalId,
        state: ProposalState,
        at: Timestamp,
    ) -> Result<Proposal, StoreError> {
        let reoffer = at - DEFERRED_AGAIN;
        let sql = sqlx::AssertSqlSafe(format!(
            "UPDATE proposals SET state = $2, decided_at = $3 \
             WHERE id = $1 \
               AND (state = 'open' \
                    OR (state = 'deferred' AND ($2 = 'stale' \
                        OR (decided_at IS NOT NULL AND decided_at <= $4)))) \
             RETURNING {PROPOSAL_COLUMNS}"
        ));
        let row = sqlx::query_as::<_, ProposalRow>(sql)
            .bind(id.0)
            .bind(state.as_str())
            .bind(to_db(at))
            .bind(to_db(reoffer))
            .fetch_optional(&self.pool)
            .await
            .map_err(db)?;
        match row {
            Some(row) => row.into_proposal(),
            None => {
                let exists: bool =
                    sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM proposals WHERE id = $1)")
                        .bind(id.0)
                        .fetch_one(&self.pool)
                        .await
                        .map_err(db)?;
                if exists {
                    Err(StoreError::Conflict(format!(
                        "proposal {id} is already decided"
                    )))
                } else {
                    Err(StoreError::NotFound(format!("proposal {id}")))
                }
            }
        }
    }

    /// Accepts a proposal in one transaction: the row is locked, the
    /// decidable and stale checks run, the decision is recorded and the change set
    /// applied — all together. A failed apply rolls the transaction back, leaving the
    /// proposal decidable; a second press cannot double-apply. A proposal that is no
    /// longer decidable is [`AcceptOutcome::NotDecidable`], not a [`StoreError::Conflict`]:
    /// a Conflict from the apply itself stays an error.
    async fn accept_proposal(
        &self,
        id: ProposalId,
        set: ChangeSet,
        at: Timestamp,
        now: Timestamp,
    ) -> Result<AcceptOutcome, StoreError> {
        set.validate().map_err(StoreError::Invalid)?;
        let mut tx = self.pool.begin().await.map_err(db)?;
        // The row lock is the race gate: a second press waits here and then finds the
        // proposal decided.
        let sql = sqlx::AssertSqlSafe(format!(
            "SELECT {PROPOSAL_COLUMNS} FROM proposals WHERE id = $1 FOR UPDATE"
        ));
        let row = sqlx::query_as::<_, ProposalRow>(sql)
            .bind(id.0)
            .fetch_optional(&mut *tx)
            .await
            .map_err(db)?;
        let Some(row) = row else {
            return Err(StoreError::NotFound(format!("proposal {id}")));
        };
        let proposal = row.into_proposal()?;
        if !proposal.is_decidable_at(now) {
            // A dedicated outcome, not a Conflict — a Conflict from
            // the apply itself must stay distinguishable (and must stay an error).
            return Ok(AcceptOutcome::NotDecidable);
        }
        // the evidence, the basis ids, the items currently linked to a
        // removed person and the accepted set's targets, locked in one ordered
        // statement before the stale check reads them — the whole accept takes
        // its item locks here, in id order, like every other writer.
        let ids = crate::locks::accept_targets(&mut tx, &proposal, &set).await?;
        crate::locks::lock_items(&mut tx, &ids).await?;
        // an item linked between the unlocked select and the lock is
        // not in the lock set — locking it now would be out of order after higher
        // ids are held. A new linked id makes the proposal out of date: answer
        // that as today, without locking it.
        let locked: HashSet<ItemId> = ids.iter().copied().collect();
        let linked_now = crate::locks::linked_items_now(&mut tx, &proposal).await?;
        if linked_now.iter().any(|item| !locked.contains(item)) {
            sqlx::query("UPDATE proposals SET state = 'stale', decided_at = $2 WHERE id = $1")
                .bind(id.0)
                .bind(to_db(now))
                .execute(&mut *tx)
                .await
                .map_err(db)?;
            tx.commit().await.map_err(db)?;
            return Ok(AcceptOutcome::Stale);
        }
        // The stale check runs inside the transaction, so nothing can move the
        // items between the check and the apply. The rule is the basis: an
        // evidence item removed, or a target removed or one of its recorded fields
        // differing — a tidy refiling an unrelated field is not stale.
        if out_of_date(&mut tx, &proposal).await? {
            sqlx::query("UPDATE proposals SET state = 'stale', decided_at = $2 WHERE id = $1")
                .bind(id.0)
                .bind(to_db(now))
                .execute(&mut *tx)
                .await
                .map_err(db)?;
            tx.commit().await.map_err(db)?;
            return Ok(AcceptOutcome::Stale);
        }
        sqlx::query("UPDATE proposals SET state = 'accepted', decided_at = $2 WHERE id = $1")
            .bind(id.0)
            .bind(to_db(at))
            .execute(&mut *tx)
            .await
            .map_err(db)?;
        if set.ops.is_empty() {
            // Note-only: decided, nothing to apply, no run written.
            tx.commit().await.map_err(db)?;
            return Ok(AcceptOutcome::Noted);
        }
        let applied = crate::knowledge::apply_set(&mut tx, set, at, &[]).await?;
        tx.commit().await.map_err(db)?;
        Ok(AcceptOutcome::Applied(applied))
    }

    /// Accept/reject counts per proposal kind (`/quality`): the decided ones
    /// by outcome, the `Open` and `Deferred` ones as undecided. `Stale` proposals
    /// count in none of them. Kinds with no proposals do not come back; the rows are
    /// ordered by kind name, so both stores list them the same way.
    async fn proposal_rates(&self) -> Result<Vec<ProposalRate>, StoreError> {
        #[derive(sqlx::FromRow)]
        struct RateRow {
            kind: String,
            accepted: i64,
            rejected: i64,
            undecided: i64,
        }
        let rows: Vec<RateRow> = sqlx::query_as(
            "SELECT kind,
                    count(*) FILTER (WHERE state = 'accepted') AS accepted,
                    count(*) FILTER (WHERE state = 'rejected') AS rejected,
                    count(*) FILTER (WHERE state IN ('open', 'deferred')) AS undecided
             FROM proposals
             GROUP BY kind
             ORDER BY kind",
        )
        .fetch_all(&self.pool)
        .await
        .map_err(db)?;
        rows.into_iter()
            .map(|row| {
                Ok(ProposalRate {
                    kind: ProposalKind::parse(&row.kind)?,
                    accepted: u32::try_from(row.accepted).map_err(backend)?,
                    rejected: u32::try_from(row.rejected).map_err(backend)?,
                    undecided: u32::try_from(row.undecided).map_err(backend)?,
                })
            })
            .collect()
    }
}

/// Whether the decision re-check finds the proposal stale: an evidence
/// item removed (or gone), or a target removed (or gone) or one of its recorded basis
/// fields differing. The current values are read inside the accept transaction; an id
/// missing from the store counts as removed.
async fn out_of_date(tx: &mut PgConnection, proposal: &Proposal) -> Result<bool, StoreError> {
    // The evidence plus every item the basis names.
    let mut ids = proposal.evidence.clone();
    if let Some(object) = proposal.basis.as_object() {
        for key in object.keys() {
            if let Ok(id) = key.parse::<ItemId>() {
                ids.push(id);
            }
        }
    }
    ids.sort_unstable();
    ids.dedup();
    if ids.is_empty() {
        return Ok(false);
    }
    let mut items: BTreeMap<ItemId, Item> = BTreeMap::new();
    // The rows are locked (`FOR UPDATE`) until the accept transaction commits, so a
    // concurrent tidy cannot slip an update in between this check and the apply. The
    // sorted ids keep the lock order defined: `load_items` reads `ORDER BY id FOR UPDATE`.
    for item in crate::items::load_items(tx, &ids, true).await? {
        items.insert(item.id, item);
    }
    // A basis entry carrying a `linked_items` field (the
    // removed item's set, recorded by `build_basis`) — the items pointing at it now
    // are read too, locked like the rest, so an item filed, removed or re-pointed
    // since the proposal is seen and makes it stale. `build_basis` records the set
    // under the entry's `fields` map, not at its top.
    let mut linked: Vec<uuid::Uuid> = Vec::new();
    if let Some(object) = proposal.basis.as_object() {
        for (key, entry) in object {
            if entry
                .get("fields")
                .and_then(|fields| fields.get("linked_items"))
                .is_some()
                && let Ok(id) = key.parse::<ItemId>()
            {
                linked.push(id.0);
            }
        }
    }
    if !linked.is_empty() {
        // `ORDER BY id` keeps the lock order defined, like the sorted ids above
        // (the rule at the batched `load_items` call).
        let rows = sqlx::query_scalar::<_, uuid::Uuid>(
            "SELECT id FROM items WHERE person_id = ANY($1) ORDER BY id FOR UPDATE",
        )
        .bind(&linked)
        .fetch_all(&mut *tx)
        .await
        .map_err(db)?;
        // The ids already loaded are skipped, then one batched locked read
        // for the rest.
        let missing: Vec<ItemId> = rows
            .into_iter()
            .map(ItemId)
            .filter(|id| !items.contains_key(id))
            .collect();
        for item in crate::items::load_items(tx, &missing, true).await? {
            items.insert(item.id, item);
        }
    }
    Ok(basis_is_stale(&proposal.basis, &proposal.evidence, &items))
}

#[cfg(test)]
mod tests {
    use super::*;
    use jiff::civil::Date;
    use letopis_core::change::{ChangeOp, ItemDraft, ItemPatch};
    use letopis_core::item::{ItemKind, Sensitivity};
    use letopis_core::ports::{ItemRead, KnowledgeWrite};

    /// A stored proposal that clears `due`, accepted on Postgres,
    /// clears it — the clear survives the change set's JSON round-trip (plain serde
    /// read it back as "unchanged" and applied nothing).
    #[tokio::test]
    async fn accepting_a_proposal_that_clears_due_clears_it() {
        let Some(store) = PgStore::fresh_test_db().await else {
            eprintln!("skipped: no LETOPIS_TEST_DATABASE_URL");
            return;
        };
        let added = "2026-12-08T10:00:00Z".parse().unwrap();
        // An item with a due date, as a user run.
        let draft = ItemDraft {
            due: Some(Date::new(2026, 12, 9).unwrap()),
            ..ItemDraft::new(ItemKind::Task, "Pay the invoice")
        };
        let applied = store
            .apply(
                ChangeSet {
                    run: letopis_core::change::RunKind::User,
                    capture: None,
                    ops: vec![ChangeOp::Create {
                        draft,
                        reason: "test".into(),
                    }],
                    role: None,
                    model: None,
                },
                added,
            )
            .await
            .unwrap();
        let item = applied.created(0).expect("created");

        // The proposal: its change clears the due.
        let proposal = store
            .add_proposal(
                NewProposal {
                    kind: ProposalKind::Link,
                    summary: "Clear the due date".into(),
                    evidence: vec![item],
                    change: ChangeSet {
                        run: letopis_core::change::RunKind::Tidy,
                        capture: None,
                        ops: vec![ChangeOp::Update {
                            id: item,
                            patch: ItemPatch {
                                due: Some(None),
                                ..ItemPatch::default()
                            },
                            reason: "clear".into(),
                        }],
                        role: None,
                        model: None,
                    },
                    sensitivity: Sensitivity::Normal,
                    source_run: None,
                },
                added,
            )
            .await
            .unwrap();

        // Accept: the change applies as a user run, as the engine does.
        let set = ChangeSet {
            run: letopis_core::change::RunKind::User,
            capture: proposal.change.capture,
            ops: proposal.change.ops.clone(),
            role: None,
            model: None,
        };
        let outcome = store
            .accept_proposal(proposal.id, set, added, added)
            .await
            .unwrap();
        assert!(
            matches!(outcome, AcceptOutcome::Applied(_)),
            "the accept applied: {outcome:?}"
        );
        let item = store.item(item).await.unwrap().expect("the item");
        assert_eq!(item.due, None, "the clear applied");
    }
}
