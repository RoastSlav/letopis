//! The nightly dreaming run against the in-memory store, scripted models and a fake
//! clock.

// Test code fails loudly on broken preconditions; R6's ban on unwrap/expect/panic is for
// library code (same reason as the testkit's crate-level allow).
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use common::Testbed;
use common::dream;
use jiff::civil::Date;
use jiff::{SignedDuration, Timestamp};
use letopis_core::capture::{CaptureKind, CaptureSource, NewCapture};
use letopis_core::change::{ChangeOp, ChangeSet, ItemDraft, ItemPatch, RunKind, UndoTarget};
use letopis_core::error::{ModelError, StoreError};
use letopis_core::ids::RunId;
use letopis_core::item::{ItemKind, Sensitivity};
use letopis_core::job::{Job, JobKind, NewJob};
use letopis_core::model::{ModelRequest, Role};
use letopis_core::ports::{CaptureRepo, Clock, JobQueue, KnowledgeWrite, KvStore};
use letopis_engine::dream::{Dream, DreamModule, DreamRun, DreamSettings, ModuleReport};
use letopis_engine::dream::{LAST_RUN_KEY, REPORT_PREFIX};
use letopis_engine::error::EngineError;
use letopis_engine::review::REVIEW_ANSWER_REASON;
use letopis_testkit::fixtures::ts;
use letopis_testkit::{Hook, HookedStore};
use serde_json::{Value, json};
use std::str::FromStr;
use std::sync::{Arc, Mutex};

/// The report key of the night the clock sits in.
const TONIGHT: &str = "dream:report:2026-12-09";

/// Sets the clock inside the quiet window and records a last completed dream run an
/// hour ago, so the wake gate has a watermark to look past.
async fn night_with_last_run() -> Testbed {
    let tb = Testbed::new();
    dream::set_quiet_night(&tb).await;
    tb
}

/// A quiet night — nothing new since the last run — no model call, the report
/// says quiet, the job completes and the watermark moves.
#[tokio::test]
async fn a_quiet_night_runs_no_module() {
    let tb = night_with_last_run().await;

    Dream::new(tb.deps(), dream::dream_settings())
        .run(tb.clock.today())
        .await
        .unwrap();

    assert!(
        tb.models.requests().is_empty(),
        "a quiet night makes no model call: {:?}",
        tb.models.requests()
    );
    let report = tb.store.kv_get(TONIGHT).await.unwrap().expect("the report");
    assert_eq!(report["quiet"], json!(true));
    assert_eq!(
        report["gate"],
        json!({"captures": 0, "review_answers": 0, "corrections": 0, "undone_runs": 0})
    );
    assert_eq!(report["modules"], json!([]));
    // The watermark moved: the night is recorded as completed.
    assert_eq!(
        tb.store.kv_get(LAST_RUN_KEY).await.unwrap(),
        Some(json!(dream::INSIDE_WINDOW))
    );
}
/// A new capture wakes the night: the tidy module runs (the scripted model
/// answers it) and the report lists it with the gate's counts.
#[tokio::test]
async fn a_new_capture_wakes_the_night_and_tidy_runs() {
    let tb = night_with_last_run().await;
    // An item changed tonight, so tidy has something to look over; the capture is what
    // wakes the gate (a seeded item is a create, not one of the gate's signals).
    tb.seed(letopis_core::item::ItemKind::Note, "A note from tonight")
        .await;
    tb.save_enriched_capture("remember the milk").await;
    // An empty-but-valid tidy reply: the call happens, nothing is applied.
    tb.models.answer_json(Role::Tidy, json!({}));

    Dream::new(tb.deps(), dream::dream_settings())
        .run(tb.clock.today())
        .await
        .unwrap();

    assert_eq!(
        tb.models.requests_for(Role::Tidy).len(),
        1,
        "the tidy module made its one call"
    );
    let report = tb.store.kv_get(TONIGHT).await.unwrap().expect("the report");
    assert_eq!(report["quiet"], json!(false));
    assert_eq!(report["gate"]["captures"], json!(1));
    assert_eq!(
        report["modules"],
        json!([{"name": "tidy", "status": "ran"}])
    );
}

/// A night whose tidy applied something records the counts line in the report —
/// the morning's Overnight section reads it from there.
#[tokio::test]
async fn a_tidy_that_applied_reports_its_counts() {
    let tb = night_with_last_run().await;
    // Seeded oldest first, so the shown list is newest first: "The car" (#1) then
    // "Car noise" (#2), as the tidy tests seed them.
    tb.seed(ItemKind::Note, "Car noise").await;
    tb.seed(ItemKind::Project, "The car").await;
    tb.save_enriched_capture("remember the milk").await;
    // The tidy reply refiles the note as a task of the project.
    tb.models.answer_json(
        Role::Tidy,
        json!({
            "refile": [{"item": 2, "kind": "task", "project": 1, "topics": null,
                        "why": "it is a concrete step"}],
            "merge_topics": [],
            "duplicates": []
        }),
    );

    Dream::new(tb.deps(), dream::dream_settings())
        .run(tb.clock.today())
        .await
        .unwrap();

    let report = tb.store.kv_get(TONIGHT).await.unwrap().expect("the report");
    assert_eq!(
        report["modules"],
        json!([{"name": "tidy", "status": "ran", "reason": "tidied 1 (1 refiled)"}]),
        "the report carries the counts line"
    );
}

/// A module that makes one model call through the run's deps — and so spends the budget.
struct CallModule {
    name: &'static str,
}

#[async_trait::async_trait]
impl DreamModule for CallModule {
    fn name(&self) -> &'static str {
        self.name
    }
    async fn run(&self, ctx: &mut DreamRun) -> Result<ModuleReport, EngineError> {
        let request = ModelRequest {
            role: Role::Tidy,
            system: String::new(),
            user: "count me".to_string(),
            images: Vec::new(),
            json: false,
            reasoning: false,
            sensitivity: Sensitivity::Normal,
        };
        ctx.deps().models.complete(request).await?;
        Ok(ModuleReport {
            detail: Some("one call".to_string()),
        })
    }
}

/// With `max_model_calls = 1`, the first module spends the only call; the
/// second is skipped with reason `budget`.
#[tokio::test]
async fn the_budget_skips_the_second_module() {
    let tb = night_with_last_run().await;
    tb.save_enriched_capture("wake the night").await;
    tb.models.answer(Role::Tidy, "ok");
    let dream = Dream::new(
        tb.deps(),
        DreamSettings {
            max_model_calls: 1,
            ..dream::dream_settings()
        },
    )
    .with_modules(vec![
        Arc::new(CallModule { name: "first" }),
        Arc::new(CallModule { name: "second" }),
    ]);

    dream.run(tb.clock.today()).await.unwrap();

    assert_eq!(
        tb.models.requests().len(),
        1,
        "only the first module's call went through"
    );
    let report = tb.store.kv_get(TONIGHT).await.unwrap().expect("the report");
    assert_eq!(
        report["modules"],
        json!([
            {"name": "first", "status": "ran", "reason": "one call"},
            {"name": "second", "status": "skipped", "reason": "budget"},
        ])
    );
}

/// A module that needs no model call (`min_calls() == 0`): the budget never holds
/// it back — it runs on a spent budget, the night completes and the watermark moves.
struct NoCallModule;

#[async_trait::async_trait]
impl DreamModule for NoCallModule {
    fn name(&self) -> &'static str {
        "no_calls"
    }
    fn min_calls(&self) -> u32 {
        0
    }
    async fn run(&self, _ctx: &mut DreamRun) -> Result<ModuleReport, EngineError> {
        Ok(ModuleReport::default())
    }
}

#[tokio::test]
async fn a_module_needing_no_calls_runs_on_a_spent_budget() {
    let tb = night_with_last_run().await;
    tb.save_enriched_capture("wake the night").await;
    tb.models.answer(Role::Tidy, "ok");
    let dream = Dream::new(
        tb.deps(),
        DreamSettings {
            max_model_calls: 1,
            ..dream::dream_settings()
        },
    )
    .with_modules(vec![
        Arc::new(CallModule { name: "first" }),
        Arc::new(NoCallModule),
    ]);

    dream.run(tb.clock.today()).await.unwrap();

    let report = tb.store.kv_get(TONIGHT).await.unwrap().expect("the report");
    assert_eq!(
        report["modules"],
        json!([
            {"name": "first", "status": "ran", "reason": "one call"},
            {"name": "no_calls", "status": "ran"},
        ]),
        "the no-call module ran on the spent budget: {report}"
    );
    assert_eq!(
        tb.store.kv_get(LAST_RUN_KEY).await.unwrap(),
        Some(json!(dream::INSIDE_WINDOW)),
        "the night completed; the watermark moved"
    );
}

