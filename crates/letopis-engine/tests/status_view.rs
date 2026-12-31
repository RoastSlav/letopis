//! The structured `/status`: `StatusReader` fills the [`StatusView`] from the
//! store ports — the same reads the chat command does — and `Commands::status` renders it.

// Test code fails loudly on broken preconditions; R6's ban on unwrap/expect/panic is for
// library code.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use async_trait::async_trait;
use common::Testbed;
use jiff::SignedDuration;
use letopis_core::change::{ChangeOp, ChangeSet, ItemDraft, RunKind};
use letopis_core::error::{ModelError, StoreError};
use letopis_core::item::ItemKind;
use letopis_core::job::{JobKind, NewJob};
use letopis_core::model::{ModelRequest, ModelResponse, ProviderStatus};
use letopis_core::passive::{NewPassiveRecord, PassiveKind};
use letopis_core::ports::{
    CaptureRepo, Clock, JobQueue, KnowledgeWrite, Models, PassiveRepo, StatusSource,
};
use letopis_core::status::PassiveLast;
use letopis_engine::commands::Commands;
use letopis_engine::deps::Deps;
use letopis_engine::status::render;
use letopis_testkit::{Hook, HookedStore};
use serde_json::json;
use std::sync::Arc;

/// A `Models` fake that only scripts the provider status (`/status` reads it, never calls).
struct StatusedModels {
    providers: Vec<ProviderStatus>,
}

#[async_trait]
impl Models for StatusedModels {
    async fn complete(&self, _request: ModelRequest) -> Result<ModelResponse, ModelError> {
        Err(ModelError::Unavailable {
            tried: vec!["the status test never calls a model".to_string()],
            retry_at: None,
            backed_off: true,
        })
    }
    async fn status(&self) -> Vec<ProviderStatus> {
        self.providers.clone()
    }
}

/// A status source that returns fixed lines.
struct FixedStatus(Vec<String>);

#[async_trait]
impl StatusSource for FixedStatus {
    async fn status_lines(&self) -> Vec<String> {
        self.0.clone()
    }
}

/// The testbed's deps with the scripted providers of the old status test: one up and
/// trusted, one down with its detail.
fn statused_deps(tb: &Testbed) -> Deps {
    let mut deps = tb.deps();
    deps.models = Arc::new(StatusedModels {
        providers: vec![
            ProviderStatus {
                name: "qwen".to_string(),
                up: true,
                trusted: true,
                detail: None,
            },
            ProviderStatus {
                name: "codex".to_string(),
                up: false,
                trusted: false,
                detail: Some("backed off until 14:20".to_string()),
            },
        ],
    });
    deps
}

/// Seeds one item as a `Filing` run (so the change log shows a filing) and returns its id.
async fn seed_run(tb: &Testbed, title: &str) -> letopis_core::ids::ItemId {
    let set = ChangeSet {
        run: RunKind::Filing,
        capture: None,
        ops: vec![ChangeOp::Create {
            draft: ItemDraft::new(ItemKind::Task, title),
            reason: "said".to_string(),
        }],
        role: None,
        model: None,
    };
    tb.store
        .apply(set, tb.clock.now())
        .await
        .unwrap()
        .created(0)
        .unwrap()
}

/// The read returns the providers, the counts, the runs and the spend as data — the
/// fixture of the old `status_lists_providers_and_runs`, asserted on the view's fields.
#[tokio::test]
async fn read_returns_the_providers_counts_runs_and_spend() {
    let tb = Testbed::new();
    tb.save_enriched_capture("hello").await;
    tb.seed(ItemKind::Task, "Call Ivan").await;
    seed_run(&tb, "Buy milk").await;
    let reader = Commands::new(statused_deps(&tb)).status_reader();

    let view = reader.read().await.unwrap();

    assert_eq!(view.at, tb.clock.now());
    assert_eq!(view.providers.len(), 2);
    assert_eq!(view.providers[0].name, "qwen");
    assert!(view.providers[0].up && view.providers[0].trusted);
    assert!(!view.providers[1].up);
    assert_eq!(
        view.providers[1].detail.as_deref(),
        Some("backed off until 14:20")
    );
    assert_eq!(view.captures_24h, 1);
    assert_eq!(view.live_items, 2);
    assert_eq!(view.passive, None);
    assert_eq!(view.spend.micro_usd, 0);
    assert_eq!(view.spend.unpriced, 0);
    assert_eq!(view.spend.failed_unpriced, 0);
    assert_eq!(view.recent_runs.len(), 2, "{:?}", view.recent_runs);
    let kinds: Vec<RunKind> = view.recent_runs.iter().map(|r| r.kind).collect();
    assert!(kinds.contains(&RunKind::Filing), "{kinds:?}");
    assert!(kinds.contains(&RunKind::User), "{kinds:?}");
    assert!(view.recent_runs.iter().all(|r| r.changes == 1 && !r.undone));
    assert!(view.jobs.counts.is_empty() && view.jobs.failed.is_empty());
    assert!(view.notes.is_empty());
}

