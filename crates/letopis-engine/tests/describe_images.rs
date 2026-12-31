//! The `describe_images` retry job: a description that failed during
//! enrichment is described again on its own, and the note lands on the capture —
//! filed or not — without moving its status, error or `processed_at`.

// Test code fails loudly on broken preconditions; R6's ban on unwrap/expect/panic is for
// library code (same reason as the testkit's crate-level allow).
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use jiff::{SignedDuration, Timestamp};
use letopis_core::capture::{
    Capture, CaptureKind, CaptureSource, CaptureStatus, Enrichment, FileRef, ImageNote, NewCapture,
};
use letopis_core::error::{ModelError, StoreError};
use letopis_core::ids::{CaptureId, JobId};
use letopis_core::item::Sensitivity;
use letopis_core::job::{CapturePayload, Job, JobKind};
use letopis_core::model::Role;
use letopis_core::ports::{CaptureRepo, Clock, FileStore, JobQueue};
use letopis_engine::budget::{budget_wait_until, outage_wait_until};
use letopis_engine::deps::Deps;
use letopis_engine::describe_images::DescribeImages;
use letopis_engine::enrich::Enricher;
use letopis_engine::error::EngineError;
use letopis_engine::worker::{JobFailure, JobHandler};
use letopis_testkit::{FakeClock, Hook, HookedStore, MemoryStore, ScriptedModels};
use serde_json::json;
use std::sync::Arc;

/// The harness: an in-memory store, a fake clock, a file store with the image bytes
/// and scripted models.
struct Bed {
    store: Arc<MemoryStore>,
    clock: Arc<FakeClock>,
    files: Arc<common::fakes::MemoryFileStore>,
    models: Arc<ScriptedModels>,
}

impl Bed {
    fn new() -> Self {
        Self {
            store: Arc::new(MemoryStore::new()),
            clock: Arc::new(FakeClock::new()),
            files: Arc::new(common::fakes::MemoryFileStore::new()),
            models: Arc::new(ScriptedModels::new()),
        }
    }

    fn deps(&self) -> Deps {
        Deps {
            store: self.store.clone(),
            files: self.files.clone(),
            models: self.models.clone(),
            transcriber: Arc::new(common::EmptyTranscriber),
            fetcher: Arc::new(common::EmptyPageFetcher),
            clock: self.clock.clone(),
            chat: Arc::new(common::fakes::RefusingChat),
            embedder: None,
            notifier: None,
            home: Vec::new(),
            morning_on_first_message: false,
            morning_at: None,
            quiet_hours: None,
            attention: Default::default(),
        }
    }

    /// Saves one image capture ("what is this?", one png), said and saved at `at`
    /// at `sensitivity`; returns the capture.
    async fn save_image(&self, sensitivity: Sensitivity, at: Timestamp) -> Capture {
        let file = self
            .files
            .put(b"png-bytes", "image/png", None)
            .await
            .unwrap();
        self.store
            .save_capture(
                NewCapture {
                    source: CaptureSource::Discord,
                    kind: CaptureKind::Image,
                    raw_text: "what is this?".to_string(),
                    files: vec![file],
                    said_at: at,
                    channel: None,
                    imported_from: None,
                    sensitivity,
                },
                at,
            )
            .await
            .unwrap()
    }

    /// Saves one capture with `n` image files (distinct bytes), at `sensitivity`,
    /// said and saved at `at`; returns the capture.
    async fn save_images(&self, n: usize, sensitivity: Sensitivity, at: Timestamp) -> Capture {
        let mut files = Vec::new();
        for i in 0..n {
            files.push(
                self.files
                    .put(format!("png-{i}").as_bytes(), "image/png", None)
                    .await
                    .unwrap(),
            );
        }
        self.store
            .save_capture(
                NewCapture {
                    source: CaptureSource::Discord,
                    kind: CaptureKind::Image,
                    raw_text: "what is this?".to_string(),
                    files,
                    said_at: at,
                    channel: None,
                    imported_from: None,
                    sensitivity,
                },
                at,
            )
            .await
            .unwrap()
    }

    /// The capture as the store holds it.
    async fn load(&self, id: CaptureId) -> Capture {
        self.store
            .capture(id)
            .await
            .unwrap()
            .expect("the capture is saved")
    }
}

/// A `describe_images` job for `capture`, attempt 1 of 5.
fn describe_job(capture: CaptureId) -> Job {
    Job {
        id: JobId::new(),
        kind: JobKind::describe_images(),
        payload: json!({ "capture": capture }),
        attempt: 1,
        max_attempts: 5,
        unique_key: Some(format!("describe:{capture}")),
    }
}

