//! The tests of the passive admin: the memory store behind every call, plus a store
//! wrapper that interferes right before the key delete, so the forget rules
//! are tested where they live.

use super::*;
use crate::clock::SimClock;
use jiff::Timestamp;
use jiff::tz::TimeZone;
use letopis_core::error::StoreError;
use letopis_memory::MemoryStore;

fn clock() -> SimClock {
    SimClock::at(TimeZone::UTC, "2026-12-20T10:00:00Z".parse().unwrap())
}

fn ts(text: &str) -> Timestamp {
    text.parse().unwrap()
}

fn record(kind: PassiveKind, key: &str, location: &str) -> NewPassiveRecord {
    NewPassiveRecord {
        kind,
        key: key.to_string(),
        title: format!("title {key}"),
        location: location.to_string(),
        text: format!("text of {key}"),
        at: ts("2026-12-19T10:00:00Z"),
        meta: serde_json::json!({"source": "chatgpt"}),
    }
}

/// desktop: visit + chat (chatgpt) + file; laptop: chat (discord).
async fn seed(store: &MemoryStore) {
    store
        .upsert_passive(
            "desktop",
            &[
                record(PassiveKind::Visit, "v1", "https://x/a"),
                record(PassiveKind::Chat, "c1", "chatgpt"),
                record(PassiveKind::File, "f1", "/home/notes"),
            ],
            ts("2026-12-19T12:00:00Z"),
        )
        .await
        .unwrap();
    store
        .upsert_passive(
            "laptop",
            &[record(PassiveKind::Chat, "c2", "discord")],
            ts("2026-12-19T13:00:00Z"),
        )
        .await
        .unwrap();
}

async fn by_key(store: &MemoryStore, client: &str, kind: PassiveKind, key: &str) -> PassiveRecord {
    store
        .search_passive(&PassiveQuery::default())
        .await
        .unwrap()
        .into_iter()
        .find(|r| r.client == client && r.kind == kind && r.key == key)
        .unwrap()
}

/// A store wrapper that interferes right before the key delete: with
/// `interfere_late` it inserts one new record of the same filters (a collector that
/// arrived after the rows were read), otherwise it leaves one saved key in the store,
/// so the deleted count comes up one short.
struct InterferingStore {
    inner: MemoryStore,
    interfere_late: bool,
}

#[async_trait::async_trait]
impl PassiveRepo for InterferingStore {
    async fn upsert_passive(
        &self,
        client: &str,
        records: &[NewPassiveRecord],
        at: Timestamp,
    ) -> Result<UpsertCounts, StoreError> {
        self.inner.upsert_passive(client, records, at).await
    }
    async fn search_passive(&self, query: &PassiveQuery) -> Result<Vec<PassiveRecord>, StoreError> {
        self.inner.search_passive(query).await
    }
    async fn count_passive(
        &self,
        client: &str,
        kind: Option<PassiveKind>,
        location: Option<&str>,
    ) -> Result<u64, StoreError> {
        self.inner.count_passive(client, kind, location).await
    }
    async fn delete_passive(
        &self,
        client: &str,
        kind: Option<PassiveKind>,
        location: Option<&str>,
    ) -> Result<u64, StoreError> {
        self.inner.delete_passive(client, kind, location).await
    }
    async fn delete_passive_keys(
        &self,
        client: &str,
        keys: &[(PassiveKind, String)],
    ) -> Result<u64, StoreError> {
        if self.interfere_late {
            self.inner
                .upsert_passive(
                    "desktop",
                    &[record(PassiveKind::Chat, "late", "chatgpt")],
                    ts("2026-12-19T12:00:00Z"),
                )
                .await?;
            self.inner.delete_passive_keys(client, keys).await
        } else {
            // One saved key stays in the store: the deleted count comes up one short.
            let one_short = &keys[..keys.len().saturating_sub(1)];
            self.inner.delete_passive_keys(client, one_short).await
        }
    }
    async fn passive_stats(&self) -> Result<PassiveStats, StoreError> {
        self.inner.passive_stats().await
    }
}