/// `/status` counts and never reads the rows: with the three row reads hooked
/// to fail — `recent_captures`, `list_items`, `unprocessed_captures` — the read still
/// comes back with the right counts. A status that read rows fails here with the hook's
/// error; the counts come from the ports' `count_*` methods instead.
#[tokio::test]
async fn status_counts_without_reading_the_rows() {
    let tb = Testbed::new();
    let inner = tb.store.clone();
    for text in ["first", "second"] {
        inner
            .save_capture(
                letopis_testkit::fixtures::text_capture(text, tb.clock.now()),
                tb.clock.now(),
            )
            .await
            .unwrap();
    }
    tb.seed(ItemKind::Task, "Call Ivan").await;
    let store = Arc::new(HookedStore::new(inner.clone(), |name| {
        if matches!(
            name,
            "recent_captures" | "list_items" | "unprocessed_captures"
        ) {
            Hook::Fail(StoreError::Backend(
                "status counts; it must not read rows".into(),
            ))
        } else {
            Hook::Pass
        }
    }));
    let mut deps = statused_deps(&tb);
    deps.store = store;

    let view = Commands::new(deps).status_reader().read().await.unwrap();

    assert_eq!(view.captures_24h, 2);
    assert_eq!(view.live_items, 1);
    // The two saved captures are pending with no job: the count is the view's
    // field, `notes` keep only what sources add, and `render` makes the
    // chat line from the field.
    assert_eq!(view.unprocessed, 2);
    assert!(view.notes.is_empty());
    let text = render(&view, &tb.clock.time_zone());
    assert!(
        text.contains("2 saved messages were never processed; see 'letopis captures unprocessed'"),
        "{text}"
    );
}

/// The registered sources' lines come back as the view's notes, in their order.
#[tokio::test]
async fn read_collects_the_source_lines_as_notes() {
    let tb = Testbed::new();
    let commands = Commands::new(tb.deps())
        .with_status_source(Arc::new(FixedStatus(vec!["first source".to_string()])))
        .with_status_source(Arc::new(FixedStatus(vec![
            "second source a".to_string(),
            "second source b".to_string(),
        ])));

    let view = commands.status_reader().read().await.unwrap();

    assert_eq!(
        view.notes,
        vec![
            "first source".to_string(),
            "second source a".to_string(),
            "second source b".to_string()
        ]
    );
}

/// Without passive records the view carries none; with them, the count and the last
/// client at its time.
#[tokio::test]
async fn read_has_no_passive_line_without_records() {
    let tb = Testbed::new();
    let reader = Commands::new(tb.deps()).status_reader();
    assert_eq!(reader.read().await.unwrap().passive, None);

    let record = |key: &str| NewPassiveRecord {
        kind: PassiveKind::Visit,
        key: key.to_string(),
        title: "A visit".to_string(),
        location: "https://example.com".to_string(),
        text: "hello".to_string(),
        at: tb.clock.now(),
        meta: serde_json::json!({}),
    };
    tb.store
        .upsert_passive("collector", &[record("v1"), record("v2")], tb.clock.now())
        .await
        .unwrap();

    let view = reader.read().await.unwrap();
    assert_eq!(
        view.passive,
        Some(PassiveLast {
            count: 2,
            client: "collector".to_string(),
            at: tb.clock.now(),
        })
    );
}

/// The read includes the job overview: a given-up job shows in `failed` with its kind,
/// error and attempts; its finish is the time `fail` was given.
#[tokio::test]
async fn read_includes_the_job_overview() {
    let tb = Testbed::new();
    let now = tb.clock.now();
    let id = tb
        .store
        .enqueue(NewJob {
            kind: JobKind::tidy(),
            payload: json!({}),
            run_at: now,
            unique_key: None,
            max_attempts: 3,
        })
        .await
        .unwrap()
        .expect("the job is enqueued");
    tb.store
        .fail(id, "the backend said no", now, None)
        .await
        .unwrap();

    let view = Commands::new(tb.deps())
        .status_reader()
        .read()
        .await
        .unwrap();

    assert_eq!(view.jobs.total(|c| c.failed), 1);
    let failed = view.jobs.failed.first().expect("the failure is listed");
    assert_eq!(failed.id, id);
    assert_eq!(failed.kind, JobKind::tidy());
    assert_eq!(failed.error, "the backend said no");
    assert_eq!(failed.attempts, 0);
    assert_eq!(failed.max_attempts, 3);
    assert_eq!(failed.at, now);
}

