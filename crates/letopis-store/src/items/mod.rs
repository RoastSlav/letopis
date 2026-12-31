//! The `items`, `item_topics`, `item_captures` and `links` tables: the row types, the
//! string conversions and the item writes `knowledge.rs` needs to apply change sets. The
//! [`ItemRead`] impl lives in `read.rs`.

mod read;

use letopis_core::{
    change::Relation,
    error::{DomainError, StoreError},
    ids::{CaptureId, ItemId},
    item::{Item, ItemKind, ItemStatus, Origin, Provenance, Sensitivity, Strength, Topic},
    repeat::Repeat,
};
use sqlx::PgConnection;

use crate::captures::sensitivity_to_str;
use crate::error::{backend, db};
use crate::time::{from_db, from_db_date, from_db_time, to_db, to_db_date, to_db_time};
use std::collections::HashMap;

/// The statuses that close an item: default lists hide them. A thing's `sold`
/// and `gone` close it like a note's `done`. The in-memory store mirrors this
/// list: `ItemStatus::is_live` is false for exactly these statuses.
pub(crate) const CLOSED_STATUSES: &str = "('done', 'achieved', 'dropped', 'superseded', 'happened', 'cancelled', 'sold', 'gone', \
     'removed')";

/// The columns of an `items` row, in the order every query reads them.
const ITEM_COLUMNS: &str = "id, kind, title, body, url, price, status, strength, due, due_time,
        acquired, warranty_until, repeat, waiting_on, project_id, person_id, provenance,
        origin, dormant, dormant_since, sensitivity, created_at, updated_at, aliases";

/// An `items` row as sqlx reads it.
#[derive(sqlx::FromRow)]
struct ItemRow {
    id: uuid::Uuid,
    kind: String,
    title: String,
    body: String,
    url: Option<String>,
    price: Option<String>,
    status: String,
    strength: Option<String>,
    due: Option<chrono::NaiveDate>,
    due_time: Option<chrono::NaiveTime>,
    acquired: Option<chrono::NaiveDate>,
    warranty_until: Option<chrono::NaiveDate>,
    repeat: Option<serde_json::Value>,
    waiting_on: Option<String>,
    project_id: Option<uuid::Uuid>,
    person_id: Option<uuid::Uuid>,
    provenance: String,
    origin: String,
    dormant: bool,
    dormant_since: Option<chrono::DateTime<chrono::Utc>>,
    sensitivity: String,
    created_at: chrono::DateTime<chrono::Utc>,
    updated_at: chrono::DateTime<chrono::Utc>,
    aliases: Vec<String>,
}

impl ItemRow {
    /// The domain type, with its topics and captures.
    fn into_item(self, topics: Vec<Topic>, captures: Vec<CaptureId>) -> Result<Item, StoreError> {
        Ok(Item {
            id: ItemId(self.id),
            kind: ItemKind::parse(&self.kind).map_err(StoreError::Invalid)?,
            title: self.title,
            body: self.body,
            url: self.url,
            price: self.price,
            status: ItemStatus::parse(&self.status).map_err(StoreError::Invalid)?,
            strength: self
                .strength
                .as_deref()
                .map(Strength::parse)
                .transpose()
                .map_err(StoreError::Invalid)?,
            due: self.due.map(from_db_date).transpose()?,
            due_time: self.due_time.map(from_db_time).transpose()?,
            acquired: self.acquired.map(from_db_date).transpose()?,
            warranty_until: self.warranty_until.map(from_db_date).transpose()?,
            repeat: match self.repeat {
                Some(value) => Some(serde_json::from_value(value).map_err(|e| {
                    StoreError::Invalid(DomainError::invalid("repeat", e.to_string()))
                })?),
                None => None,
            },
            waiting_on: self.waiting_on,
            project: self.project_id.map(ItemId),
            person: self.person_id.map(ItemId),
            topics,
            provenance: provenance_from_str(&self.provenance)?,
            origin: origin_from_str(&self.origin)?,
            dormant: self.dormant,
            dormant_since: self.dormant_since.map(from_db).transpose()?,
            sensitivity: crate::captures::sensitivity_from_str(&self.sensitivity)?,
            captures,
            created_at: from_db(self.created_at)?,
            updated_at: from_db(self.updated_at)?,
            aliases: self.aliases,
        })
    }
}