/// A module that fails with a fixed error and makes no model call.
struct ErrModule;

#[async_trait::async_trait]
impl DreamModule for ErrModule {
    fn name(&self) -> &'static str {
        "broken"
    }
    fn min_calls(&self) -> u32 {
        0
    }
    async fn run(&self, _ctx: &mut DreamRun) -> Result<ModuleReport, EngineError> {
        Err(EngineError::Store(StoreError::Backend(
            "the store is down".to_string(),
        )))
    }
}

/// A module that needs calls but fails for another reason before asking for one.
struct FailBeforeCallModule;

#[async_trait::async_trait]
impl DreamModule for FailBeforeCallModule {
    fn name(&self) -> &'static str {
        "fails_before_calling"
    }
    async fn run(&self, _ctx: &mut DreamRun) -> Result<ModuleReport, EngineError> {
        Err(EngineError::Store(StoreError::Backend(
            "the store is down".to_string(),
        )))
    }
}

/// A real failure of a no-call module after an earlier module's refused call is a
/// `failed`, not a budget stop: the refusal belongs to the earlier module, and this
/// module's own run refused nothing.
#[tokio::test]
async fn a_real_failure_of_a_no_call_module_after_an_earlier_refusal_is_reported_as_failed() {
    let tb = night_with_last_run().await;
    tb.save_enriched_capture("wake the night").await;
    tb.models.answer(Role::Tidy, "ok");
    let dream = Dream::new(
        tb.deps(),
        DreamSettings {
            max_model_calls: 1,
            ..dream::dream_settings()
        },
    )
    .with_modules(vec![Arc::new(GreedyModule), Arc::new(ErrModule)]);

    dream.run(tb.clock.today()).await.unwrap();

    let report = tb.store.kv_get(TONIGHT).await.unwrap().expect("the report");
    let modules = report["modules"].as_array().expect("the modules");
    assert_eq!(
        modules[0]["status"],
        json!("stopped"),
        "the greedy module stopped: {report}"
    );
    assert_eq!(
        modules[1]["status"],
        json!("failed"),
        "the no-call module's real failure is a failure, not a budget stop: {report}"
    );
    assert!(
        modules[1]["reason"]
            .as_str()
            .expect("the reason")
            .contains("the store is down"),
        "the report carries the error: {report}"
    );
}

/// A module that needs calls but fails for another reason before asking for one is a
/// `failed`: no call was refused during its own run, so the budget is not the reason.
#[tokio::test]
async fn a_call_needing_module_that_fails_before_asking_is_reported_as_failed() {
    let tb = night_with_last_run().await;
    tb.save_enriched_capture("wake the night").await;
    let dream = Dream::new(tb.deps(), dream::dream_settings())
        .with_modules(vec![Arc::new(FailBeforeCallModule)]);

    dream.run(tb.clock.today()).await.unwrap();

    let report = tb.store.kv_get(TONIGHT).await.unwrap().expect("the report");
    let modules = report["modules"].as_array().expect("the modules");
    assert_eq!(
        modules[0]["status"],
        json!("failed"),
        "the module failed, it did not stop: {report}"
    );
    assert!(
        modules[0]["reason"]
            .as_str()
            .expect("the reason")
            .contains("the store is down"),
        "the report carries the error: {report}"
    );
}

/// A module that errors does not lose the night: the next module still runs and
/// the report shows the error.
#[tokio::test]
async fn a_failing_module_does_not_lose_the_night() {
    let tb = night_with_last_run().await;
    tb.save_enriched_capture("wake the night").await;
    // The first call fails (the scripted queue is per role, in order); the second gets
    // an answer.
    tb.models.fail(
        Role::Tidy,
        ModelError::Call("the provider is down".to_string()),
    );
    tb.models.answer(Role::Tidy, "ok");
    let dream = Dream::new(tb.deps(), dream::dream_settings()).with_modules(vec![
        Arc::new(CallModule { name: "broken" }),
        Arc::new(CallModule { name: "healthy" }),
    ]);

    dream.run(tb.clock.today()).await.unwrap();

    let report = tb.store.kv_get(TONIGHT).await.unwrap().expect("the report");
    let modules = report["modules"].as_array().expect("the modules");
    assert_eq!(modules[0]["name"], json!("broken"));
    assert_eq!(modules[0]["status"], json!("failed"));
    assert!(
        modules[0]["reason"]
            .as_str()
            .expect("the error")
            .contains("the provider is down"),
        "the report shows the error: {modules:?}"
    );
    assert_eq!(modules[1]["name"], json!("healthy"));
    assert_eq!(modules[1]["status"], json!("ran"));
}

/// A module that calls the model three times: with a budget of one, the second call is
/// refused and the module stops cleanly (`stopped`), not `failed`.
struct GreedyModule;

#[async_trait::async_trait]
impl DreamModule for GreedyModule {
    fn name(&self) -> &'static str {
        "greedy"
    }
    async fn run(&self, ctx: &mut DreamRun) -> Result<ModuleReport, EngineError> {
        for _ in 0..3 {
            let request = ModelRequest {
                role: Role::Tidy,
                system: String::new(),
                user: "keep going".to_string(),
                images: Vec::new(),
                json: false,
                reasoning: false,
                sensitivity: Sensitivity::Normal,
            };
            ctx.deps().models.complete(request).await?;
        }
        Ok(ModuleReport::default())
    }
}

/// A module that hits the
/// model-call budget stops cleanly — the report says `stopped`, and the modules after
/// it are skipped with reason `budget`.
#[tokio::test]
async fn a_module_that_outruns_the_budget_stops_cleanly() {
    let tb = night_with_last_run().await;
    tb.save_enriched_capture("wake the night").await;
    for _ in 0..3 {
        tb.models.answer(Role::Tidy, "ok");
    }
    let dream = Dream::new(
        tb.deps(),
        DreamSettings {
            max_model_calls: 1,
            ..dream::dream_settings()
        },
    )
    .with_modules(vec![
        Arc::new(GreedyModule),
        Arc::new(CallModule { name: "later" }),
    ]);

    dream.run(tb.clock.today()).await.unwrap();

    assert_eq!(
        tb.models.requests().len(),
        1,
        "the refused call never reached the provider"
    );
    let report = tb.store.kv_get(TONIGHT).await.unwrap().expect("the report");
    assert_eq!(
        report["modules"],
        json!([
            {"name": "greedy", "status": "stopped", "reason": "budget"},
            {"name": "later", "status": "skipped", "reason": "budget"},
        ])
    );
}

/// A module whose model call is refused by the monthly budget stops cleanly —
/// the report says `stopped`, reason `budget`, not `failed` (the night's own call
/// budget is untouched).
#[tokio::test]
async fn a_module_refused_by_the_monthly_budget_stops_cleanly() {
    let tb = night_with_last_run().await;
    tb.save_enriched_capture("wake the night").await;
    tb.models.fail(
        Role::Tidy,
        ModelError::BudgetSpent {
            detail: "the monthly budget refused the cloud calls".to_string(),
        },
    );
    let dream = Dream::new(tb.deps(), dream::dream_settings())
        .with_modules(vec![Arc::new(CallModule { name: "spent" })]);

    dream.run(tb.clock.today()).await.unwrap();

    let report = tb.store.kv_get(TONIGHT).await.unwrap().expect("the report");
    assert_eq!(
        report["modules"],
        json!([{"name": "spent", "status": "stopped", "reason": "budget"}])
    );
}

/// A module that needs more calls than remain is skipped before it starts
/// — tidy needs its call plus the repair, so with one call left it does not run and
/// does not waste the last call on a repair it cannot finish.
#[tokio::test]
async fn tidy_is_skipped_when_one_call_is_left() {
    let tb = night_with_last_run().await;
    tb.save_enriched_capture("wake the night").await;
    let dream = Dream::new(
        tb.deps(),
        DreamSettings {
            max_model_calls: 1,
            ..dream::dream_settings()
        },
    );

    dream.run(tb.clock.today()).await.unwrap();

    assert!(
        tb.models.requests().is_empty(),
        "tidy made no call: {:?}",
        tb.models.requests()
    );
    let report = tb.store.kv_get(TONIGHT).await.unwrap().expect("the report");
    assert_eq!(
        report["modules"],
        json!([{"name": "tidy", "status": "skipped", "reason": "budget"}])
    );
}

