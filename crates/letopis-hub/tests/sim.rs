//! The sim runner's tests: the script's steps over an in-memory store, scripted
//! models, a moved clock and the recording chat — the whole daily loop without a
//! database and without a real model.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "test code fails loudly on broken preconditions; R6's ban is for library code"
)]
#![allow(
    clippy::print_stderr,
    reason = "the skip notes go to stderr; there is no logging subscriber in a test binary"
)]

mod common;

use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use common::TestDatabase;
use jiff::SignedDuration;
use jiff::Timestamp;
use jiff::civil::Time;
use jiff::tz::TimeZone;
use letopis_config::{Dreaming, Schedule};
use letopis_core::capture::{CaptureKind, FileRef};
use letopis_core::change::{ChangeOp, ChangeSet, ItemDraft, ItemRef, RunKind};
use letopis_core::chat::{ChannelRef, Outbound};
use letopis_core::error::{FetchError, FileError, ModelError};
use letopis_core::item::{Item, ItemKind, Sensitivity};
use letopis_core::job::{Job, JobKind, NewJob};
use letopis_core::model::{ModelRequest, Role, TranscribeHint};
use letopis_core::pages::KnowledgePage;
use letopis_core::ports::{
    CaptureRepo, ChatGateway, FileStore, ItemQuery, ItemRead, JobQueue, KnowledgeWrite, LinkInfo,
    Models, PageFetcher, ProposalRepo, Transcriber,
};
use letopis_core::proposal::{NewProposal, ProposalKind, ProposalState};
use letopis_core::web_page::Page;
use letopis_engine::check::CheckCapture;
use letopis_engine::deps::Deps;
use letopis_engine::morning::Morning;
use letopis_engine::process::ProcessCapture;
use letopis_engine::proposals::ProposalCardJob;
use letopis_engine::tidy::Tidy;
use letopis_engine::vault_export::{ExportVault, NoteRenderer, PageNoteRenderer};
use letopis_engine::worker::{JobFailure, JobHandler};
use letopis_hub::sim::{
    FaultWhat, Faults, FaultyModels, PressRecord, Report, Sim, SimError, build, check_database,
    parse_script, run_script, wrap,
};
use letopis_hub::{Kind, RecordingChat, SimClock};
use letopis_testkit::filing::{FilingItem, FilingReply};
use letopis_testkit::{FakeClock, MemoryStore, ScriptedModels, fixtures};
use letopis_vault::DirVaultWriter;
use serde_json::json;
use sha2::Digest;

/// An in-memory file store: bytes by SHA-256, as the real one addresses them.
#[derive(Default)]
struct MemoryFiles {
    map: Mutex<HashMap<String, Vec<u8>>>,
}

#[async_trait]
impl FileStore for MemoryFiles {
    async fn put(
        &self,
        bytes: &[u8],
        mime: &str,
        name: Option<&str>,
    ) -> Result<FileRef, FileError> {
        let sha = hex::encode(sha2::Sha256::digest(bytes));
        self.map.lock().unwrap().insert(sha.clone(), bytes.to_vec());
        Ok(FileRef {
            sha256: sha,
            mime: mime.to_string(),
            name: name.map(str::to_string),
            bytes: bytes.len() as u64,
            duration_secs: None,
        })
    }

    async fn get(&self, sha256: &str) -> Result<Vec<u8>, FileError> {
        self.map
            .lock()
            .unwrap()
            .get(sha256)
            .cloned()
            .ok_or_else(|| FileError::NotFound(sha256.to_string()))
    }
}

/// A transcriber with one scripted transcript: every voice note hears the same words.
struct ScriptedTranscriber(String);

#[async_trait]
impl Transcriber for ScriptedTranscriber {
    async fn transcribe(
        &self,
        _audio: &[u8],
        _mime: &str,
        _hint: &TranscribeHint,
    ) -> Result<String, ModelError> {
        Ok(self.0.clone())
    }
}

/// A page fetcher that refuses everything: the test texts carry no URLs.
struct NoFetch;

#[async_trait]
impl PageFetcher for NoFetch {
    async fn fetch(&self, url: &str) -> Result<Page, FetchError> {
        Err(FetchError::Network {
            message: format!("the sim test never fetches {url}"),
        })
    }
}

/// The example schedule: morning 08:30, evening review 19:00.
fn schedule() -> Schedule {
    Schedule {
        morning: Time::new(8, 30, 0, 0).unwrap(),
        morning_on_first_message: true,
        evening_review: Time::new(19, 0, 0, 0).unwrap(),
    }
}

/// The user's dreaming config: quiet 01:00–06:00, on.
fn dreaming() -> Dreaming {
    Dreaming {
        quiet_start: Time::new(1, 0, 0, 0).unwrap(),
        quiet_end: Time::new(6, 0, 0, 0).unwrap(),
        enabled: true,
        max_model_calls: 20,
        max_minutes: 60,
    }
}

/// The testbed: an in-memory store, scripted models, a sim clock starting
/// 2026-12-13 06:00 UTC (08:00 in Sofia) and a recording chat in a temp dir.
struct Simbed {
    // Keeps the log file's dir alive for the whole test.
    #[allow(dead_code, reason = "the temp dir lives as long as the testbed")]
    dir: tempfile::TempDir,
    store: Arc<MemoryStore>,
    models: Arc<ScriptedModels>,
    clock: Arc<SimClock>,
    chat: Arc<RecordingChat>,
    /// The sim's faults: the sim wraps its ports over them, and a fault step arms
    /// them — the same path the hub run takes through the build hook.
    faults: Arc<Faults>,
}

impl Simbed {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let tz = TimeZone::get("Europe/Sofia").unwrap();
        let store = Arc::new(MemoryStore::default());
        let models = Arc::new(ScriptedModels::new());
        let clock = Arc::new(SimClock::at(tz, fixtures::ts("2026-12-13T06:00:00Z")));
        let chat =
            Arc::new(RecordingChat::open(clock.clone(), dir.path().join("events.jsonl")).unwrap());
        Self {
            dir,
            store,
            models,
            clock,
            chat,
            faults: Arc::new(Faults::new()),
        }
    }

    /// Deps over the testbed: the user's channel is "5001", no embedder, no notifier.
    fn deps(&self) -> Deps {
        Deps {
            store: self.store.clone(),
            files: Arc::new(MemoryFiles::default()),
            models: self.models.clone(),
            transcriber: Arc::new(ScriptedTranscriber("buy milk tomorrow".to_string())),
            fetcher: Arc::new(NoFetch),
            clock: self.clock.clone(),
            chat: self.chat.clone(),
            embedder: None,
            notifier: None,
            home: vec![ChannelRef("discord:5001".to_string())],
            morning_on_first_message: false,
            morning_at: Some(schedule().morning),
            quiet_hours: None,
            attention: Default::default(),
        }
    }

    /// The sim: process, morning and proposal cards on the main lane, nothing on the
    /// dream lane — enough for the daily loop, nothing that calls an unscripted role.
    /// The deps are wrapped over the testbed's faults (the hub run's path through the
    /// build hook), so a fault step fails the ports every handler uses.
    fn sim(&self) -> Sim {
        let deps = wrap(self.deps(), self.faults.clone());
        let main: Vec<(JobKind, Arc<dyn JobHandler>)> = vec![
            (
                JobKind::process_capture(),
                Arc::new(ProcessCapture::new(deps.clone(), None)),
            ),
            (JobKind::morning(), Arc::new(Morning::new(deps.clone()))),
            (
                JobKind::proposal_card(),
                Arc::new(ProposalCardJob::new(deps.clone())),
            ),
        ];
        Sim::with_faults(
            self.clock.clone(),
            deps,
            self.chat.clone(),
            main,
            Vec::new(),
            schedule(),
            dreaming(),
            self.faults.clone(),
        )
    }

    /// The zone the scripts are written in.
    fn tz(&self) -> TimeZone {
        TimeZone::get("Europe/Sofia").unwrap()
    }
}

/// A filing reply that creates one task with `title`.
fn task_reply(title: &str) -> serde_json::Value {
    FilingReply::new("capture")
        .item(FilingItem::new("task", title))
        .build()
}

/// A filing reply that files nothing.
fn empty_reply() -> serde_json::Value {
    FilingReply::new("capture").build()
}

/// Seeds one open task due `due` (a user run) and returns its id — the morning
/// message's anchor.
async fn seed_anchor(
    store: &MemoryStore,
    title: &str,
    due: &str,
    at: Timestamp,
) -> letopis_core::ids::ItemId {
    let mut draft = ItemDraft::new(ItemKind::Task, title);
    draft.due = Some(due.parse().unwrap());
    let set = ChangeSet {
        run: RunKind::User,
        capture: None,
        ops: vec![ChangeOp::Create {
            draft,
            reason: "test fixture".to_string(),
        }],
        role: None,
        model: None,
    };
    store.apply(set, at).await.unwrap().created(0).unwrap()
}

/// Seeds one proposal with `evidence` as its evidence and returns its id.
async fn seed_proposal(
    store: &MemoryStore,
    evidence: letopis_core::ids::ItemId,
) -> letopis_core::ids::ProposalId {
    store
        .add_proposal(
            NewProposal {
                kind: ProposalKind::Link,
                summary: "Link the dentist task to Ivan".to_string(),
                evidence: vec![evidence],
                change: ChangeSet::new(RunKind::Tidy, None),
                sensitivity: Sensitivity::Normal,
                source_run: None,
            },
            fixtures::ts("2026-12-12T22:00:00Z"),
        )
        .await
        .unwrap()
        .id
}

/// The config for the runner tests: minimal but valid, one local provider on every
/// role, the database URL given, the pricing fetch off (the runner test never
/// fetches), and the data and vault dirs given — the fix-1 test points them
/// somewhere the run must never write.
fn minimal_config(
    data_dir: &std::path::Path,
    vault_dir: &std::path::Path,
    database_url: &str,
) -> String {
    format!(
        r#"
[general]
time_zone = "Europe/Sofia"
data_dir = "{dir}"

[database]
url = "{url}"

[discord]
token = "not-a-real-token"
owner_id = 1

[vault]
dir = "{vault}"

[speech]
url = "http://127.0.0.1:9/v1/audio/transcriptions"
model = "whisper"

[providers.qwen]
kind = "openai"
base_url = "http://127.0.0.1:9/v1"
model = "qwen"
vision = true

[roles]
quick_pass = ["qwen"]
check = ["qwen"]
chat = ["qwen"]
vision = ["qwen"]
tidy = ["qwen"]

[reasoning]

[schedule]

[dreaming]

[pricing]
litellm = false
"#,
        dir = data_dir.display(),
        vault = vault_dir.display(),
        url = database_url,
    )
}

