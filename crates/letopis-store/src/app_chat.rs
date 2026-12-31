//! The web chat outbox: the conversation rows, behind one advisory lock per write.
//!
//! Every write takes `pg_advisory_xact_lock(7240001)` first and takes its `seq` from
//! `app_messages_seq` inside that lock, so commit order equals `seq` order and a poller that
//! remembers the highest `seq` it saw never skips a row that commits late.

use async_trait::async_trait;
use jiff::Timestamp;
use letopis_core::chat::{AnswerLine, Button, ChannelRef};
use letopis_core::error::{DomainError, StoreError};
use letopis_core::ports::{
    APP_MESSAGE_LIMIT_MAX, AppDirection, AppMessage, AppOutbox, NewAppMessage, valid_app_channel,
};
use serde_json::Value;

use crate::error::{backend, db};
use crate::pool::PgStore;
use crate::time::{from_db, to_db};

/// The rows of one channel with `seq > $2`, oldest `seq` first, at most `$3`.
const ROWS_AFTER: &str = "SELECT id, seq, channel, direction, text, buttons, lines, images, reactions, reply_to, at, updated_at, handled_at \
                         FROM app_messages WHERE channel = $1 AND seq > $2 ORDER BY seq LIMIT $3";

/// One row by id.
const ROW_BY_ID: &str = "SELECT id, seq, channel, direction, text, buttons, lines, images, reactions, reply_to, at, updated_at, handled_at \
                        FROM app_messages WHERE id = $1";

/// The newest `$2` rows of one channel, in conversation order.
const ROWS_RECENT: &str = "SELECT id, seq, channel, direction, text, buttons, lines, images, reactions, reply_to, at, updated_at, handled_at \
                          FROM (SELECT id, seq, channel, direction, text, buttons, lines, images, reactions, reply_to, at, updated_at, handled_at \
                                FROM app_messages WHERE channel = $1 ORDER BY id DESC LIMIT $2) recent \
                          ORDER BY id";

/// The newest `$3` rows of one channel with `id < $2`, in conversation order.
const ROWS_BEFORE: &str = "SELECT id, seq, channel, direction, text, buttons, lines, images, reactions, reply_to, at, updated_at, handled_at \
                          FROM (SELECT id, seq, channel, direction, text, buttons, lines, images, reactions, reply_to, at, updated_at, handled_at \
                                FROM app_messages WHERE channel = $1 AND id < $2 ORDER BY id DESC LIMIT $3) older \
                          ORDER BY id";

/// One new row, `seq` taken from the sequence inside the advisory lock.
const INSERT_ROW: &str = "INSERT INTO app_messages (channel, direction, text, buttons, lines, images, reply_to, at, updated_at) \
                         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $8) \
                         RETURNING id, seq, channel, direction, text, buttons, lines, images, reactions, reply_to, at, updated_at, handled_at";

/// One new row with the browser's key: a key the channel already filed
/// conflicts, files nothing and answers nothing back.
const INSERT_ROW_KEYED: &str = "INSERT INTO app_messages (channel, direction, text, buttons, lines, images, reply_to, client_key, at, updated_at) \
                               VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $9) \
                               ON CONFLICT (channel, client_key) WHERE client_key IS NOT NULL DO NOTHING \
                               RETURNING id, seq, channel, direction, text, buttons, lines, images, reactions, reply_to, at, updated_at, handled_at";

/// The row one key filed in one channel.
const ROW_BY_KEY: &str = "SELECT id, seq, channel, direction, text, buttons, lines, images, reactions, reply_to, at, updated_at, handled_at \
                         FROM app_messages WHERE channel = $1 AND client_key = $2";

/// An `app_messages` row as sqlx reads it.
#[derive(sqlx::FromRow)]
struct MessageRow {
    id: i64,
    seq: i64,
    channel: String,
    direction: String,
    text: String,
    buttons: Value,
    lines: Value,
    images: Value,
    reactions: Vec<String>,
    reply_to: Option<i64>,
    at: chrono::DateTime<chrono::Utc>,
    updated_at: chrono::DateTime<chrono::Utc>,
    handled_at: Option<chrono::DateTime<chrono::Utc>>,
}

impl MessageRow {
    fn into_message(self) -> Result<AppMessage, StoreError> {
        Ok(AppMessage {
            id: self.id,
            seq: self.seq,
            channel: ChannelRef(self.channel),
            direction: AppDirection::from_str(&self.direction)
                .ok_or_else(|| backend(format!("unknown app direction {:?}", self.direction)))?,
            text: self.text,
            buttons: buttons(&self.buttons)?,
            lines: lines(&self.lines)?,
            images: serde_json::from_value(self.images).map_err(backend)?,
            reactions: self.reactions,
            reply_to: self.reply_to,
            at: from_db(self.at)?,
            updated_at: from_db(self.updated_at)?,
            handled_at: from_db_opt(self.handled_at)?,
        })
    }
}

/// A database timestamp that may be `None`: the keyed row's `handled_at`.
fn from_db_opt(
    value: Option<chrono::DateTime<chrono::Utc>>,
) -> Result<Option<Timestamp>, StoreError> {
    value.map(from_db).transpose()
}