/// A module that records it ran, for the interactive-first tests.
#[derive(Default)]
struct Marker {
    ran: Mutex<Vec<String>>,
}

/// The marker module: records that it started, makes no model call.
struct MarkerModule {
    marker: Arc<Marker>,
}

#[async_trait::async_trait]
impl DreamModule for MarkerModule {
    fn name(&self) -> &'static str {
        "marker"
    }
    async fn run(&self, _ctx: &mut DreamRun) -> Result<ModuleReport, EngineError> {
        self.marker.ran.lock().unwrap().push("marker".to_string());
        Ok(ModuleReport::default())
    }
}

/// Interactive first: with a capture job queued, the module waits for the queue to
/// drain before it starts. Paused time makes the poll and the two-minute bound fake:
/// the drain completes the job after one poll, and the module still runs.
#[tokio::test(start_paused = true)]
async fn a_queued_capture_job_delays_the_module_until_the_queue_drains() {
    let tb = night_with_last_run().await;
    tb.save_enriched_capture("wake the night").await;
    let job = tb
        .store
        .enqueue(NewJob {
            kind: JobKind::process_capture(),
            payload: json!({}),
            run_at: ts(dream::INSIDE_WINDOW),
            unique_key: None,
            max_attempts: 3,
        })
        .await
        .unwrap()
        .expect("the job enqueues");
    // The queue drains after one poll interval.
    let store = tb.store.clone();
    let drain = tokio::spawn(async move {
        tokio::time::sleep(std::time::Duration::from_secs(2)).await;
        store.complete(job, ts(dream::INSIDE_WINDOW)).await.unwrap();
    });
    let marker = Arc::new(Marker::default());
    let dream =
        Dream::new(tb.deps(), dream::dream_settings()).with_modules(vec![Arc::new(MarkerModule {
            marker: marker.clone(),
        })]);
    let date = tb.clock.today();
    let run = tokio::spawn(async move { dream.run(date).await.unwrap() });
    run.await.unwrap();
    drain.await.unwrap();
    assert_eq!(&*marker.ran.lock().unwrap(), &["marker".to_string()]);
}

/// The wait is bounded by the clock: a queue that never drains starts the module after
/// two minutes of clock time, not forever.
#[tokio::test(start_paused = true)]
async fn the_wait_for_the_queue_is_bounded_by_the_clock() {
    let tb = night_with_last_run().await;
    tb.save_enriched_capture("wake the night").await;
    tb.store
        .enqueue(NewJob {
            kind: JobKind::process_capture(),
            payload: json!({}),
            run_at: ts(dream::INSIDE_WINDOW),
            unique_key: None,
            max_attempts: 3,
        })
        .await
        .expect("the job enqueues");
    let marker = Arc::new(Marker::default());
    let dream =
        Dream::new(tb.deps(), dream::dream_settings()).with_modules(vec![Arc::new(MarkerModule {
            marker: marker.clone(),
        })]);
    let date = tb.clock.today();
    let run = tokio::spawn(async move { dream.run(date).await.unwrap() });
    // Wait on the actual condition, not a fixed pass count: the progress
    // note is written just before the module starts waiting for the queue, so once it
    // is there the dream task has computed its two-minute bound. A real-time limit
    // bounds the wait — on a busy machine the dream task may not run during quick
    // passes, and a pass count would move the clock before the bound exists, which
    // would strand the wait.
    let note = letopis_engine::dream::DoneState::key(date);
    let start = std::time::Instant::now();
    while tb.store.kv_get(&note).await.unwrap().is_none() {
        assert!(
            start.elapsed() <= std::time::Duration::from_secs(2),
            "the dream never reached its interactive wait"
        );
        tokio::task::yield_now().await;
    }
    // Move the clock past the two-minute bound: the wait ends and the module starts.
    tb.clock.advance(SignedDuration::from_mins(3));
    run.await.unwrap();
    assert_eq!(&*marker.ran.lock().unwrap(), &["marker".to_string()]);
}

/// The report is stored and only the 14 newest are kept, older ones deleted.
#[tokio::test]
async fn only_the_fourteen_newest_reports_are_kept() {
    // The testbed's default clock (2026-12-08 10:00 UTC) with a last run the day
    // before: a quiet night, so the window and the budget do not matter here.
    let tb = Testbed::new();
    tb.store
        .kv_set(LAST_RUN_KEY, &json!("2026-12-07T10:00:00Z"))
        .await
        .unwrap();
    // Sixteen older night reports.
    for day in 1..=16 {
        let key = format!("{REPORT_PREFIX}2026-11-{day:02}");
        tb.store
            .kv_set(&key, &json!({"quiet": true}))
            .await
            .unwrap();
    }

    Dream::new(tb.deps(), dream::dream_settings())
        .run(tb.clock.today())
        .await
        .unwrap();

    let keys = tb.store.kv_keys(REPORT_PREFIX).await.unwrap();
    assert_eq!(keys.len(), 14, "the 14 newest are kept: {keys:?}");
    assert!(keys.contains(&"dream:report:2026-12-08".to_string()));
    assert!(keys.contains(&"dream:report:2026-11-16".to_string()));
    assert!(!keys.contains(&"dream:report:2026-11-01".to_string()));
    assert!(!keys.contains(&"dream:report:2026-11-02".to_string()));
    assert!(!keys.contains(&"dream:report:2026-11-03".to_string()));
}

/// A module that snapshots the night's progress note when it starts. The
/// incremental-write test uses it to see what a retried dream would find.
struct SnapshotModule {
    seen: Arc<Mutex<Value>>,
}

#[async_trait::async_trait]
impl DreamModule for SnapshotModule {
    fn name(&self) -> &'static str {
        "snapshot"
    }
    async fn run(&self, ctx: &mut DreamRun) -> Result<ModuleReport, EngineError> {
        let note = ctx
            .deps()
            .store
            .kv_get(&letopis_engine::dream::DoneState::key(
                ctx.deps().clock.today(),
            ))
            .await
            .unwrap();
        *self.seen.lock().unwrap() = note.unwrap_or(Value::Null);
        Ok(ModuleReport::default())
    }
}

/// A retried dream does not run a completed module again. With tidy recorded in
/// `dream:done:<date>`, the retry skips it, reuses its report line, and spends only the
/// budget that is left.
#[tokio::test]
async fn a_retry_does_not_run_a_completed_module_again() {
    let tb = night_with_last_run().await;
    tb.save_enriched_capture("wake the night").await;
    // The first attempt completed tidy (one model call) and then died.
    let done = json!({
        "modules": [{"name": "tidy", "status": "ran", "reason": "tidied overnight"}],
        "calls_used": 1,
    });
    tb.store
        .kv_set(
            &letopis_engine::dream::DoneState::key(tb.clock.today()),
            &done,
        )
        .await
        .unwrap();
    tb.models.answer(Role::Tidy, "ok");
    let dream = Dream::new(
        tb.deps(),
        DreamSettings {
            max_model_calls: 2,
            ..dream::dream_settings()
        },
    )
    .with_modules(vec![
        Arc::new(CallModule { name: "tidy" }),
        Arc::new(CallModule { name: "later" }),
    ]);

    dream.run(tb.clock.today()).await.unwrap();

    // Only the "later" module called the model: the recorded tidy was skipped.
    assert_eq!(
        tb.models.requests().len(),
        1,
        "the completed module made no new call"
    );
    let report = tb.store.kv_get(TONIGHT).await.unwrap().expect("the report");
    assert_eq!(
        report["modules"],
        json!([
            {"name": "tidy", "status": "ran", "reason": "tidied overnight"},
            {"name": "later", "status": "ran", "reason": "one call"},
        ])
    );
    // The progress note now holds both modules and the calls spent (1 recorded + 1).
    let note = tb
        .store
        .kv_get(&letopis_engine::dream::DoneState::key(tb.clock.today()))
        .await
        .unwrap()
        .expect("the note");
    assert_eq!(note["calls_used"], json!(2));
    assert_eq!(note["modules"].as_array().unwrap().len(), 2);
}

/// A module that records the night's run id it runs under.
struct RunIdModule {
    seen: Arc<Mutex<Option<RunId>>>,
}

#[async_trait::async_trait]
impl DreamModule for RunIdModule {
    fn name(&self) -> &'static str {
        "run_id"
    }
    async fn run(&self, ctx: &mut DreamRun) -> Result<ModuleReport, EngineError> {
        *self.seen.lock().unwrap() = Some(ctx.run_id());
        Ok(ModuleReport::default())
    }
}