/// How many files are under `root`, recursively (0 when it does not exist).
fn count_files(root: &std::path::Path) -> usize {
    let mut count = 0;
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
            } else {
                count += 1;
            }
        }
    }
    count
}

/// A wrong `--confirm-db` refuses before anything is written: no log file, no
/// connection. The matching name passes the guard.
#[tokio::test]
async fn a_wrong_confirm_db_refuses_before_writing_anything() {
    let dir = tempfile::tempdir().unwrap();
    let config_path = dir.path().join("letopis.toml");
    std::fs::write(
        &config_path,
        minimal_config(
            dir.path(),
            &dir.path().join("vault"),
            "postgres://u:p@127.0.0.1:5432/copydb",
        ),
    )
    .unwrap();
    let script_path = dir.path().join("script.json");
    std::fs::write(&script_path, "[]").unwrap();
    let log_path = dir.path().join("events.jsonl");
    let err = letopis_hub::sim::run(
        config_path.to_str().unwrap(),
        script_path.to_str().unwrap(),
        log_path.to_str().unwrap(),
        "some-other-db",
        false,
        false,
    )
    .await
    .unwrap_err();
    assert!(
        matches!(err, SimError::Guard(_)),
        "the guard refuses a wrong name: {err}"
    );
    assert!(
        !log_path.exists(),
        "nothing is written before the guard passes"
    );
    assert!(
        check_database("postgres://u:p@127.0.0.1:5432/copydb", "copydb").is_ok(),
        "the matching name passes"
    );
    assert!(
        check_database("postgres://u:p@127.0.0.1:5432/copydb", "").is_err(),
        "an empty confirmation never matches"
    );
}

/// A press on an unknown message or label fails, and the failure names the step.
#[tokio::test]
async fn a_press_on_an_unknown_button_fails_naming_the_step() {
    let tb = Simbed::new();
    let sim = tb.sim();
    let steps = parse_script(
        r#"[{"at": "2026-12-13T08:05", "press": {"msg": 99, "button": "Nope"}}]"#,
        &tb.tz(),
    )
    .unwrap();
    let report = run_script(&sim, &steps).await.unwrap();
    assert_eq!(report.steps, 1, "the step ran (and failed)");
    assert_eq!(report.errors.len(), 1, "one error: {:?}", report.errors);
    assert!(
        report.errors[0].starts_with("step 1:"),
        "the error names the step: {}",
        report.errors[0]
    );
    assert!(
        report.errors[0].contains("Nope"),
        "the error names the button: {}",
        report.errors[0]
    );
}

/// The whole daily loop: a `say` gets its receipt, an `until` past the morning time
/// runs the morning message and queues the proposal card, and a `press` on the
/// card's button decides it — the log holds the receipt, the morning message with
/// its buttons, and the press's response, in order.
#[tokio::test]
async fn a_day_runs_the_loop_and_a_press_decides_the_morning_card() {
    let tb = Simbed::new();
    let anchor = seed_anchor(
        &tb.store,
        "Buy milk",
        "2026-12-13",
        fixtures::ts("2026-12-13T06:00:00Z"),
    )
    .await;
    let proposal = seed_proposal(&tb.store, anchor).await;
    tb.models
        .answer_json(Role::QuickPass, task_reply("Order a pump"));
    let sim = tb.sim();
    let steps = parse_script(
        r#"[
            {"at": "2026-12-13T08:05", "say": "milk and bread"},
            {"until": "2026-12-13T09:00"}
        ]"#,
        &tb.tz(),
    )
    .unwrap();
    let report = run_script(&sim, &steps).await.unwrap();
    assert!(report.errors.is_empty(), "{:?}", report.errors);
    // The receipt, the morning message and the card, in order.
    let events = tb.chat.events();
    let receipt = events
        .iter()
        .position(|e| e.kind == Kind::Send && e.text.contains("+ task **Order a pump**"))
        .expect("the receipt went out");
    let morning = events
        .iter()
        .position(|e| e.kind == Kind::Send && e.text.contains("Good morning"))
        .expect("the morning message went out");
    let card = events
        .iter()
        .rev()
        .find(|e| {
            e.kind == Kind::Send
                && e.buttons.iter().any(|b| b.label == "Accept")
                && e.buttons.iter().any(|b| b.label == "Not now")
        })
        .expect("the proposal card went out with its buttons");
    assert!(
        receipt < morning,
        "the receipt comes before the morning message: {receipt} < {morning}"
    );
    assert!(
        morning + 1 < card.n as usize,
        "the morning message comes before the card"
    );
    // The press: the card's "Not now" button, found in the log by number and label.
    let press = parse_script(
        &format!(
            r#"[{{"at": "2026-12-13T09:05", "press": {{"msg": {}, "button": "Not now"}}}}]"#,
            card.n
        ),
        &tb.tz(),
    )
    .unwrap();
    let report = run_script(&sim, &press).await.unwrap();
    assert!(report.errors.is_empty(), "{:?}", report.errors);
    // The press's response: the card edited to "Later", the proposal deferred.
    let edited = tb.chat.events().iter().any(|e| {
        e.kind == Kind::Edit
            && e.target.as_deref() == Some(card.n.to_string().as_str())
            && e.text.ends_with("\n-# later")
    });
    assert!(edited, "the card shows the decision");
    let decided = tb.store.get_proposal(proposal).await.unwrap().unwrap();
    assert_eq!(decided.state, ProposalState::Deferred, "Not now defers");
}

/// A `command` step runs the slash command through the handler: the answer goes out
/// as a recorded `respond` event.
#[tokio::test]
async fn a_command_step_answers_through_the_handler() {
    let tb = Simbed::new();
    let sim = tb.sim();
    let steps = parse_script(
        r#"[{"at": "2026-12-13T08:05", "command": "status"}]"#,
        &tb.tz(),
    )
    .unwrap();
    let report = run_script(&sim, &steps).await.unwrap();
    assert!(report.errors.is_empty(), "{:?}", report.errors);
    let answered = tb
        .chat
        .events()
        .iter()
        .any(|e| e.kind == Kind::Respond && !e.text.is_empty());
    assert!(answered, "the command's answer was recorded");
}

/// A `say` with files: the voice note reaches the capture with its transcript
/// (scripted speech), the image with its description (scripted vision).
#[tokio::test]
async fn voice_and_image_say_reach_the_capture() {
    let tb = Simbed::new();
    tb.models.answer_json(Role::QuickPass, empty_reply());
    tb.models.answer_json(Role::QuickPass, empty_reply());
    tb.models
        .answer(Role::Vision, "a whiteboard with three todos");
    let files_dir = tempfile::tempdir().unwrap();
    let voice = files_dir.path().join("voice1.ogg");
    std::fs::write(&voice, b"not-really-ogg").unwrap();
    let image = files_dir.path().join("note.png");
    std::fs::write(&image, b"not-really-png").unwrap();
    let sim = tb.sim();
    let steps = parse_script(
        &format!(
            r#"[
                {{"at": "2026-12-13T08:05", "say": "", "files": [{{"path": "{}", "mime": "audio/ogg", "voice": true}}]}},
                {{"at": "2026-12-13T08:06", "say": "look at this", "files": [{{"path": "{}", "mime": "image/png"}}]}}
            ]"#,
            voice.display(),
            image.display()
        ),
        &tb.tz(),
    )
    .unwrap();
    let report = run_script(&sim, &steps).await.unwrap();
    assert!(report.errors.is_empty(), "{:?}", report.errors);
    let captures = tb
        .store
        .recent_captures(fixtures::ts("2020-01-01T00:00:00Z"), 10)
        .await
        .unwrap();
    assert_eq!(captures.len(), 2, "both says saved a capture");
    let voice_capture = captures
        .iter()
        .find(|c| c.input.kind == CaptureKind::Voice)
        .expect("the voice note is a voice capture");
    assert_eq!(
        voice_capture.enrichment.transcript.as_deref(),
        Some("buy milk tomorrow"),
        "the voice note reached the capture with its transcript"
    );
    let image_capture = captures
        .iter()
        .find(|c| c.input.files.iter().any(|f| f.is_image()))
        .expect("the image capture");
    assert_eq!(image_capture.enrichment.images.len(), 1);
    assert_eq!(
        image_capture.enrichment.images[0].description, "a whiteboard with three todos",
        "the image reached the capture with its description"
    );
}

/// The sim never writes outside its own folder: with a config whose vault dir and
/// data dir point elsewhere, the run stores its file and writes its vault export
/// under the log's folder, and the configured dirs stay empty. Skipped when
/// `LETOPIS_TEST_DATABASE_URL` is not set, like the other end-to-end tests.
#[tokio::test]
async fn the_sim_writes_only_inside_its_own_folder() {
    let Some(server_url) = std::env::var("LETOPIS_TEST_DATABASE_URL").ok() else {
        eprintln!("skipped: LETOPIS_TEST_DATABASE_URL is not set");
        return;
    };
    let database = TestDatabase::create(&server_url).await;
    let url = database.url();
    // One item, so the quarter-hourly export has a note to write.
    let store = letopis_store::PgStore::connect(&url).await.unwrap();
    store
        .apply(
            ChangeSet {
                run: RunKind::User,
                capture: None,
                ops: vec![ChangeOp::Create {
                    draft: ItemDraft::new(ItemKind::Note, "The dentist called back"),
                    reason: "test fixture".to_string(),
                }],
                role: None,
                model: None,
            },
            fixtures::ts("2026-12-12T22:00:00Z"),
        )
        .await
        .unwrap();
    drop(store);
    // The config points the data and vault dirs somewhere the run must never write.
    let dirs = tempfile::tempdir().unwrap();
    let configured_data = dirs.path().join("real-data");
    let configured_vault = dirs.path().join("real-vault");
    let config_path = dirs.path().join("letopis.toml");
    std::fs::write(
        &config_path,
        minimal_config(&configured_data, &configured_vault, &url),
    )
    .unwrap();
    let image = dirs.path().join("note.png");
    std::fs::write(&image, b"not-really-png").unwrap();
    let script_path = dirs.path().join("script.json");
    std::fs::write(
        &script_path,
        format!(
            r#"[
                {{"at": "2026-12-13T08:05", "say": "look at this", "files": [{{"path": "{}", "mime": "image/png"}}]}},
                {{"until": "2026-12-13T09:00"}}
            ]"#,
            image.display()
        ),
    )
    .unwrap();
    let log_dir = tempfile::tempdir().unwrap();
    let log_path = log_dir.path().join("events.jsonl");
    // `--export-vault`: this test wants the real export, to prove it writes under
    // the log's folder and nowhere else.
    let report = letopis_hub::sim::run(
        config_path.to_str().unwrap(),
        script_path.to_str().unwrap(),
        log_path.to_str().unwrap(),
        database.name(),
        true,
        false,
    )
    .await
    .unwrap();
    assert!(report.errors.is_empty(), "{:?}", report.errors);
    // `--export-vault` implies `--quarter-steps`: the walk stepped the quarter
    // hours (08:20, 08:35, 08:50, 09:00), not the jump's two stops.
    assert_eq!(
        report.until_stops, 4,
        "--export-vault implies --quarter-steps"
    );
    // The stored file and the vault note land under the log's folder.
    assert!(
        count_files(&log_dir.path().join("data")) >= 1,
        "the capture's file was stored under the log's data dir"
    );
    assert!(
        count_files(&log_dir.path().join("vault")) >= 1,
        "the vault export wrote under the log's vault dir"
    );
    // The configured dirs stay empty: nothing was created or written in them.
    assert!(
        !configured_data.join("files").exists(),
        "the configured data dir was not written"
    );
    assert!(
        !configured_vault.exists(),
        "the configured vault dir was not written"
    );
}

