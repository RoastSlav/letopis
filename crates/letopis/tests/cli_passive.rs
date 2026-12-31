//! `letopis passive` stats/forget/restore against a fresh database: forget
//! without `--yes` deletes nothing, with it deletes only the matching records and
//! writes them to a file, `restore` puts them back, `stats` prints the counts.
//! Skipped without `LETOPIS_TEST_DATABASE_URL`.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "test code fails loudly on broken preconditions"
)]
#![allow(
    clippy::print_stderr,
    reason = "the skip note goes to stderr; there is no logging subscriber in a test binary"
)]

#[path = "../../letopis-hub/tests/common/mod.rs"]
mod common;

use std::path::PathBuf;
use std::process::{Command, Output};

use common::TestDatabase;
use letopis_core::passive::{NewPassiveRecord, PassiveKind, PassiveQuery};
use letopis_core::ports::PassiveRepo;
use letopis_store::PgStore;

fn file_text(database_url: &str, data_dir: &str) -> String {
    format!(
        r#"
[general]
time_zone = "Europe/Sofia"
data_dir = "{data_dir}"

[database]
url = "{database_url}"

[discord]
token = "tok"
owner_id = 42

[providers.qwen]
kind = "openai"
base_url = "http://127.0.0.1:9/v1"
model = "m"
vision = true

[providers.codex]
kind = "codex"
binary = "codex"

[vault]
dir = "/data/vault"

[speech]
url = "http://127.0.0.1:9/v1/audio/transcriptions"
model = "whisper"

[reasoning]

[roles]
quick_pass = ["qwen"]
check = ["qwen"]
chat = ["qwen"]
vision = ["qwen"]
tidy = ["qwen"]

[schedule]
morning = "08:30"
evening_review = "19:00"
"#
    )
}

struct Fixture {
    _database: TestDatabase,
    _dir: tempfile::TempDir,
    path: PathBuf,
    store: PgStore,
}

async fn fixture() -> Option<Fixture> {
    let Ok(server_url) = std::env::var("LETOPIS_TEST_DATABASE_URL") else {
        eprintln!("skipped: LETOPIS_TEST_DATABASE_URL is not set");
        return None;
    };
    let database = TestDatabase::create(&server_url).await;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("letopis.toml");
    std::fs::write(
        &path,
        file_text(&database.url(), &dir.path().display().to_string()),
    )
    .unwrap();
    let store = PgStore::connect(&database.url()).await.unwrap();
    Some(Fixture {
        _database: database,
        _dir: dir,
        path,
        store,
    })
}

#[allow(
    clippy::disallowed_methods,
    reason = "the test runs the built binary itself; R3 is about the product code spawning processes"
)]
/// Runs `letopis --config <file> <args>`; the blocking spawn stays off the async threads.
async fn letopis(path: PathBuf, args: &[&str]) -> Output {
    let args: Vec<String> = args.iter().map(|s| s.to_string()).collect();
    tokio::task::spawn_blocking(move || {
        Command::new(env!("CARGO_BIN_EXE_letopis"))
            .arg("--config")
            .arg(path)
            .args(args)
            .env_remove("LETOPIS_CONFIG")
            .output()
            .unwrap()
    })
    .await
    .unwrap()
}

fn out(o: &Output) -> String {
    String::from_utf8_lossy(&o.stdout).to_string()
}

fn err(o: &Output) -> String {
    String::from_utf8_lossy(&o.stderr).to_string()
}