/// A retried night keeps its run id: the seeded note's id is what the modules run
/// under, and the note written back still carries it.
#[tokio::test]
async fn a_retried_night_keeps_its_run_id() {
    let tb = night_with_last_run().await;
    tb.save_enriched_capture("wake the night").await;
    let run_id = RunId::new();
    let done = json!({
        "modules": [{"name": "earlier", "status": "ran", "reason": "done before"}],
        "calls_used": 0,
        "run_id": run_id.to_string(),
    });
    tb.store
        .kv_set(
            &letopis_engine::dream::DoneState::key(tb.clock.today()),
            &done,
        )
        .await
        .unwrap();
    let seen = Arc::new(Mutex::new(None));
    let dream = Dream::new(tb.deps(), dream::dream_settings())
        .with_modules(vec![Arc::new(RunIdModule { seen: seen.clone() })]);

    dream.run(tb.clock.today()).await.unwrap();

    assert_eq!(
        *seen.lock().unwrap(),
        Some(run_id),
        "the module runs under the seeded run id"
    );
    let note = tb
        .store
        .kv_get(&letopis_engine::dream::DoneState::key(tb.clock.today()))
        .await
        .unwrap()
        .expect("the note");
    assert_eq!(
        note["run_id"],
        json!(run_id.to_string()),
        "the note written back carries the seeded run id: {note}"
    );
}

/// A module that records the run's start time it sees.
struct StartedModule {
    seen: Arc<Mutex<Option<Timestamp>>>,
}

#[async_trait::async_trait]
impl DreamModule for StartedModule {
    fn name(&self) -> &'static str {
        "started"
    }
    async fn run(&self, ctx: &mut DreamRun) -> Result<ModuleReport, EngineError> {
        *self.seen.lock().unwrap() = Some(ctx.started());
        Ok(ModuleReport::default())
    }
}

/// A retried night keeps its first start: the note's start is what the night's
/// modules sample from (the grader's window), and the note written back still
/// carries it — not the retry's own now.
#[tokio::test]
async fn a_retried_night_keeps_its_first_start() {
    let tb = night_with_last_run().await;
    tb.save_enriched_capture("wake the night").await;
    // The night's first start: an hour before the clock sits.
    let first_start = dream::AN_HOUR_AGO;
    let done = json!({
        "modules": [{"name": "earlier", "status": "ran", "reason": "done before"}],
        "calls_used": 0,
        "started": first_start,
    });
    tb.store
        .kv_set(
            &letopis_engine::dream::DoneState::key(tb.clock.today()),
            &done,
        )
        .await
        .unwrap();
    let seen = Arc::new(Mutex::new(None));
    let dream = Dream::new(tb.deps(), dream::dream_settings())
        .with_modules(vec![Arc::new(StartedModule { seen: seen.clone() })]);

    dream.run(tb.clock.today()).await.unwrap();

    assert_eq!(
        *seen.lock().unwrap(),
        Some(ts(first_start)),
        "the module sees the night's first start, not the retry's"
    );
    let note = tb
        .store
        .kv_get(&letopis_engine::dream::DoneState::key(tb.clock.today()))
        .await
        .unwrap()
        .expect("the note");
    assert_eq!(
        note["started"],
        json!(first_start),
        "the note written back carries the first start: {note}"
    );
}

/// The progress note is written after every module, so a timeout or a store
/// outage loses at most the module in flight. The second module sees the first one
/// recorded while the run is still going.
#[tokio::test]
async fn the_progress_note_is_written_after_every_module() {
    let tb = night_with_last_run().await;
    tb.save_enriched_capture("wake the night").await;
    let seen = Arc::new(Mutex::new(Value::Null));
    let dream = Dream::new(tb.deps(), dream::dream_settings()).with_modules(vec![
        Arc::new(CallModule { name: "first" }),
        Arc::new(SnapshotModule { seen: seen.clone() }),
    ]);
    // The first module needs an answer; the snapshot module makes no call.
    tb.models.answer(Role::Tidy, "ok");

    dream.run(tb.clock.today()).await.unwrap();

    // When the second module started, the first was already recorded.
    let seen = seen.lock().unwrap().clone();
    assert_eq!(
        seen["modules"],
        json!([{"name": "first", "status": "ran", "reason": "one call"}]),
        "the note holds the completed module: {seen}"
    );
    // After the run, both are recorded and the call spent is counted.
    let note = tb
        .store
        .kv_get(&letopis_engine::dream::DoneState::key(tb.clock.today()))
        .await
        .unwrap()
        .expect("the note");
    assert_eq!(note["calls_used"], json!(1));
    assert_eq!(note["modules"].as_array().unwrap().len(), 2);
}

/// The gate counts captures by save time — a capture said before the watermark
/// but saved after it (a delayed voice note) still wakes the night, where the said-time
/// listing would have called it quiet.
#[tokio::test]
async fn a_capture_saved_after_the_watermark_wakes_the_night() {
    let tb = night_with_last_run().await;
    // Said three days ago (before the watermark an hour ago), saved now (after it).
    let said_before = tb.clock.now() - SignedDuration::from_hours(72);
    let capture = NewCapture {
        source: CaptureSource::Discord,
        kind: CaptureKind::Voice,
        raw_text: String::new(),
        files: Vec::new(),
        said_at: said_before,
        channel: Some("dm".to_string()),
        imported_from: None,
        sensitivity: Sensitivity::Normal,
    };
    tb.store
        .save_capture(capture, tb.clock.now())
        .await
        .unwrap();

    Dream::new(tb.deps(), dream::dream_settings())
        .run(tb.clock.today())
        .await
        .unwrap();

    let report = tb.store.kv_get(TONIGHT).await.unwrap().expect("the report");
    assert_eq!(
        report["quiet"],
        json!(false),
        "a capture saved after the watermark wakes the night"
    );
    assert_eq!(report["gate"]["captures"], json!(1));
}

/// An undo is its own run. Undoing a filing from three days ago tonight wakes
/// the night, where counting the undone run's age would have called it quiet.
#[tokio::test]
async fn undoing_an_old_filing_tonight_wakes_the_night() {
    let tb = night_with_last_run().await;
    // A filing run from three days ago: it creates an item.
    let old = tb.clock.now() - SignedDuration::from_hours(72);
    let set = ChangeSet {
        run: RunKind::Filing,
        capture: None,
        ops: vec![ChangeOp::Create {
            draft: ItemDraft::new(ItemKind::Note, "An old filing"),
            reason: "said".into(),
        }],
        role: None,
        model: None,
    };
    let applied = tb.store.apply(set, old).await.unwrap();
    // Tonight, the user undoes it.
    tb.store
        .undo(UndoTarget::Run(applied.run), tb.clock.now())
        .await
        .unwrap();
    // Tidy may look over what the undo touched; an empty reply applies nothing.
    tb.models.answer_json(Role::Tidy, json!({}));

    Dream::new(tb.deps(), dream::dream_settings())
        .run(tb.clock.today())
        .await
        .unwrap();

    let report = tb.store.kv_get(TONIGHT).await.unwrap().expect("the report");
    assert_eq!(report["quiet"], json!(false), "the undo wakes the night");
    assert_eq!(report["gate"]["undone_runs"], json!(1));
}

