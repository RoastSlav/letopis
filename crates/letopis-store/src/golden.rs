//! Golden cases: the corrections the user saved with "Add to tests".
//! Bookkeeping, not knowledge: never in the change log, never undone.

use async_trait::async_trait;
use jiff::Timestamp;
use letopis_core::error::StoreError;
use letopis_core::golden::{GoldenCase, NewGoldenCase};
use letopis_core::ids::GoldenCaseId;
use letopis_core::ports::GoldenRepo;

use crate::captures::{sensitivity_from_str, sensitivity_to_str};
use crate::error::{backend, db};
use crate::pool::PgStore;
use crate::time::{from_db, to_db};

/// A `golden_cases` row as sqlx reads it.
#[derive(sqlx::FromRow)]
struct GoldenRow {
    id: uuid::Uuid,
    kind: String,
    capture_text: String,
    conversation: serde_json::Value,
    items: serde_json::Value,
    expected: serde_json::Value,
    answer_note: Option<String>,
    sensitivity: String,
    source_run: Option<uuid::Uuid>,
    created_at: chrono::DateTime<chrono::Utc>,
}

impl GoldenRow {
    /// The domain type.
    fn into_case(self) -> Result<GoldenCase, StoreError> {
        Ok(GoldenCase {
            id: GoldenCaseId(self.id),
            kind: letopis_core::golden::GoldenKind::parse(&self.kind)?,
            capture_text: self.capture_text,
            conversation: serde_json::from_value(self.conversation).map_err(backend)?,
            items: serde_json::from_value(self.items).map_err(backend)?,
            expected: serde_json::from_value(self.expected).map_err(backend)?,
            answer_note: self.answer_note,
            sensitivity: sensitivity_from_str(&self.sensitivity)?,
            source_run: self.source_run.map(letopis_core::ids::RunId),
            created_at: from_db(self.created_at)?,
        })
    }
}

const GOLDEN_COLUMNS: &str = "id, kind, capture_text, conversation, items, expected, \
        answer_note, sensitivity, source_run, created_at";

#[async_trait]
impl GoldenRepo for PgStore {
    /// Adds a case, created at `at`. Invalid input is [`StoreError::Invalid`]; a
    /// second case for a run that already has one is [`StoreError::Conflict`] (the
    /// unique key on `source_run`).
    async fn add_golden(
        &self,
        case: NewGoldenCase,
        at: Timestamp,
    ) -> Result<GoldenCase, StoreError> {
        case.validate()?;
        let id = GoldenCaseId::new();
        sqlx::query(
            "INSERT INTO golden_cases (id, kind, capture_text, conversation, items, \
             expected, answer_note, sensitivity, source_run, created_at) \
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10)",
        )
        .bind(id.0)
        .bind(case.kind.as_str())
        .bind(&case.capture_text)
        .bind(serde_json::to_value(&case.conversation).map_err(backend)?)
        .bind(serde_json::to_value(&case.items).map_err(backend)?)
        .bind(serde_json::to_value(&case.expected).map_err(backend)?)
        .bind(case.answer_note.as_deref())
        .bind(sensitivity_to_str(case.sensitivity))
        .bind(case.source_run.map(|run| run.0))
        .bind(to_db(at))
        .execute(&self.pool)
        .await
        .map_err(db)?;
        Ok(GoldenCase {
            id,
            kind: case.kind,
            capture_text: case.capture_text,
            conversation: case.conversation,
            items: case.items,
            expected: case.expected,
            answer_note: case.answer_note,
            sensitivity: case.sensitivity,
            source_run: case.source_run,
            created_at: at,
        })
    }

    /// Every case, oldest first — the order and numbering `/tests` shows.
    async fn golden_cases(&self) -> Result<Vec<GoldenCase>, StoreError> {
        let sql = format!("SELECT {GOLDEN_COLUMNS} FROM golden_cases ORDER BY created_at, id");
        let rows = sqlx::query_as::<_, GoldenRow>(sqlx::AssertSqlSafe(sql))
            .fetch_all(&self.pool)
            .await
            .map_err(db)?;
        rows.into_iter().map(GoldenRow::into_case).collect()
    }

    /// How many cases there are: the count [`golden_cases`](Self::golden_cases)
    /// would return, as a number.
    async fn golden_count(&self) -> Result<u32, StoreError> {
        let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM golden_cases")
            .fetch_one(&self.pool)
            .await
            .map_err(db)?;
        u32::try_from(count).map_err(|_| backend(format!("golden case count {count} does not fit")))
    }

    /// Removes one case; an unknown id is [`StoreError::NotFound`].
    async fn remove_golden(&self, id: GoldenCaseId) -> Result<(), StoreError> {
        let result = sqlx::query("DELETE FROM golden_cases WHERE id = $1")
            .bind(id.0)
            .execute(&self.pool)
            .await
            .map_err(db)?;
        if result.rows_affected() == 0 {
            return Err(StoreError::NotFound(format!("golden case {id}")));
        }
        Ok(())
    }
}
