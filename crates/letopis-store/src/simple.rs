//! Preferences, vocabulary and the model-call log.
//!
//! The turns live in [`crate::turns`].

use async_trait::async_trait;
use jiff::Timestamp;
use jiff::tz::TimeZone;
use letopis_core::{
    error::StoreError,
    ids::{CaptureId, PreferenceId},
    model::{Cost, ModelCall, Usage},
    ports::{CallSpend, ModelCallLog, ModelCallStats, PreferenceRepo, UsageRow, VocabularyRepo},
    prefs::{Preference, VocabularyEntry},
    pricing::CostSource,
};

use crate::captures::sensitivity_to_str;
use crate::error::{backend, db};
use crate::pool::PgStore;
use crate::time::{from_db, to_db, truncate};

/// A `preferences` row as sqlx reads it.
#[derive(sqlx::FromRow)]
struct PreferenceRow {
    id: uuid::Uuid,
    text: String,
    capture_id: Option<uuid::Uuid>,
    created_at: chrono::DateTime<chrono::Utc>,
    active: bool,
}

impl PreferenceRow {
    /// The domain type.
    fn into_preference(self) -> Result<Preference, StoreError> {
        Ok(Preference {
            id: PreferenceId(self.id),
            text: self.text,
            capture: self.capture_id.map(CaptureId),
            created_at: from_db(self.created_at)?,
            active: self.active,
        })
    }
}

/// A `vocabulary` row as sqlx reads it.
#[derive(sqlx::FromRow)]
struct VocabularyRow {
    heard: String,
    right_form: String,
}

#[async_trait]
impl PreferenceRepo for PgStore {
    /// Active preferences, oldest first.
    async fn active_preferences(&self) -> Result<Vec<Preference>, StoreError> {
        let rows = sqlx::query_as::<_, PreferenceRow>(
            "SELECT id, text, capture_id, created_at, active FROM preferences
             WHERE active ORDER BY created_at, id",
        )
        .fetch_all(&self.pool)
        .await
        .map_err(db)?;
        rows.into_iter()
            .map(PreferenceRow::into_preference)
            .collect()
    }

    /// Adds one, active.
    async fn add_preference(
        &self,
        text: &str,
        capture: Option<CaptureId>,
        at: Timestamp,
    ) -> Result<Preference, StoreError> {
        let id = PreferenceId::new();
        sqlx::query(
            "INSERT INTO preferences (id, text, capture_id, created_at) VALUES ($1, $2, $3, $4)",
        )
        .bind(id.0)
        .bind(text)
        .bind(capture.map(|c| c.0))
        .bind(to_db(at))
        .execute(&self.pool)
        .await
        .map_err(db)?;
        Ok(Preference {
            id,
            text: text.to_string(),
            capture,
            // The database keeps microseconds; hand back what it will store.
            created_at: truncate(at)?,
            active: true,
        })
    }

    /// Turns one off (`/forget`).
    async fn deactivate_preference(&self, id: PreferenceId) -> Result<(), StoreError> {
        let result = sqlx::query("UPDATE preferences SET active = FALSE WHERE id = $1")
            .bind(id.0)
            .execute(&self.pool)
            .await
            .map_err(db)?;
        if result.rows_affected() == 0 {
            return Err(StoreError::NotFound(format!("preference {id}")));
        }
        Ok(())
    }
}

#[async_trait]
impl VocabularyRepo for PgStore {
    /// Every entry, oldest first.
    async fn vocabulary(&self) -> Result<Vec<VocabularyEntry>, StoreError> {
        let rows = sqlx::query_as::<_, VocabularyRow>(
            // The vocabulary has no id; `heard` is its key and keeps the order stable.
            "SELECT heard, right_form FROM vocabulary ORDER BY created_at, heard",
        )
        .fetch_all(&self.pool)
        .await
        .map_err(db)?;
        Ok(rows
            .into_iter()
            .map(|r| VocabularyEntry {
                heard: r.heard,
                right: r.right_form,
            })
            .collect())
    }

