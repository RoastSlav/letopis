//! Migration 0041: captures an old word fix rewound to `enriched` are repaired from
//! their own rows, every change is logged in `capture_status_repairs`, and the undo
//! in the migration's comment brings them back — except a capture whose status moved
//! after the repair. Needs LETOPIS_TEST_DATABASE_URL; without it the test prints
//! "skipped" and passes.

use crate::pool::PgStore;

const MIGRATION: &str = include_str!("../migrations/0041_repair_capture_status.sql");
/// The undo from the migration's comment, run as written.
const UNDO: &str = "UPDATE captures c SET status = r.old_status \
                    FROM capture_status_repairs r \
                    WHERE r.capture_id = c.id AND c.status = r.new_status";

async fn text(store: &PgStore, sql: &'static str) -> Vec<String> {
    sqlx::query_scalar::<_, String>(sql)
        .fetch_all(&store.pool)
        .await
        .unwrap()
}

/// One capture with the given status; `imported` sets its `imported_from` marker.
/// `at` is distinct per capture, so `ORDER BY saved_at` is the seed order.
async fn seed_capture(store: &PgStore, status: &str, imported: bool, at: &str) -> uuid::Uuid {
    let id = uuid::Uuid::now_v7();
    sqlx::query(
        "INSERT INTO captures (id, source, kind, raw_text, said_at, saved_at, status, imported_from) \
         VALUES ($1, 'cli', 'text', 'seed', $2, $2, $3, $4)",
    )
    .bind(id)
    .bind(at.parse::<chrono::DateTime<chrono::Utc>>().unwrap())
    .bind(status)
    .bind(if imported { Some("old-notes.md") } else { None::<&str> })
    .execute(&store.pool)
    .await
    .unwrap();
    id
}

/// One change run of `kind` for `capture`.
async fn seed_run(store: &PgStore, kind: &str, capture: uuid::Uuid) {
    sqlx::query("INSERT INTO change_runs (id, kind, capture_id, at) VALUES ($1, $2, $3, now())")
        .bind(uuid::Uuid::now_v7())
        .bind(kind)
        .bind(capture)
        .execute(&store.pool)
        .await
        .unwrap();
}

/// One job of `kind` in `state` whose payload names `capture`.
async fn seed_job(store: &PgStore, kind: &str, state: &str, capture: uuid::Uuid) {
    sqlx::query(
        "INSERT INTO jobs (id, kind, payload, run_at, state, created_at) \
         VALUES ($1, $2, jsonb_build_object('capture', $3::text), now(), $4, now())",
    )
    .bind(uuid::Uuid::now_v7())
    .bind(kind)
    .bind(capture)
    .bind(state)
    .execute(&store.pool)
    .await
    .unwrap();
}

/// The statuses in seed order, as one string list.
async fn statuses(store: &PgStore) -> Vec<String> {
    text(store, "SELECT status FROM captures ORDER BY saved_at, id").await
}