/// The buttons of one row: a JSON cell that is not a button list is a backend failure.
fn buttons(value: &Value) -> Result<Vec<Button>, StoreError> {
    serde_json::from_value(value.clone()).map_err(|e| backend(format!("app buttons: {e}")))
}

/// The answer lines of one row.
fn lines(value: &Value) -> Result<Vec<AnswerLine>, StoreError> {
    serde_json::from_value(value.clone()).map_err(|e| backend(format!("app lines: {e}")))
}

/// The read's limit, clamped to 1..=500 rows.
fn clamp_limit(limit: u32) -> i64 {
    i64::from(limit.clamp(1, APP_MESSAGE_LIMIT_MAX))
}

/// An update that touched no row: the id is not there.
fn missing(id: i64, rows: &sqlx::postgres::PgQueryResult) -> Result<(), StoreError> {
    if rows.rows_affected() == 0 {
        return Err(StoreError::NotFound(format!("app message {id}")));
    }
    Ok(())
}

/// The rows of one channel, oldest `seq` first, at most the clamped `limit`.
async fn after(
    store: &PgStore,
    channel: &str,
    after_seq: i64,
    limit: u32,
) -> Result<Vec<AppMessage>, StoreError> {
    sqlx::query_as::<_, MessageRow>(ROWS_AFTER)
        .bind(channel)
        .bind(after_seq)
        .bind(clamp_limit(limit))
        .fetch_all(&store.pool)
        .await
        .map_err(db)?
        .into_iter()
        .map(MessageRow::into_message)
        .collect()
}

/// Holds the app outbox's lock inside `tx`: the first statement of every write.
async fn lock(tx: &mut sqlx::PgConnection) -> Result<(), StoreError> {
    sqlx::query("SELECT pg_advisory_xact_lock(7240001)")
        .execute(&mut *tx)
        .await
        .map_err(db)?;
    Ok(())
}

/// The channel of a new row: `app:<local>` or the one `Invalid` both writes refuse.
fn check_channel(message: &NewAppMessage) -> Result<(), StoreError> {
    if valid_app_channel(&message.channel) {
        Ok(())
    } else {
        Err(StoreError::Invalid(DomainError::invalid(
            "app channel",
            format!("{:?} is not app:<local>", message.channel.0),
        )))
    }
}

/// Files one row inside `tx`, the advisory lock already held. A new row comes back;
/// a keyed row whose key the channel already filed conflicts, files nothing and
/// answers `None`.
async fn file_row(
    tx: &mut sqlx::PgConnection,
    message: &NewAppMessage,
    key: Option<&str>,
    at: Timestamp,
) -> Result<Option<MessageRow>, StoreError> {
    let buttons = serde_json::to_value(&message.buttons).map_err(backend)?;
    let lines = serde_json::to_value(&message.lines).map_err(backend)?;
    let images = serde_json::to_value(&message.images).map_err(backend)?;
    match key {
        None => {
            let row = sqlx::query_as::<_, MessageRow>(INSERT_ROW)
                .bind(message.channel.0.as_str())
                .bind(message.direction.as_str())
                .bind(message.text.as_str())
                .bind(&buttons)
                .bind(&lines)
                .bind(&images)
                .bind(message.reply_to)
                .bind(to_db(at))
                .fetch_one(&mut *tx)
                .await
                .map_err(db)?;
            Ok(Some(row))
        }
        Some(key) => sqlx::query_as::<_, MessageRow>(INSERT_ROW_KEYED)
            .bind(message.channel.0.as_str())
            .bind(message.direction.as_str())
            .bind(message.text.as_str())
            .bind(&buttons)
            .bind(&lines)
            .bind(&images)
            .bind(message.reply_to)
            .bind(key)
            .bind(to_db(at))
            .fetch_optional(&mut *tx)
            .await
            .map_err(db),
    }
}

#[async_trait]
impl AppOutbox for PgStore {
    async fn add_app_message(
        &self,
        message: NewAppMessage,
        at: Timestamp,
    ) -> Result<AppMessage, StoreError> {
        check_channel(&message)?;
        let mut tx = self.pool.begin().await.map_err(db)?;
        lock(&mut tx).await?;
        let Some(row) = file_row(&mut tx, &message, None, at).await? else {
            return Err(backend("the plain write filed nothing".to_string()));
        };
        tx.commit().await.map_err(db)?;
        row.into_message()
    }

    async fn add_app_message_keyed(
        &self,
        message: NewAppMessage,
        key: Option<&str>,
        at: Timestamp,
    ) -> Result<(AppMessage, bool), StoreError> {
        check_channel(&message)?;
        let mut tx = self.pool.begin().await.map_err(db)?;
        lock(&mut tx).await?;
        if let Some(row) = file_row(&mut tx, &message, key, at).await? {
            tx.commit().await.map_err(db)?;
            return Ok((row.into_message()?, false));
        }
        // The key was already filed in this channel: the row it filed is the answer.
        let Some(key) = key else {
            return Err(backend("a keyed write filed nothing".to_string()));
        };
        let row = sqlx::query_as::<_, MessageRow>(ROW_BY_KEY)
            .bind(message.channel.0.as_str())
            .bind(key)
            .fetch_optional(&mut *tx)
            .await
            .map_err(db)?
            .ok_or_else(|| backend("the keyed row vanished".to_string()))?;
        tx.commit().await.map_err(db)?;
        Ok((row.into_message()?, true))
    }