/// The gate reads the user runs in one batch: a hooked store that fails
/// `run_changes` (the per-run read) leaves the counts the same as a faultless
/// store gives. Three counting user runs in different parts of the window — a
/// batch that drops the later runs would count fewer.
#[tokio::test]
async fn the_gate_reads_user_runs_in_one_batch() {
    let tb = night_with_last_run().await;
    let answer1 = tb.seed(ItemKind::Note, "a note to answer").await;
    let fix = tb.seed(ItemKind::Note, "a note to fix").await;
    let answer2 = tb.seed(ItemKind::Note, "a note to answer again").await;
    // Three user runs since the watermark (22:30), in different parts of the
    // window: a review answer, a correction of an extracted item, another
    // review answer.
    let runs: [(Vec<ChangeOp>, &str); 3] = [
        (
            vec![ChangeOp::Update {
                id: answer1,
                patch: ItemPatch {
                    title: Some("a note to answer v2".into()),
                    ..ItemPatch::default()
                },
                reason: format!("{REVIEW_ANSWER_REASON}the owner answered"),
            }],
            "2026-12-08T22:40:00Z",
        ),
        (
            vec![ChangeOp::Update {
                id: fix,
                patch: ItemPatch {
                    title: Some("a note to fix v2".into()),
                    ..ItemPatch::default()
                },
                reason: "the owner fixed it".to_string(),
            }],
            "2026-12-08T22:50:00Z",
        ),
        (
            vec![ChangeOp::Update {
                id: answer2,
                patch: ItemPatch {
                    title: Some("a note to answer again v2".into()),
                    ..ItemPatch::default()
                },
                reason: format!("{REVIEW_ANSWER_REASON}the owner answered again"),
            }],
            "2026-12-08T23:00:00Z",
        ),
    ];
    for (ops, at) in runs {
        let set = ChangeSet {
            run: RunKind::User,
            capture: None,
            ops,
            role: None,
            model: None,
        };
        tb.store.apply(set, ts(at)).await.unwrap();
    }

    // The store fails the per-run read; the batched read must go through.
    let mut deps = tb.deps();
    deps.store = Arc::new(HookedStore::new(tb.store.clone(), |name| {
        if name == "run_changes" {
            Hook::Fail(StoreError::Backend(
                "run_changes is down in this test".into(),
            ))
        } else {
            Hook::Pass
        }
    }));

    Dream::new(deps, dream::dream_settings())
        .with_modules(vec![])
        .run(tb.clock.today())
        .await
        .unwrap();

    let report = tb.store.kv_get(TONIGHT).await.unwrap().expect("the report");
    assert_eq!(
        report["gate"],
        json!({"captures": 0, "review_answers": 2, "corrections": 1, "undone_runs": 0}),
        "the same counts a faultless store gives: {report}"
    );
}

/// The watermark moves only when the night completed — every module ran. A night
/// with a module skipped for the budget keeps the watermark (the next night tries
/// again); a night where every module ran moves it.
#[tokio::test]
async fn the_watermark_moves_only_when_the_night_completes() {
    // A night with a budget-skipped module: the watermark stays.
    let tb = night_with_last_run().await;
    tb.save_enriched_capture("wake the night").await;
    tb.models.answer(Role::Tidy, "ok");
    let dream = Dream::new(
        tb.deps(),
        DreamSettings {
            max_model_calls: 1,
            ..dream::dream_settings()
        },
    )
    .with_modules(vec![
        Arc::new(CallModule { name: "first" }),
        Arc::new(CallModule { name: "second" }),
    ]);
    dream.run(tb.clock.today()).await.unwrap();
    assert_eq!(
        tb.store.kv_get(LAST_RUN_KEY).await.unwrap(),
        Some(json!(dream::AN_HOUR_AGO)),
        "a skipped module keeps the watermark"
    );

    // A night where every module ran: the watermark moves.
    let tb = night_with_last_run().await;
    tb.save_enriched_capture("wake the night").await;
    tb.models.answer(Role::Tidy, "ok");
    let dream = Dream::new(tb.deps(), dream::dream_settings())
        .with_modules(vec![Arc::new(CallModule { name: "only" })]);
    dream.run(tb.clock.today()).await.unwrap();
    assert_eq!(
        tb.store.kv_get(LAST_RUN_KEY).await.unwrap(),
        Some(json!(dream::INSIDE_WINDOW)),
        "a completed night moves the watermark"
    );
}

/// When the night completes, the `proposals` job is queued — key
/// `proposals:<date>`, so the open proposal cards go out tonight. A night that did
/// not complete queues nothing (its retry does); a quiet night queues too, so
/// leftover open proposals still get their cards.
#[tokio::test]
async fn the_completed_night_queues_the_proposals_job() {
    // A completed night: one module runs, the job is queued and claimable.
    let tb = night_with_last_run().await;
    tb.save_enriched_capture("wake the night").await;
    tb.models.answer(Role::Tidy, "ok");
    Dream::new(tb.deps(), dream::dream_settings())
        .with_modules(vec![Arc::new(CallModule { name: "only" })])
        .run(tb.clock.today())
        .await
        .unwrap();
    assert!(
        tb.store.seen("proposals:2026-12-09").await.unwrap(),
        "the completed night queued the proposals job"
    );
    let job = tb
        .store
        .claim(
            &[JobKind::proposals()],
            tb.clock.now(),
            SignedDuration::from_mins(5),
        )
        .await
        .unwrap();
    let job = job.expect("the proposals job is claimable");
    assert_eq!(job.unique_key.as_deref(), Some("proposals:2026-12-09"));

    // A night that did not complete queues nothing: its retry does.
    let tb = night_with_last_run().await;
    tb.save_enriched_capture("wake the night").await;
    tb.models.answer(Role::Tidy, "ok");
    let dream = Dream::new(
        tb.deps(),
        DreamSettings {
            max_model_calls: 1,
            ..dream::dream_settings()
        },
    )
    .with_modules(vec![
        Arc::new(CallModule { name: "first" }),
        Arc::new(CallModule { name: "second" }),
    ]);
    dream.run(tb.clock.today()).await.unwrap();
    assert!(
        !tb.store.seen("proposals:2026-12-09").await.unwrap(),
        "an incomplete night queues nothing"
    );

    // A quiet night queues too: leftover open proposals still get their cards.
    let tb = night_with_last_run().await;
    Dream::new(tb.deps(), dream::dream_settings())
        .run(tb.clock.today())
        .await
        .unwrap();
    assert!(
        tb.store.seen("proposals:2026-12-09").await.unwrap(),
        "a quiet night queues the proposals job too"
    );
}

/// No cards at night — the completed night queues the proposals job
/// for the morning-message time (08:30 local), not right away; a morning time that
/// has already passed runs it right away.
#[tokio::test]
async fn the_proposals_job_waits_for_the_morning_message_time() {
    let lease = SignedDuration::from_mins(5);
    // The night completes at 01:30 local (23:30 UTC); the morning message is 08:30.
    let tb = night_with_last_run().await;
    let mut deps = tb.deps();
    deps.morning_at = Some(jiff::civil::Time::new(8, 30, 0, 0).unwrap());
    Dream::new(deps, dream::dream_settings())
        .run(tb.clock.today())
        .await
        .unwrap();
    assert!(tb.store.seen("proposals:2026-12-09").await.unwrap());
    assert!(
        tb.store
            .claim(&[JobKind::proposals()], tb.clock.now(), lease)
            .await
            .unwrap()
            .is_none(),
        "no cards at night: the job waits for 08:30"
    );
    // In the morning (08:31 local) it is due.
    tb.clock.set(ts("2026-12-09T06:31:00Z"));
    assert!(
        tb.store
            .claim(&[JobKind::proposals()], tb.clock.now(), lease)
            .await
            .unwrap()
            .is_some(),
        "the cards go out with the morning message"
    );

    // A morning time that has already passed runs right away.
    let tb = night_with_last_run().await;
    let mut deps = tb.deps();
    deps.morning_at = Some(jiff::civil::Time::new(1, 0, 0, 0).unwrap());
    Dream::new(deps, dream::dream_settings())
        .run(tb.clock.today())
        .await
        .unwrap();
    assert!(
        tb.store
            .claim(&[JobKind::proposals()], tb.clock.now(), lease)
            .await
            .unwrap()
            .is_some(),
        "a passed morning time runs right away"
    );
}

/// A quiet window that starts before midnight (23:00 -> 06:00) with a morning time
/// earlier than the quiet start holds the cards for the next morning: the night of
/// 2026-12-09 runs at 23:30 local, and its cards go out 2026-12-10 07:00 local, not
/// at night on the job's date.
#[tokio::test]
async fn a_window_from_before_midnight_holds_the_cards_for_the_next_morning() {
    let lease = SignedDuration::from_mins(5);
    let tb = Testbed::new();
    // 2026-12-09T21:30:00Z is 23:30 in Sofia on 2026-12-09.
    tb.clock.set(ts("2026-12-09T21:30:00Z"));
    tb.store
        .kv_set(LAST_RUN_KEY, &json!("2026-12-09T20:30:00Z"))
        .await
        .unwrap();
    tb.save_enriched_capture("wake the night").await;
    let mut deps = tb.deps();
    deps.morning_at = Some(jiff::civil::Time::new(7, 0, 0, 0).unwrap());
    Dream::new(deps, crossing_settings())
        .with_modules(vec![])
        .run(Date::from_str("2026-12-09").unwrap())
        .await
        .unwrap();
    assert!(
        tb.store.seen("proposals:2026-12-10").await.unwrap(),
        "the cards day is the next morning, not the night's date"
    );
    assert!(
        tb.store
            .claim(&[JobKind::proposals()], tb.clock.now(), lease)
            .await
            .unwrap()
            .is_none(),
        "no cards at night: the job waits for 07:00 local on the cards day"
    );
    // In the morning (07:01 local on 2026-12-10) it is due.
    tb.clock.set(ts("2026-12-10T05:01:00Z"));
    assert!(
        tb.store
            .claim(&[JobKind::proposals()], tb.clock.now(), lease)
            .await
            .unwrap()
            .is_some(),
        "the cards go out with the morning message"
    );
}

