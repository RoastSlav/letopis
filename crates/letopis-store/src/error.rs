//! Mapping backend failures to [`StoreError`].

use letopis_core::error::StoreError;
use std::fmt::Display;

/// Any backend message as [`StoreError::Backend`].
pub(crate) fn backend(e: impl Display) -> StoreError {
    StoreError::Backend(e.to_string())
}

/// A database failure: a row that must exist and does not becomes [`StoreError::NotFound`],
/// a unique violation (SQLSTATE 23505) becomes [`StoreError::Conflict`], everything else
/// [`StoreError::Backend`].
pub(crate) fn db(e: sqlx::Error) -> StoreError {
    match e {
        sqlx::Error::RowNotFound => StoreError::NotFound("the row does not exist".into()),
        sqlx::Error::Database(err) => database_error(err.as_ref()),
        other => backend(other),
    }
}

/// A backend database error: the unique-violation SQLSTATE becomes
/// [`StoreError::Conflict`] — the caller repairs or gives up, it does not retry the job
/// (a retry would re-run the model call against the same clash). Everything else, including
/// a backend that reports no code at all, stays [`StoreError::Backend`].
fn database_error(err: &dyn sqlx::error::DatabaseError) -> StoreError {
    if err.code().as_deref() == Some("23505") {
        StoreError::Conflict(err.message().to_string())
    } else {
        backend(err.message())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A stand-in for a backend error: the real types are private, but the mapping only
    /// ever looks at `code()` and `message()`.
    #[derive(Debug)]
    struct FakeDbError {
        message: String,
        code: Option<String>,
    }

    impl Display for FakeDbError {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str(&self.message)
        }
    }

    impl std::error::Error for FakeDbError {}

    impl sqlx::error::DatabaseError for FakeDbError {
        fn message(&self) -> &str {
            &self.message
        }
        fn code(&self) -> Option<std::borrow::Cow<'_, str>> {
            self.code.as_deref().map(std::borrow::Cow::Borrowed)
        }
        fn kind(&self) -> sqlx::error::ErrorKind {
            if self.code.as_deref() == Some("23505") {
                sqlx::error::ErrorKind::UniqueViolation
            } else {
                sqlx::error::ErrorKind::Other
            }
        }
        fn as_error(&self) -> &(dyn std::error::Error + Send + Sync + 'static) {
            self
        }
        fn as_error_mut(&mut self) -> &mut (dyn std::error::Error + Send + Sync + 'static) {
            self
        }
        fn into_error(self: Box<Self>) -> Box<dyn std::error::Error + Send + Sync + 'static> {
            self
        }
    }

    #[test]
    fn a_unique_violation_maps_to_conflict() {
        let err = FakeDbError {
            message: "duplicate key value violates unique constraint".into(),
            code: Some("23505".into()),
        };
        match database_error(&err) {
            StoreError::Conflict(msg) => assert!(msg.contains("duplicate key")),
            other => panic!("expected Conflict, got {other:?}"),
        }
    }

    #[test]
    fn any_other_database_error_maps_to_backend() {
        let err = FakeDbError {
            message: "insert with foreign key violated".into(),
            code: Some("23503".into()),
        };
        assert!(matches!(database_error(&err), StoreError::Backend(_)));
        let no_code = FakeDbError {
            message: "something went wrong".into(),
            code: None,
        };
        assert!(matches!(database_error(&no_code), StoreError::Backend(_)));
    }
}