/// A chat_send fault through the hub's own morning handler: the run builds the hub
/// with the fault hook and a `FaultyChat` as the chat, so the first send fails, the
/// job retries and the morning message goes out exactly once. The fault is armed at
/// 08:29 — just before the morning time — so it hits the morning send whatever walk
/// carries the run: a capture whose model is down gives up (and tells the user) before
/// the quarter walk reaches the morning time, and the jump walk's exact backoff ends
/// it even earlier. Skipped when `LETOPIS_TEST_DATABASE_URL` is not set, like the
/// other end-to-end tests.
#[tokio::test]
async fn a_chat_send_fault_through_the_hub_sends_once() {
    let Some(server_url) = std::env::var("LETOPIS_TEST_DATABASE_URL").ok() else {
        eprintln!("skipped: LETOPIS_TEST_DATABASE_URL is not set");
        return;
    };
    let database = TestDatabase::create(&server_url).await;
    let url = database.url();
    // One item due that day, so the morning message has something to say.
    let store = letopis_store::PgStore::connect(&url).await.unwrap();
    store
        .apply(
            ChangeSet {
                run: RunKind::User,
                capture: None,
                ops: vec![ChangeOp::Create {
                    draft: {
                        let mut draft = ItemDraft::new(ItemKind::Task, "Buy milk");
                        draft.due = Some("2026-12-13".parse().unwrap());
                        draft
                    },
                    reason: "test fixture".to_string(),
                }],
                role: None,
                model: None,
            },
            fixtures::ts("2026-12-12T22:00:00Z"),
        )
        .await
        .unwrap();
    drop(store);
    let dirs = tempfile::tempdir().unwrap();
    let config_path = dirs.path().join("letopis.toml");
    std::fs::write(
        &config_path,
        minimal_config(&dirs.path().join("data"), &dirs.path().join("vault"), &url),
    )
    .unwrap();
    let script_path = dirs.path().join("script.json");
    std::fs::write(
        &script_path,
        r#"[
            {"at": "2026-12-13T08:05", "say": "milk and bread"},
            {"at": "2026-12-13T08:29", "fault": {"what": "chat_send", "times": 1}},
            {"until": "2026-12-13T09:30"}
        ]"#,
    )
    .unwrap();
    let log_dir = tempfile::tempdir().unwrap();
    let log_path = log_dir.path().join("events.jsonl");
    let report = letopis_hub::sim::run(
        config_path.to_str().unwrap(),
        script_path.to_str().unwrap(),
        log_path.to_str().unwrap(),
        database.name(),
        false,
        false,
    )
    .await
    .unwrap();
    assert!(report.errors.is_empty(), "{:?}", report.errors);
    let log = std::fs::read_to_string(&log_path).unwrap();
    let mornings = log
        .lines()
        .filter(|line| line.contains("Good morning"))
        .count();
    assert_eq!(
        mornings, 1,
        "the morning message went out once after the retry"
    );
    assert!(
        report.job_failures.get("morning").copied().unwrap_or(0) >= 1,
        "the fault reached the hub's own morning handler: {:?}",
        report.job_failures
    );
}

/// A model fault through the hub's own process handler: the run builds the hub with
/// the fault hook, so the model call fails before any HTTP request — the counting
/// listener the config's provider URL points at sees no connection. Skipped when
/// `LETOPIS_TEST_DATABASE_URL` is not set, like the other end-to-end tests.
#[tokio::test]
async fn a_model_fault_reaches_the_hubs_own_process_handler() {
    let Some(server_url) = std::env::var("LETOPIS_TEST_DATABASE_URL").ok() else {
        eprintln!("skipped: LETOPIS_TEST_DATABASE_URL is not set");
        return;
    };
    let database = TestDatabase::create(&server_url).await;
    let url = database.url();
    // A counting listener where the config's provider URL points: a model call that
    // reaches HTTP would connect here and be counted. The accept loop is a tokio
    // task, aborted and awaited before the asserts — no thread outlives the run.
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let accepted = Arc::new(AtomicUsize::new(0));
    let counter = accepted.clone();
    let accept_task = tokio::spawn(async move {
        loop {
            let Ok((stream, _)) = listener.accept().await else {
                break;
            };
            counter.fetch_add(1, Ordering::SeqCst);
            drop(stream);
        }
    });
    let dirs = tempfile::tempdir().unwrap();
    let config_path = dirs.path().join("letopis.toml");
    let config_text = minimal_config(&dirs.path().join("data"), &dirs.path().join("vault"), &url)
        .replace(
            "base_url = \"http://127.0.0.1:9/v1\"",
            &format!("base_url = \"http://{addr}/v1\""),
        );
    std::fs::write(&config_path, &config_text).unwrap();
    // The config really points at the listener: without this, `accepted == 0`
    // below would prove nothing.
    assert!(
        config_text.contains(&format!("http://{addr}/v1")),
        "the config points the provider at the listener"
    );
    let script_path = dirs.path().join("script.json");
    std::fs::write(
        &script_path,
        r#"[
            {"at": "2026-12-13T08:05", "fault": {"what": "model", "times": 100}},
            {"at": "2026-12-13T08:05", "say": "milk and bread"},
            {"until": "2026-12-13T08:20"}
        ]"#,
    )
    .unwrap();
    let log_dir = tempfile::tempdir().unwrap();
    let log_path = log_dir.path().join("events.jsonl");
    let report = letopis_hub::sim::run(
        config_path.to_str().unwrap(),
        script_path.to_str().unwrap(),
        log_path.to_str().unwrap(),
        database.name(),
        false,
        false,
    )
    .await
    .unwrap();
    // The accept task is done before the counts are read: aborted, awaited.
    accept_task.abort();
    let _ = accept_task.await;
    assert!(
        report
            .job_failures
            .get("process_capture")
            .copied()
            .unwrap_or(0)
            >= 1,
        "the fault reached the hub's own process handler: {:?}",
        report.job_failures
    );
    assert_eq!(
        accepted.load(Ordering::SeqCst),
        0,
        "the model fault fails before any HTTP request"
    );
}

/// A chat_send fault hits a button reply: the press is acknowledged before the reply
/// is sent, and the reply's send takes the armed fault — the log holds
/// exactly one `Send`, the seeded card sent before the script ran, whatever the
/// reply's wording. Through the sim's own wiring.
#[tokio::test]
async fn a_chat_send_fault_hits_a_button_reply() {
    let tb = Simbed::new();
    let item = seed_anchor(
        &tb.store,
        "Buy milk",
        "2026-12-13",
        fixtures::ts("2026-12-13T06:00:00Z"),
    )
    .await;
    tb.chat
        .send(card_outbound("a card about the milk", item))
        .await
        .unwrap();
    let sim = tb.sim();
    let steps = parse_script(
        r#"[
            {"at": "2026-12-13T08:05", "fault": {"what": "chat_send", "times": 1}},
            {"at": "2026-12-13T08:06", "press": {"card": "milk", "button": "Done"}}
        ]"#,
        &tb.tz(),
    )
    .unwrap();
    let report = run_script(&sim, &steps).await.unwrap();
    assert!(report.errors.is_empty(), "{:?}", report.errors);
    // The reply's send took the fault: the only `Send` in the log is the seeded
    // card — a wording-free count, so a changed reply text cannot slip through.
    let sends = tb
        .chat
        .events()
        .iter()
        .filter(|e| e.kind == Kind::Send)
        .count();
    assert_eq!(
        sends,
        1,
        "the reply's send took the chat fault: {:?}",
        tb.chat.events()
    );
    assert!(
        tb.chat.events().iter().any(|e| e.kind == Kind::Acknowledge),
        "the press is acknowledged before the reply is sent"
    );
    // The press ran the card's Done action on the item: the task is done, whatever
    // the reply's wording is.
    let decided = tb.store.item(item).await.unwrap().expect("the item exists");
    assert_eq!(
        decided.status,
        letopis_core::item::ItemStatus::Done,
        "the press acted on the item"
    );
}