/// The reader is a cloneable snapshot: a clone reads the same facts, and sources added to
/// `Commands` afterwards never reach a reader already handed out.
#[tokio::test]
async fn status_reader_is_cloneable_and_independent_of_commands() {
    let tb = Testbed::new();
    let commands = Commands::new(tb.deps())
        .with_status_source(Arc::new(FixedStatus(vec!["first".to_string()])));
    let reader = commands.status_reader();
    let clone = reader.clone();
    let later =
        commands.with_status_source(Arc::new(FixedStatus(vec!["a later source".to_string()])));

    let view = clone.read().await.unwrap();
    assert_eq!(view.notes, vec!["first".to_string()]);
    assert_eq!(
        later.status_reader().read().await.unwrap().notes,
        vec!["first".to_string(), "a later source".to_string()]
    );
}

/// Enqueues one `tidy` job with `run_at` `run_at` and returns its id.
async fn enqueue_job(tb: &Testbed, run_at: jiff::Timestamp) -> letopis_core::ids::JobId {
    tb.store
        .enqueue(NewJob {
            kind: JobKind::tidy(),
            payload: json!({}),
            run_at,
            unique_key: None,
            max_attempts: 3,
        })
        .await
        .unwrap()
        .expect("the job is enqueued")
}

/// The unprocessed count appears only when there are some: pending
/// captures saved without a job are counted in the view's field, the
/// render makes the chat line from it, and nothing is processed silently — the
/// web home page shows the same count from the field.
#[tokio::test]
async fn the_unprocessed_count_appears_only_when_there_are_some() {
    let tb = Testbed::new();
    let reader = Commands::new(tb.deps()).status_reader();
    let view = reader.read().await.unwrap();
    assert_eq!(view.unprocessed, 0);
    assert!(view.notes.is_empty());
    assert!(
        !render(&view, &tb.clock.time_zone()).contains("never processed"),
        "no line at zero"
    );

    // One pending capture with no job: the count, singular.
    tb.store
        .save_capture(
            letopis_testkit::fixtures::text_capture("left behind", tb.clock.now()),
            tb.clock.now(),
        )
        .await
        .unwrap();
    let view = reader.read().await.unwrap();
    assert_eq!(view.unprocessed, 1);
    assert!(view.notes.is_empty());
    let text = render(&view, &tb.clock.time_zone());
    assert!(
        text.contains("1 saved message was never processed"),
        "{text}"
    );

    // A second one: the count and the plural.
    tb.store
        .save_capture(
            letopis_testkit::fixtures::text_capture("another one", tb.clock.now()),
            tb.clock.now(),
        )
        .await
        .unwrap();
    let view = reader.read().await.unwrap();
    assert_eq!(view.unprocessed, 2);
    let text = render(&view, &tb.clock.time_zone());
    assert!(
        text.contains("2 saved messages were never processed"),
        "{text}"
    );
}

/// The unprocessed count is a field of the [`StatusView`], not a
/// note: the reader fills it from the count port, the render makes the chat line
/// from it before the sources' notes, and `notes` keep only what sources add.
#[tokio::test]
async fn the_unprocessed_count_is_a_field() {
    let tb = Testbed::new();
    tb.store
        .save_capture(
            letopis_testkit::fixtures::text_capture("left behind", tb.clock.now()),
            tb.clock.now(),
        )
        .await
        .unwrap();
    let commands = Commands::new(tb.deps())
        .with_status_source(Arc::new(FixedStatus(vec!["a source line".to_string()])));

    let view = commands.status_reader().read().await.unwrap();

    assert_eq!(view.unprocessed, 1);
    assert_eq!(view.notes, vec!["a source line".to_string()]);
    let text = render(&view, &tb.clock.time_zone());
    let line = "1 saved message was never processed; see 'letopis captures unprocessed'";
    assert!(text.contains(line), "{text}");
    let at = text.find(line).expect("the line is there");
    let source_at = text
        .find("a source line")
        .expect("the source's note is there");
    assert!(at < source_at, "the line stands before the notes: {text}");
}

