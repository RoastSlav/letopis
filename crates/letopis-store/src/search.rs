//! Search over items: full text over the generated `items.search` column and
//! vectors over `embeddings`, merged by reciprocal rank fusion, plus the embedding
//! lifecycle.

use async_trait::async_trait;
use letopis_core::{
    error::StoreError,
    ids::ItemId,
    item::{ItemStatus, Sensitivity},
    ports::{Search, SearchHit, SearchQuery},
    search::{rrf, search_words},
};

use crate::captures::sensitivity_to_str;
use crate::error::db;
use crate::items::CLOSED_STATUSES;
use crate::pool::PgStore;
use crate::sql::{push_kinds, push_limit};
use crate::time::to_db;

/// The filters both search parts apply: `kinds` narrows, closed items stay out unless the
/// query asks for them, the list filters (`topic`, `without_removed`, `normal_only`)
/// narrow in the query itself — before the limit — and the date window narrows on the item's
/// newest stated time (its captures' `said_at`, the apply time only when there are none).
fn push_filters(qb: &mut sqlx::QueryBuilder<sqlx::Postgres>, query: &SearchQuery) {
    if !query.kinds.is_empty() {
        push_kinds(qb, &query.kinds);
    }
    if !query.include_closed {
        qb.push(" AND status NOT IN ").push(CLOSED_STATUSES);
    }
    if let Some(topic) = &query.topic {
        qb.push(" AND id IN (SELECT item_id FROM item_topics WHERE topic = ")
            .push_bind(topic.as_str())
            .push(")");
    }
    // The removed ones are left out by the query itself, before the limit, like
    // `ItemQuery::without_removed` in the item reads.
    if query.without_removed {
        qb.push(" AND status <> ")
            .push_bind(ItemStatus::Removed.as_str());
    }
    // Only normal items: the search of a session with the switch off never matches
    // a sensitive item, so neither lists nor counts it.
    if query.normal_only {
        qb.push(" AND sensitivity = ")
            .push_bind(sensitivity_to_str(Sensitivity::Normal));
    }
    // The date window: the item's newest **stated** time — any
    // capture said in the window — and the apply time only for items with no captures
    // at all (an import said in 2023 and filed today matches "last week" only when its
    // capture says so; `updated_at` alone would match nothing and miss everything).
    // `since` inclusive, `until` exclusive. The subqueries correlate on `items.id`,
    // qualified so they never bind to `captures.id`.
    if query.since.is_some() || query.until.is_some() {
        qb.push(
            " AND (EXISTS (SELECT 1 FROM item_captures ic
                           JOIN captures c ON c.id = ic.capture_id
                           WHERE ic.item_id = items.id",
        );
        if let Some(since) = query.since {
            qb.push(" AND c.said_at >= ").push_bind(to_db(since));
        }
        if let Some(until) = query.until {
            qb.push(" AND c.said_at < ").push_bind(to_db(until));
        }
        qb.push(
            ") OR (NOT EXISTS (SELECT 1 FROM item_captures ic2
                               WHERE ic2.item_id = items.id)",
        );
        if let Some(since) = query.since {
            qb.push(" AND items.updated_at >= ").push_bind(to_db(since));
        }
        if let Some(until) = query.until {
            qb.push(" AND items.updated_at < ").push_bind(to_db(until));
        }
        qb.push("))");
    }
}

/// A vector as pgvector text: `[0.1,0.2,…]`, the form `$1::vector` parses (no pgvector
/// Rust crate needed).
fn vector_text(vector: &[f32]) -> String {
    let mut out = String::with_capacity(vector.len() * 8 + 2);
    out.push('[');
    for (at, value) in vector.iter().enumerate() {
        if at > 0 {
            out.push(',');
        }
        out.push_str(&value.to_string());
    }
    out.push(']');
    out
}