    /// Adds an entry; the same `heard` again (any case) replaces its `right`, keeping the
    /// original `created_at`.
    async fn add_vocabulary(
        &self,
        entry: &VocabularyEntry,
        at: Timestamp,
    ) -> Result<(), StoreError> {
        sqlx::query(
            "INSERT INTO vocabulary (heard, right_form, created_at)
             VALUES ($1, $2, $3)
             ON CONFLICT (heard) DO UPDATE SET right_form = EXCLUDED.right_form",
        )
        .bind(entry.heard.to_lowercase())
        .bind(entry.right.as_str())
        .bind(to_db(at))
        .execute(&self.pool)
        .await
        .map_err(db)?;
        Ok(())
    }

    /// Removes the entry for `heard` (any case); true when a row went.
    async fn remove_vocabulary(&self, heard: &str) -> Result<bool, StoreError> {
        let result = sqlx::query("DELETE FROM vocabulary WHERE heard = $1")
            .bind(heard.to_lowercase())
            .execute(&self.pool)
            .await
            .map_err(db)?;
        Ok(result.rows_affected() > 0)
    }
}

#[async_trait]
impl ModelCallLog for PgStore {
    /// Stores one attempt; without usage the cost is `unknown` and there is no cost
    /// source. Recording the same `id` twice — the router's retry after an ambiguous
    /// failure — is a no-op: `ON CONFLICT (id) DO NOTHING` keeps a call from being
    /// counted twice.
    async fn record(&self, call: &ModelCall) -> Result<(), StoreError> {
        let (cost_kind, cost_micro_usd) = match call.usage {
            None => ("unknown", None),
            Some(Usage { cost, .. }) => match cost {
                Cost::Free => ("free", None),
                Cost::MicroUsd(micro) => (
                    "micro_usd",
                    Some(
                        i64::try_from(micro)
                            .map_err(|_| backend(format!("cost {micro} does not fit")))?,
                    ),
                ),
                Cost::Subscription => ("subscription", None),
                Cost::Unknown => ("unknown", None),
            },
        };
        sqlx::query(
            "INSERT INTO model_calls
                (id, role, provider, model, ok, error, input_tokens, output_tokens,
                 cost_kind, cost_micro_usd, cost_source, duration_ms, sensitivity, at)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14)
             ON CONFLICT (id) DO NOTHING",
        )
        .bind(call.id)
        .bind(call.role.as_str())
        .bind(call.provider.as_str())
        .bind(call.model.as_str())
        .bind(call.ok)
        .bind(call.error.as_deref())
        .bind(
            call.usage
                .as_ref()
                .and_then(|u| u.input_tokens.map(i64::from)),
        )
        .bind(
            call.usage
                .as_ref()
                .and_then(|u| u.output_tokens.map(i64::from)),
        )
        .bind(cost_kind)
        .bind(cost_micro_usd)
        .bind(call.cost_source.map(CostSource::as_str))
        .bind(i64::from(call.duration_ms))
        .bind(sensitivity_to_str(call.sensitivity))
        .bind(to_db(call.at))
        .execute(&self.pool)
        .await
        .map_err(db)?;
        Ok(())
    }
}

