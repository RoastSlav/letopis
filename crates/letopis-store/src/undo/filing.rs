//! The filing target: which rows a `Filing` undo takes and in which order.
//! The rows are every change row (`undoes_change` empty) with `undone_at` empty of
//! every automatic run of the filing run's capture — a check the user already undid
//! is left alone, one they redid is taken. The undo run's `op_index` gives each source
//! run its own block, so undoing the undo replays the blocks oldest first, the order
//! that built them.

use letopis_core::{change::RunKind, error::StoreError, ids::RunId};
use sqlx::PgConnection;

use super::TargetRow;

/// The rows the filing undo takes, newest first: by the row's run `(at, id)`, then
/// `op_index`, both descending. A filing run the log does not hold, or one with no
/// capture, is a Conflict — there is nothing the filing's follow-ups can name.
pub(super) async fn rows(tx: &mut PgConnection, run: RunId) -> Result<Vec<TargetRow>, StoreError> {
    // A NULL `capture_id` decodes as `None`, not as a decode error: the row is held,
    // its capture is not.
    let capture: Option<uuid::Uuid> = sqlx::query_scalar::<_, Option<uuid::Uuid>>(
        "SELECT capture_id FROM change_runs WHERE id = $1",
    )
    .bind(run.0)
    .fetch_optional(&mut *tx)
    .await
    .map_err(crate::error::db)?
    .flatten();
    let Some(capture) = capture else {
        return Err(StoreError::Conflict("nothing left to undo".into()));
    };
    let kinds: Vec<&str> = RunKind::ALL
        .into_iter()
        .filter(|kind| kind.is_automatic())
        .map(RunKind::as_str)
        .collect();
    let sql = "SELECT cl.id, cl.run_id, r.kind, r.capture_id, cl.op_index, cl.item_id,
                    cl.collection_id, cl.page_id, cl.op, cl.before, cl.at, cl.undone_at,
                    cl.undoes_change
             FROM change_log cl JOIN change_runs r ON r.id = cl.run_id
             WHERE r.capture_id = $1
               AND r.kind = ANY($2)
               AND cl.undoes_change IS NULL
               AND cl.undone_at IS NULL
             ORDER BY r.at DESC, r.id DESC, cl.op_index DESC";
    let rows = sqlx::query_as::<_, TargetRow>(sqlx::AssertSqlSafe(sql.to_string()))
        .bind(capture)
        .bind(&kinds)
        .fetch_all(&mut *tx)
        .await
        .map_err(crate::error::db)?;
    Ok(rows)
}

/// The undo run's `op_index` per row, in `rows`' order: each source run gets its own
/// block, bases assigned to the source runs from oldest to newest, each the previous
/// base plus the previous max op_index, plus one — so undoing the undo run replays the
/// oldest run's rows first, the order that built them. `rows` come newest run first,
/// op_index descending within a run ([`rows`] orders them so).
pub(super) fn op_indexes(rows: &[TargetRow]) -> Vec<i32> {
    let mut out = vec![0; rows.len()];
    let mut base: i32 = 0;
    let mut end = rows.len();
    while end > 0 {
        // The oldest run not yet shifted: the rows from its start down to `end`.
        let start = rows[..end]
            .iter()
            .rposition(|row| row.run_id != rows[end - 1].run_id)
            .map_or(0, |pos| pos + 1);
        let max = rows[start..end]
            .iter()
            .map(|row| row.op_index)
            .max()
            .unwrap_or(0);
        for (slot, row) in out[start..end].iter_mut().zip(&rows[start..end]) {
            *slot = row.op_index + base;
        }
        base += max + 1;
        end = start;
    }
    out
}