/// Inbound message ids continue across runs on one log: a second run over the same
/// log never reuses "sim-1".
#[tokio::test]
async fn inbound_ids_continue_across_runs_on_one_log() {
    let tb = Simbed::new();
    tb.models.answer_json(Role::QuickPass, empty_reply());
    tb.models.answer_json(Role::QuickPass, empty_reply());
    let sim1 = tb.sim();
    let first = parse_script(r#"[{"at": "2026-12-13T08:05", "say": "one"}]"#, &tb.tz()).unwrap();
    run_script(&sim1, &first).await.unwrap();
    // A second sim over the same log: its inbound ids start where the first left off.
    let sim2 = tb.sim();
    let second = parse_script(r#"[{"at": "2026-12-13T08:06", "say": "two"}]"#, &tb.tz()).unwrap();
    run_script(&sim2, &second).await.unwrap();
    let mut seen: Vec<String> = Vec::new();
    for event in tb.chat.events() {
        if let Some(target) = event.target
            && target.starts_with("sim-")
            && !seen.contains(&target)
        {
            seen.push(target);
        }
    }
    assert_eq!(
        seen,
        vec!["sim-1".to_string(), "sim-2".to_string()],
        "the inbound ids continue across runs on one log"
    );
}

/// A card with the buttons of one item, for the press-by-card tests.
fn card_outbound(text: &str, item: letopis_core::ids::ItemId) -> letopis_core::chat::Outbound {
    let mut out = letopis_core::chat::Outbound::text(ChannelRef("5001".to_string()), text);
    out.buttons = vec![letopis_core::chat::Button {
        label: "Done".to_string(),
        action: letopis_core::chat::ButtonAction::Card {
            item,
            action: letopis_core::chat::CardAction::Done,
        },
    }];
    out
}

/// A press by card text finds the **newest** message whose current text contains the
/// text: two cards with the same button, the newer one is pressed (its buttons are
/// spent by the press), the older one stands.
#[tokio::test]
async fn a_press_by_card_text_finds_the_newest_matching_card() {
    let tb = Simbed::new();
    let item = seed_anchor(
        &tb.store,
        "Buy milk",
        "2026-12-13",
        fixtures::ts("2026-12-13T06:00:00Z"),
    )
    .await;
    let older = tb
        .chat
        .send(card_outbound("old card about the milk", item))
        .await
        .unwrap();
    let newer = tb
        .chat
        .send(card_outbound("new card about the milk", item))
        .await
        .unwrap();
    let sim = tb.sim();
    let steps = parse_script(
        r#"[{"at": "2026-12-13T08:05", "press": {"card": "milk", "button": "Done"}}]"#,
        &tb.tz(),
    )
    .unwrap();
    let report = run_script(&sim, &steps).await.unwrap();
    assert!(report.errors.is_empty(), "{:?}", report.errors);
    let events = tb.chat.events();
    let spent = |id: &letopis_core::chat::MessageRef| {
        events
            .iter()
            .any(|e| e.kind == Kind::Edit && e.target.as_deref() == Some(id.id.as_str()))
    };
    assert!(
        spent(&newer),
        "the newer card was pressed: its buttons are spent"
    );
    assert!(!spent(&older), "the older card stands");
    // The press acted on the item: the task is done.
    let decided = tb.store.item(item).await.unwrap().expect("the item exists");
    assert_eq!(decided.status, letopis_core::item::ItemStatus::Done);
}

/// A card whose buttons were removed (an edit spent them) is not matched by a press
/// on its text: the step fails, naming itself.
#[tokio::test]
async fn a_press_by_card_text_does_not_match_a_card_whose_buttons_are_gone() {
    let tb = Simbed::new();
    let item = seed_anchor(
        &tb.store,
        "Buy milk",
        "2026-12-13",
        fixtures::ts("2026-12-13T06:00:00Z"),
    )
    .await;
    let card = tb
        .chat
        .send(card_outbound("card about the milk", item))
        .await
        .unwrap();
    tb.chat
        .edit(
            &card,
            letopis_core::chat::Outbound::text(
                ChannelRef("5001".to_string()),
                "card about the milk",
            ),
        )
        .await
        .unwrap();
    let sim = tb.sim();
    let steps = parse_script(
        r#"[{"at": "2026-12-13T08:05", "press": {"card": "milk", "button": "Done"}}]"#,
        &tb.tz(),
    )
    .unwrap();
    let report = run_script(&sim, &steps).await.unwrap();
    assert_eq!(report.errors.len(), 1, "one error: {:?}", report.errors);
    assert!(
        report.errors[0].starts_with("step 1:"),
        "the error names the step: {}",
        report.errors[0]
    );
    assert!(
        report.errors[0].contains("milk"),
        "the error names the text: {}",
        report.errors[0]
    );
}

/// Seeds one project and one task in it; returns the task's id.
async fn seed_project_task(
    store: &MemoryStore,
    project: &str,
    task: &str,
    at: Timestamp,
) -> letopis_core::ids::ItemId {
    let project_id = store
        .apply(
            ChangeSet {
                run: RunKind::User,
                capture: None,
                ops: vec![ChangeOp::Create {
                    draft: ItemDraft::new(ItemKind::Project, project),
                    reason: "test fixture".to_string(),
                }],
                role: None,
                model: None,
            },
            at,
        )
        .await
        .unwrap()
        .created(0)
        .unwrap();
    let mut draft = ItemDraft::new(ItemKind::Task, task);
    draft.project = Some(ItemRef::Existing(project_id));
    store
        .apply(
            ChangeSet {
                run: RunKind::User,
                capture: None,
                ops: vec![ChangeOp::Create {
                    draft,
                    reason: "test fixture".to_string(),
                }],
                role: None,
                model: None,
            },
            at,
        )
        .await
        .unwrap()
        .created(0)
        .unwrap()
}

/// The item form of an expectation: title text, kind, status, project and count,
/// each passing and failing as the seeded store says.
#[tokio::test]
async fn an_expect_item_form_passes_and_fails_as_expected() {
    let tb = Simbed::new();
    seed_anchor(
        &tb.store,
        "Buy milk",
        "2026-12-13",
        fixtures::ts("2026-12-13T06:00:00Z"),
    )
    .await;
    seed_project_task(
        &tb.store,
        "Home Lab",
        "Order a pump",
        fixtures::ts("2026-12-13T06:00:00Z"),
    )
    .await;
    let sim = tb.sim();
    let steps = parse_script(
        r#"[
            {"at": "2026-12-13T08:00", "expect": {"item": "milk"}},
            {"at": "2026-12-13T08:01", "expect": {"item": "nonexistent"}},
            {"at": "2026-12-13T08:02", "expect": {"item": "pump", "project": "Home Lab"}},
            {"at": "2026-12-13T08:03", "expect": {"item": "pump", "project": "Nope"}},
            {"at": "2026-12-13T08:04", "expect": {"item": "milk", "kind": "task"}},
            {"at": "2026-12-13T08:05", "expect": {"item": "milk", "kind": "note"}},
            {"at": "2026-12-13T08:06", "expect": {"item": "milk", "count": 0}},
            {"at": "2026-12-13T08:07", "expect": {"item": "milk", "count": 1}},
            {"at": "2026-12-13T08:08", "expect": {"item": "milk", "count": 2}}
        ]"#,
        &tb.tz(),
    )
    .unwrap();
    let report = run_script(&sim, &steps).await.unwrap();
    assert!(report.errors.is_empty(), "{:?}", report.errors);
    let passed: Vec<bool> = report.expectations.iter().map(|e| e.passed).collect();
    assert_eq!(
        passed,
        vec![true, false, true, false, true, false, false, true, false]
    );
    assert_eq!(report.expectations.len(), 9, "one result per expect step");
    assert!(
        report.expectations[0].found.contains("Buy milk"),
        "the pass names what was found: {}",
        report.expectations[0].found
    );
}

/// A project expectation names a project, so when no project matches its name the
/// expectation fails — an item with no project does not slip through.
#[tokio::test]
async fn a_project_expectation_fails_when_no_project_matches() {
    let tb = Simbed::new();
    seed_anchor(
        &tb.store,
        "Buy milk",
        "2026-12-13",
        fixtures::ts("2026-12-13T06:00:00Z"),
    )
    .await;
    seed_project_task(
        &tb.store,
        "Home Lab",
        "Order a pump",
        fixtures::ts("2026-12-13T06:00:00Z"),
    )
    .await;
    let sim = tb.sim();
    let steps = parse_script(
        r#"[
            {"at": "2026-12-13T08:00", "expect": {"item": "milk", "project": "Nope"}},
            {"at": "2026-12-13T08:01", "expect": {"item": "pump", "project": "Nope"}}
        ]"#,
        &tb.tz(),
    )
    .unwrap();
    let report = run_script(&sim, &steps).await.unwrap();
    assert!(report.errors.is_empty(), "{:?}", report.errors);
    assert_eq!(report.expectations.len(), 2);
    for expect in &report.expectations {
        assert!(
            !expect.passed,
            "an unmatched project matches nothing, but {:?} passed",
            expect
        );
    }
}

/// The said / not_said forms: outbound text since the previous expectation (or the
/// run's start), and an explicit `since`.
#[tokio::test]
async fn an_expect_said_form_passes_and_fails_as_expected() {
    let tb = Simbed::new();
    tb.models
        .answer_json(Role::QuickPass, task_reply("Order a pump"));
    tb.models
        .answer_json(Role::QuickPass, task_reply("Buy eggs"));
    let sim = tb.sim();
    let steps = parse_script(
        r#"[
            {"at": "2026-12-13T08:05", "say": "milk and bread"},
            {"at": "2026-12-13T08:06", "expect": {"said": "Order a pump"}},
            {"at": "2026-12-13T08:07", "expect": {"not_said": "Order a pump"}},
            {"at": "2026-12-13T08:08", "expect": {"said": "no such text"}},
            {"at": "2026-12-13T08:09", "expect": {"not_said": "no such text"}},
            {"at": "2026-12-13T08:10", "expect": {"said": "Order a pump", "since": "2026-12-14T00:00"}},
            {"at": "2026-12-13T08:11", "say": "buy eggs"},
            {"at": "2026-12-13T08:12", "expect": {"said": "Buy eggs"}}
        ]"#,
        &tb.tz(),
    )
    .unwrap();
    let report = run_script(&sim, &steps).await.unwrap();
    assert!(report.errors.is_empty(), "{:?}", report.errors);
    let passed: Vec<bool> = report.expectations.iter().map(|e| e.passed).collect();
    // The second expect only sees what came after the first: the receipt is behind it.
    assert_eq!(passed, vec![true, true, false, true, false, true]);
}

/// A model fault on a capture: the first model call fails, the job retries as in
/// production, the capture is filed after the retry, and the receipt goes out once.
/// Through the sim's own wiring (the hub run's path over the wrapped ports).
#[tokio::test]
async fn a_model_fault_delays_the_capture_and_sends_nothing_twice() {
    let tb = Simbed::new();
    tb.models
        .answer_json(Role::QuickPass, task_reply("Order a pump"));
    let sim = tb.sim();
    let steps = parse_script(
        r#"[
            {"at": "2026-12-13T08:05", "fault": {"what": "model", "times": 1}},
            {"at": "2026-12-13T08:05", "say": "milk and bread"},
            {"until": "2026-12-13T09:00"}
        ]"#,
        &tb.tz(),
    )
    .unwrap();
    let report = run_script(&sim, &steps).await.unwrap();
    assert!(report.errors.is_empty(), "{:?}", report.errors);
    let items = tb
        .store
        .list_items(&ItemQuery {
            include_closed: true,
            limit: 0,
            ..Default::default()
        })
        .await
        .unwrap();
    assert!(
        items.iter().any(|item| item.title == "Order a pump"),
        "the capture was filed after the retry"
    );
    let receipts = tb
        .chat
        .events()
        .iter()
        .filter(|e| e.kind == Kind::Send && e.text.contains("Order a pump"))
        .count();
    assert_eq!(receipts, 1, "the receipt was sent once in the end");
}

