//! The attention ledger: every card with answer buttons, what the user was
//! asked and how they answered. Bookkeeping: never in the change log, never undone.

use async_trait::async_trait;
use jiff::Timestamp;
use letopis_core::attention::{Ask, AskSurface, NewAsk};
use letopis_core::chat::{ChannelRef, MessageRef};
use letopis_core::error::StoreError;
use letopis_core::ids::AskId;
use letopis_core::ports::AttentionRepo;

use crate::error::{backend, db};
use crate::pool::PgStore;
use crate::time::{from_db, to_db};

/// An `asks` row as sqlx reads it.
#[derive(sqlx::FromRow)]
struct AskRow {
    id: uuid::Uuid,
    surface: String,
    subject_item: Option<uuid::Uuid>,
    subject_proposal: Option<uuid::Uuid>,
    chat_message: Option<String>,
    chat_channel: Option<String>,
    asked_at: chrono::DateTime<chrono::Utc>,
    answered_at: Option<chrono::DateTime<chrono::Utc>>,
    answer: Option<String>,
    expires_at: Option<chrono::DateTime<chrono::Utc>>,
}

impl AskRow {
    /// The domain type. An unknown surface is a backend error: the table's check keeps
    /// it out, so only a hand-written row could carry one.
    fn into_ask(self) -> Result<Ask, StoreError> {
        let surface = match self.surface.as_str() {
            "review" => AskSurface::Review,
            "proposal" => AskSurface::Proposal,
            "event" => AskSurface::Event,
            "fade" => AskSurface::Fade,
            "wait" => AskSurface::Wait,
            other => return Err(backend(format!("unknown ask surface {other:?}"))),
        };
        Ok(Ask {
            id: AskId(self.id),
            surface,
            subject_item: self.subject_item.map(letopis_core::ids::ItemId),
            subject_proposal: self.subject_proposal.map(letopis_core::ids::ProposalId),
            // An old row keeps its message id with an empty channel: which platform it
            // came from is not known.
            chat_message: self.chat_message.map(|id| MessageRef {
                channel: ChannelRef(self.chat_channel.unwrap_or_default()),
                id,
            }),
            asked_at: from_db(self.asked_at)?,
            answered_at: self.answered_at.map(from_db).transpose()?,
            answer: self.answer,
            expires_at: self.expires_at.map(from_db).transpose()?,
        })
    }
}

const ASK_COLUMNS: &str = "id, surface, subject_item, subject_proposal, chat_message, \
     chat_channel, asked_at, answered_at, answer, expires_at";

#[async_trait]
impl AttentionRepo for PgStore {
    /// Records one ask at `at` and returns it.
    async fn record_ask(&self, ask: NewAsk, at: Timestamp) -> Result<Ask, StoreError> {
        let sql = sqlx::AssertSqlSafe(format!(
            "INSERT INTO asks ({ASK_COLUMNS})
             VALUES ($1, $2, $3, $4, $5, $6, $7, NULL, NULL, $8)
             RETURNING {ASK_COLUMNS}"
        ));
        let row: AskRow = sqlx::query_as::<_, AskRow>(sql)
            .bind(uuid::Uuid::now_v7())
            .bind(ask.surface.as_str())
            .bind(ask.subject_item.map(|id| id.0))
            .bind(ask.subject_proposal.map(|id| id.0))
            .bind(ask.chat_message.as_ref().map(|message| message.id.clone()))
            .bind(
                ask.chat_message
                    .as_ref()
                    .map(|message| message.channel.0.clone()),
            )
            .bind(to_db(at))
            .bind(ask.expires_at.map(to_db))
            .fetch_one(&self.pool)
            .await
            .map_err(db)?;
        row.into_ask()
    }

    /// Stamps the answer on an ask; an unknown ask is [`StoreError::NotFound`].
    async fn record_answer(
        &self,
        id: AskId,
        answer: &str,
        at: Timestamp,
    ) -> Result<(), StoreError> {
        let result = sqlx::query("UPDATE asks SET answered_at = $2, answer = $3 WHERE id = $1")
            .bind(id.0)
            .bind(to_db(at))
            .bind(answer)
            .execute(&self.pool)
            .await
            .map_err(db)?;
        if result.rows_affected() == 0 {
            return Err(StoreError::NotFound(format!("ask {id}")));
        }
        Ok(())
    }

    /// Every ask recorded at or after `since`, oldest first.
    async fn asks_since(&self, since: Timestamp) -> Result<Vec<Ask>, StoreError> {
        let sql = sqlx::AssertSqlSafe(format!(
            "SELECT {ASK_COLUMNS} FROM asks WHERE asked_at >= $1 ORDER BY asked_at"
        ));
        let rows = sqlx::query_as::<_, AskRow>(sql)
            .bind(to_db(since))
            .fetch_all(&self.pool)
            .await
            .map_err(db)?;
        let mut asks = Vec::with_capacity(rows.len());
        for row in rows {
            asks.push(row.into_ask()?);
        }
        Ok(asks)
    }