/// One item with its topics and captures, `None` when there is none. `lock` takes a row lock
/// (inside a transaction) so a following write in the same set is safe.
pub(crate) async fn load_item(
    conn: &mut PgConnection,
    id: ItemId,
    lock: bool,
) -> Result<Option<Item>, StoreError> {
    let sql = if lock {
        format!("SELECT {ITEM_COLUMNS} FROM items WHERE id = $1 FOR UPDATE")
    } else {
        format!("SELECT {ITEM_COLUMNS} FROM items WHERE id = $1")
    };
    // The two strings above are constants; the user input travels as a bind.
    let Some(row) = sqlx::query_as::<_, ItemRow>(sqlx::AssertSqlSafe(sql))
        .bind(id.0)
        .fetch_optional(&mut *conn)
        .await
        .map_err(db)?
    else {
        return Ok(None);
    };
    let topics = topics_of(conn, id).await?;
    let captures = captures_of(conn, id).await?;
    Ok(Some(row.into_item(topics, captures)?))
}

/// Many items in three queries: the rows, their topics and their captures, each
/// `= ANY($1)` over the asked ids. The topics and captures are grouped per item in a
/// [`HashMap`], then `ids` is walked **in the given order**, pushing a clone of each
/// known item — unknown ids skipped, repeated ids repeated, exactly what looping
/// [`load_item`] does. Empty `ids` reads nothing. `lock` takes the row lock (inside a
/// transaction); `ORDER BY id` keeps the lock order defined (Rust `Uuid` and Postgres
/// `uuid` both order bytewise), the same order the sorted per-id loop locked in.
///
/// # Errors
///
/// [`StoreError::Backend`] when a query fails, [`StoreError::Invalid`] when a stored
/// field does not parse.
pub(crate) async fn load_items(
    conn: &mut PgConnection,
    ids: &[ItemId],
    lock: bool,
) -> Result<Vec<Item>, StoreError> {
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    let wanted: Vec<uuid::Uuid> = ids.iter().map(|id| id.0).collect();
    let sql = if lock {
        format!("SELECT {ITEM_COLUMNS} FROM items WHERE id = ANY($1) ORDER BY id FOR UPDATE")
    } else {
        format!("SELECT {ITEM_COLUMNS} FROM items WHERE id = ANY($1) ORDER BY id")
    };
    // Both strings are constants; the ids travel as one bind.
    let rows = sqlx::query_as::<_, ItemRow>(sqlx::AssertSqlSafe(sql))
        .bind(&wanted)
        .fetch_all(&mut *conn)
        .await
        .map_err(db)?;
    // The topics per item, in position order (the per-item read's order).
    let topic_rows = sqlx::query_as::<_, (uuid::Uuid, String)>(
        "SELECT item_id, topic FROM item_topics WHERE item_id = ANY($1) ORDER BY item_id, position",
    )
    .bind(&wanted)
    .fetch_all(&mut *conn)
    .await
    .map_err(db)?;
    let mut topics: HashMap<uuid::Uuid, Vec<Topic>> = HashMap::new();
    for (item_id, topic) in topic_rows {
        topics
            .entry(item_id)
            .or_default()
            .push(Topic::parse(&topic).map_err(StoreError::Invalid)?);
    }
    // The captures per item, oldest said first (the per-item read's order).
    let capture_rows = sqlx::query_as::<_, (uuid::Uuid, uuid::Uuid)>(
        "SELECT ic.item_id, ic.capture_id FROM item_captures ic
         JOIN captures c ON c.id = ic.capture_id
         WHERE ic.item_id = ANY($1)
         ORDER BY ic.item_id, c.said_at, ic.capture_id",
    )
    .bind(&wanted)
    .fetch_all(&mut *conn)
    .await
    .map_err(db)?;
    let mut captures: HashMap<uuid::Uuid, Vec<CaptureId>> = HashMap::new();
    for (item_id, capture_id) in capture_rows {
        captures
            .entry(item_id)
            .or_default()
            .push(CaptureId(capture_id));
    }
    let mut by_id: HashMap<uuid::Uuid, Item> = HashMap::with_capacity(rows.len());
    for row in rows {
        let id = row.id;
        let item = row.into_item(
            topics.remove(&id).unwrap_or_default(),
            captures.remove(&id).unwrap_or_default(),
        )?;
        by_id.insert(id, item);
    }
    // The order asked: unknown ids skipped, repeated ids repeated.
    let mut out = Vec::with_capacity(ids.len());
    for id in ids {
        if let Some(item) = by_id.get(&id.0) {
            out.push(item.clone());
        }
    }
    Ok(out)
}