/// A chat_send fault: the first send fails, the job retries, and the card goes out
/// exactly once in the end. Through the sim's own wiring.
#[tokio::test]
async fn a_chat_send_fault_sends_the_card_once() {
    let tb = Simbed::new();
    let anchor = seed_anchor(
        &tb.store,
        "Buy milk",
        "2026-12-13",
        fixtures::ts("2026-12-13T06:00:00Z"),
    )
    .await;
    seed_proposal(&tb.store, anchor).await;
    let sim = tb.sim();
    let steps = parse_script(
        r#"[
            {"at": "2026-12-13T08:00", "fault": {"what": "chat_send", "times": 1}},
            {"until": "2026-12-13T09:30"}
        ]"#,
        &tb.tz(),
    )
    .unwrap();
    let report = run_script(&sim, &steps).await.unwrap();
    assert!(report.errors.is_empty(), "{:?}", report.errors);
    let mornings = tb
        .chat
        .events()
        .iter()
        .filter(|e| e.kind == Kind::Send && e.text.contains("Good morning"))
        .count();
    assert_eq!(
        mornings, 1,
        "the morning message went out once after the retry"
    );
    let cards = tb
        .chat
        .events()
        .iter()
        .filter(|e| e.kind == Kind::Send && e.buttons.iter().any(|b| b.label == "Accept"))
        .count();
    assert_eq!(cards, 1, "the card was sent once in the end");
}

/// A small script produces the expected counts and lint hits: the day's messages,
/// the cards by kind, the answered cards, the expectations, and the lint over the
/// outbound texts (the same text twice within a minute).
#[tokio::test]
async fn a_small_script_produces_the_scorecard_counts_and_lint_hits() {
    let tb = Simbed::new();
    let anchor = seed_anchor(
        &tb.store,
        "Buy milk",
        "2026-12-13",
        fixtures::ts("2026-12-13T06:00:00Z"),
    )
    .await;
    seed_proposal(&tb.store, anchor).await;
    tb.models
        .answer_json(Role::QuickPass, task_reply("Order a pump"));
    let sim = tb.sim();
    let steps = parse_script(
        r#"[
            {"at": "2026-12-13T08:05", "say": "milk and bread"},
            {"until": "2026-12-13T09:00"},
            {"at": "2026-12-13T09:05", "press": {"card": "dentist", "button": "Accept"}},
            {"at": "2026-12-13T09:06", "expect": {"item": "Order a pump"}}
        ]"#,
        &tb.tz(),
    )
    .unwrap();
    let report = run_script(&sim, &steps).await.unwrap();
    assert!(report.errors.is_empty(), "{:?}", report.errors);
    // Lint material: the same text sent twice within a minute.
    let channel = ChannelRef("5001".to_string());
    tb.chat
        .send(letopis_core::chat::Outbound::text(
            channel.clone(),
            "same text",
        ))
        .await
        .unwrap();
    tb.chat
        .send(letopis_core::chat::Outbound::text(
            channel.clone(),
            "same text",
        ))
        .await
        .unwrap();
    let card = tb
        .chat
        .send(card_outbound("a card about milk", anchor))
        .await
        .unwrap();
    tb.chat
        .edit(&card, letopis_core::chat::Outbound::text(channel, ""))
        .await
        .unwrap();
    let scorecard = build(&tb.chat, &report, &*tb.store).await.unwrap();
    assert_eq!(scorecard.days.len(), 1, "one sim day");
    let day = &scorecard.days[0];
    assert_eq!(day.day, "2026-12-13");
    assert_eq!(
        day.messages, 6,
        "receipt + morning + card + 2 duplicates + a card"
    );
    assert_eq!(
        (day.proposal_cards, day.review_cards, day.other_cards),
        (1, 1, 1),
        "the proposal card, the review card and the receipt"
    );
    assert_eq!(
        day.answered, 1,
        "the pressed card counts once; the empty edit is not a press"
    );
    assert_eq!(
        day.repeats, 1,
        "the review card repeats the subject the proposal card carried as evidence"
    );
    assert_eq!(scorecard.totals.expectations_passed, 1);
    assert_eq!(scorecard.totals.expectations_failed, 0);
    assert!(scorecard.totals.check_corrections.is_empty());
    assert!(
        scorecard.totals.job_failures.is_empty(),
        "no job failed: {:?}",
        scorecard.totals.job_failures
    );
    assert!(scorecard.totals.job_given_up.is_empty());
    assert_eq!(scorecard.totals.tidy_changes, 0);
    assert_eq!(scorecard.totals.tidy_undone, 0);
    // The lint hits name their messages: the second duplicate.
    let events = tb.chat.events();
    let second_duplicate = events
        .iter()
        .rev()
        .find(|e| e.kind == Kind::Send && e.text == "same text")
        .expect("the duplicate went out")
        .n;
    let hits: Vec<(&str, u64)> = scorecard
        .lint
        .iter()
        .map(|hit| (hit.kind, hit.message))
        .collect();
    assert!(
        hits.contains(&("same text twice", second_duplicate)),
        "the duplicate is listed: {hits:?}"
    );
    assert!(
        !hits.iter().any(|(kind, _)| *kind == "empty edit"),
        "an empty edit is not a lint hit: {hits:?}"
    );
    // The scorecard writes next to the log and reads back.
    let path = tb.dir.path().join("scorecard.json");
    scorecard.write(&path).unwrap();
    let text = std::fs::read_to_string(&path).unwrap();
    let back: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert_eq!(
        back["days"][0]["messages"], 6,
        "the written scorecard reads back"
    );
}

/// Repeats cover every card kind: a proposal card whose evidence was carded before,
/// and a review card about a subject a proposal already carded, both count.
#[tokio::test]
async fn repeats_cover_every_card_kind() {
    let tb = Simbed::new();
    let anchor = seed_anchor(
        &tb.store,
        "Buy milk",
        "2026-12-13",
        fixtures::ts("2026-12-13T06:00:00Z"),
    )
    .await;
    let proposal_id = seed_proposal(&tb.store, anchor).await;
    tb.clock.set(fixtures::ts("2026-12-13T08:00:00Z"));
    tb.chat
        .send(card_outbound("a card about milk", anchor))
        .await
        .unwrap();
    let mut proposal_card =
        letopis_core::chat::Outbound::text(ChannelRef("5001".to_string()), "Link the dentist task");
    proposal_card.buttons = vec![letopis_core::chat::Button {
        label: "Accept".to_string(),
        action: letopis_core::chat::ButtonAction::Proposal {
            id: proposal_id,
            action: letopis_core::proposal::ProposalDecision::Accept,
        },
    }];
    tb.clock.set(fixtures::ts("2026-12-13T09:00:00Z"));
    tb.chat.send(proposal_card).await.unwrap();
    tb.clock.set(fixtures::ts("2026-12-13T10:00:00Z"));
    tb.chat
        .send(card_outbound("a card about milk again", anchor))
        .await
        .unwrap();
    let report = run_script(&tb.sim(), &[]).await.unwrap();
    let scorecard = build(&tb.chat, &report, &*tb.store).await.unwrap();
    assert_eq!(
        scorecard.days[0].repeats, 2,
        "the proposal card repeats the review card's subject, and the second \
         review card repeats the subject again"
    );
}

/// Answered counts the run's presses on the press day: a press step counts once;
/// an edit that is not a press — a check-pass correction — never counts.
#[tokio::test]
async fn answered_counts_presses_not_edits() {
    let tb = Simbed::new();
    let anchor = seed_anchor(
        &tb.store,
        "Buy milk",
        "2026-12-13",
        fixtures::ts("2026-12-13T06:00:00Z"),
    )
    .await;
    let card = tb
        .chat
        .send(card_outbound("a card about milk", anchor))
        .await
        .unwrap();
    let sim = tb.sim();
    let steps = parse_script(
        r#"[{"at": "2026-12-13T09:00", "press": {"card": "milk", "button": "Done"}}]"#,
        &tb.tz(),
    )
    .unwrap();
    let report = run_script(&sim, &steps).await.unwrap();
    assert!(report.errors.is_empty(), "{:?}", report.errors);
    // An edit that is not a press: a check-pass correction on the card.
    tb.chat
        .edit(
            &card,
            letopis_core::chat::Outbound::text(ChannelRef("5001".to_string()), "checked: fixed"),
        )
        .await
        .unwrap();
    let scorecard = build(&tb.chat, &report, &*tb.store).await.unwrap();
    assert_eq!(
        scorecard.days[0].answered, 1,
        "the press counts once; the check-pass edit does not"
    );
}

/// A press on a day with no sends is counted: the scorecard's day comes from the
/// press itself, not only from the log.
#[tokio::test]
async fn a_press_on_a_day_without_sends_is_counted() {
    let tb = Simbed::new();
    let report = Report {
        presses: vec![PressRecord {
            day: "2026-12-14".to_string(),
            msg: 7,
        }],
        ..Default::default()
    };
    let scorecard = build(&tb.chat, &report, &*tb.store).await.unwrap();
    assert_eq!(scorecard.days.len(), 1, "one day, from the press alone");
    let day = &scorecard.days[0];
    assert_eq!(day.day, "2026-12-14");
    assert_eq!(day.answered, 1, "the press counts on a day with no sends");
    assert_eq!(day.messages, 0, "nothing was sent that day");
}

/// A step whose time is before the previous step's time is a script error, naming
/// the step; an `until` stepping backward is caught too; equal times are fine.
#[test]
fn a_step_before_the_previous_one_is_a_script_error() {
    let tz = TimeZone::get("Europe/Sofia").unwrap();
    let err = parse_script(
        r#"[{"at": "2026-12-13T08:00", "say": "a"}, {"at": "2026-12-13T07:00", "say": "b"}]"#,
        &tz,
    )
    .unwrap_err();
    assert!(
        matches!(err, SimError::Script { step: 2, .. }),
        "the backward step is named: {err}"
    );
    let err = parse_script(
        r#"[{"at": "2026-12-13T08:00", "say": "a"}, {"until": "2026-12-13T07:00"}]"#,
        &tz,
    )
    .unwrap_err();
    assert!(
        matches!(err, SimError::Script { step: 2, .. }),
        "the backward until is named: {err}"
    );
    assert!(
        parse_script(
            r#"[{"at": "2026-12-13T08:00", "say": "a"}, {"at": "2026-12-13T08:00", "say": "b"}]"#,
            &tz
        )
        .is_ok()
    );
}