impl PgStore {
    /// Every item's newest embedding with the same dimension as the query vector, with its
    /// cosine similarity to the query, best first (ties by the item's last update, then
    /// id, both descending — the memory store's order), through the query's filters, at
    /// least `min_similarity` when given, at most `query.limit`. Both the fusion's vector
    /// arm and `similar_items` run this one statement.
    async fn vector_rows(
        &self,
        query: &SearchQuery,
        embedding: &[f32],
        min_similarity: Option<f32>,
    ) -> Result<Vec<(uuid::Uuid, f32)>, StoreError> {
        let vector = vector_text(embedding);
        let mut qb = sqlx::QueryBuilder::new(
            "SELECT item_id, similarity FROM (SELECT item_id, (1 - (vector <=> ",
        );
        qb.push_bind(vector.as_str());
        qb.push(
            "::vector))::float4 AS similarity, items.updated_at AS updated_at FROM (
            SELECT DISTINCT ON (item_id) item_id, vector
            FROM embeddings
            WHERE vector_dims(vector) = vector_dims(",
        );
        qb.push_bind(vector.as_str());
        qb.push(
            "::vector)
            ORDER BY item_id, updated_at DESC) e
            JOIN items ON items.id = e.item_id
            WHERE TRUE",
        );
        // The filters name columns of `items`, the joined table.
        push_filters(&mut qb, query);
        qb.push(") scored WHERE TRUE");
        if let Some(floor) = min_similarity {
            qb.push(" AND similarity >= ").push_bind(floor);
        }
        qb.push(" ORDER BY similarity DESC, updated_at DESC, item_id DESC");
        push_limit(&mut qb, query.limit);
        qb.build_query_as::<(uuid::Uuid, f32)>()
            .fetch_all(&self.pool)
            .await
            .map_err(db)
    }

    /// The vector half of a search, as ids: one arm of the fusion, capped before it.
    async fn vector_arm(
        &self,
        query: &SearchQuery,
        embedding: &[f32],
    ) -> Result<Vec<uuid::Uuid>, StoreError> {
        let rows = self.vector_rows(query, embedding, None).await?;
        Ok(rows.into_iter().map(|(id, _)| id).collect())
    }
}

#[async_trait]
impl Search for PgStore {
    /// Items matching the query, best first. The text query and the vector query each take
    /// the top `limit` — each arm is capped **before** the fusion, so one arm can't crowd
    /// out the others — and reciprocal rank fusion (k = 60) merges them by position; the
    /// fused list is cut to `limit`.
    async fn search_items(&self, query: &SearchQuery) -> Result<Vec<SearchHit>, StoreError> {
        let mut arms: Vec<Vec<uuid::Uuid>> = Vec::new();
        let words = search_words(&query.text);
        if !words.is_empty() {
            // Any word matches; the tokens are alphanumeric, so the tsquery stays simple.
            let tsquery = words.join(" | ");
            let mut qb =
                sqlx::QueryBuilder::new("SELECT id, ts_rank(search, to_tsquery('simple', ");
            qb.push_bind(tsquery.as_str());
            qb.push(")) AS rank FROM items WHERE search @@ to_tsquery('simple', ");
            qb.push_bind(tsquery.as_str());
            qb.push(")");
            push_filters(&mut qb, query);
            // Ties by the item's last update, then id, both descending — the
            // memory store's order.
            qb.push(" ORDER BY rank DESC, updated_at DESC, id DESC");
            push_limit(&mut qb, query.limit);
            let rows = qb
                .build_query_as::<(uuid::Uuid, f32)>()
                .fetch_all(&self.pool)
                .await
                .map_err(db)?;
            arms.push(rows.into_iter().map(|(id, _)| id).collect());
        }
        if let Some(embedding) = &query.embedding {
            arms.push(self.vector_arm(query, embedding).await?);
        }
        let mut merged = rrf(&arms);
        if query.limit > 0 {
            merged.truncate(query.limit as usize);
        }
        Ok(merged
            .into_iter()
            .map(|(item, score)| SearchHit {
                item: ItemId(item),
                score,
            })
            .collect())
    }