/// An item's topics, in position order.
async fn topics_of(conn: &mut PgConnection, id: ItemId) -> Result<Vec<Topic>, StoreError> {
    let rows = sqlx::query_scalar::<_, String>(
        "SELECT topic FROM item_topics WHERE item_id = $1 ORDER BY position",
    )
    .bind(id.0)
    .fetch_all(conn)
    .await
    .map_err(db)?;
    rows.iter()
        .map(|t| Topic::parse(t).map_err(StoreError::Invalid))
        .collect()
}

/// The captures an item came from, oldest said first (Principle 2).
async fn captures_of(conn: &mut PgConnection, id: ItemId) -> Result<Vec<CaptureId>, StoreError> {
    let rows = sqlx::query_scalar::<_, uuid::Uuid>(
        "SELECT ic.capture_id FROM item_captures ic
         JOIN captures c ON c.id = ic.capture_id
         WHERE ic.item_id = $1
         ORDER BY c.said_at, ic.capture_id",
    )
    .bind(id.0)
    .fetch_all(conn)
    .await
    .map_err(db)?;
    Ok(rows.into_iter().map(CaptureId).collect())
}

/// `Provenance` as the database spells it (links carry the same values).
pub(crate) fn provenance_to_str(provenance: Provenance) -> &'static str {
    match provenance {
        Provenance::Stated => "stated",
        Provenance::Extracted => "extracted",
        Provenance::Inferred => "inferred",
        Provenance::Confirmed => "confirmed",
    }
}

/// `Provenance` from the database.
pub(crate) fn provenance_from_str(s: &str) -> Result<Provenance, StoreError> {
    match s {
        "stated" => Ok(Provenance::Stated),
        "extracted" => Ok(Provenance::Extracted),
        "inferred" => Ok(Provenance::Inferred),
        "confirmed" => Ok(Provenance::Confirmed),
        other => Err(StoreError::Invalid(DomainError::invalid(
            "provenance",
            format!("unknown provenance {other:?}"),
        ))),
    }
}

/// `Origin` as the database spells it.
pub(crate) fn origin_to_str(origin: Origin) -> &'static str {
    match origin {
        Origin::Said => "said",
        Origin::Imported => "imported",
    }
}

/// `Origin` from the database.
pub(crate) fn origin_from_str(s: &str) -> Result<Origin, StoreError> {
    match s {
        "said" => Ok(Origin::Said),
        "imported" => Ok(Origin::Imported),
        other => Err(StoreError::Invalid(DomainError::invalid(
            "origin",
            format!("unknown origin {other:?}"),
        ))),
    }
}

/// An item's recurrence as the JSON column holds it, `None` for a one-off
/// date.
pub(crate) fn repeat_to_json(
    repeat: Option<Repeat>,
) -> Result<Option<serde_json::Value>, StoreError> {
    repeat
        .map(|repeat| serde_json::to_value(repeat).map_err(backend))
        .transpose()
}

/// `Relation` as the database spells it.
pub(crate) fn relation_to_str(relation: Relation) -> &'static str {
    match relation {
        Relation::About => "about",
        Relation::For => "for",
        Relation::PartOf => "part_of",
        Relation::SameAs => "same_as",
        Relation::Replaces => "replaces",
        Relation::WaitsFor => "waits_for",
    }
}

/// `Relation` from the database.
pub(crate) fn relation_from_str(s: &str) -> Result<Relation, StoreError> {
    match s {
        "about" => Ok(Relation::About),
        "for" => Ok(Relation::For),
        "part_of" => Ok(Relation::PartOf),
        "same_as" => Ok(Relation::SameAs),
        "replaces" => Ok(Relation::Replaces),
        "waits_for" => Ok(Relation::WaitsFor),
        other => Err(StoreError::Invalid(DomainError::invalid(
            "relation",
            format!("unknown relation {other:?}"),
        ))),
    }
}