/// A crossing window (23:00 -> 06:00) with a morning time AFTER the quiet start
/// (23:45): the cards belong to the night's own date — the morning is inside the
/// window's night, not before it.
#[tokio::test]
async fn a_crossing_window_with_a_morning_after_the_quiet_start_keeps_the_nights_date() {
    let lease = SignedDuration::from_mins(5);
    let tb = Testbed::new();
    // 2026-12-09T21:30:00Z is 23:30 in Sofia on 2026-12-09.
    tb.clock.set(ts("2026-12-09T21:30:00Z"));
    tb.store
        .kv_set(LAST_RUN_KEY, &json!("2026-12-09T20:30:00Z"))
        .await
        .unwrap();
    tb.save_enriched_capture("wake the night").await;
    let mut deps = tb.deps();
    deps.morning_at = Some(jiff::civil::Time::new(23, 45, 0, 0).unwrap());
    Dream::new(deps, crossing_settings())
        .with_modules(vec![])
        .run(Date::from_str("2026-12-09").unwrap())
        .await
        .unwrap();
    assert!(
        tb.store.seen("proposals:2026-12-09").await.unwrap(),
        "the morning is after the quiet start: the cards stay on the night's date"
    );
    assert!(
        tb.store
            .claim(&[JobKind::proposals()], tb.clock.now(), lease)
            .await
            .unwrap()
            .is_none(),
        "no cards at night: the job waits for 23:45 local"
    );
    // At 23:46 local it is due.
    tb.clock.set(ts("2026-12-09T21:46:00Z"));
    assert!(
        tb.store
            .claim(&[JobKind::proposals()], tb.clock.now(), lease)
            .await
            .unwrap()
            .is_some(),
        "the cards go out at 23:45 local"
    );
}

/// A window that does not cross midnight (01:00 -> 06:00) with a morning time
/// before the quiet start (00:30): the cards stay on the night's date — the morning
/// time on that date has already passed, so the job runs right away.
#[tokio::test]
async fn a_window_that_does_not_cross_with_a_morning_before_the_quiet_start_keeps_the_nights_date()
{
    let lease = SignedDuration::from_mins(5);
    let tb = Testbed::new();
    tb.clock.set(ts(dream::INSIDE_WINDOW));
    tb.store
        .kv_set(LAST_RUN_KEY, &json!(dream::AN_HOUR_AGO))
        .await
        .unwrap();
    tb.save_enriched_capture("wake the night").await;
    let mut deps = tb.deps();
    deps.morning_at = Some(jiff::civil::Time::new(0, 30, 0, 0).unwrap());
    Dream::new(deps, dream::dream_settings())
        .with_modules(vec![])
        .run(tb.clock.today())
        .await
        .unwrap();
    assert!(
        tb.store.seen("proposals:2026-12-09").await.unwrap(),
        "the window does not cross: the cards stay on the night's date"
    );
    assert!(
        tb.store
            .claim(&[JobKind::proposals()], tb.clock.now(), lease)
            .await
            .unwrap()
            .is_some(),
        "the morning time on the night's date has passed: the job runs right away"
    );
}

/// A crossing window with no morning time: the cards stay on the night's date and
/// run right away — there is no morning message to wait for.
#[tokio::test]
async fn a_crossing_window_with_no_morning_time_keeps_the_nights_date() {
    let lease = SignedDuration::from_mins(5);
    let tb = Testbed::new();
    // 2026-12-09T21:30:00Z is 23:30 in Sofia on 2026-12-09.
    tb.clock.set(ts("2026-12-09T21:30:00Z"));
    tb.store
        .kv_set(LAST_RUN_KEY, &json!("2026-12-09T20:30:00Z"))
        .await
        .unwrap();
    tb.save_enriched_capture("wake the night").await;
    Dream::new(tb.deps(), crossing_settings())
        .with_modules(vec![])
        .run(Date::from_str("2026-12-09").unwrap())
        .await
        .unwrap();
    assert!(
        tb.store.seen("proposals:2026-12-09").await.unwrap(),
        "no morning time: the cards stay on the night's date"
    );
    assert!(
        tb.store
            .claim(&[JobKind::proposals()], tb.clock.now(), lease)
            .await
            .unwrap()
            .is_some(),
        "no morning time: the job runs right away"
    );
}

/// A retry at 00:30 of the night that began at 23:30 (a crossing window with a
/// 07:00 morning): the same night, the same cards day — the same key, one job.
#[tokio::test]
async fn a_retry_of_the_night_queues_the_cards_job_once() {
    let lease = SignedDuration::from_mins(5);
    let tb = Testbed::new();
    let night = Date::from_str("2026-12-09").unwrap();
    // Attempt 1 at 23:30 local on 2026-12-09 (21:30Z).
    tb.clock.set(ts("2026-12-09T21:30:00Z"));
    tb.store
        .kv_set(LAST_RUN_KEY, &json!("2026-12-09T20:30:00Z"))
        .await
        .unwrap();
    tb.save_enriched_capture("wake the night").await;
    let mut deps = tb.deps();
    deps.morning_at = Some(jiff::civil::Time::new(7, 0, 0, 0).unwrap());
    Dream::new(deps.clone(), crossing_settings())
        .with_modules(vec![])
        .run(night)
        .await
        .unwrap();
    assert!(
        tb.store.seen("proposals:2026-12-10").await.unwrap(),
        "the first attempt queued the cards for the next morning"
    );
    // The retry at 00:30 local on 2026-12-10 (22:30Z on 2026-12-09): the same night.
    tb.clock.set(ts("2026-12-09T22:30:00Z"));
    tb.save_enriched_capture("wake the retry").await;
    Dream::new(deps, crossing_settings())
        .with_modules(vec![])
        .run(night)
        .await
        .unwrap();
    assert!(
        tb.store.seen("proposals:2026-12-10").await.unwrap(),
        "the retry queues the same key"
    );
    assert!(
        !tb.store.seen("proposals:2026-12-11").await.unwrap(),
        "the retry did not take the cards day from the clock's date"
    );
    // One job: claim it, complete it, and nothing is left — even at the next
    // morning's time, where a second job keyed on the clock's date would be due.
    tb.clock.set(ts("2026-12-11T05:01:00Z"));
    let job = tb
        .store
        .claim(&[JobKind::proposals()], tb.clock.now(), lease)
        .await
        .unwrap()
        .expect("the job");
    tb.store.complete(job.id, tb.clock.now()).await.unwrap();
    assert!(
        tb.store
            .claim(&[JobKind::proposals()], tb.clock.now(), lease)
            .await
            .unwrap()
            .is_none(),
        "one job only: the retry did not queue a second"
    );
}

/// A module that records the run's deadline and makes no model call.
struct DeadlineModule {
    seen: Arc<Mutex<Option<Timestamp>>>,
}

#[async_trait::async_trait]
impl DreamModule for DeadlineModule {
    fn name(&self) -> &'static str {
        "deadline"
    }
    async fn run(&self, ctx: &mut DreamRun) -> Result<ModuleReport, EngineError> {
        *self.seen.lock().unwrap() = Some(ctx.deadline());
        Ok(ModuleReport::default())
    }
}

/// The midnight-crossing window (23:00 -> 06:00) of the anchoring tests.
fn crossing_settings() -> DreamSettings {
    DreamSettings {
        quiet_start: jiff::civil::Time::new(23, 0, 0, 0).unwrap(),
        quiet_end: jiff::civil::Time::new(6, 0, 0, 0).unwrap(),
        ..dream::dream_settings()
    }
}