/// `Faults::arm` adds to the remaining count: two arms of one each fail two calls,
/// the third goes through.
#[tokio::test]
async fn fault_arming_adds_to_the_remaining_count() {
    let faults = Arc::new(Faults::new());
    let models = Arc::new(ScriptedModels::new());
    models.answer(Role::QuickPass, "ok");
    let faulty = FaultyModels::new(models, faults.clone());
    faults.arm(FaultWhat::Model, 1);
    faults.arm(FaultWhat::Model, 1);
    let request = ModelRequest::new(Role::QuickPass, "sys", "user");
    for attempt in 1..=2 {
        assert!(
            matches!(
                faulty.complete(request.clone()).await,
                Err(ModelError::Call(_))
            ),
            "armed call {attempt} fails"
        );
    }
    assert!(
        faulty.complete(request).await.is_ok(),
        "the count ran out after two armed calls"
    );
}

/// The lint's internal-number hit is case-insensitive: "Item 42" is as internal as
/// "item 42".
#[tokio::test]
async fn the_item_number_lint_is_case_insensitive() {
    let tb = Simbed::new();
    tb.chat
        .send(letopis_core::chat::Outbound::text(
            ChannelRef("5001".to_string()),
            "Item 42 is on the list",
        ))
        .await
        .unwrap();
    let report = run_script(&tb.sim(), &[]).await.unwrap();
    let scorecard = build(&tb.chat, &report, &*tb.store).await.unwrap();
    assert!(
        scorecard
            .lint
            .iter()
            .any(|hit| hit.kind == "internal number"),
        "the lint hit is there: {:?}",
        scorecard.lint
    );
}

/// Every expectation's result also goes to the JSONL log: one `expect` line per
/// expect step, naming what was checked and the verdict.
#[tokio::test]
async fn expect_results_go_to_the_jsonl_log() {
    let tb = Simbed::new();
    seed_anchor(
        &tb.store,
        "Buy milk",
        "2026-12-13",
        fixtures::ts("2026-12-13T06:00:00Z"),
    )
    .await;
    let sim = tb.sim();
    let steps = parse_script(
        r#"[{"at": "2026-12-13T08:00", "expect": {"item": "milk"}}]"#,
        &tb.tz(),
    )
    .unwrap();
    let report = run_script(&sim, &steps).await.unwrap();
    assert!(report.errors.is_empty(), "{:?}", report.errors);
    let all = tb.chat.events();
    let expects: Vec<_> = all.iter().filter(|e| e.kind == Kind::Expect).collect();
    assert_eq!(expects.len(), 1, "one expect line per expect step");
    assert!(
        expects[0].text.contains("milk"),
        "the line names what was checked: {}",
        expects[0].text
    );
    let text = std::fs::read_to_string(tb.dir.path().join("events.jsonl")).unwrap();
    assert!(
        text.contains("\"expect\""),
        "the line is in the log file: {text}"
    );
}

/// A press with an empty card text matches the newest card that still carries the
/// button: "" filters nothing, so the newest message with that button is pressed.
#[tokio::test]
async fn an_empty_card_press_matches_the_newest_card_with_the_button() {
    let tb = Simbed::new();
    let item = seed_anchor(
        &tb.store,
        "Buy milk",
        "2026-12-13",
        fixtures::ts("2026-12-13T06:00:00Z"),
    )
    .await;
    let older = tb
        .chat
        .send(card_outbound("old card about the milk", item))
        .await
        .unwrap();
    let newer = tb
        .chat
        .send(card_outbound("new card about the milk", item))
        .await
        .unwrap();
    let sim = tb.sim();
    let steps = parse_script(
        r#"[{"at": "2026-12-13T08:05", "press": {"card": "", "button": "Done"}}]"#,
        &tb.tz(),
    )
    .unwrap();
    let report = run_script(&sim, &steps).await.unwrap();
    assert!(report.errors.is_empty(), "{:?}", report.errors);
    let events = tb.chat.events();
    let spent = |id: &letopis_core::chat::MessageRef| {
        events
            .iter()
            .any(|e| e.kind == Kind::Edit && e.target.as_deref() == Some(id.id.as_str()))
    };
    assert!(spent(&newer), "the newest card with the button was pressed");
    assert!(!spent(&older), "the older card stands");
}

/// An edit line without a target (a hand-written or torn log) is skipped by the
/// press search, not taken to abort it: the send after it is still found.
#[tokio::test]
async fn a_targetless_edit_line_does_not_abort_the_press_search() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("events.jsonl");
    std::fs::write(
        &path,
        "{\"n\":1,\"at\":\"2026-12-13T08:00:00+02:00\",\"kind\":\"edit\",\"channel\":null,\"target\":null,\"text\":\"x\",\"buttons\":[],\"edits\":1,\"emoji\":null,\"interaction\":null}\n",
    )
    .unwrap();
    let chat = RecordingChat::open(Arc::new(FakeClock::new()), &path).unwrap();
    chat.send(card_outbound(
        "a card about milk",
        letopis_core::ids::ItemId::new(),
    ))
    .await
    .unwrap();
    assert!(
        chat.find_button_by_text("milk", "Done").is_some(),
        "the send after the targetless edit is still found"
    );
}

/// A renderer with one note: a real export would write it, so an empty vault dir
/// proves the export never ran.
struct OneNote;

impl NoteRenderer for OneNote {
    fn render_all(
        &self,
        _: &[Item],
        _: &[LinkInfo],
        _: jiff::civil::Date,
    ) -> Vec<(String, String)> {
        vec![("milk.md".to_string(), "# Milk\n".to_string())]
    }
}

impl PageNoteRenderer for OneNote {
    fn render_pages(
        &self,
        _: &[KnowledgePage],
        _: &std::collections::BTreeMap<letopis_core::ids::ItemId, String>,
    ) -> Vec<(String, String)> {
        Vec::new()
    }
}

/// A dream job as one tidy pass: the test's dream lane carries no dream modules.
struct DreamAsTidy(Tidy);

#[async_trait]
impl JobHandler for DreamAsTidy {
    async fn run(&self, _job: &Job) -> Result<(), JobFailure> {
        self.0
            .tidy()
            .await
            .map_err(|e| JobFailure::GiveUp(e.to_string()))?;
        Ok(())
    }
}

/// The sim never exports the vault: a day with a say, a tidy night and a check runs
/// no export — nothing under the vault dir and no pending `export_vault` job — even
/// though the lane carries the real export handler and the check queues an export on
/// demand. The skipped exports leave the report's counts out too.
#[tokio::test]
async fn a_sim_day_runs_no_vault_export() {
    let tb = Simbed::new();
    tb.models
        .answer_json(Role::QuickPass, task_reply("Buy milk"));
    tb.models
        .answer_json(Role::Check, json!({"fixes": [], "question": null}));
    tb.models.answer_json(Role::Tidy, json!({}));
    let vault_dir = tb.dir.path().join("vault");
    std::fs::create_dir_all(&vault_dir).unwrap();
    let deps = wrap(tb.deps(), tb.faults.clone());
    let main: Vec<(JobKind, Arc<dyn JobHandler>)> = vec![
        (
            JobKind::process_capture(),
            Arc::new(ProcessCapture::new(deps.clone(), None)),
        ),
        (
            JobKind::check_capture(),
            Arc::new(CheckCapture::new(deps.clone())),
        ),
        (
            JobKind::export_vault(),
            Arc::new(ExportVault::new(
                deps.clone(),
                Arc::new(OneNote),
                Arc::new(OneNote),
                Arc::new(DirVaultWriter::new(vault_dir.clone())),
            )),
        ),
    ];
    let dream: Vec<(JobKind, Arc<dyn JobHandler>)> = vec![(
        JobKind::dream(),
        Arc::new(DreamAsTidy(Tidy::new(deps.clone()))),
    )];
    let sim = Sim::with_faults(
        tb.clock.clone(),
        deps,
        tb.chat.clone(),
        main,
        dream,
        schedule(),
        dreaming(),
        tb.faults.clone(),
    );
    let steps = parse_script(
        r#"[
            {"at": "2026-12-13T08:05", "say": "milk and bread"},
            {"until": "2026-12-14T09:00"}
        ]"#,
        &tb.tz(),
    )
    .unwrap();
    let report = run_script(&sim, &steps).await.unwrap();
    assert!(report.errors.is_empty(), "{:?}", report.errors);
    assert_eq!(
        count_files(&vault_dir),
        0,
        "the sim wrote no vault note: the export never ran"
    );
    let late = fixtures::ts("2026-12-15T00:00:00Z");
    assert!(
        tb.store
            .claim(
                &[JobKind::export_vault()],
                late,
                SignedDuration::from_mins(5)
            )
            .await
            .unwrap()
            .is_none(),
        "no export job is pending: every one was completed at once"
    );
    assert!(
        !report.jobs.contains_key("export_vault"),
        "the skipped exports leave the counts out: {:?}",
        report.jobs
    );
    // The day's work ran: the capture processed, the check checked, the tidy night ran.
    assert!(
        report.jobs.contains_key("process_capture"),
        "{:?}",
        report.jobs
    );
    assert!(
        report.jobs.contains_key("check_capture"),
        "{:?}",
        report.jobs
    );
    assert!(report.jobs.contains_key("dream"), "{:?}", report.jobs);
}

/// The recorded outbound texts, in order: what the parity test compares.
fn send_texts(chat: &RecordingChat) -> Vec<String> {
    chat.events()
        .into_iter()
        .filter(|e| e.kind == Kind::Send)
        .map(|e| e.text)
        .collect()
}