/// Without `--yes`: the count reports and nothing is written or deleted.
#[tokio::test]
async fn forget_without_yes_counts_and_deletes_nothing() {
    let (store, clock) = (MemoryStore::new(), clock());
    seed(&store).await;
    let dir = tempfile::tempdir().unwrap();
    let outcome = forget(
        &store,
        &clock,
        &dir.path().join(FORGOTTEN_DIR),
        "desktop",
        Some(PassiveKind::Chat),
        Some("chatgpt"),
        false,
    )
    .await
    .unwrap();
    assert_eq!(
        outcome,
        ForgetOutcome {
            matched: 1,
            file: None,
            deleted: 0
        }
    );
    assert_eq!(store.count_passive("desktop", None, None).await.unwrap(), 3);
    assert!(!dir.path().join(FORGOTTEN_DIR).exists());
}

/// With `--yes`: the matching rows go to the clock-stamped jsonl first, then only
/// they are deleted.
#[tokio::test]
async fn forget_with_yes_writes_only_the_matching_rows_then_deletes_them() {
    let (store, clock) = (MemoryStore::new(), clock());
    seed(&store).await;
    let dir = tempfile::tempdir().unwrap();
    let forgotten = dir.path().join(FORGOTTEN_DIR);
    let outcome = forget(
        &store,
        &clock,
        &forgotten,
        "desktop",
        Some(PassiveKind::Chat),
        Some("chatgpt"),
        true,
    )
    .await
    .unwrap();
    assert_eq!(outcome.matched, 1);
    assert_eq!(outcome.deleted, 1);
    let file = outcome.file.clone().unwrap();
    assert_eq!(file.parent(), Some(forgotten.as_path()));
    assert_eq!(file.file_name().unwrap(), "2026-12-20T10:00:00Z.jsonl");
    let text = std::fs::read_to_string(&file).unwrap();
    assert_eq!(text.lines().count(), 1);
    let row: PassiveRecord = serde_json::from_str(text.lines().next().unwrap()).unwrap();
    assert_eq!(row.key, "c1");
    assert_eq!(row.location, "chatgpt");
    // Only the chat record of desktop went; the visit, file and laptop stay.
    assert_eq!(store.count_passive("desktop", None, None).await.unwrap(), 2);
    assert_eq!(
        store
            .count_passive("desktop", Some(PassiveKind::Chat), None)
            .await
            .unwrap(),
        0
    );
    assert_eq!(store.count_passive("laptop", None, None).await.unwrap(), 1);
}

/// A record inserted after the rows were read survives: the delete names exactly the
/// saved rows' keys.
#[tokio::test]
async fn forget_deletes_exactly_what_it_saved() {
    let store = InterferingStore {
        inner: MemoryStore::new(),
        interfere_late: true,
    };
    seed(&store.inner).await;
    let clock = clock();
    let dir = tempfile::tempdir().unwrap();
    let outcome = forget(
        &store,
        &clock,
        &dir.path().join(FORGOTTEN_DIR),
        "desktop",
        Some(PassiveKind::Chat),
        Some("chatgpt"),
        true,
    )
    .await
    .unwrap();
    assert_eq!(outcome.deleted, 1);
    // The late record stayed; only the saved one went.
    assert_eq!(
        store
            .inner
            .count_passive("desktop", Some(PassiveKind::Chat), Some("chatgpt"))
            .await
            .unwrap(),
        1
    );
    let late = by_key(&store.inner, "desktop", PassiveKind::Chat, "late").await;
    assert_eq!(late.text, "text of late");
    // The file holds exactly the saved row.
    let text = std::fs::read_to_string(outcome.file.unwrap()).unwrap();
    assert_eq!(text.lines().count(), 1);
    let saved: PassiveRecord = serde_json::from_str(text.lines().next().unwrap()).unwrap();
    assert_eq!(saved.key, "c1");
}