    async fn mark_app_message_handled(&self, id: i64, at: Timestamp) -> Result<(), StoreError> {
        let mut tx = self.pool.begin().await.map_err(db)?;
        lock(&mut tx).await?;
        let rows = sqlx::query("UPDATE app_messages SET handled_at = $2 WHERE id = $1")
            .bind(id)
            .bind(to_db(at))
            .execute(&mut *tx)
            .await
            .map_err(db)?;
        missing(id, &rows)?;
        tx.commit().await.map_err(db)?;
        Ok(())
    }

    async fn app_message(&self, id: i64) -> Result<Option<AppMessage>, StoreError> {
        sqlx::query_as::<_, MessageRow>(ROW_BY_ID)
            .bind(id)
            .fetch_optional(&self.pool)
            .await
            .map_err(db)?
            .map(MessageRow::into_message)
            .transpose()
    }

    async fn edit_app_message(
        &self,
        id: i64,
        text: Option<&str>,
        buttons: &[Button],
        at: Timestamp,
    ) -> Result<(), StoreError> {
        let mut tx = self.pool.begin().await.map_err(db)?;
        lock(&mut tx).await?;
        let rows = sqlx::query(
            "UPDATE app_messages
                SET text = COALESCE($2, text),
                    lines = CASE WHEN $2 IS NOT NULL THEN '[]' ELSE lines END,
                    buttons = $3,
                    seq = nextval('app_messages_seq'),
                    updated_at = $4
              WHERE id = $1",
        )
        .bind(id)
        .bind(text)
        .bind(&serde_json::to_value(buttons).map_err(backend)?)
        .bind(to_db(at))
        .execute(&mut *tx)
        .await
        .map_err(db)?;
        missing(id, &rows)?;
        tx.commit().await.map_err(db)?;
        Ok(())
    }

    async fn set_app_reaction(
        &self,
        id: i64,
        emoji: &str,
        on: bool,
        at: Timestamp,
    ) -> Result<(), StoreError> {
        let mut tx = self.pool.begin().await.map_err(db)?;
        lock(&mut tx).await?;
        let rows = sqlx::query(
            "UPDATE app_messages
                SET reactions = CASE WHEN $3 THEN
                        CASE WHEN $2 = ANY(reactions) THEN reactions
                             ELSE array_append(reactions, $2) END
                    ELSE array_remove(reactions, $2) END,
                    seq = nextval('app_messages_seq'),
                    updated_at = $4
              WHERE id = $1",
        )
        .bind(id)
        .bind(emoji)
        .bind(on)
        .bind(to_db(at))
        .execute(&mut *tx)
        .await
        .map_err(db)?;
        missing(id, &rows)?;
        tx.commit().await.map_err(db)?;
        Ok(())
    }

    async fn app_messages_after(
        &self,
        channel: &str,
        after_seq: i64,
        limit: u32,
    ) -> Result<Vec<AppMessage>, StoreError> {
        after(self, channel, after_seq, limit).await
    }

    async fn app_messages_recent(
        &self,
        channel: &str,
        limit: u32,
    ) -> Result<Vec<AppMessage>, StoreError> {
        sqlx::query_as::<_, MessageRow>(ROWS_RECENT)
            .bind(channel)
            .bind(clamp_limit(limit))
            .fetch_all(&self.pool)
            .await
            .map_err(db)?
            .into_iter()
            .map(MessageRow::into_message)
            .collect()
    }

    async fn app_messages_before(
        &self,
        channel: &str,
        before_id: i64,
        limit: u32,
    ) -> Result<Vec<AppMessage>, StoreError> {
        sqlx::query_as::<_, MessageRow>(ROWS_BEFORE)
            .bind(channel)
            .bind(before_id)
            .bind(clamp_limit(limit))
            .fetch_all(&self.pool)
            .await
            .map_err(db)?
            .into_iter()
            .map(MessageRow::into_message)
            .collect()
    }

    async fn app_max_seq(&self, channel: &str) -> Result<i64, StoreError> {
        sqlx::query_scalar("SELECT COALESCE(MAX(seq), 0) FROM app_messages WHERE channel = $1")
            .bind(channel)
            .fetch_one(&self.pool)
            .await
            .map_err(db)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The limit clamp: 0 rows becomes 1 row, and a big one becomes the cap.
    #[test]
    fn limits_are_clamped() {
        assert_eq!(clamp_limit(0), 1);
        assert_eq!(clamp_limit(7), 7);
        assert_eq!(clamp_limit(u32::MAX), i64::from(APP_MESSAGE_LIMIT_MAX));
    }
}