/// Deps over a hooked store: `hook` decides per method name, the inner store is
/// the bed's memory store.
fn hooked_deps(bed: &Bed, hook: impl Fn(&'static str) -> Hook + Send + Sync + 'static) -> Deps {
    let mut deps = bed.deps();
    deps.store = Arc::new(HookedStore::new(bed.store.clone(), hook));
    deps
}

/// The retry is queued right after `set_enrichment`, so a
/// failing `set_capture_status` cannot lose it — `enrich` fails as today, and the
/// `describe_images` job is queued under its own key.
#[tokio::test]
async fn a_failing_set_capture_status_keeps_the_queued_retry() {
    let bed = Bed::new();
    bed.models
        .fail(Role::Vision, ModelError::Call("vision is down".to_string()));
    let capture = bed.save_image(Sensitivity::Normal, bed.clock.now()).await;
    let deps = hooked_deps(&bed, |name| {
        if name == "set_capture_status" {
            Hook::Fail(StoreError::Backend("the status write is down".into()))
        } else {
            Hook::Pass
        }
    });

    let err = Enricher::new(deps).enrich(capture.id).await.unwrap_err();

    assert!(
        matches!(err, EngineError::Store(_)),
        "enrich fails as today: {err:?}"
    );
    assert!(
        bed.store
            .seen(&format!("describe:{}", capture.id))
            .await
            .unwrap(),
        "the retry is queued before the failing call"
    );
}

/// A failed description queues one retry: an hour out, five attempts, one per
/// capture, carrying the capture's id and no chat source. The claim before the
/// hour takes nothing — the time it claims at differs from the clock's now and
/// from the run time alike.
#[tokio::test]
async fn a_failed_description_queues_one_retry() {
    let bed = Bed::new();
    bed.models
        .fail(Role::Vision, ModelError::Call("vision is down".to_string()));
    let capture = bed.save_image(Sensitivity::Normal, bed.clock.now()).await;

    Enricher::new(bed.deps()).enrich(capture.id).await.unwrap();

    let stored = bed.load(capture.id).await;
    assert!(stored.enrichment.images.is_empty(), "no note landed");
    assert!(
        stored
            .error
            .as_deref()
            .is_some_and(|error| error.contains("image description failed")),
        "the failure is recorded: {:?}",
        stored.error
    );
    assert!(
        bed.store
            .seen(&format!("describe:{}", capture.id))
            .await
            .unwrap(),
        "one retry is queued under its own key"
    );
    let an_hour = bed
        .clock
        .now()
        .checked_add(SignedDuration::from_hours(1))
        .unwrap();
    assert!(
        bed.store
            .claim(
                &[JobKind::describe_images()],
                bed.clock.now(),
                SignedDuration::from_mins(5)
            )
            .await
            .unwrap()
            .is_none(),
        "not due before the hour"
    );
    let job = bed
        .store
        .claim(
            &[JobKind::describe_images()],
            an_hour,
            SignedDuration::from_mins(5),
        )
        .await
        .unwrap()
        .expect("due an hour out");
    assert_eq!(job.max_attempts, 5);
    let payload: CapturePayload = serde_json::from_value(job.payload).unwrap();
    assert_eq!(payload.capture, capture.id);
    assert_eq!(payload.source, None, "the retry carries no chat source");
}

/// A successful enrich queues none: the note is stored, nothing waits.
#[tokio::test]
async fn a_successful_enrich_queues_none() {
    let bed = Bed::new();
    bed.models
        .answer(Role::Vision, "A red box with a price tag: 25.99.");
    let capture = bed.save_image(Sensitivity::Normal, bed.clock.now()).await;

    Enricher::new(bed.deps()).enrich(capture.id).await.unwrap();

    assert!(
        !bed.store
            .seen(&format!("describe:{}", capture.id))
            .await
            .unwrap(),
        "nothing to retry"
    );
    assert_eq!(
        bed.load(capture.id).await.enrichment.images.len(),
        1,
        "the note is stored"
    );
}

/// The retry adds the note and leaves the capture alone: status `Filed`, the old
/// error and the `processed_at` of filing all stay — times and texts that differ
/// from every other value in the test. The level raised after filing is the one
/// the retry describes at.
#[tokio::test]
async fn the_retry_adds_the_note_and_leaves_the_status() {
    let bed = Bed::new();
    let filed_at: Timestamp = "2026-12-08T09:00:00Z".parse().unwrap();
    let capture = bed.save_image(Sensitivity::Normal, bed.clock.now()).await;
    bed.store
        .set_enrichment(capture.id, &Enrichment::default())
        .await
        .unwrap();
    bed.store
        .set_capture_status(
            capture.id,
            CaptureStatus::Filed,
            Some("filed with a note".into()),
            filed_at,
        )
        .await
        .unwrap();
    assert!(
        bed.store
            .raise_capture_sensitivity(capture.id)
            .await
            .unwrap(),
        "the capture is raised after filing"
    );
    bed.models
        .answer(Role::Vision, "A red box with a price tag: 25.99.");

    DescribeImages::new(bed.deps())
        .run(&describe_job(capture.id))
        .await
        .unwrap();

    let stored = bed.load(capture.id).await;
    assert_eq!(
        stored.enrichment.images,
        vec![ImageNote {
            sha256: capture.input.files[0].sha256.clone(),
            description: "A red box with a price tag: 25.99.".to_string(),
        }],
        "the note landed"
    );
    assert_eq!(stored.status, CaptureStatus::Filed, "the status stays");
    assert_eq!(
        stored.error.as_deref(),
        Some("filed with a note"),
        "the old error stays"
    );
    assert_eq!(stored.processed_at, Some(filed_at), "processed_at stays");
    assert!(
        bed.store.seen("vault:now").await.unwrap(),
        "the vault catches up after the success"
    );
    let request = &bed.models.requests_for(Role::Vision)[0];
    assert_eq!(
        request.sensitivity,
        Sensitivity::Sensitive,
        "the retry describes at the current level"
    );
}

/// A budget refusal waits an hour without burning an attempt.
#[tokio::test]
async fn a_budget_refusal_waits() {
    let bed = Bed::new();
    let capture = bed.save_image(Sensitivity::Normal, bed.clock.now()).await;
    bed.store
        .set_enrichment(capture.id, &Enrichment::default())
        .await
        .unwrap();
    bed.models.fail(
        Role::Vision,
        ModelError::BudgetSpent {
            detail: "over the cap".to_string(),
        },
    );

    let failure = DescribeImages::new(bed.deps())
        .run(&describe_job(capture.id))
        .await
        .unwrap_err();
    assert!(
        matches!(failure, JobFailure::Wait(run_at) if run_at == budget_wait_until(bed.clock.now())),
        "the budget refusal waits an hour: {failure:?}"
    );
}

/// Any other failure retries — a call failure, not an outage and not the budget.
#[tokio::test]
async fn another_failure_retries() {
    let bed = Bed::new();
    let capture = bed.save_image(Sensitivity::Normal, bed.clock.now()).await;
    bed.store
        .set_enrichment(capture.id, &Enrichment::default())
        .await
        .unwrap();
    bed.models
        .fail(Role::Vision, ModelError::Call("vision is down".to_string()));

    let failure = DescribeImages::new(bed.deps())
        .run(&describe_job(capture.id))
        .await
        .unwrap_err();
    assert!(
        matches!(failure, JobFailure::Retry(_)),
        "any other failure retries: {failure:?}"
    );
}

/// A backed-off outage with a known retry time waits until it; the wait time is
/// the provider's own, not the clock's.
#[tokio::test]
async fn an_outage_with_a_retry_at_waits() {
    let bed = Bed::new();
    let capture = bed.save_image(Sensitivity::Normal, bed.clock.now()).await;
    bed.store
        .set_enrichment(capture.id, &Enrichment::default())
        .await
        .unwrap();
    let retry_at: Timestamp = "2026-12-08T10:20:00Z".parse().unwrap();
    bed.models.fail(
        Role::Vision,
        ModelError::Unavailable {
            tried: vec!["vision provider".to_string()],
            retry_at: Some(retry_at),
            backed_off: false,
        },
    );

    let failure = DescribeImages::new(bed.deps())
        .run(&describe_job(capture.id))
        .await
        .unwrap_err();
    assert!(
        matches!(failure, JobFailure::Wait(run_at) if run_at == retry_at),
        "the outage waits until the provider's retry time: {failure:?}"
    );
}

/// A full day of waiting past the outage cap is given up, like a normal last
/// attempt: the capture was saved 25 hours ago.
#[tokio::test]
async fn an_outage_past_the_cap_is_given_up() {
    let bed = Bed::new();
    let saved = bed
        .clock
        .now()
        .checked_sub(SignedDuration::from_hours(25))
        .unwrap();
    let capture = bed.save_image(Sensitivity::Normal, saved).await;
    bed.store
        .set_enrichment(capture.id, &Enrichment::default())
        .await
        .unwrap();
    bed.models.fail(
        Role::Vision,
        ModelError::Unavailable {
            tried: vec!["vision provider".to_string()],
            retry_at: None,
            backed_off: true,
        },
    );

    let failure = DescribeImages::new(bed.deps())
        .run(&describe_job(capture.id))
        .await
        .unwrap_err();
    assert!(
        matches!(failure, JobFailure::GiveUp(_)),
        "a full day of waiting is given up: {failure:?}"
    );
}

/// A missing capture is given up, not retried: it will never come back.
#[tokio::test]
async fn a_missing_capture_is_given_up() {
    let bed = Bed::new();
    let failure = DescribeImages::new(bed.deps())
        .run(&describe_job(CaptureId::new()))
        .await
        .unwrap_err();
    assert!(
        matches!(failure, JobFailure::GiveUp(_)),
        "a gone capture is given up: {failure:?}"
    );
}

/// A bad payload is given up: the job can never run it.
#[tokio::test]
async fn a_bad_payload_is_given_up() {
    let bed = Bed::new();
    let job = Job {
        id: JobId::new(),
        kind: JobKind::describe_images(),
        payload: json!({ "not": "a capture id" }),
        attempt: 1,
        max_attempts: 5,
        unique_key: None,
    };
    let failure = DescribeImages::new(bed.deps()).run(&job).await.unwrap_err();
    assert!(
        matches!(failure, JobFailure::GiveUp(_)),
        "a bad payload is given up: {failure:?}"
    );
}

/// Nothing missing calls no model: the image already has its note.
#[tokio::test]
async fn nothing_missing_calls_no_model() {
    let bed = Bed::new();
    let capture = bed.save_image(Sensitivity::Normal, bed.clock.now()).await;
    let note = ImageNote {
        sha256: capture.input.files[0].sha256.clone(),
        description: "already described".to_string(),
    };
    bed.store
        .set_enrichment(
            capture.id,
            &Enrichment {
                images: vec![note],
                ..Enrichment::default()
            },
        )
        .await
        .unwrap();

    DescribeImages::new(bed.deps())
        .run(&describe_job(capture.id))
        .await
        .unwrap();

    assert!(
        bed.models.requests_for(Role::Vision).is_empty(),
        "no model call"
    );
}

/// Several images: the noted one is not described again; a failure before a
/// success does not stop the retry — the success is saved and the vault is
/// queued; the outcome is the first failure (a call error retries).
#[tokio::test]
async fn a_noted_image_is_not_described_again_and_the_success_is_saved() {
    let bed = Bed::new();
    let capture = bed
        .save_images(3, Sensitivity::Normal, bed.clock.now())
        .await;
    let noted = capture.input.files[0].sha256.clone();
    bed.store
        .set_enrichment(
            capture.id,
            &Enrichment {
                images: vec![ImageNote {
                    sha256: noted.clone(),
                    description: "already described".to_string(),
                }],
                ..Enrichment::default()
            },
        )
        .await
        .unwrap();
    // A failure comes before a success.
    bed.models
        .fail(Role::Vision, ModelError::Call("vision is down".to_string()));
    bed.models.answer(Role::Vision, "A red box.");

    let failure = DescribeImages::new(bed.deps())
        .run(&describe_job(capture.id))
        .await
        .unwrap_err();

    assert!(
        matches!(failure, JobFailure::Retry(_)),
        "the first failure decides: {failure:?}"
    );
    let requests = bed.models.requests_for(Role::Vision);
    assert_eq!(requests.len(), 2, "the noted image is not described again");
    let described: Vec<&str> = requests
        .iter()
        .map(|request| std::str::from_utf8(&request.images[0].bytes).unwrap())
        .collect();
    assert_eq!(described, vec!["png-1", "png-2"], "in file order");
    let stored = bed.load(capture.id).await;
    assert_eq!(
        stored.enrichment.images,
        vec![
            ImageNote {
                sha256: noted,
                description: "already described".to_string(),
            },
            ImageNote {
                sha256: capture.input.files[2].sha256.clone(),
                description: "A red box.".to_string(),
            },
        ],
        "the noted one stays and the success is appended"
    );
    assert!(
        bed.store.seen("vault:now").await.unwrap(),
        "the vault catches up after the success"
    );
}

/// Two different failures: the first decides. A budget refusal first, then a call
/// error: the job waits for the budget.
#[tokio::test]
async fn the_first_failure_decides_budget_first_waits() {
    let bed = Bed::new();
    let capture = bed
        .save_images(2, Sensitivity::Normal, bed.clock.now())
        .await;
    bed.models.fail(
        Role::Vision,
        ModelError::BudgetSpent {
            detail: "over the cap".to_string(),
        },
    );
    bed.models
        .fail(Role::Vision, ModelError::Call("vision is down".to_string()));

    let failure = DescribeImages::new(bed.deps())
        .run(&describe_job(capture.id))
        .await
        .unwrap_err();

    assert!(
        matches!(failure, JobFailure::Wait(run_at) if run_at == budget_wait_until(bed.clock.now())),
        "the first failure is the budget refusal: {failure:?}"
    );
}

/// Two different failures the other way round: a call error first, then a budget
/// refusal: the first decides, so the job retries.
#[tokio::test]
async fn the_first_failure_decides_call_first_retries() {
    let bed = Bed::new();
    let capture = bed
        .save_images(2, Sensitivity::Normal, bed.clock.now())
        .await;
    bed.models
        .fail(Role::Vision, ModelError::Call("vision is down".to_string()));
    bed.models.fail(
        Role::Vision,
        ModelError::BudgetSpent {
            detail: "over the cap".to_string(),
        },
    );

    let failure = DescribeImages::new(bed.deps())
        .run(&describe_job(capture.id))
        .await
        .unwrap_err();

    assert!(
        matches!(failure, JobFailure::Retry(_)),
        "the first failure is the call error: {failure:?}"
    );
}

/// `add_image_note` fails: the job retries, and no vault job is queued — nothing
/// was stored.
#[tokio::test]
async fn a_failed_add_image_note_retries_and_no_vault_job() {
    let bed = Bed::new();
    let capture = bed.save_image(Sensitivity::Normal, bed.clock.now()).await;
    bed.models.answer(Role::Vision, "A red box.");
    let deps = hooked_deps(&bed, |name| {
        if name == "add_image_note" {
            Hook::Fail(StoreError::Backend("the note write is down".into()))
        } else {
            Hook::Pass
        }
    });

    let failure = DescribeImages::new(deps)
        .run(&describe_job(capture.id))
        .await
        .unwrap_err();

    assert!(
        matches!(failure, JobFailure::Retry(_)),
        "a store failure retries: {failure:?}"
    );
    assert!(
        !bed.store.seen("vault:now").await.unwrap(),
        "no vault job for a note that never landed"
    );
}

/// The capture read fails: the job retries, and no model call is made.
#[tokio::test]
async fn a_failed_capture_read_retries() {
    let bed = Bed::new();
    let capture = bed.save_image(Sensitivity::Normal, bed.clock.now()).await;
    let deps = hooked_deps(&bed, |name| {
        if name == "capture" {
            Hook::Fail(StoreError::Backend("the capture read is down".into()))
        } else {
            Hook::Pass
        }
    });

    let failure = DescribeImages::new(deps)
        .run(&describe_job(capture.id))
        .await
        .unwrap_err();

    assert!(
        matches!(failure, JobFailure::Retry(_)),
        "a store failure retries: {failure:?}"
    );
    assert!(
        bed.models.requests_for(Role::Vision).is_empty(),
        "no model call for a capture that could not be read"
    );
}

/// The image file is missing from the file store: a file read failure counts as
/// "any other error" — the job retries.
#[tokio::test]
async fn a_missing_image_file_retries() {
    let bed = Bed::new();
    // A FileRef whose bytes were never stored.
    let capture = bed
        .store
        .save_capture(
            NewCapture {
                source: CaptureSource::Discord,
                kind: CaptureKind::Image,
                raw_text: "what is this?".to_string(),
                files: vec![FileRef {
                    sha256: "f".repeat(64),
                    mime: "image/png".to_string(),
                    name: None,
                    bytes: 9,
                    duration_secs: None,
                }],
                said_at: bed.clock.now(),
                channel: None,
                imported_from: None,
                sensitivity: Sensitivity::Normal,
            },
            bed.clock.now(),
        )
        .await
        .unwrap();
    // A good answer is queued: if the handler ever reached the model, the request
    // would show — the retry must stop at the file read.
    bed.models.answer(Role::Vision, "A red box.");

    let failure = DescribeImages::new(bed.deps())
        .run(&describe_job(capture.id))
        .await
        .unwrap_err();

    assert!(
        matches!(failure, JobFailure::Retry(_)),
        "a file read failure retries: {failure:?}"
    );
    assert!(
        bed.models.requests_for(Role::Vision).is_empty(),
        "the retry stopped at the file read: no model call"
    );
    assert!(
        !bed.store.seen("vault:now").await.unwrap(),
        "no vault job for a description that never landed"
    );
}

/// The retry enqueue fails in `enrich`: a warn, never fatal — `enrich` is Ok and
/// the enrichment is stored.
#[tokio::test]
async fn a_failed_retry_enqueue_is_ok_and_stores_the_enrichment() {
    let bed = Bed::new();
    bed.models
        .fail(Role::Vision, ModelError::Call("vision is down".to_string()));
    let capture = bed.save_image(Sensitivity::Normal, bed.clock.now()).await;
    let deps = hooked_deps(&bed, |name| {
        if name == "enqueue" {
            Hook::Fail(StoreError::Backend("the queue is down".into()))
        } else {
            Hook::Pass
        }
    });

    let enrichment = Enricher::new(deps).enrich(capture.id).await.unwrap();

    assert_eq!(
        enrichment.images.len(),
        0,
        "the enrichment is stored without the note"
    );
    let stored = bed.load(capture.id).await;
    assert_eq!(stored.status, CaptureStatus::Enriched);
    assert!(
        stored
            .error
            .as_deref()
            .is_some_and(|error| error.contains("image description failed")),
        "the failure is recorded: {:?}",
        stored.error
    );
    assert!(
        !bed.store
            .seen(&format!("describe:{}", capture.id))
            .await
            .unwrap(),
        "the retry could not be queued"
    );
}

/// An outage with neither a back-off nor a retry time is not an outage wait: any
/// other error — the job retries. The condition in `outcome` needs this test:
/// dropping the condition would go unnoticed otherwise.
#[tokio::test]
async fn an_outage_with_neither_backoff_nor_retry_at_retries() {
    let bed = Bed::new();
    let capture = bed.save_image(Sensitivity::Normal, bed.clock.now()).await;
    bed.store
        .set_enrichment(capture.id, &Enrichment::default())
        .await
        .unwrap();
    bed.models.fail(
        Role::Vision,
        ModelError::Unavailable {
            tried: vec!["vision provider".to_string()],
            retry_at: None,
            backed_off: false,
        },
    );

    let failure = DescribeImages::new(bed.deps())
        .run(&describe_job(capture.id))
        .await
        .unwrap_err();

    assert!(
        matches!(failure, JobFailure::Retry(_)),
        "no back-off and no retry time is not an outage wait: {failure:?}"
    );
}

/// Each half alone: a back-off without a retry time is an outage wait — the
/// growing back-off, the first one. (A retry time alone is
/// `an_outage_with_a_retry_at_waits`.)
#[tokio::test]
async fn a_backed_off_outage_without_retry_at_waits() {
    let bed = Bed::new();
    let capture = bed.save_image(Sensitivity::Normal, bed.clock.now()).await;
    bed.store
        .set_enrichment(capture.id, &Enrichment::default())
        .await
        .unwrap();
    bed.models.fail(
        Role::Vision,
        ModelError::Unavailable {
            tried: vec!["vision provider".to_string()],
            retry_at: None,
            backed_off: true,
        },
    );

    let failure = DescribeImages::new(bed.deps())
        .run(&describe_job(capture.id))
        .await
        .unwrap_err();

    assert!(
        matches!(
            failure,
            JobFailure::Wait(run_at) if run_at == outage_wait_until(bed.clock.now(), None, 1)
        ),
        "a back-off alone waits: {failure:?}"
    );
}

/// All descriptions fail: nothing was stored, so `vault:now` is not queued.
#[tokio::test]
async fn all_descriptions_failing_queues_no_vault() {
    let bed = Bed::new();
    let capture = bed
        .save_images(2, Sensitivity::Normal, bed.clock.now())
        .await;
    bed.models
        .fail(Role::Vision, ModelError::Call("vision is down".to_string()));
    bed.models
        .fail(Role::Vision, ModelError::Call("vision is down".to_string()));

    let failure = DescribeImages::new(bed.deps())
        .run(&describe_job(capture.id))
        .await
        .unwrap_err();

    assert!(
        matches!(failure, JobFailure::Retry(_)),
        "the first failure retries: {failure:?}"
    );
    assert!(
        !bed.store.seen("vault:now").await.unwrap(),
        "no vault job when nothing landed"
    );
}