/// A deleted count short of the saved count is an error naming both counts and the
/// file, which still holds every saved row.
#[tokio::test]
async fn forget_fails_when_the_deleted_count_is_short() {
    let store = InterferingStore {
        inner: MemoryStore::new(),
        interfere_late: false,
    };
    seed(&store.inner).await;
    let clock = clock();
    let dir = tempfile::tempdir().unwrap();
    let forgotten = dir.path().join(FORGOTTEN_DIR);
    let err = forget(&store, &clock, &forgotten, "desktop", None, None, true)
        .await
        .unwrap_err();
    let text = err.to_string();
    assert!(text.contains("2 of the 3 saved rows"), "{text}");
    let file = std::fs::read_dir(&forgotten)
        .unwrap()
        .map(|e| e.unwrap().path())
        .next()
        .unwrap();
    assert!(text.contains(&file.display().to_string()), "{text}");
    // The file still holds every saved row; the one key that stayed is still there.
    let content = std::fs::read_to_string(&file).unwrap();
    assert_eq!(content.lines().count(), 3);
    assert_eq!(
        store
            .inner
            .count_passive("desktop", None, None)
            .await
            .unwrap(),
        1
    );
}

/// A blocked forget dir — a file where the folder must be — is an error: every row
/// stays in the store and nothing is written under the final name.
#[tokio::test]
async fn a_blocked_forget_dir_leaves_nothing_written() {
    let (store, clock) = (MemoryStore::new(), clock());
    seed(&store).await;
    let dir = tempfile::tempdir().unwrap();
    let blocked = dir.path().join(FORGOTTEN_DIR);
    std::fs::write(&blocked, "not a directory").unwrap();
    let err = forget(&store, &clock, &blocked, "desktop", None, None, true)
        .await
        .unwrap_err();
    assert!(err.to_string().contains("cannot create"), "{err}");
    // Every row is still in the store.
    assert_eq!(store.count_passive("desktop", None, None).await.unwrap(), 3);
    assert_eq!(store.count_passive("laptop", None, None).await.unwrap(), 1);
    // No .jsonl or .tmp left anywhere in the temp dir.
    let names: Vec<String> = std::fs::read_dir(&dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().to_string())
        .collect();
    assert!(
        names
            .iter()
            .all(|name| !name.ends_with(".jsonl") && !name.ends_with(".tmp")),
        "{names:?}"
    );
}

/// Every saved row ends up in the file and every one of them is gone.
#[tokio::test]
async fn forget_saves_every_row_it_deletes() {
    let (store, clock) = (MemoryStore::new(), clock());
    let records: Vec<NewPassiveRecord> = (0..60)
        .map(|n| record(PassiveKind::Chat, &format!("c{n}"), "chatgpt"))
        .collect();
    store
        .upsert_passive("desktop", &records, ts("2026-12-19T12:00:00Z"))
        .await
        .unwrap();
    let dir = tempfile::tempdir().unwrap();
    let outcome = forget(
        &store,
        &clock,
        &dir.path().join(FORGOTTEN_DIR),
        "desktop",
        Some(PassiveKind::Chat),
        None,
        true,
    )
    .await
    .unwrap();
    assert_eq!(outcome.deleted, 60);
    let content = std::fs::read_to_string(outcome.file.unwrap()).unwrap();
    let lines: Vec<&str> = content.lines().collect();
    assert_eq!(lines.len(), 60);
    let mut keys: Vec<String> = Vec::new();
    for line in &lines {
        let row: PassiveRecord = serde_json::from_str(line).unwrap();
        keys.push(row.key);
    }
    keys.sort();
    keys.dedup();
    assert_eq!(keys.len(), 60);
    assert_eq!(store.count_passive("desktop", None, None).await.unwrap(), 0);
}

/// Running `restore` twice: the second run reports every record unchanged.
#[tokio::test]
async fn restore_twice_reports_every_record_unchanged() {
    let (store, clock) = (MemoryStore::new(), clock());
    seed(&store).await;
    let dir = tempfile::tempdir().unwrap();
    let outcome = forget(
        &store,
        &clock,
        &dir.path().join(FORGOTTEN_DIR),
        "desktop",
        None,
        None,
        true,
    )
    .await
    .unwrap();
    let file = outcome.file.unwrap();
    let first = restore(&store, &clock, &file).await.unwrap();
    assert_eq!(first.rows, 3);
    assert_eq!(first.counts.inserted, 3);
    let second = restore(&store, &clock, &file).await.unwrap();
    assert_eq!(second.rows, 3);
    assert_eq!(second.counts.inserted, 0);
    assert_eq!(second.counts.updated, 0);
    assert_eq!(second.counts.unchanged, 3);
}

