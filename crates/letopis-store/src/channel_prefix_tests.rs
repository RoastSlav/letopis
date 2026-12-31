//! Migration 0029: bare numeric channels become `discord:<id>` in captures, turns and queued
//! jobs, and running the statements again changes nothing. Needs LETOPIS_TEST_DATABASE_URL;
//! without it the test prints "skipped" and passes.

use crate::pool::PgStore;

const MIGRATION: &str = include_str!("../migrations/0029_channel_prefix.sql");

async fn text(store: &PgStore, sql: &'static str) -> Vec<String> {
    sqlx::query_scalar::<_, String>(sql)
        .fetch_all(&store.pool)
        .await
        .unwrap()
}

#[tokio::test]
async fn bare_channels_read_back_prefixed_and_the_migration_is_idempotent() {
    let Some(store) = PgStore::fresh_test_db().await else {
        eprintln!("skipped: no LETOPIS_TEST_DATABASE_URL");
        return;
    };
    // The fresh database is already migrated; put bare rows in, as an old database has them.
    let capture = uuid::Uuid::now_v7();
    sqlx::query(
        "INSERT INTO captures (id, source, kind, said_at, saved_at, channel) VALUES \
         ($1, 'discord', 'text', now(), now(), '5001')",
    )
    .bind(capture)
    .execute(&store.pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO captures (id, source, kind, said_at, saved_at, channel) VALUES \
         ($1, 'cli', 'text', now(), now(), NULL), ($2, 'import', 'text', now(), now(), 'api:hermes:s1')",
    )
    .bind(uuid::Uuid::now_v7())
    .bind(uuid::Uuid::now_v7())
    .execute(&store.pool)
    .await
    .unwrap();
    for channel in ["5001", "cli", "api:hermes:s1", "eval"] {
        sqlx::query(
            "INSERT INTO turns (id, channel, speaker, text, at) VALUES ($1, $2, 'user', 't', now())",
        )
        .bind(uuid::Uuid::now_v7())
        .bind(channel)
        .execute(&store.pool)
        .await
        .unwrap();
    }
    let job = |state: &str, channel: &str| {
        let payload = serde_json::json!({
            "capture": uuid::Uuid::now_v7(),
            "source": { "channel": channel, "id": "1" },
        });
        (state.to_string(), payload)
    };
    let check = |state: &str, channel: &str| {
        let payload = serde_json::json!({
            "capture": uuid::Uuid::now_v7(),
            "receipt": { "message": { "channel": channel, "id": "1" }, "text": "r" },
        });
        (state.to_string(), payload)
    };
    for (state, payload) in [
        check("queued", "5001"),
        check("done", "5001"),
        check("queued", "api:x:y"),
        job("queued", "5001"),
        job("done", "5001"),
        job("queued", "api:x:y"),
    ] {
        sqlx::query(
            "INSERT INTO jobs (id, kind, payload, run_at, state, created_at) \
             VALUES ($1, 'process', $2, now(), $3, now())",
        )
        .bind(uuid::Uuid::now_v7())
        .bind(payload)
        .bind(state)
        .execute(&store.pool)
        .await
        .unwrap();
    }

    for _ in 0..2 {
        sqlx::raw_sql(MIGRATION).execute(&store.pool).await.unwrap();
        assert_eq!(
            text(&store, "SELECT channel FROM captures WHERE id IS NOT NULL AND channel IS NOT NULL ORDER BY channel").await,
            ["api:hermes:s1", "discord:5001"]
        );
        assert_eq!(
            text(&store, "SELECT channel FROM turns ORDER BY channel").await,
            ["api:hermes:s1", "cli", "discord:5001", "eval"]
        );
        assert_eq!(
            text(
                &store,
                "SELECT state || ' ' || (payload->'receipt'->'message'->>'channel') FROM jobs \
                 WHERE payload ? 'receipt' ORDER BY 1"
            )
            .await,
            ["done 5001", "queued api:x:y", "queued discord:5001"],
            "only queued check jobs are rewritten"
        );
        assert_eq!(
            text(
                &store,
                "SELECT state || ' ' || (payload->'source'->>'channel') FROM jobs WHERE payload ? 'source' ORDER BY 1"
            )
            .await,
            ["done 5001", "queued api:x:y", "queued discord:5001"],
            "only queued jobs are rewritten"
        );
    }
}