/// The jump and the quarter walk agree over three days: the run gives the same
/// recorded outbound texts and the same job counts as `--quarter-steps` — while
/// stopping far fewer times (scheduled and retry times only, not every quarter
/// hour). No model fault here: a retried capture's receipt carries a "from
/// earlier" line when the retry ran two minutes or more late, and the two walks
/// run retries at different times — the real paths' parity lives in
/// `the_jump_and_the_quarter_walk_agree_on_the_real_paths` below.
#[tokio::test]
async fn the_jump_and_the_quarter_walk_agree_over_three_days() {
    let steps = parse_script(
        r#"[
            {"at": "2026-12-13T08:05", "say": "milk and bread"},
            {"until": "2026-12-14T08:00"},
            {"at": "2026-12-14T09:00", "say": "buy batteries"},
            {"until": "2026-12-15T08:00"},
            {"at": "2026-12-15T09:00", "say": "call the dentist"},
            {"until": "2026-12-16T08:00"}
        ]"#,
        &TimeZone::get("Europe/Sofia").unwrap(),
    )
    .unwrap();

    // The jump run: the sim's default walk.
    let jump = Simbed::new();
    jump.models
        .answer_json(Role::QuickPass, task_reply("Buy milk"));
    jump.models
        .answer_json(Role::QuickPass, task_reply("Buy batteries"));
    jump.models
        .answer_json(Role::QuickPass, task_reply("Call the dentist"));
    let jump_report = run_script(&jump.sim(), &steps).await.unwrap();
    assert!(jump_report.errors.is_empty(), "{:?}", jump_report.errors);
    let jump_texts = send_texts(&jump.chat);
    let jump_stops = jump_report.until_stops;
    assert!(
        jump_texts.iter().any(|t| t.contains("Call the dentist")),
        "the third capture was filed: {jump_texts:?}"
    );

    // The quarter walk: the same script on a fresh testbed.
    let walk = Simbed::new();
    walk.models
        .answer_json(Role::QuickPass, task_reply("Buy milk"));
    walk.models
        .answer_json(Role::QuickPass, task_reply("Buy batteries"));
    walk.models
        .answer_json(Role::QuickPass, task_reply("Call the dentist"));
    let report = run_script(&walk.sim().with_quarter_steps(), &steps)
        .await
        .unwrap();
    assert!(report.errors.is_empty(), "{:?}", report.errors);

    assert_eq!(
        send_texts(&walk.chat),
        jump_texts,
        "the outbound texts agree: the jump gives the same run"
    );
    assert_eq!(report.jobs, jump_report.jobs, "the job counts agree");
    assert_eq!(
        report.job_failures, jump_report.job_failures,
        "the failures agree"
    );
    assert_eq!(
        report.job_given_up, jump_report.job_given_up,
        "the give-ups agree"
    );
    // The jump stops at scheduled and retry times only: three days of quarter hours
    // are ~280 steps, the walk lands on the dozen stops that matter.
    assert!(
        report.until_stops > 200,
        "the quarter walk steps through the days: {}",
        report.until_stops
    );
    assert!(
        jump_stops < 40,
        "the jump stops only at scheduled and retry times: {jump_stops}"
    );
}

/// The summary carries the timing: wall time per step kind and the model-call
/// time; the scorecard carries both too.
#[tokio::test]
async fn the_summary_carries_the_step_and_model_times() {
    let tb = Simbed::new();
    tb.models.answer_json(Role::QuickPass, empty_reply());
    let sim = tb.sim();
    let steps = parse_script(
        r#"[
            {"at": "2026-12-13T08:05", "say": "milk and bread"},
            {"until": "2026-12-13T09:00"}
        ]"#,
        &tb.tz(),
    )
    .unwrap();
    let report = run_script(&sim, &steps).await.unwrap();
    assert!(report.errors.is_empty(), "{:?}", report.errors);
    let summary = report.summary();
    assert!(
        summary.contains("step times:"),
        "the summary names the step times: {summary}"
    );
    assert!(
        summary.contains("model calls:"),
        "the summary names the model-call time: {summary}"
    );
    assert!(
        report.step_times.contains_key("say") && report.step_times.contains_key("until"),
        "the times are there per kind: {:?}",
        report.step_times
    );
    let scorecard = build(&tb.chat, &report, &*tb.store).await.unwrap();
    assert!(
        !scorecard.totals.step_times.is_empty(),
        "the scorecard carries the step times: {:?}",
        scorecard.totals.step_times
    );
}

/// A dream-lane job: queues main-lane work for `now`, the way tidy, the summaries
/// and the dream run's proposals do — and an `eval` job with a past run time that
/// no lane handles, the stuck job `/eval` queues (commands.rs).
struct DreamQueuesEcho {
    deps: Deps,
}

impl DreamQueuesEcho {
    fn new(deps: Deps) -> Self {
        Self { deps }
    }
}

#[async_trait]
impl JobHandler for DreamQueuesEcho {
    async fn run(&self, job: &Job) -> Result<(), JobFailure> {
        let key = job.unique_key.clone().unwrap_or_else(|| job.id.to_string());
        let now = self.deps.clock.now();
        self.deps
            .store
            .enqueue(NewJob {
                kind: JobKind("echo".to_string()),
                payload: serde_json::json!({}),
                run_at: now,
                unique_key: Some(format!("echo:{key}")),
                max_attempts: 3,
            })
            .await
            .map_err(|e| JobFailure::Retry(e.to_string()))?;
        // Stuck and unhandled: a past run time no lane claims.
        let stuck = now
            .checked_sub(SignedDuration::from_hours(2))
            .unwrap_or(now);
        self.deps
            .store
            .enqueue(NewJob {
                kind: JobKind::eval(),
                payload: serde_json::json!({}),
                run_at: stuck,
                unique_key: Some(format!("eval:{key}")),
                max_attempts: 3,
            })
            .await
            .map_err(|e| JobFailure::Retry(e.to_string()))?;
        Ok(())
    }
}

/// A main-lane job: sends one line with the clock time it ran at — the walk's
/// timing shows in the recorded text.
struct EchoMain {
    deps: Deps,
}

impl EchoMain {
    fn new(deps: Deps) -> Self {
        Self { deps }
    }
}

#[async_trait]
impl JobHandler for EchoMain {
    async fn run(&self, _job: &Job) -> Result<(), JobFailure> {
        let at = self
            .deps
            .clock
            .now()
            .to_zoned_datetime(self.deps.clock.time_zone())
            .strftime("%H:%M");
        let outbound = Outbound::text(ChannelRef("5001".to_string()), format!("echo done at {at}"));
        self.deps
            .chat
            .send(outbound)
            .await
            .map_err(|e| JobFailure::Retry(e.to_string()))?;
        Ok(())
    }
}

/// The settle: a dream-lane job queues main-lane work for `now`. The walk runs it
/// in the same stop — the run ends at the dream's stop, so without the settle the
/// queued job stays unrun.
#[tokio::test]
async fn the_settle_runs_main_work_queued_at_the_stop() {
    let tb = Simbed::new();
    let deps = wrap(tb.deps(), tb.faults.clone());
    let main: Vec<(JobKind, Arc<dyn JobHandler>)> = vec![(
        JobKind("echo".to_string()),
        Arc::new(EchoMain::new(deps.clone())),
    )];
    let dream: Vec<(JobKind, Arc<dyn JobHandler>)> = vec![(
        JobKind::dream(),
        Arc::new(DreamQueuesEcho::new(deps.clone())),
    )];
    let sim = Sim::with_faults(
        tb.clock.clone(),
        deps,
        tb.chat.clone(),
        main,
        dream,
        schedule(),
        dreaming(),
        tb.faults.clone(),
    );
    // The run ends at the dream's stop (the quiet start, 01:00).
    let steps = parse_script(r#"[{"until": "2026-12-14T01:00"}]"#, &tb.tz()).unwrap();
    let report = run_script(&sim, &steps).await.unwrap();
    assert!(report.errors.is_empty(), "{:?}", report.errors);
    assert_eq!(
        report.jobs.get("echo"),
        Some(&1),
        "the queued main-lane job ran in the stop: {:?}",
        report.jobs
    );
    assert!(report.jobs.contains_key("dream"), "{:?}", report.jobs);
    assert_eq!(
        send_texts(&tb.chat),
        vec!["echo done at 01:00".to_string()],
        "the echo went out at the stop"
    );
    // The stuck eval job no lane handles is named in the summary.
    assert!(
        report.unhandled.contains_key("eval"),
        "the stuck eval job is listed: {:?}",
        report.unhandled
    );
    assert!(
        report.summary().contains("unhandled: eval ×1"),
        "the summary names the unhandled kind: {}",
        report.summary()
    );
}

/// A main-lane job that retries once, then files a task due today: the morning
/// message lists the anchor when the retry ran before the morning time. Fixed
/// text — the walk's timing must not change what it says. It records the sim
/// clock time of every run, so the test can tell *when* the retry ran.
struct RetryAnchor {
    deps: Deps,
    ran_at: Arc<Mutex<Vec<String>>>,
}

impl RetryAnchor {
    fn new(deps: Deps, ran_at: Arc<Mutex<Vec<String>>>) -> Self {
        Self { deps, ran_at }
    }
}

#[async_trait]
impl JobHandler for RetryAnchor {
    async fn run(&self, job: &Job) -> Result<(), JobFailure> {
        let now = self.deps.clock.now();
        let at = now
            .to_zoned_datetime(self.deps.clock.time_zone())
            .strftime("%H:%M:%S")
            .to_string();
        self.ran_at.lock().unwrap().push(at);
        if job.attempt < 2 {
            return Err(JobFailure::Retry("flaky: the first try fails".to_string()));
        }
        let today = now.to_zoned_datetime(self.deps.clock.time_zone()).date();
        let mut draft = ItemDraft::new(ItemKind::Task, "Retry anchor");
        draft.due = Some(today);
        let set = ChangeSet {
            run: RunKind::User,
            capture: None,
            ops: vec![ChangeOp::Create {
                draft,
                reason: "the retry test".to_string(),
            }],
            role: None,
            model: None,
        };
        self.deps
            .store
            .apply(set, now)
            .await
            .map_err(|e| JobFailure::Retry(e.to_string()))?;
        Ok(())
    }
}

/// The real-path scenario on `tb`: a stuck, unhandled `eval` job with a past run
/// time, and the retry job due at the say time — the retry runs behind the stuck
/// one.
async fn seed_real_paths(tb: &Simbed) {
    tb.store
        .enqueue(NewJob {
            kind: JobKind::eval(),
            payload: json!({}),
            run_at: fixtures::ts("2026-12-13T06:00:00Z"),
            unique_key: Some("eval:stuck".to_string()),
            max_attempts: 3,
        })
        .await
        .unwrap();
    // Due at the say time (08:15 local): the retry runs behind the stuck eval.
    tb.store
        .enqueue(NewJob {
            kind: JobKind("retry".to_string()),
            payload: json!({}),
            run_at: fixtures::ts("2026-12-13T06:15:00Z"),
            unique_key: Some("retry:once".to_string()),
            max_attempts: 3,
        })
        .await
        .unwrap();
}

/// The sim for the real-path parity test: process, morning, echo and retry on the
/// main lane; the dream lane queues the echo for `now` and a second stuck eval.
/// `retry_ran_at` collects the clock time of every retry run.
fn real_paths_sim(tb: &Simbed, retry_ran_at: Arc<Mutex<Vec<String>>>) -> Sim {
    let deps = wrap(tb.deps(), tb.faults.clone());
    let main: Vec<(JobKind, Arc<dyn JobHandler>)> = vec![
        (
            JobKind::process_capture(),
            Arc::new(ProcessCapture::new(deps.clone(), None)),
        ),
        (JobKind::morning(), Arc::new(Morning::new(deps.clone()))),
        (
            JobKind("echo".to_string()),
            Arc::new(EchoMain::new(deps.clone())),
        ),
        (
            JobKind("retry".to_string()),
            Arc::new(RetryAnchor::new(deps.clone(), retry_ran_at)),
        ),
    ];
    let dream: Vec<(JobKind, Arc<dyn JobHandler>)> = vec![(
        JobKind::dream(),
        Arc::new(DreamQueuesEcho::new(deps.clone())),
    )];
    Sim::with_faults(
        tb.clock.clone(),
        deps,
        tb.chat.clone(),
        main,
        dream,
        schedule(),
        dreaming(),
        tb.faults.clone(),
    )
}

/// Parity on the real paths: the dream lane queues main-lane work for `now`, and
/// a stuck unhandled job sits in front of the retry job. The jump and the quarter
/// walk give the same outbound texts and job counts — the retry runs before the
/// morning time in both, so the morning message lists its anchor in both. The say
/// sits on the quarter grid (08:15), so both walks reach the dream's 01:00 stop
/// exactly and the echo's clock time agrees.
///
/// The parity alone cannot see the strictly-ahead earliest-run query: the retry's
/// backoff (08:15:30) runs before the 08:30 morning job in both walks either way,
/// because `claim` takes the oldest `run_at` first. The jump-only timing assertion
/// below is what pins it: only the jump makes the backoff its own clock stop.
#[tokio::test]
async fn the_jump_and_the_quarter_walk_agree_on_the_real_paths() {
    let steps = parse_script(
        r#"[
            {"at": "2026-12-13T08:15", "say": "milk and bread"},
            {"until": "2026-12-14T09:00"}
        ]"#,
        &TimeZone::get("Europe/Sofia").unwrap(),
    )
    .unwrap();

    let jump_tb = Simbed::new();
    jump_tb
        .models
        .answer_json(Role::QuickPass, task_reply("Buy milk"));
    seed_real_paths(&jump_tb).await;
    let jump_retry = Arc::new(Mutex::new(Vec::new()));
    let jump_report = run_script(&real_paths_sim(&jump_tb, jump_retry.clone()), &steps)
        .await
        .unwrap();
    assert!(jump_report.errors.is_empty(), "{:?}", jump_report.errors);

    let walk_tb = Simbed::new();
    walk_tb
        .models
        .answer_json(Role::QuickPass, task_reply("Buy milk"));
    seed_real_paths(&walk_tb).await;
    let walk_retry = Arc::new(Mutex::new(Vec::new()));
    let walk_report = run_script(
        &real_paths_sim(&walk_tb, walk_retry.clone()).with_quarter_steps(),
        &steps,
    )
    .await
    .unwrap();
    assert!(walk_report.errors.is_empty(), "{:?}", walk_report.errors);

    assert_eq!(
        send_texts(&walk_tb.chat),
        send_texts(&jump_tb.chat),
        "the outbound texts agree"
    );
    assert_eq!(walk_report.jobs, jump_report.jobs, "the job counts agree");
    assert_eq!(
        walk_report.job_failures, jump_report.job_failures,
        "the failures agree"
    );
    assert_eq!(
        walk_report.job_given_up, jump_report.job_given_up,
        "the give-ups agree"
    );
    // The retry ran before the morning time in both: the anchor is in the morning
    // message, and the stuck eval job is named unhandled in both.
    let jump_texts = send_texts(&jump_tb.chat);
    let morning = jump_texts
        .iter()
        .find(|text| text.starts_with("Good morning"))
        .expect("the morning message went out");
    assert!(
        morning.contains("Retry anchor"),
        "the retry ran before the morning message: {morning}"
    );
    assert!(
        jump_texts
            .iter()
            .any(|text| text.starts_with("echo done at 01:00"))
    );
    assert!(
        jump_report.unhandled.contains_key("eval"),
        "the stuck eval job is named: {:?}",
        jump_report.unhandled
    );
    // Jump-only (the strictly-ahead earliest-run query): the retry's backoff,
    // 08:15:30, is a clock stop of its own in the jump, so the retry ran then.
    // The quarter walk has no such stop — its retry ran at the 08:30 quarter
    // hour, together with the morning job (whose run_at is later, so `claim`
    // takes it second).
    let jump_times = jump_retry.lock().unwrap();
    assert!(
        jump_times.iter().any(|at| at == "08:15:30"),
        "the jump stopped at the retry's backoff: {jump_times:?}"
    );
    let walk_times = walk_retry.lock().unwrap();
    assert!(
        !walk_times.iter().any(|at| at == "08:15:30"),
        "the quarter walk has no 08:15:30 stop: {walk_times:?}"
    );
}