#[tokio::test]
async fn rewound_captures_are_repaired_from_their_rows_once() {
    let Some(store) = PgStore::fresh_test_db().await else {
        eprintln!("skipped: no LETOPIS_TEST_DATABASE_URL");
        return;
    };
    // The fresh database is already migrated; seed the rows an old database has:
    // enriched captures whose own rows prove a state past it, and one still pending.
    let imported = seed_capture(&store, "enriched", true, "2026-12-20T09:00:00Z").await;
    let check_run = seed_capture(&store, "enriched", false, "2026-12-20T09:00:01Z").await;
    seed_run(&store, "check", check_run).await;
    let filing_run = seed_capture(&store, "enriched", false, "2026-12-20T09:00:02Z").await;
    seed_run(&store, "filing", filing_run).await;
    let done_job = seed_capture(&store, "enriched", false, "2026-12-20T09:00:03Z").await;
    seed_job(&store, "process_capture", "done", done_job).await;
    let check_job = seed_capture(&store, "enriched", false, "2026-12-20T09:00:04Z").await;
    seed_job(&store, "check_capture", "done", check_job).await;
    let failed_job = seed_capture(&store, "enriched", false, "2026-12-20T09:00:05Z").await;
    seed_job(&store, "process_capture", "failed", failed_job).await;
    let queued = seed_capture(&store, "enriched", false, "2026-12-20T09:00:06Z").await;
    seed_run(&store, "filing", queued).await;
    seed_job(&store, "process_capture", "queued", queued).await;
    let _bare = seed_capture(&store, "enriched", false, "2026-12-20T09:00:07Z").await;
    // The `c.status = 'enriched'` guard: a capture already past `enriched` is left
    // alone even when a row would prove a state — no repair, no log row.
    let checked_with_filing = seed_capture(&store, "checked", false, "2026-12-20T09:00:08Z").await;
    seed_run(&store, "filing", checked_with_filing).await;
    let failed_with_done_job = seed_capture(&store, "failed", false, "2026-12-20T09:00:09Z").await;
    seed_job(&store, "process_capture", "done", failed_with_done_job).await;
    // A queued `check_capture` job is neither a done check job nor a queued process
    // job: the filing run repairs this one to `filed`, with a log row.
    let queued_check_job = seed_capture(&store, "enriched", false, "2026-12-20T09:00:10Z").await;
    seed_run(&store, "filing", queued_check_job).await;
    seed_job(&store, "check_capture", "queued", queued_check_job).await;
    // A `describe_images` job proves nothing: not failed, not done — the capture
    // stays `enriched` in either state.
    let failed_describe = seed_capture(&store, "enriched", false, "2026-12-20T09:00:11Z").await;
    seed_job(&store, "describe_images", "failed", failed_describe).await;
    let done_describe = seed_capture(&store, "enriched", false, "2026-12-20T09:00:12Z").await;
    seed_job(&store, "describe_images", "done", done_describe).await;
    let _pending = seed_capture(&store, "pending", false, "2026-12-20T09:00:13Z").await;

    // Run twice: the repair is idempotent, and the log stays at the seven changes.
    for _ in 0..2 {
        sqlx::raw_sql(MIGRATION).execute(&store.pool).await.unwrap();
    }
    assert_eq!(
        statuses(&store).await,
        [
            "checked", "checked", "filed", "filed", "checked", "failed", "enriched", "enriched",
            "checked", "failed", "filed", "enriched", "enriched", "pending"
        ],
        "repaired from their own rows; the guard, the queued-job, the describe-only and the \
         bare and pending captures are left alone"
    );
    // The log's rows, not only their number: every repair came from `enriched` to
    // the state the capture's own rows prove, in seed order.
    assert_eq!(
        text(
            &store,
            "SELECT r.old_status || '>' || r.new_status FROM capture_status_repairs r \
             JOIN captures c ON c.id = r.capture_id ORDER BY c.saved_at"
        )
        .await,
        [
            "enriched>checked",
            "enriched>checked",
            "enriched>filed",
            "enriched>filed",
            "enriched>checked",
            "enriched>failed",
            "enriched>filed"
        ],
        "exactly seven log rows with their right old and new status, and the second run \
         adds none"
    );

    // One repaired capture gets a status of its own after the repair: the undo's
    // `c.status = r.new_status` keeps it, and the other six go back to `enriched`.
    sqlx::query("UPDATE captures SET status = 'failed' WHERE id = $1")
        .bind(imported)
        .execute(&store.pool)
        .await
        .unwrap();
    sqlx::raw_sql(UNDO).execute(&store.pool).await.unwrap();
    assert_eq!(
        statuses(&store).await,
        [
            "failed", "enriched", "enriched", "enriched", "enriched", "enriched", "enriched",
            "enriched", "checked", "failed", "enriched", "enriched", "enriched", "pending"
        ],
        "the undo brings the seven back to enriched, except the one changed after the \
         repair; the untouched ones keep their status"
    );
}
