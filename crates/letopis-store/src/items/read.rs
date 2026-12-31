//! The read side of the item store: the [`ItemRead`] impl (items, topics, links and the
//! collection reads). The row types, the string conversions and the writes live
//! in `mod.rs`.

use super::{CLOSED_STATUSES, load_item, load_items, relation_from_str};
use crate::error::{backend, db};
use crate::pool::PgStore;
use crate::sql::{push_kinds, push_limit, push_offset};
use crate::time::{from_db, to_db};
use async_trait::async_trait;
use letopis_core::{
    collection::Collection,
    error::StoreError,
    ids::{CollectionId, ItemId},
    item::{Item, ItemStatus, Topic},
    ports::{ItemQuery, ItemRead, LinkInfo},
};
use sqlx::Row;

#[async_trait]
impl ItemRead for PgStore {
    /// One item, whatever its status.
    async fn item(&self, id: ItemId) -> Result<Option<Item>, StoreError> {
        let mut conn = self.pool.acquire().await.map_err(db)?;
        load_item(&mut conn, id, false).await
    }

    /// Several items, in the order asked, skipping unknown ids.
    async fn items_by_id(&self, ids: &[ItemId]) -> Result<Vec<Item>, StoreError> {
        let mut conn = self.pool.acquire().await.map_err(db)?;
        load_items(&mut conn, ids, false).await
    }

    /// Items matching a query, newest update first.
    async fn list_items(&self, query: &ItemQuery) -> Result<Vec<Item>, StoreError> {
        let mut qb = sqlx::QueryBuilder::new("SELECT id FROM items WHERE TRUE");
        if !query.kinds.is_empty() {
            push_kinds(&mut qb, &query.kinds);
        }
        if let Some(project) = query.project {
            qb.push(" AND project_id = ").push_bind(project.0);
        }
        if let Some(person) = query.person {
            qb.push(" AND person_id = ").push_bind(person.0);
        }
        // The person pages — items for any of these people.
        if !query.persons.is_empty() {
            let ids: Vec<uuid::Uuid> = query.persons.iter().map(|person| person.0).collect();
            qb.push(" AND person_id = ANY(").push_bind(ids).push(")");
        }
        // The waiting-on scope — items waiting on exactly this condition.
        if let Some(waiting) = &query.waiting_on {
            qb.push(" AND waiting_on = ").push_bind(waiting.trim());
        }
        // The waiting list — items that wait on
        // something, bounded; a blank condition is no condition.
        if query.has_waiting_on {
            qb.push(" AND waiting_on IS NOT NULL AND trim(waiting_on) <> ''");
        }
        if let Some(capture) = query.capture {
            qb.push(" AND id IN (SELECT item_id FROM item_captures WHERE capture_id = ")
                .push_bind(capture.0)
                .push(")");
        }
        if let Some(topic) = &query.topic {
            qb.push(" AND id IN (SELECT item_id FROM item_topics WHERE topic = ")
                .push_bind(topic.as_str())
                .push(")");
        }
        if !query.topics.is_empty() {
            let topics: Vec<&str> = query.topics.iter().map(|topic| topic.as_str()).collect();
            qb.push(" AND id IN (SELECT item_id FROM item_topics WHERE topic = ANY(")
                .push_bind(topics)
                .push("))");
        }
        if query.awake_only {
            qb.push(" AND dormant = FALSE");
        }
        if !query.include_closed {
            qb.push(" AND status NOT IN ").push(CLOSED_STATUSES);
        }
        // The removed ones are left out by the query itself, before the limit: a page of
        // them must not fill the read and hide the older items behind it.
        if query.without_removed {
            qb.push(" AND status <> ")
                .push_bind(ItemStatus::Removed.as_str());
        }
        // Only items with this sensitivity, in the query itself, before
        // the limit.
        if let Some(sensitivity) = query.sensitivity {
            qb.push(" AND sensitivity = ")
                .push_bind(crate::captures::sensitivity_to_str(sensitivity));
        }
        if let Some(since) = query.updated_since {
            qb.push(" AND updated_at >= ").push_bind(to_db(since));
        }
        if let Some(before) = query.updated_before {
            qb.push(" AND updated_at < ").push_bind(to_db(before));
        }
        if let Some(before) = query.stale_or_dormant_before {
            qb.push(" AND (dormant OR updated_at < ")
                .push_bind(to_db(before))
                .push(")");
        }
        qb.push(" ORDER BY updated_at DESC, id DESC");
        push_limit(&mut qb, query.limit);
        push_offset(&mut qb, query.offset);
        let mut conn = self.pool.acquire().await.map_err(db)?;
        let ids = qb
            .build_query_scalar::<uuid::Uuid>()
            .fetch_all(&mut *conn)
            .await
            .map_err(db)?;
        let ids: Vec<ItemId> = ids.into_iter().map(ItemId).collect();
        load_items(&mut conn, &ids, false).await
    }