    /// Live items at or above the similarity floor, through the fusion's own vector
    /// statement.
    async fn similar_items(
        &self,
        embedding: &[f32],
        min_similarity: f32,
        limit: u32,
    ) -> Result<Vec<(ItemId, f32)>, StoreError> {
        let query = SearchQuery {
            limit,
            ..Default::default()
        };
        let rows = self
            .vector_rows(&query, embedding, Some(min_similarity))
            .await?;
        Ok(rows.into_iter().map(|(id, s)| (ItemId(id), s)).collect())
    }

    /// Stores an item's vector for an embedding model, replacing an older one, only
    /// while the item's text is still the `text` the vector was made from: an embed
    /// job that read old text stores nothing and the item stays listed. A
    /// `Sensitive` item takes no vector at all: the embed job may race
    /// a raise, so the row's own sensitivity decides under the same lock. The
    /// row's `updated_at` is the item's own, so staleness is exact: stale exactly when
    /// the item changed after it was embedded. An unknown item is
    /// [`StoreError::NotFound`].
    async fn set_embedding(
        &self,
        item: ItemId,
        model: &str,
        text: &str,
        vector: &[f32],
    ) -> Result<(), StoreError> {
        let mut tx = self.pool.begin().await.map_err(db)?;
        // The item's current text and sensitivity under a shared lock: a vector of
        // text the item no longer has is not stored, so the item stays listed for a
        // fresh embedding, and a raised item stores nothing — the lock is the one the
        // raising `UPDATE` takes, so the two cannot interleave.
        let current: Option<(String, String, String)> =
            sqlx::query_as("SELECT title, body, sensitivity FROM items WHERE id = $1 FOR SHARE")
                .bind(item.0)
                .fetch_optional(&mut *tx)
                .await
                .map_err(db)?;
        let Some((title, body, sensitivity)) = current else {
            return Err(StoreError::NotFound(format!("item {item}")));
        };
        if sensitivity != "normal" {
            tx.commit().await.map_err(db)?;
            return Ok(());
        }
        if format!("{title}\n{body}") != text {
            tx.commit().await.map_err(db)?;
            return Ok(());
        }
        let vector = vector_text(vector);
        // The item's own `updated_at` comes from the row itself, never a clock (R14).
        let stored = sqlx::query_scalar::<_, uuid::Uuid>(
            "INSERT INTO embeddings (item_id, model, vector, updated_at)
             SELECT $1, $2, $3::vector, updated_at FROM items WHERE id = $1
             ON CONFLICT (item_id, model) DO UPDATE
             SET vector = EXCLUDED.vector, updated_at = EXCLUDED.updated_at
             RETURNING item_id",
        )
        .bind(item.0)
        .bind(model)
        .bind(vector.as_str())
        .fetch_optional(&mut *tx)
        .await
        .map_err(db)?;
        if stored.is_none() {
            return Err(StoreError::NotFound(format!("item {item}")));
        }
        tx.commit().await.map_err(db)?;
        Ok(())
    }