/// Writes an item's row, its topics and its captures.
pub(crate) async fn insert_item(conn: &mut PgConnection, item: &Item) -> Result<(), StoreError> {
    sqlx::query(
        "INSERT INTO items
            (id, kind, title, body, url, price, status, strength, due, due_time, acquired,
             warranty_until, repeat, waiting_on, project_id, person_id, provenance,
             origin, dormant, dormant_since, sensitivity, created_at, updated_at, aliases)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15,
                 $16, $17, $18, $19, $20, $21, $22, $23, $24)",
    )
    .bind(item.id.0)
    .bind(item.kind.as_str())
    .bind(item.title.as_str())
    .bind(item.body.as_str())
    .bind(item.url.as_deref())
    .bind(item.price.as_deref())
    .bind(item.status.as_str())
    .bind(item.strength.map(Strength::as_str))
    .bind(item.due.map(to_db_date))
    .bind(item.due_time.map(to_db_time))
    .bind(item.acquired.map(to_db_date))
    .bind(item.warranty_until.map(to_db_date))
    .bind(repeat_to_json(item.repeat)?)
    .bind(item.waiting_on.as_deref())
    .bind(item.project.map(|p| p.0))
    .bind(item.person.map(|p| p.0))
    .bind(provenance_to_str(item.provenance))
    .bind(origin_to_str(item.origin))
    .bind(item.dormant)
    .bind(item.dormant_since.map(to_db))
    .bind(sensitivity_to_str(item.sensitivity))
    .bind(to_db(item.created_at))
    .bind(to_db(item.updated_at))
    .bind(&item.aliases)
    .execute(&mut *conn)
    .await
    .map_err(db)?;
    write_topics(conn, item.id, &item.topics).await?;
    for capture in &item.captures {
        sqlx::query(
            "INSERT INTO item_captures (item_id, capture_id) VALUES ($1, $2)
             ON CONFLICT DO NOTHING",
        )
        .bind(item.id.0)
        .bind(capture.0)
        .execute(&mut *conn)
        .await
        .map_err(db)?;
    }
    Ok(())
}

/// Writes an item's changed fields back (its row and topics), leaving captures to the caller.
pub(crate) async fn update_item_row(
    conn: &mut PgConnection,
    item: &Item,
) -> Result<(), StoreError> {
    sqlx::query(
        "UPDATE items SET
            kind = $2, title = $3, body = $4, url = $5, price = $6, status = $7,
            strength = $8, due = $9, due_time = $10, acquired = $11,
            warranty_until = $12, repeat = $13, waiting_on = $14, project_id = $15,
            person_id = $16, provenance = $17, origin = $18, dormant = $19,
            dormant_since = $20, sensitivity = $21, updated_at = $22, aliases = $23
         WHERE id = $1",
    )
    .bind(item.id.0)
    .bind(item.kind.as_str())
    .bind(item.title.as_str())
    .bind(item.body.as_str())
    .bind(item.url.as_deref())
    .bind(item.price.as_deref())
    .bind(item.status.as_str())
    .bind(item.strength.map(Strength::as_str))
    .bind(item.due.map(to_db_date))
    .bind(item.due_time.map(to_db_time))
    .bind(item.acquired.map(to_db_date))
    .bind(item.warranty_until.map(to_db_date))
    .bind(repeat_to_json(item.repeat)?)
    .bind(item.waiting_on.as_deref())
    .bind(item.project.map(|p| p.0))
    .bind(item.person.map(|p| p.0))
    .bind(provenance_to_str(item.provenance))
    .bind(origin_to_str(item.origin))
    .bind(item.dormant)
    .bind(item.dormant_since.map(to_db))
    .bind(sensitivity_to_str(item.sensitivity))
    .bind(to_db(item.updated_at))
    .bind(&item.aliases)
    .execute(&mut *conn)
    .await
    .map_err(db)?;
    write_topics(conn, item.id, &item.topics).await?;
    // a `Sensitive` item holds no vectors — derived data, not the
    // owner's, so every model's vector of it goes in this same transaction; an undo
    // back to `Normal` leaves them out and `needs_embedding` lists the item for a
    // fresh embedding.
    if item.sensitivity == Sensitivity::Sensitive {
        sqlx::query("DELETE FROM embeddings WHERE item_id = $1")
            .bind(item.id.0)
            .execute(&mut *conn)
            .await
            .map_err(db)?;
    }
    Ok(())
}

/// Replaces an item's topics with `topics`, keeping their order (positions 0..n).
pub(crate) async fn write_topics(
    conn: &mut PgConnection,
    item: ItemId,
    topics: &[Topic],
) -> Result<(), StoreError> {
    sqlx::query("DELETE FROM item_topics WHERE item_id = $1")
        .bind(item.0)
        .execute(&mut *conn)
        .await
        .map_err(db)?;
    for (position, topic) in topics.iter().enumerate() {
        sqlx::query("INSERT INTO item_topics (item_id, topic, position) VALUES ($1, $2, $3)")
            .bind(item.0)
            .bind(topic.as_str())
            .bind(
                i16::try_from(position)
                    .map_err(|_| backend("an item cannot have that many topics"))?,
            )
            .execute(&mut *conn)
            .await
            .map_err(db)?;
    }
    Ok(())
}