    /// The bodies of items in any status whose body contains `needle` — `strpos` is a
    /// plain substring compare, `%` and `_` are not patterns — in id order.
    async fn bodies_containing(&self, needle: &str) -> Result<Vec<String>, StoreError> {
        sqlx::query_scalar::<_, String>(
            "SELECT body FROM items WHERE strpos(body, $1) > 0 ORDER BY id",
        )
        .bind(needle)
        .fetch_all(&self.pool)
        .await
        .map_err(db)
    }

    /// How many live items: the one rule the default [`list_items`](Self::list_items)
    /// keeps — `CLOSED_STATUSES` left out — counted, without reading the rows.
    async fn count_live_items(&self) -> Result<u32, StoreError> {
        let sql = format!("SELECT COUNT(*) FROM items WHERE status NOT IN {CLOSED_STATUSES}");
        // CLOSED_STATUSES is a constant; no input reaches the string.
        let count: i64 = sqlx::query_scalar(sqlx::AssertSqlSafe(sql))
            .fetch_one(&self.pool)
            .await
            .map_err(db)?;
        u32::try_from(count).map_err(|_| backend(format!("item count {count} does not fit")))
    }

    /// Every topic in use on live items, with how many items have it, most used first, then
    /// by name.
    async fn topics(&self) -> Result<Vec<(Topic, u32)>, StoreError> {
        self.topic_counts(true).await
    }

    /// Like [`topics`], but with `include_sensitive` false counts only items whose
    /// `sensitivity` is `Normal`; true is the same as [`topics`].
    async fn topics_visible(
        &self,
        include_sensitive: bool,
    ) -> Result<Vec<(Topic, u32)>, StoreError> {
        self.topic_counts(include_sensitive).await
    }

    /// The waiting conditions in use on live items, with counts, most used first, then by
    /// name, at most `limit`: the filing context shows them so the
    /// model reuses a condition. Trimmed compare, blank conditions left out.
    async fn waiting_on_values(&self, limit: u32) -> Result<Vec<(String, u32)>, StoreError> {
        let sql = format!(
            "SELECT trim(waiting_on) AS value, count(*)::int AS n
             FROM items
             WHERE status NOT IN {CLOSED_STATUSES}
               AND trim(waiting_on) <> ''
             GROUP BY trim(waiting_on)
             ORDER BY n DESC, value
             LIMIT $1"
        );
        // CLOSED_STATUSES is a constant; the only input is the bound limit.
        let rows = sqlx::query_as::<_, (String, i32)>(sqlx::AssertSqlSafe(sql))
            .bind(i64::from(limit))
            .fetch_all(&self.pool)
            .await
            .map_err(db)?;
        rows.into_iter()
            .map(|(value, n)| {
                let n = u32::try_from(n).map_err(|_| backend(format!("waiting count {n}")))?;
                Ok((value, n))
            })
            .collect()
    }

    /// The current (not removed) links of an item, in both directions.
    async fn links(&self, item: ItemId) -> Result<Vec<LinkInfo>, StoreError> {
        let rows = sqlx::query_as::<_, (uuid::Uuid, uuid::Uuid, String)>(
            "SELECT from_id, to_id, relation FROM links
             WHERE removed_at IS NULL AND (from_id = $1 OR to_id = $1)
             ORDER BY created_at, from_id, to_id, relation",
        )
        .bind(item.0)
        .fetch_all(&self.pool)
        .await
        .map_err(db)?;
        rows.into_iter()
            .map(|(from, to, relation)| {
                Ok(LinkInfo {
                    relation: relation_from_str(&relation)?,
                    from: ItemId(from),
                    to: ItemId(to),
                })
            })
            .collect()
    }

    /// Every current link with either end in `items`, each once, in the order
    /// [`links`](Self::links) uses: one query, the link rows themselves — a link
    /// between two asked items is one row, so it comes back once. An empty `items`
    /// reads as no rows.
    async fn links_of(&self, items: &[ItemId]) -> Result<Vec<LinkInfo>, StoreError> {
        if items.is_empty() {
            return Ok(Vec::new());
        }
        let ids: Vec<uuid::Uuid> = items.iter().map(|item| item.0).collect();
        let rows = sqlx::query_as::<_, (uuid::Uuid, uuid::Uuid, String)>(
            "SELECT from_id, to_id, relation FROM links
             WHERE removed_at IS NULL AND (from_id = ANY($1) OR to_id = ANY($1))
             ORDER BY created_at, from_id, to_id, relation",
        )
        .bind(ids)
        .fetch_all(&self.pool)
        .await
        .map_err(db)?;
        rows.into_iter()
            .map(|(from, to, relation)| {
                Ok(LinkInfo {
                    relation: relation_from_str(&relation)?,
                    from: ItemId(from),
                    to: ItemId(to),
                })
            })
            .collect()
    }