#[async_trait]
impl ModelCallStats for PgStore {
    /// The spend and the unpriced count of the calls at or after `since`.
    /// The spend sums the priced rows (`cost_kind = 'micro_usd'`); the counts are
    /// the calls the router could not price (`cost_source = 'unpriced'`), split by
    /// whether they answered (unpriced *responses* make the
    /// month unmeasurable; failed attempts are shown separately). The sum is
    /// `NUMERIC`, never cast to `::BIGINT` in SQL: a month of large costs could
    /// overflow it, so it travels as text and clamps to the i64 top in Rust.
    async fn call_spend(&self, since: Timestamp) -> Result<CallSpend, StoreError> {
        let (spend, unpriced, failed_unpriced): (String, i64, i64) = sqlx::query_as(
            "SELECT COALESCE(SUM(cost_micro_usd), 0)::TEXT,
                    COUNT(*) FILTER (WHERE cost_source = 'unpriced' AND ok),
                    COUNT(*) FILTER (WHERE cost_source = 'unpriced' AND NOT ok)
             FROM model_calls WHERE at >= $1",
        )
        .bind(to_db(since))
        .fetch_one(&self.pool)
        .await
        .map_err(db)?;
        Ok(CallSpend {
            micro_usd: clamp_sum(&spend),
            unpriced: u64::try_from(unpriced.max(0)).unwrap_or(u64::MAX),
            failed_unpriced: u64::try_from(failed_unpriced.max(0)).unwrap_or(u64::MAX),
        })
    }
    /// The groups in `[since, until)`, one per local day, role, provider and model
    /// (`usage.rs` holds the query).
    async fn usage(
        &self,
        since: Timestamp,
        until: Timestamp,
        tz: &TimeZone,
    ) -> Result<Vec<UsageRow>, StoreError> {
        crate::usage::usage_rows(&self.pool, since, until, tz).await
    }
}

/// A `NUMERIC` sum out of its text — micro-USD or a token count — clamped to the i64
/// top: a sum past that is reported as the top, never wrapped or refused.
/// Text that is not a number counts as the top, matching the old `::BIGINT` cast's
/// failure mode rather than panicking.
pub(crate) fn clamp_sum(numeric: &str) -> u64 {
    numeric
        .parse::<i128>()
        .map(|sum| u64::try_from(sum.max(0).min(i64::MAX as i128)).unwrap_or(u64::MAX))
        .unwrap_or(u64::MAX)
}

#[cfg(test)]
mod tests {
    use super::*;
    use letopis_core::{item::Sensitivity, model::Role};

    /// The month sum clamps to the i64 top in Rust instead of
    /// overflowing a `::BIGINT` cast; unparseable text counts as the top.
    #[test]
    fn the_month_sum_clamps_in_rust() {
        assert_eq!(clamp_sum("123"), 123);
        assert_eq!(clamp_sum("0"), 0);
        assert_eq!(clamp_sum("-5"), 0, "a negative sum clamps to zero");
        assert_eq!(clamp_sum(&i64::MAX.to_string()), i64::MAX as u64);
        assert_eq!(
            clamp_sum("99999999999999999999999999"),
            i64::MAX as u64,
            "a sum past the i64 top clamps"
        );
        assert_eq!(clamp_sum("not a number"), u64::MAX);
    }

    /// Records a call and counts the rows; skipped without a test database.
    #[tokio::test]
    async fn record_counts_rows() {
        let Some(store) = PgStore::fresh_test_db().await else {
            eprintln!("skipped: no LETOPIS_TEST_DATABASE_URL");
            return;
        };
        let call = ModelCall {
            id: uuid::Uuid::now_v7(),
            role: Role::QuickPass,
            provider: "test".into(),
            model: "test-model".into(),
            ok: true,
            error: None,
            usage: Some(Usage {
                input_tokens: Some(10),
                output_tokens: Some(5),
                cost: Cost::MicroUsd(7),
            }),
            cost_source: None,
            duration_ms: 12,
            sensitivity: Sensitivity::Normal,
            at: "2026-12-08T09:00:00Z".parse().unwrap(),
        };
        store.record(&call).await.unwrap();
        let (n,): (i64,) = sqlx::query_as::<_, (i64,)>("SELECT count(*) FROM model_calls")
            .fetch_one(&store.pool)
            .await
            .unwrap();
        assert_eq!(n, 1);
    }