/// The dream is anchored to its job's date. `dream:2026-12-09` with a
/// midnight-crossing window, run at 00:30 on D+1, ends at 06:00 on D+1 (quiet_end on
/// the job's date, plus one day crossing midnight) and runs; the report belongs to the
/// job's date, not the clock's today.
#[tokio::test]
async fn a_dream_anchored_to_its_date_runs_past_midnight() {
    let tb = Testbed::new();
    // 2026-12-09T22:30:00Z is 00:30 in Sofia on 2026-12-10: D+1.
    tb.clock.set(ts("2026-12-09T22:30:00Z"));
    tb.store
        .kv_set(LAST_RUN_KEY, &json!("2026-12-09T21:30:00Z"))
        .await
        .unwrap();
    tb.save_enriched_capture("wake the night").await;
    let seen = Arc::new(Mutex::new(None));
    let dream = Dream::new(
        tb.deps(),
        DreamSettings {
            max_minutes: 600,
            ..crossing_settings()
        },
    )
    .with_modules(vec![Arc::new(DeadlineModule { seen: seen.clone() })]);

    dream
        .run(Date::from_str("2026-12-09").unwrap())
        .await
        .unwrap();

    // The 600-minute limit would end at 08:30Z on D+1; the window end — 06:00 local on
    // D+1, 04:00Z — is earlier and clamps the deadline.
    assert_eq!(
        *seen.lock().unwrap(),
        Some(ts("2026-12-10T04:00:00Z")),
        "the deadline is the window end, 06:00 local on D+1"
    );
    let report = tb
        .store
        .kv_get("dream:report:2026-12-09")
        .await
        .unwrap()
        .expect("the report");
    assert_eq!(
        report["modules"][0]["status"],
        json!("ran"),
        "the module ran inside the window: {report}"
    );
}

/// `dream:2026-12-09` run at 07:00 on D+1 is past the window (06:00 on D+1):
/// it runs nothing, reports "window ended" and keeps the watermark.
#[tokio::test]
async fn a_dream_anchored_to_its_date_past_its_window_runs_nothing() {
    let tb = Testbed::new();
    // 2026-12-10T05:00:00Z is 07:00 in Sofia on D+1.
    tb.clock.set(ts("2026-12-10T05:00:00Z"));
    tb.store
        .kv_set(LAST_RUN_KEY, &json!("2026-12-10T04:00:00Z"))
        .await
        .unwrap();
    tb.save_enriched_capture("wake the night").await;
    let dream = Dream::new(tb.deps(), crossing_settings())
        .with_modules(vec![Arc::new(CallModule { name: "late" })]);

    dream
        .run(Date::from_str("2026-12-09").unwrap())
        .await
        .unwrap();

    assert!(
        tb.models.requests().is_empty(),
        "nothing ran: {:?}",
        tb.models.requests()
    );
    let report = tb
        .store
        .kv_get("dream:report:2026-12-09")
        .await
        .unwrap()
        .expect("the report");
    assert_eq!(
        report["modules"],
        json!([{"name": "late", "status": "skipped", "reason": "window ended"}])
    );
    assert_eq!(
        tb.store.kv_get(LAST_RUN_KEY).await.unwrap(),
        Some(json!("2026-12-10T04:00:00Z")),
        "the watermark stays (fix 5)"
    );
}

/// A no-call module in a run that started after the window (07:00 on D+1, past the
/// 06:00 quiet end): it is skipped with "window ended" before the interactive wait —
/// the budget never holds it back, but the window does, and a busy queue must not
/// hold a module the window has already closed.
#[tokio::test(start_paused = true)]
async fn a_no_call_module_in_a_run_started_after_the_window_is_skipped_with_window_ended() {
    let tb = Testbed::new();
    // 2026-12-10T05:00:00Z is 07:00 in Sofia on D+1.
    tb.clock.set(ts("2026-12-10T05:00:00Z"));
    tb.store
        .kv_set(LAST_RUN_KEY, &json!("2026-12-10T04:00:00Z"))
        .await
        .unwrap();
    tb.save_enriched_capture("wake the night").await;
    // A queued capture job: with the window closed the module must be skipped before
    // the interactive wait, not wait for a queue it will never drain.
    tb.store
        .enqueue(NewJob {
            kind: JobKind::process_capture(),
            payload: json!({}),
            run_at: ts("2026-12-10T04:00:00Z"),
            unique_key: None,
            max_attempts: 3,
        })
        .await
        .expect("the job enqueues");
    let dream =
        Dream::new(tb.deps(), crossing_settings()).with_modules(vec![Arc::new(NoCallModule)]);

    // A timeout so a hung interactive wait fails the test instead of hanging it:
    // paused time makes the bound fake, and the run itself needs no fake time.
    let result = tokio::time::timeout(
        std::time::Duration::from_secs(30),
        dream.run(Date::from_str("2026-12-09").unwrap()),
    )
    .await;
    assert!(
        result.is_ok(),
        "the module was skipped before the interactive wait, not hung in it"
    );
    result.unwrap().unwrap();

    let report = tb
        .store
        .kv_get("dream:report:2026-12-09")
        .await
        .unwrap()
        .expect("the report");
    assert_eq!(
        report["modules"],
        json!([{"name": "no_calls", "status": "skipped", "reason": "window ended"}])
    );
    assert_eq!(
        tb.store.kv_get(LAST_RUN_KEY).await.unwrap(),
        Some(json!("2026-12-10T04:00:00Z")),
        "the night did not complete; the watermark stays"
    );
}

/// The window closing during the interactive wait (a queued capture and a clock that
/// moves past the deadline): the no-call module is skipped with "window ended" after
/// the wait, not run.
#[tokio::test(start_paused = true)]
async fn the_window_closing_during_the_wait_skips_a_no_call_module() {
    let tb = night_with_last_run().await;
    tb.save_enriched_capture("wake the night").await;
    tb.store
        .enqueue(NewJob {
            kind: JobKind::process_capture(),
            payload: json!({}),
            run_at: ts(dream::INSIDE_WINDOW),
            unique_key: None,
            max_attempts: 3,
        })
        .await
        .expect("the job enqueues");
    let dream =
        Dream::new(tb.deps(), dream::dream_settings()).with_modules(vec![Arc::new(NoCallModule)]);
    let date = tb.clock.today();
    let run = tokio::spawn(async move { dream.run(date).await.unwrap() });
    // Wait on the actual condition, not a fixed pass count: the progress note is
    // written just before the module starts waiting for the queue, so once it is
    // there the dream task has computed its two-minute bound.
    let note = letopis_engine::dream::DoneState::key(date);
    let start = std::time::Instant::now();
    while tb.store.kv_get(&note).await.unwrap().is_none() {
        assert!(
            start.elapsed() <= std::time::Duration::from_secs(2),
            "the dream never reached its interactive wait"
        );
        tokio::task::yield_now().await;
    }
    // Move the clock past the deadline (the 60-minute limit): the wait ends and the
    // module's window check fails.
    tb.clock.advance(SignedDuration::from_mins(61));
    run.await.unwrap();
    let report = tb.store.kv_get(TONIGHT).await.unwrap().expect("the report");
    assert_eq!(
        report["modules"],
        json!([{"name": "no_calls", "status": "skipped", "reason": "window ended"}])
    );
    assert_eq!(
        tb.store.kv_get(LAST_RUN_KEY).await.unwrap(),
        Some(json!(dream::AN_HOUR_AGO)),
        "the night did not complete; the watermark stays"
    );
}

/// A retry after midnight finds its `dream:done:<date>` note. The first attempt
/// of `dream:2026-12-09` completes one module at 23:30 local; the retry runs at 00:30
/// on D+1, where the clock's today is already D+1 — but the job's night keeps its own
/// progress note, so the recorded module is skipped and only the new one runs.
#[tokio::test]
async fn a_retry_after_midnight_finds_its_progress_note() {
    let night = Date::from_str("2026-12-09").unwrap();
    let tb = Testbed::new();
    // Attempt 1 at 23:30 local on 2026-12-09 (21:30Z): one module runs.
    tb.clock.set(ts("2026-12-09T21:30:00Z"));
    tb.store
        .kv_set(LAST_RUN_KEY, &json!("2026-12-09T20:30:00Z"))
        .await
        .unwrap();
    tb.save_enriched_capture("wake the night").await;
    tb.models.answer(Role::Tidy, "ok");
    let dream = Dream::new(tb.deps(), crossing_settings())
        .with_modules(vec![Arc::new(CallModule { name: "first" })]);
    dream.run(night).await.unwrap();
    let note = tb
        .store
        .kv_get(&letopis_engine::dream::DoneState::key(night))
        .await
        .unwrap()
        .expect("the progress note of the job's date");
    assert_eq!(note["calls_used"], json!(1));

    // Attempt 2 (the retry) at 00:30 local on D+1: the clock's today is D+1 now.
    tb.clock.set(ts("2026-12-09T22:30:00Z"));
    tb.models.answer(Role::Tidy, "ok");
    let dream = Dream::new(tb.deps(), crossing_settings()).with_modules(vec![
        Arc::new(CallModule { name: "first" }),
        Arc::new(CallModule { name: "second" }),
    ]);
    dream.run(night).await.unwrap();

    // The recorded "first" was reused — no new call for it; only "second" ran.
    assert_eq!(
        tb.models.requests().len(),
        2,
        "one call per attempt, the retry made none for the recorded module"
    );
    let report = tb
        .store
        .kv_get("dream:report:2026-12-09")
        .await
        .unwrap()
        .expect("the report");
    assert_eq!(
        report["modules"],
        json!([
            {"name": "first", "status": "ran", "reason": "one call"},
            {"name": "second", "status": "ran", "reason": "one call"},
        ])
    );
}