    /// Live items that have no vector for `model`, or whose vector is older than their last
    /// update, with the text to embed (title and body), newest update first.
    async fn needs_embedding(
        &self,
        model: &str,
        limit: u32,
    ) -> Result<Vec<(ItemId, String)>, StoreError> {
        let mut qb = sqlx::QueryBuilder::new(
            "SELECT i.id, i.title || E'\\n' || i.body AS text
             FROM items i
             LEFT JOIN embeddings e ON e.item_id = i.id AND e.model = ",
        );
        qb.push_bind(model);
        // CLOSED_STATUSES is a constant; no user input reaches the string.
        qb.push(" WHERE i.status NOT IN ").push(CLOSED_STATUSES);
        // Sensitive text never reaches the embeddings endpoint.
        qb.push(" AND i.sensitivity = 'normal'");
        qb.push(
            " AND (e.item_id IS NULL OR e.updated_at < i.updated_at)
             ORDER BY i.updated_at DESC, i.id DESC",
        );
        push_limit(&mut qb, limit);
        let rows = qb
            .build_query_as::<(uuid::Uuid, String)>()
            .fetch_all(&self.pool)
            .await
            .map_err(db)?;
        Ok(rows
            .into_iter()
            .map(|(id, text)| (ItemId(id), text))
            .collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::locks::lockwait::{assert_a_lock_waiter, blocked_pid};
    use crate::pool::PgStore;
    use letopis_core::change::{ChangeOp, ChangeSet, ItemDraft, ItemPatch, RunKind};
    use letopis_core::item::{ItemKind, Sensitivity};
    use letopis_core::ports::KnowledgeWrite;
    use letopis_testkit::fixtures::ts;
    use sqlx::Acquire;

    const MIGRATION: &str = include_str!("../migrations/0042_drop_sensitive_embeddings.sql");

    /// One item of the given sensitivity, created through the store.
    async fn seed_item(store: &PgStore, sensitivity: Sensitivity, title: &str, at: &str) -> ItemId {
        let mut draft = ItemDraft::new(ItemKind::Note, title);
        draft.sensitivity = sensitivity;
        store
            .apply(
                ChangeSet {
                    run: RunKind::User,
                    capture: None,
                    ops: vec![ChangeOp::Create {
                        draft,
                        reason: "seed".into(),
                    }],
                    role: None,
                    model: None,
                },
                ts(at),
            )
            .await
            .unwrap()
            .created(0)
            .unwrap()
    }

    /// One embeddings row planted directly — the rows an old database has.
    async fn seed_vector(store: &PgStore, item: ItemId, model: &str) {
        sqlx::query(
            "INSERT INTO embeddings (item_id, model, vector, updated_at)
             VALUES ($1, $2, '[1,0]'::vector, now())",
        )
        .bind(item.0)
        .bind(model)
        .execute(&store.pool)
        .await
        .unwrap();
    }

    /// The embeddings of one item, models sorted.
    async fn vectors_of(store: &PgStore, item: ItemId) -> Vec<String> {
        sqlx::query_scalar::<_, String>(
            "SELECT model FROM embeddings WHERE item_id = $1 ORDER BY model",
        )
        .bind(item.0)
        .fetch_all(&store.pool)
        .await
        .unwrap()
    }

    /// Migration 0042: a `Sensitive` item's vectors go, every model's, run
    /// twice; a normal item keeps its vectors — the `WHERE` half is what spares them.
    #[tokio::test]
    async fn the_migration_drops_sensitive_vectors_and_keeps_normal_ones() {
        let Some(store) = PgStore::fresh_test_db().await else {
            eprintln!("skipped: no LETOPIS_TEST_DATABASE_URL");
            return;
        };
        let normal = seed_item(
            &store,
            Sensitivity::Normal,
            "Open specs",
            "2026-12-08T10:00:00Z",
        )
        .await;
        let sensitive = seed_item(
            &store,
            Sensitivity::Sensitive,
            "Health notes",
            "2026-12-08T11:00:00Z",
        )
        .await;
        for (item, model) in [
            (normal, "m1"),
            (normal, "m2"),
            (sensitive, "m1"),
            (sensitive, "m2"),
        ] {
            seed_vector(&store, item, model).await;
        }
        // Run twice: the repair is idempotent.
        for _ in 0..2 {
            sqlx::raw_sql(MIGRATION).execute(&store.pool).await.unwrap();
        }
        assert_eq!(
            vectors_of(&store, sensitive).await,
            Vec::<String>::new(),
            "the sensitive item lost every model's vector"
        );
        assert_eq!(
            vectors_of(&store, normal).await,
            vec!["m1".to_string(), "m2".to_string()],
            "the normal item kept both vectors"
        );
    }

    /// race (style): `set_embedding` waits on the item row while a
    /// raise holds it, and after the raise commits stores nothing — the row's own
    /// sensitivity decides under the shared lock.
    #[tokio::test]
    async fn set_embedding_waits_on_a_raise_and_stores_nothing_after_it() {
        let Some(store) = PgStore::fresh_test_db().await else {
            eprintln!("skipped: no LETOPIS_TEST_DATABASE_URL");
            return;
        };
        let item = seed_item(
            &store,
            Sensitivity::Normal,
            "Race note",
            "2026-12-08T10:00:00Z",
        )
        .await;
        // The raise's row lock, held open.
        let mut conn = store.pool().acquire().await.unwrap();
        let mut tx = conn.begin().await.unwrap();
        sqlx::query("UPDATE items SET sensitivity = 'sensitive' WHERE id = $1")
            .bind(item.0)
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
                .set_embedding(item, "m1", "Race note\n", &[1.0, 0.0])
                .await
        });
        assert_a_lock_waiter(&store, holder).await;
        tx.commit().await.unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(10), handle)
            .await
            .expect("set_embedding finished after the release")
            .unwrap()
            .unwrap();
        assert!(
            vectors_of(&store, item).await.is_empty(),
            "the raised row stored nothing"
        );
    }

    /// race, the other way round: the real `set_embedding` holds the item
    /// `FOR SHARE` and waits at its INSERT on a `LOCK TABLE embeddings IN SHARE
    /// MODE` holder; the raise starts and waits on `set_embedding` — the helper of
    /// the other lock tests proves it; on the release the store commits its vector
    /// and the raise goes on to drop it: no vector survives a raise, and neither
    /// side deadlocks.
    #[tokio::test]
    async fn a_raise_waits_on_set_embedding_and_drops_its_vector_after_it() {
        let Some(store) = PgStore::fresh_test_db().await else {
            eprintln!("skipped: no LETOPIS_TEST_DATABASE_URL");
            return;
        };
        let item = seed_item(
            &store,
            Sensitivity::Normal,
            "Race note b",
            "2026-12-08T10:00:00Z",
        )
        .await;
        // The holder: a SHARE lock on the embeddings table, so the real
        // `set_embedding` waits at its INSERT while it holds the item `FOR SHARE`.
        let mut conn = store.pool().acquire().await.unwrap();
        let mut tx = conn.begin().await.unwrap();
        sqlx::query("LOCK TABLE embeddings IN SHARE MODE")
            .execute(&mut *tx)
            .await
            .unwrap();
        let holder: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
            .fetch_one(&mut *tx)
            .await
            .unwrap();
        // The real `set_embedding`: it locks the item, passes the guards and waits
        // at its INSERT — the backend the holder blocks is the one holding the item.
        let writer = store.clone();
        let stored = tokio::spawn(async move {
            writer
                .set_embedding(item, "m1", "Race note b\n", &[1.0, 0.0])
                .await
        });
        let writer_pid = blocked_pid(&store, holder).await;
        // The raise: one update patch to Sensitive, whose UPDATE waits on the item
        // lock `set_embedding` holds.
        let waiter = store.clone();
        let handle = tokio::spawn(async move {
            waiter
                .apply(
                    ChangeSet {
                        run: RunKind::User,
                        capture: None,
                        ops: vec![ChangeOp::Update {
                            id: item,
                            patch: ItemPatch {
                                sensitivity: Some(Sensitivity::Sensitive),
                                ..Default::default()
                            },
                            reason: "race".into(),
                        }],
                        role: None,
                        model: None,
                    },
                    ts("2026-12-08T11:00:00Z"),
                )
                .await
        });
        assert_a_lock_waiter(&store, writer_pid).await;
        // Release: the store commits its vector, the raise goes on and drops it.
        tx.commit().await.unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(10), stored)
            .await
            .expect("set_embedding finished after the release")
            .unwrap()
            .unwrap();
        let applied = tokio::time::timeout(std::time::Duration::from_secs(10), handle)
            .await
            .expect("the raise finished after the release")
            .unwrap()
            .unwrap();
        assert!(
            applied.changes.iter().any(|c| c.change.is_some()),
            "the raise applied once the lock was free"
        );
        assert!(
            vectors_of(&store, item).await.is_empty(),
            "the raise dropped the vector the store had committed"
        );
    }
}