    /// Recording the same call twice — the router's retry after an
    /// ambiguous failure — counts one row: the insert reuses the row id and skips
    /// the duplicate.
    #[tokio::test]
    async fn a_retried_call_counts_once() {
        let Some(store) = PgStore::fresh_test_db().await else {
            eprintln!("skipped: no LETOPIS_TEST_DATABASE_URL");
            return;
        };
        let call = ModelCall {
            id: uuid::Uuid::now_v7(),
            role: Role::QuickPass,
            provider: "test".into(),
            model: "test-model".into(),
            ok: true,
            error: None,
            usage: Some(Usage {
                input_tokens: Some(10),
                output_tokens: Some(5),
                cost: Cost::MicroUsd(7),
            }),
            cost_source: None,
            duration_ms: 12,
            sensitivity: Sensitivity::Normal,
            at: "2026-12-08T09:00:00Z".parse().unwrap(),
        };
        store.record(&call).await.unwrap();
        store.record(&call).await.unwrap(); // the retry
        let (n,): (i64,) =
            sqlx::query_as::<_, (i64,)>("SELECT count(*) FROM model_calls WHERE id = $1")
                .bind(call.id)
                .fetch_one(&store.pool)
                .await
                .unwrap();
        assert_eq!(n, 1, "the retry did not double-count the call");
    }

    /// The cost source travels with the row, and `call_spend` sums the priced
    /// calls since a moment and counts the unpriced ones (calls before the window do
    /// not count).
    #[tokio::test]
    async fn record_stores_the_cost_source_and_spend() {
        let Some(store) = PgStore::fresh_test_db().await else {
            eprintln!("skipped: no LETOPIS_TEST_DATABASE_URL");
            return;
        };
        let call = |at: &str, usage: Option<Usage>, source: Option<CostSource>| ModelCall {
            id: uuid::Uuid::now_v7(),
            role: Role::QuickPass,
            provider: "test".into(),
            model: "test-model".into(),
            ok: usage.is_some(),
            error: None,
            usage,
            cost_source: source,
            duration_ms: 12,
            sensitivity: Sensitivity::Normal,
            at: at.parse().unwrap(),
        };
        store
            .record(&call(
                "2026-12-08T09:00:00Z",
                Some(Usage {
                    input_tokens: Some(10),
                    output_tokens: Some(5),
                    cost: Cost::MicroUsd(2500),
                }),
                Some(CostSource::Litellm),
            ))
            .await
            .unwrap();
        store
            .record(&call(
                "2026-12-08T10:00:00Z",
                Some(Usage {
                    input_tokens: Some(4),
                    output_tokens: None,
                    cost: Cost::MicroUsd(1200),
                }),
                Some(CostSource::ProviderReported),
            ))
            .await
            .unwrap();
        store
            .record(&call(
                "2026-12-08T11:00:00Z",
                Some(Usage {
                    input_tokens: Some(4),
                    output_tokens: None,
                    cost: Cost::Unknown,
                }),
                Some(CostSource::Unpriced),
            ))
            .await
            .unwrap();
        // A call that reached the provider but failed: no usage,
        // so `ok = false` — counted as a failed attempt, not as an unpriced
        // response.
        store
            .record(&call(
                "2026-12-08T12:00:00Z",
                None,
                Some(CostSource::Unpriced),
            ))
            .await
            .unwrap();
        // Before the window: priced, but not counted.
        store
            .record(&call(
                "2026-11-15T09:00:00Z",
                Some(Usage {
                    input_tokens: Some(10),
                    output_tokens: None,
                    cost: Cost::MicroUsd(9999),
                }),
                Some(CostSource::Manual),
            ))
            .await
            .unwrap();

        let spend = store
            .call_spend("2026-12-01T00:00:00Z".parse().unwrap())
            .await
            .unwrap();
        assert_eq!(spend.micro_usd, 3700);
        assert_eq!(spend.unpriced, 1, "only the answered unpriced call");
        assert_eq!(spend.failed_unpriced, 1, "the failed attempt is separate");
    }

    /// A preference added with a sub-microsecond time equals the one listed back.
    #[tokio::test]
    async fn add_preference_matches_reload() {
        let Some(store) = PgStore::fresh_test_db().await else {
            eprintln!("skipped: no LETOPIS_TEST_DATABASE_URL");
            return;
        };
        let at = "2026-12-08T10:00:00.123456789Z".parse().unwrap();
        let added = store.add_preference("rule", None, at).await.unwrap();
        let listed = store.active_preferences().await.unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0], added);
    }
}