/// A dream that starts after its window (catch-up after a restart) runs
/// nothing: every module is skipped with "window ended", the report says so, and the
/// watermark stays.
#[tokio::test]
async fn a_catch_up_dream_after_the_window_runs_nothing() {
    let tb = night_with_last_run().await;
    // 2026-12-09T05:30:00Z is 07:30 in Sofia: past the 06:00 quiet end of the
    // same-day 01:00 -> 06:00 window.
    tb.clock.set(ts("2026-12-09T05:30:00Z"));
    tb.save_enriched_capture("wake the night").await;
    let dream = Dream::new(tb.deps(), dream::dream_settings())
        .with_modules(vec![Arc::new(CallModule { name: "late" })]);

    dream.run(tb.clock.today()).await.unwrap();

    assert!(
        tb.models.requests().is_empty(),
        "nothing ran: {:?}",
        tb.models.requests()
    );
    let report = tb.store.kv_get(TONIGHT).await.unwrap().expect("the report");
    assert_eq!(report["quiet"], json!(false), "the gate still woke");
    assert_eq!(
        report["modules"],
        json!([{"name": "late", "status": "skipped", "reason": "window ended"}])
    );
    // The night did not complete: the watermark stays.
    assert_eq!(
        tb.store.kv_get(LAST_RUN_KEY).await.unwrap(),
        Some(json!(dream::AN_HOUR_AGO))
    );
}

/// A job whose run time is in the future — a retry backing off — does not
/// count, so it does not delay the dream. If the dream waited for it, the poll would
/// never end (the manual clock is frozen here), and the test would hang.
#[tokio::test(start_paused = true)]
async fn a_backing_off_retry_does_not_delay_the_module() {
    let tb = night_with_last_run().await;
    tb.save_enriched_capture("wake the night").await;
    // The capture job's run time is an hour ahead: it is backing off.
    let run_at = ts(dream::INSIDE_WINDOW)
        .checked_add(SignedDuration::from_hours(1))
        .unwrap();
    tb.store
        .enqueue(NewJob {
            kind: JobKind::process_capture(),
            payload: json!({}),
            run_at,
            unique_key: None,
            max_attempts: 3,
        })
        .await
        .unwrap();
    let marker = Arc::new(Marker::default());
    let dream =
        Dream::new(tb.deps(), dream::dream_settings()).with_modules(vec![Arc::new(MarkerModule {
            marker: marker.clone(),
        })]);
    let date = tb.clock.today();
    let run = tokio::spawn(async move { dream.run(date).await.unwrap() });
    run.await.unwrap();
    assert_eq!(&*marker.ran.lock().unwrap(), &["marker".to_string()]);
}

/// A module that reports an absurdly long line; the run caps it.
struct ChattyModule;

#[async_trait::async_trait]
impl DreamModule for ChattyModule {
    fn name(&self) -> &'static str {
        "chatty"
    }
    async fn run(&self, _ctx: &mut DreamRun) -> Result<ModuleReport, EngineError> {
        Ok(ModuleReport {
            detail: Some("verbose ".repeat(100)),
        })
    }
}

/// The module's report line is capped at 300 characters like any error (R13):
/// a chatty module cannot bloat the night's report.
#[tokio::test]
async fn the_module_detail_is_capped() {
    let tb = night_with_last_run().await;
    tb.save_enriched_capture("wake the night").await;
    let dream =
        Dream::new(tb.deps(), dream::dream_settings()).with_modules(vec![Arc::new(ChattyModule)]);

    dream.run(tb.clock.today()).await.unwrap();

    let report = tb.store.kv_get(TONIGHT).await.unwrap().expect("the report");
    let reason = report["modules"][0]["reason"].as_str().unwrap();
    assert_eq!(
        reason.chars().count(),
        300,
        "the detail is capped at 300 characters: {}",
        reason.chars().count()
    );
    assert!(
        reason.starts_with("verbose"),
        "the detail is cut from the front: {reason}"
    );
}

/// The handler anchors the run to the job's `dream:<date>` key: the clock sits
/// on D+1 but the job is `dream:2026-12-09`, and the report lands under the job's
/// date, not the clock's today.
#[tokio::test]
async fn the_handler_anchors_the_run_to_the_job_key() {
    let tb = Testbed::new();
    // 2026-12-09T22:30:00Z is 00:30 in Sofia on 2026-12-10: the clock's today is D+1.
    tb.clock.set(ts("2026-12-09T22:30:00Z"));
    tb.store
        .kv_set(LAST_RUN_KEY, &json!("2026-12-09T21:30:00Z"))
        .await
        .unwrap();
    tb.save_enriched_capture("wake the night").await;
    tb.models.answer_json(Role::Tidy, json!({}));
    let dream = Dream::new(tb.deps(), crossing_settings());
    let job = Job {
        id: letopis_core::ids::JobId::new(),
        kind: JobKind::dream(),
        payload: json!({}),
        attempt: 1,
        max_attempts: 3,
        unique_key: Some("dream:2026-12-09".to_string()),
    };

    letopis_engine::worker::JobHandler::run(&dream, &job)
        .await
        .unwrap();

    let report = tb
        .store
        .kv_get("dream:report:2026-12-09")
        .await
        .unwrap()
        .expect("the report under the job's date");
    assert_eq!(
        report["modules"][0]["status"],
        json!("ran"),
        "tidy ran inside the window: {report}"
    );
    assert!(
        tb.store
            .kv_get("dream:report:2026-12-10")
            .await
            .unwrap()
            .is_none(),
        "nothing is written under the clock's today"
    );
}

/// A module that spends one model call and then runs forever: the test kills the run
/// while it is in flight.
struct KillerModule;

#[async_trait::async_trait]
impl DreamModule for KillerModule {
    fn name(&self) -> &'static str {
        "slow"
    }
    async fn run(&self, ctx: &mut DreamRun) -> Result<ModuleReport, EngineError> {
        let request = ModelRequest {
            role: Role::Tidy,
            system: String::new(),
            user: "count me".to_string(),
            images: Vec::new(),
            json: false,
            reasoning: false,
            sensitivity: Sensitivity::Normal,
        };
        ctx.deps().models.complete(request).await?;
        tokio::time::sleep(std::time::Duration::from_secs(600)).await;
        Ok(ModuleReport::default())
    }
}

/// A module killed mid-run still counts its calls. The run is killed while
/// "slow" is in flight; the progress note already holds both calls — "first"'s and the
/// in-flight one — so a retry spends only the budget that is truly left.
#[tokio::test(start_paused = true)]
async fn a_module_killed_mid_run_still_counts_its_calls() {
    let tb = night_with_last_run().await;
    tb.save_enriched_capture("wake the night").await;
    tb.models.answer(Role::Tidy, "ok");
    tb.models.answer(Role::Tidy, "ok");
    let dream = Dream::new(tb.deps(), dream::dream_settings()).with_modules(vec![
        Arc::new(CallModule { name: "first" }),
        Arc::new(KillerModule),
    ]);
    // The run is killed while "slow" is in flight; its sleep never ends. Paused time
    // makes the kill deterministic: the runtime advances to the timeout once every
    // task is idle, which is exactly when the module is parked in its sleep.
    let killed = tokio::time::timeout(
        std::time::Duration::from_millis(200),
        dream.run(tb.clock.today()),
    )
    .await;
    assert!(killed.is_err(), "the run was killed mid-module");

    let note = tb
        .store
        .kv_get(&letopis_engine::dream::DoneState::key(tb.clock.today()))
        .await
        .unwrap()
        .expect("the progress note");
    assert_eq!(
        note["calls_used"],
        json!(2),
        "the killed module's in-flight call is counted: {note}"
    );
    assert_eq!(
        note["modules"],
        json!([{"name": "first", "status": "ran", "reason": "one call"}]),
        "only the completed module joins the note's modules: {note}"
    );
}