/// An empty queue says `jobs: idle`.
#[tokio::test]
async fn an_idle_queue_says_jobs_idle() {
    let tb = Testbed::new();
    let view = Commands::new(tb.deps())
        .status_reader()
        .read()
        .await
        .unwrap();
    let text = render(&view, &tb.clock.time_zone());
    assert!(text.contains("jobs: idle"), "{}", text);
}

/// Queued and running jobs are counted across kinds — the line sums them over the
/// kinds: two jobs of two kinds, one claimed.
#[tokio::test]
async fn queued_and_running_jobs_are_counted_across_kinds() {
    let tb = Testbed::new();
    let now = tb.clock.now();
    for kind in [JobKind::process_capture(), JobKind::check_capture()] {
        tb.store
            .enqueue(NewJob {
                kind,
                payload: json!({}),
                run_at: now,
                unique_key: None,
                max_attempts: 3,
            })
            .await
            .unwrap()
            .expect("the job is enqueued");
    }
    tb.store
        .claim(
            &[JobKind::process_capture()],
            now,
            SignedDuration::from_mins(5),
        )
        .await
        .unwrap()
        .expect("the capture job is claimable");

    let view = Commands::new(tb.deps())
        .status_reader()
        .read()
        .await
        .unwrap();
    assert_eq!(view.jobs.total(|c| c.queued), 1);
    assert_eq!(view.jobs.total(|c| c.running), 1);
    let text = render(&view, &tb.clock.time_zone());
    assert!(text.contains("jobs: 1 queued, 1 running"), "{}", text);
}

/// A failed job adds its line with kind, finish time (local) and tries — the error
/// text is not quoted in the chat reply (it can quote captures or model output): it
/// stays only in the view, for the web to show behind the switch in W2b1.
#[tokio::test]
async fn a_failed_job_line_does_not_quote_the_error() {
    let tb = Testbed::new();
    let error = "private quote\n\rSECRET-JOB-ERROR-TOKEN".to_string();
    let id = enqueue_job(&tb, tb.clock.now()).await;
    tb.store
        .fail(id, &error, tb.clock.now(), None)
        .await
        .unwrap();

    let view = Commands::new(tb.deps())
        .status_reader()
        .read()
        .await
        .unwrap();
    assert_eq!(view.jobs.failed.len(), 1);
    assert_eq!(
        view.jobs.failed[0].error, error,
        "the view keeps the error for the web"
    );
    let text = render(&view, &tb.clock.time_zone());
    // The clock is 2026-12-08 10:00 UTC, 12:00 in Sofia.
    assert!(
        text.contains("✗ tidy failed 12:00 after 0/3 tries"),
        "{}",
        text
    );
    assert!(
        !text.contains("SECRET-JOB-ERROR-TOKEN"),
        "the error stays out of the chat text: {}",
        text
    );
    assert!(text.contains("1 failed in 24 h"), "{}", text);
}

/// At most three failed-job lines, from the newest of the four.
#[tokio::test]
async fn at_most_three_failed_lines() {
    let tb = Testbed::new();
    let now = tb.clock.now();
    for hours_ago in [1, 2, 3, 4] {
        let run_at = now
            .saturating_sub(SignedDuration::from_hours(hours_ago))
            .unwrap_or(now);
        let id = enqueue_job(&tb, run_at).await;
        tb.store.fail(id, "boom", run_at, None).await.unwrap();
    }
    let view = Commands::new(tb.deps())
        .status_reader()
        .read()
        .await
        .unwrap();
    assert_eq!(view.jobs.failed.len(), 4, "the overview lists all four");
    let text = render(&view, &tb.clock.time_zone());
    let shown = text.lines().filter(|l| l.contains(" tries")).count();
    assert_eq!(shown, 3, "only three lines show: {}", text);
}

/// A failure given up more than 24 hours ago is not shown: the queue says idle.
#[tokio::test]
async fn failures_older_than_24_hours_are_not_shown() {
    let tb = Testbed::new();
    let now = tb.clock.now();
    let old = now
        .saturating_sub(SignedDuration::from_hours(25))
        .unwrap_or(now);
    let id = enqueue_job(&tb, old).await;
    tb.store.fail(id, "long ago", old, None).await.unwrap();

    let view = Commands::new(tb.deps())
        .status_reader()
        .read()
        .await
        .unwrap();
    assert!(
        view.jobs.failed.is_empty(),
        "the old failure is out of the window"
    );
    let text = render(&view, &tb.clock.time_zone());
    assert!(text.contains("jobs: idle"), "{}", text);
    assert!(!text.contains(" tries"), "{}", text);
}