#[tokio::test]
async fn an_optional_press_with_no_match_is_skipped_and_counted() {
    let tb = Simbed::new();
    let sim = tb.sim();
    let steps = parse_script(
        r#"[{"at":"2026-12-13T08:05","press":{"msg":99,"button":"Nope","optional":true}}]"#,
        &tb.tz(),
    )
    .unwrap();
    let report = run_script(&sim, &steps).await.unwrap();
    assert!(
        report.errors.is_empty(),
        "optional miss is not an error: {:?}",
        report.errors
    );
    assert_eq!(report.skipped_presses, 1);
    let scorecard = build(&tb.chat, &report, &*tb.store).await.unwrap();
    assert_eq!(scorecard.totals.skipped_presses, 1);
}

#[tokio::test]
async fn answer_all_presses_open_cards_newest_first_up_to_max() {
    use letopis_core::chat::{Button, ButtonAction, CardAction, ChannelRef, Outbound};

    let tb = Simbed::new();
    // Two cards with a "Done" button, sent at different times.
    let ch = ChannelRef("5001".to_string());
    let item_a = letopis_core::ids::ItemId::new();
    let item_b = letopis_core::ids::ItemId::new();
    let msg_a = tb
        .chat
        .send(Outbound {
            channel: ch.clone(),
            text: "older card".to_string(),
            buttons: vec![Button {
                label: "Done".to_string(),
                action: ButtonAction::Card {
                    item: item_a,
                    action: CardAction::Done,
                },
            }],
            button_rows: vec![],
            reply_to: None,
            images: vec![],
            lines: vec![],
        })
        .await
        .unwrap();
    let _msg_b = tb
        .chat
        .send(Outbound {
            channel: ch,
            text: "newer card".to_string(),
            buttons: vec![Button {
                label: "Done".to_string(),
                action: ButtonAction::Card {
                    item: item_b,
                    action: CardAction::Done,
                },
            }],
            button_rows: vec![],
            reply_to: None,
            images: vec![],
            lines: vec![],
        })
        .await
        .unwrap();
    let sim = tb.sim();
    // max 1: only the newest card is pressed.
    let steps = parse_script(
        r#"[{"at":"2026-12-13T08:05","answer_all":{"button":"Done","max":1}}]"#,
        &tb.tz(),
    )
    .unwrap();
    let report = run_script(&sim, &steps).await.unwrap();
    assert!(report.errors.is_empty(), "{:?}", report.errors);
    assert_eq!(report.presses.len(), 1);
    // Newest is msg_b (n=2), not msg_a (n=1).
    assert_ne!(report.presses[0].msg.to_string(), msg_a.id);
}

/// A waiting capture (model unavailable, no retry time) backs off and is filed
/// once the model answers; the jump and the quarter walk agree.
#[tokio::test]
async fn a_waiting_capture_is_filed_after_an_outage_and_jump_matches_walk() {
    let steps = parse_script(
        r#"[
            {"at": "2026-12-13T08:05", "say": "buy milk"},
            {"until": "2026-12-13T12:00"}
        ]"#,
        &TimeZone::get("Europe/Sofia").unwrap(),
    )
    .unwrap();

    let unavailable = || letopis_core::error::ModelError::Unavailable {
        tried: vec!["down".into()],
        retry_at: None,
        backed_off: true,
    };

    // Before the 3rd wait is over (5 + 10 + 20 min from 08:05 = 08:40), not filed.
    let before = Simbed::new();
    for _ in 0..3 {
        before.models.fail(Role::QuickPass, unavailable());
    }
    before
        .models
        .answer_json(Role::QuickPass, task_reply("Buy milk"));
    let early = parse_script(
        r#"[
            {"at": "2026-12-13T08:05", "say": "buy milk"},
            {"until": "2026-12-13T08:39"}
        ]"#,
        &TimeZone::get("Europe/Sofia").unwrap(),
    )
    .unwrap();
    run_script(&before.sim(), &early).await.unwrap();
    assert!(
        !send_texts(&before.chat)
            .iter()
            .any(|t| t.contains("Buy milk")),
        "not filed before the 3rd wait ends: {:?}",
        send_texts(&before.chat)
    );

    let jump = Simbed::new();
    for _ in 0..3 {
        jump.models.fail(Role::QuickPass, unavailable());
    }
    jump.models
        .answer_json(Role::QuickPass, task_reply("Buy milk"));
    let jump_report = run_script(&jump.sim(), &steps).await.unwrap();
    assert!(jump_report.errors.is_empty(), "{:?}", jump_report.errors);

    let walk = Simbed::new();
    for _ in 0..3 {
        walk.models.fail(Role::QuickPass, unavailable());
    }
    walk.models
        .answer_json(Role::QuickPass, task_reply("Buy milk"));
    let walk_report = run_script(&walk.sim().with_quarter_steps(), &steps)
        .await
        .unwrap();
    assert!(walk_report.errors.is_empty(), "{:?}", walk_report.errors);

    let jump_texts = send_texts(&jump.chat);
    let walk_texts = send_texts(&walk.chat);
    assert_eq!(walk_texts, jump_texts, "the outbound texts agree");
    assert_eq!(walk_report.jobs, jump_report.jobs, "the job counts agree");
    let receipts: Vec<_> = jump_texts
        .iter()
        .filter(|t| t.contains("Buy milk"))
        .collect();
    assert_eq!(receipts.len(), 1, "filed once: {jump_texts:?}");
    assert!(
        !jump_texts.iter().any(|t| t.contains("couldn't file")),
        "no give-up: {jump_texts:?}"
    );

    let captures = jump
        .store
        .recent_captures(jiff::Timestamp::UNIX_EPOCH, 10)
        .await
        .unwrap();
    assert_eq!(captures.len(), 1);
    assert_eq!(
        captures[0].status,
        letopis_core::capture::CaptureStatus::Filed
    );
}