/// With `--yes` and nothing matching: no file, no deletion.
#[tokio::test]
async fn forget_with_nothing_matching_writes_no_file() {
    let (store, clock) = (MemoryStore::new(), clock());
    seed(&store).await;
    let dir = tempfile::tempdir().unwrap();
    let forgotten = dir.path().join(FORGOTTEN_DIR);
    let outcome = forget(&store, &clock, &forgotten, "nobody", None, None, true)
        .await
        .unwrap();
    assert_eq!(
        outcome,
        ForgetOutcome {
            matched: 0,
            file: None,
            deleted: 0
        }
    );
    assert!(!forgotten.exists());
    assert_eq!(store.count_passive("desktop", None, None).await.unwrap(), 3);
}

/// `restore` upserts the rows back with their own `at`, so the record is as it was.
#[tokio::test]
async fn restore_puts_the_forgotten_rows_back() {
    let (store, clock) = (MemoryStore::new(), clock());
    seed(&store).await;
    let before = by_key(&store, "desktop", PassiveKind::Chat, "c1").await;
    let dir = tempfile::tempdir().unwrap();
    let outcome = forget(
        &store,
        &clock,
        &dir.path().join(FORGOTTEN_DIR),
        "desktop",
        Some(PassiveKind::Chat),
        Some("chatgpt"),
        true,
    )
    .await
    .unwrap();
    assert_eq!(store.count_passive("desktop", None, None).await.unwrap(), 2);
    let restored = restore(&store, &clock, &outcome.file.unwrap())
        .await
        .unwrap();
    assert_eq!(restored.rows, 1);
    assert_eq!(restored.counts.inserted, 1);
    let after = by_key(&store, "desktop", PassiveKind::Chat, "c1").await;
    assert_eq!(after.kind, before.kind);
    assert_eq!(after.key, before.key);
    assert_eq!(after.title, before.title);
    assert_eq!(after.location, before.location);
    assert_eq!(after.text, before.text);
    assert_eq!(after.at, before.at);
    assert_eq!(after.meta, before.meta);
    assert_eq!(store.count_passive("desktop", None, None).await.unwrap(), 3);
}

/// A line that is not a record is refused, naming the line, and nothing is written.
#[tokio::test]
async fn restore_refuses_a_line_that_is_not_a_record() {
    let (store, clock) = (MemoryStore::new(), clock());
    seed(&store).await;
    let dir = tempfile::tempdir().unwrap();
    let outcome = forget(
        &store,
        &clock,
        &dir.path().join(FORGOTTEN_DIR),
        "desktop",
        None,
        None,
        true,
    )
    .await
    .unwrap();
    let path = dir.path().join("broken.jsonl");
    let good = std::fs::read_to_string(outcome.file.unwrap()).unwrap();
    std::fs::write(&path, format!("{good}not a record\n")).unwrap();
    let err = restore(&store, &clock, &path).await.unwrap_err();
    assert!(err.to_string().contains("line 4"), "{err}");
    // The valid line before it was not put back either.
    assert_eq!(store.count_passive("desktop", None, None).await.unwrap(), 0);
}

/// `stats`: the store's totals plus the count per client and kind, sorted.
#[tokio::test]
async fn stats_totals_and_per_client_kind_counts() {
    let store = MemoryStore::new();
    let empty = stats(&store).await.unwrap();
    assert_eq!(empty.stats.count, 0);
    assert_eq!(empty.stats.last, None);
    assert!(empty.per_client_kind.is_empty());
    seed(&store).await;
    let report = stats(&store).await.unwrap();
    assert_eq!(report.stats.count, 4);
    assert_eq!(
        report.stats.last,
        Some(("laptop".to_string(), ts("2026-12-19T13:00:00Z")))
    );
    assert_eq!(
        report.per_client_kind,
        BTreeMap::from([
            (("desktop".to_string(), "visit"), 1),
            (("desktop".to_string(), "chat"), 1),
            (("desktop".to_string(), "file"), 1),
            (("laptop".to_string(), "chat"), 1),
        ])
    );
}