fn rec(kind: PassiveKind, key: &str, location: &str) -> NewPassiveRecord {
    NewPassiveRecord {
        kind,
        key: key.to_string(),
        title: format!("title {key}"),
        location: location.to_string(),
        text: format!("text of {key}"),
        at: "2026-12-19T10:00:00Z".parse().unwrap(),
        meta: serde_json::json!({"source": "test"}),
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn passive_forget_needs_yes_and_restore_puts_the_rows_back() {
    let Some(f) = fixture().await else { return };
    let at = "2026-12-19T10:00:00Z".parse().unwrap();
    f.store
        .upsert_passive(
            "desktop",
            &[
                rec(PassiveKind::Visit, "v1", "https://x/a"),
                rec(PassiveKind::Chat, "c1", "chatgpt"),
                rec(PassiveKind::File, "f1", "/home/notes"),
            ],
            at,
        )
        .await
        .unwrap();
    f.store
        .upsert_passive("laptop", &[rec(PassiveKind::Chat, "c2", "discord")], at)
        .await
        .unwrap();

    // Without `--yes`: the count prints and nothing goes.
    let asked = letopis(
        f.path.clone(),
        &["passive", "forget", "--client", "desktop", "--kind", "chat"],
    )
    .await;
    assert!(asked.status.success(), "{}", err(&asked));
    let text = out(&asked);
    assert!(
        text.contains("1 record of desktop kind=chat would go"),
        "{text}"
    );
    assert_eq!(
        f.store
            .count_passive("desktop", Some(PassiveKind::Chat), None)
            .await
            .unwrap(),
        1
    );

    // With `--yes`: only the matching records go, and the rows are written to the
    // forgotten folder first.
    let done = letopis(
        f.path.clone(),
        &[
            "passive", "forget", "--client", "desktop", "--kind", "chat", "--yes",
        ],
    )
    .await;
    assert!(done.status.success(), "{}", err(&done));
    let text = out(&done);
    assert!(
        text.contains("forgot 1 record of desktop kind=chat"),
        "{text}"
    );
    assert_eq!(
        f.store
            .count_passive("desktop", Some(PassiveKind::Chat), None)
            .await
            .unwrap(),
        0
    );
    assert_eq!(
        f.store.count_passive("desktop", None, None).await.unwrap(),
        2
    );
    assert_eq!(
        f.store.count_passive("laptop", None, None).await.unwrap(),
        1
    );
    let folder = f._dir.path().join("passive-forgotten");
    let files: Vec<PathBuf> = std::fs::read_dir(&folder)
        .unwrap()
        .map(|e| e.unwrap().path())
        .collect();
    assert_eq!(files.len(), 1);
    let file = &files[0];
    assert!(text.contains(&file.display().to_string()), "{text}");
    let content = std::fs::read_to_string(file).unwrap();
    let lines: Vec<&str> = content.lines().collect();
    assert_eq!(lines.len(), 1);
    let row: serde_json::Value = serde_json::from_str(lines[0]).unwrap();
    assert_eq!(row["key"], "c1");
    assert_eq!(row["location"], "chatgpt");

    // `stats` prints the counts per client and kind.
    let stats = letopis(f.path.clone(), &["passive", "stats"]).await;
    assert!(stats.status.success(), "{}", err(&stats));
    let text = out(&stats);
    assert!(text.contains("total: 3"), "{text}");
    assert!(text.contains("desktop: file=1 visit=1"), "{text}");
    assert!(text.contains("laptop: chat=1"), "{text}");

    // `restore` puts the forgotten record back, as it was.
    let restored = letopis(
        f.path.clone(),
        &["passive", "restore", &file.display().to_string()],
    )
    .await;
    assert!(restored.status.success(), "{}", err(&restored));
    let text = out(&restored);
    assert!(text.contains("restored 1 record (inserted 1"), "{text}");
    let found = f
        .store
        .search_passive(&PassiveQuery::default())
        .await
        .unwrap()
        .into_iter()
        .find(|r| r.key == "c1")
        .unwrap();
    assert_eq!(found.client, "desktop");
    assert_eq!(found.kind, PassiveKind::Chat);
    assert_eq!(found.location, "chatgpt");
    assert_eq!(found.title, "title c1");
    assert_eq!(found.text, "text of c1");
    assert_eq!(found.at, at);
    assert_eq!(
        f.store.count_passive("desktop", None, None).await.unwrap(),
        3
    );
}