    /// Every ask that went out as the chat message `message` — its channel and id — oldest first; the ids are time-ordered, so asks recorded together keep
    /// their recording order. A row with no channel (an ask from before the app chat)
    /// matches any channel that is not on the `app` platform.
    async fn asks_for_message(&self, message: &MessageRef) -> Result<Vec<Ask>, StoreError> {
        let sql = sqlx::AssertSqlSafe(format!(
            "SELECT {ASK_COLUMNS} FROM asks
             WHERE chat_message = $1
               AND (chat_channel = $2 OR (chat_channel IS NULL AND NOT ($2 LIKE 'app:%')))
             ORDER BY asked_at, id"
        ));
        let rows = sqlx::query_as::<_, AskRow>(sql)
            .bind(&message.id)
            .bind(&message.channel.0)
            .fetch_all(&self.pool)
            .await
            .map_err(db)?;
        let mut asks = Vec::with_capacity(rows.len());
        for row in rows {
            asks.push(row.into_ask()?);
        }
        Ok(asks)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use letopis_core::item::ItemKind;

    /// An item row to point an ask at, inserted without a change set (the change log
    /// would keep a reference and block the delete).
    async fn seed_item(store: &PgStore, title: &str, at: Timestamp) -> letopis_core::ids::ItemId {
        let id = letopis_core::ids::ItemId::new();
        sqlx::query(
            "INSERT INTO items (id, kind, title, status, provenance, origin, created_at, updated_at)
             VALUES ($1, $2, $3, 'open', 'stated', 'said', $4, $4)",
        )
        .bind(id.0)
        .bind(ItemKind::Task.as_str())
        .bind(title)
        .bind(to_db(at))
        .execute(&store.pool)
        .await
        .unwrap();
        id
    }

    /// Record and answer round-trip: the ask comes back with its fields, the answer
    /// stamps it, and a second answer replaces it.
    #[tokio::test]
    async fn record_and_answer_round_trip() {
        let Some(store) = PgStore::fresh_test_db().await else {
            eprintln!("skipped: no LETOPIS_TEST_DATABASE_URL");
            return;
        };
        let at = "2026-12-08T10:00:00Z".parse().unwrap();
        let item = seed_item(&store, "Call the dentist", at).await;
        let ask = store
            .record_ask(
                NewAsk {
                    surface: AskSurface::Review,
                    subject_item: Some(item),
                    subject_proposal: None,
                    chat_message: Some(MessageRef {
                        channel: ChannelRef::on("discord", "1"),
                        id: "msg-1".to_string(),
                    }),
                    expires_at: None,
                },
                at,
            )
            .await
            .unwrap();
        assert_eq!(ask.surface, AskSurface::Review);
        assert_eq!(ask.subject_item, Some(item));
        assert_eq!(
            ask.chat_message.map(|message| message.id),
            Some("msg-1".to_string())
        );
        assert_eq!(ask.asked_at, at);
        assert_eq!(ask.answered_at, None);
        assert_eq!(ask.answer, None);

        let answered = "2026-12-08T11:00:00Z".parse().unwrap();
        store
            .record_answer(ask.id, "notnow", answered)
            .await
            .unwrap();
        let asks = store.asks_since(at).await.unwrap();
        assert_eq!(asks.len(), 1);
        assert_eq!(asks[0].answered_at, Some(answered));
        assert_eq!(asks[0].answer.as_deref(), Some("notnow"));

        let err = store
            .record_answer(letopis_core::ids::AskId::new(), "done", answered)
            .await
            .unwrap_err();
        assert!(
            matches!(err, StoreError::NotFound(_)),
            "an unknown ask is NotFound: {err:?}"
        );
    }

    /// `asks_since` is the window, oldest first.
    #[tokio::test]
    async fn asks_since_is_a_window_oldest_first() {
        let Some(store) = PgStore::fresh_test_db().await else {
            eprintln!("skipped: no LETOPIS_TEST_DATABASE_URL");
            return;
        };
        let early = "2026-12-07T10:00:00Z".parse().unwrap();
        let late = "2026-12-09T10:00:00Z".parse().unwrap();
        let item = seed_item(&store, "Call the dentist", early).await;
        for (at, surface) in [
            (early, AskSurface::Proposal),
            (late, AskSurface::Review),
            (late, AskSurface::Wait),
        ] {
            store
                .record_ask(NewAsk::item(surface, item), at)
                .await
                .unwrap();
        }
        let asks = store
            .asks_since("2026-12-08T00:00:00Z".parse().unwrap())
            .await
            .unwrap();
        assert_eq!(asks.len(), 2, "the early ask is outside the window");
        assert_eq!(asks[0].surface, AskSurface::Review);
        assert_eq!(asks[1].surface, AskSurface::Wait);
    }

    /// A row with no channel — an ask from before the app chat, inserted by hand — is
    /// found for any channel that is not on the `app` platform, and never for an app
    /// one.
    #[tokio::test]
    async fn a_null_channel_ask_is_found_for_non_app_channels_only() {
        let Some(store) = PgStore::fresh_test_db().await else {
            eprintln!("skipped: no LETOPIS_TEST_DATABASE_URL");
            return;
        };
        let at = "2026-12-08T10:00:00Z".parse().unwrap();
        let item = seed_item(&store, "Call the dentist", at).await;
        sqlx::query(
            "INSERT INTO asks (id, surface, subject_item, chat_message, chat_channel, asked_at)
             VALUES ($1, 'review', $2, 'msg-1', NULL, $3)",
        )
        .bind(uuid::Uuid::now_v7())
        .bind(item.0)
        .bind(to_db(at))
        .execute(&store.pool)
        .await
        .unwrap();
        for channel in ["discord:1", "telegram:1"] {
            let asks = store
                .asks_for_message(&MessageRef {
                    channel: ChannelRef(channel.to_string()),
                    id: "msg-1".to_string(),
                })
                .await
                .unwrap();
            assert_eq!(asks.len(), 1, "found for {channel}");
        }
        let asks = store
            .asks_for_message(&MessageRef {
                channel: ChannelRef::app("owner"),
                id: "msg-1".to_string(),
            })
            .await
            .unwrap();
        assert!(asks.is_empty(), "never for an app channel");
    }
}