    /// Every collection with how many items are in it, most members first, then by name. Only live (not removed) members count.
    async fn collections(&self) -> Result<Vec<(Collection, u32)>, StoreError> {
        let rows = sqlx::query(
            "SELECT c.id, c.name, c.sensitivity, c.created_at,
                    count(ci.item_id) FILTER (WHERE i.status <> 'removed') AS members
             FROM collections c
             LEFT JOIN collection_items ci ON ci.collection_id = c.id
             LEFT JOIN items i ON i.id = ci.item_id
             GROUP BY c.id, c.name, c.sensitivity, c.created_at
             ORDER BY members DESC, c.name, c.id",
        )
        .fetch_all(&self.pool)
        .await
        .map_err(db)?;
        rows.iter()
            .map(|row| {
                let members: i64 = row.try_get("members").map_err(db)?;
                Ok((
                    collection_from_row(row)?,
                    u32::try_from(members)
                        .map_err(|_| backend(format!("member count {members}")))?,
                ))
            })
            .collect()
    }

    /// The items of one collection, oldest membership first.
    async fn collection_items(&self, id: CollectionId) -> Result<Vec<ItemId>, StoreError> {
        let rows = sqlx::query_scalar::<_, uuid::Uuid>(
            "SELECT item_id FROM collection_items WHERE collection_id = $1
             ORDER BY created_at, item_id",
        )
        .bind(id.0)
        .fetch_all(&self.pool)
        .await
        .map_err(db)?;
        Ok(rows.into_iter().map(ItemId).collect())
    }

    /// The collections an item sits in, oldest first.
    async fn collections_of(&self, item: ItemId) -> Result<Vec<Collection>, StoreError> {
        let rows = sqlx::query(
            "SELECT c.id, c.name, c.sensitivity, c.created_at
             FROM collections c
             JOIN collection_items ci ON ci.collection_id = c.id
             JOIN items i ON i.id = ci.item_id
             WHERE ci.item_id = $1 AND i.status <> 'removed'
             ORDER BY c.created_at, c.id",
        )
        .bind(item.0)
        .fetch_all(&self.pool)
        .await
        .map_err(db)?;
        rows.iter().map(collection_from_row).collect()
    }
}

/// The topic counts of [`ItemRead::topics`]: the one query both reads share, with
/// `AND i.sensitivity = 'normal'` added when `include_sensitive` is false, so a
/// topic only sensitive items carry is absent and shared topics count normal ones.
impl PgStore {
    async fn topic_counts(&self, include_sensitive: bool) -> Result<Vec<(Topic, u32)>, StoreError> {
        let filter = if include_sensitive {
            ""
        } else {
            " AND i.sensitivity = 'normal'"
        };
        let sql = format!(
            "SELECT t.topic, count(*)::int AS n
             FROM item_topics t JOIN items i ON i.id = t.item_id
             WHERE i.status NOT IN {CLOSED_STATUSES}{filter}
             GROUP BY t.topic
             ORDER BY n DESC, t.topic"
        );
        // CLOSED_STATUSES and the filter are constants; no user input reaches the string.
        let rows = sqlx::query_as::<_, (String, i32)>(sqlx::AssertSqlSafe(sql))
            .fetch_all(&self.pool)
            .await
            .map_err(db)?;
        rows.into_iter()
            .map(|(topic, n)| {
                let topic = Topic::parse(&topic).map_err(StoreError::Invalid)?;
                let n = u32::try_from(n).map_err(|_| backend(format!("topic count {n}")))?;
                Ok((topic, n))
            })
            .collect()
    }
}

/// One `collections`/`collections_of` row as a domain [`Collection`].
fn collection_from_row(row: &sqlx::postgres::PgRow) -> Result<Collection, StoreError> {
    let id: uuid::Uuid = row.try_get("id").map_err(db)?;
    let name: String = row.try_get("name").map_err(db)?;
    let sensitivity: String = row.try_get("sensitivity").map_err(db)?;
    let created_at: chrono::DateTime<chrono::Utc> = row.try_get("created_at").map_err(db)?;
    Ok(Collection {
        id: CollectionId(id),
        name,
        sensitivity: crate::captures::sensitivity_from_str(&sensitivity)?,
        created_at: from_db(created_at)?,
    })
}
