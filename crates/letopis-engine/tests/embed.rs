//! The embed job and the query vector: batches of stale or vector-less
//! items get vectors, everything is a no-op without an embedder, searches carry the
//! query vector, and processing a capture queues one `embed` job.

// Test code fails loudly on broken preconditions; R6's ban on unwrap/expect/panic is for
// library code (same reason as the testkit's crate-level allow).
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use async_trait::async_trait;
use common::{Testbed, process_job};
use jiff::SignedDuration;
use letopis_core::capture::CaptureStatus;
use letopis_core::change::{ChangeOp, ChangeSet, ItemPatch, RunKind};
use letopis_core::error::ModelError;
use letopis_core::ids::JobId;
use letopis_core::item::{ItemKind, Sensitivity};
use letopis_core::job::{Job, JobKind};
use letopis_core::model::Role;
use letopis_core::ports::{Clock, Embedder, JobQueue, KnowledgeWrite, Search};
use letopis_engine::context;
use letopis_engine::deps::Deps;
use letopis_engine::embed::EmbedItems;
use letopis_engine::process::ProcessCapture;
use letopis_engine::quick_pass::QuickPass;
use letopis_engine::worker::{JobFailure, JobHandler};
use letopis_testkit::filing::{FilingItem, FilingReply};
use std::sync::{Arc, Mutex};

/// A fake embedder: every call is recorded, every text gets a fixed-size vector derived
/// from its length (the values never matter to these tests).
#[derive(Debug)]
struct FakeEmbedder {
    calls: Mutex<Vec<Vec<String>>>,
}

impl FakeEmbedder {
    /// A fresh fake.
    fn new() -> Self {
        Self {
            calls: Mutex::new(Vec::new()),
        }
    }

    /// The texts of every `embed` call so far, in order.
    fn calls(&self) -> Vec<Vec<String>> {
        self.calls.lock().unwrap().clone()
    }
}

#[async_trait]
impl Embedder for FakeEmbedder {
    fn model(&self) -> &str {
        "fake-mini"
    }

    async fn embed(&self, texts: &[String]) -> Result<Vec<Vec<f32>>, ModelError> {
        self.calls.lock().unwrap().push(texts.to_vec());
        Ok(texts
            .iter()
            .map(|text| vec![text.chars().count() as f32, 1.0])
            .collect())
    }
}

/// An embedder that is always down: every call fails.
struct BrokenEmbedder;

#[async_trait]
impl Embedder for BrokenEmbedder {
    fn model(&self) -> &str {
        "broken"
    }
    async fn embed(&self, _texts: &[String]) -> Result<Vec<Vec<f32>>, ModelError> {
        Err(ModelError::Call("the provider is down".into()))
    }
}

/// An embedder that returns the same vector `[1, 0]` for every text.
struct ConstantEmbedder;

#[async_trait]
impl Embedder for ConstantEmbedder {
    fn model(&self) -> &str {
        "const"
    }
    async fn embed(&self, texts: &[String]) -> Result<Vec<Vec<f32>>, ModelError> {
        Ok(vec![vec![1.0, 0.0]; texts.len()])
    }
}

/// A reply that files nothing (chitchat), for tests that only care about the request.
fn chitchat_reply() -> serde_json::Value {
    FilingReply::new("chitchat").build()
}

/// Deps over the testbed with `embedder` configured.
fn deps_with(tb: &Testbed, embedder: Option<Arc<dyn Embedder>>) -> Deps {
    let mut deps = tb.deps();
    deps.embedder = embedder;
    deps
}

/// A claimed-style `embed` job (the payload is empty).
fn embed_job() -> Job {
    Job {
        id: JobId::new(),
        kind: JobKind::embed(),
        payload: serde_json::json!({}),
        attempt: 1,
        max_attempts: 3,
        unique_key: None,
    }
}

/// One run embeds all three items, a second run embeds none, and updating one
/// item makes exactly that one stale again.
#[tokio::test]
async fn batches_embed_missing_and_stale_vectors() {
    let tb = Testbed::new();
    tb.seed(ItemKind::Note, "Milk").await;
    let bread = tb.seed(ItemKind::Note, "Bread").await;
    tb.seed(ItemKind::Note, "Eggs").await;
    let embedder = Arc::new(FakeEmbedder::new());
    let handler = EmbedItems::new(deps_with(&tb, Some(embedder.clone())));

    handler.run(&embed_job()).await.expect("the job succeeds");
    let calls = embedder.calls();
    assert_eq!(calls.len(), 1, "one batch for three items: {calls:?}");
    assert_eq!(calls[0].len(), 3);

    handler.run(&embed_job()).await.expect("the job succeeds");
    assert_eq!(embedder.calls().len(), 1, "a second run embeds nothing");

    // Update one item: its vector is now older than its update. The clock moves on so
    // the store sees the update as newer than the vector.
    tb.clock.advance(SignedDuration::from_secs(60));
    let set = ChangeSet {
        run: RunKind::User,
        capture: None,
        ops: vec![ChangeOp::Update {
            id: bread,
            patch: ItemPatch {
                title: Some("Sourdough bread".to_string()),
                ..ItemPatch::default()
            },
            reason: "test fixture".to_string(),
        }],
        role: None,
        model: None,
    };
    tb.store.apply(set, tb.clock.now()).await.unwrap();

    handler.run(&embed_job()).await.expect("the job succeeds");
    let calls = embedder.calls();
    assert_eq!(
        calls.len(),
        2,
        "one more batch for the stale item: {calls:?}"
    );
    assert_eq!(calls[1].len(), 1);
    assert!(calls[1][0].contains("Sourdough"), "{}", calls[1][0]);
}

/// An embed failure makes the job retry, not give up.
#[tokio::test]
async fn an_embed_error_retries() {
    let tb = Testbed::new();
    tb.seed(ItemKind::Note, "Milk").await;
    let handler = EmbedItems::new(deps_with(&tb, Some(Arc::new(BrokenEmbedder))));
    let result = handler.run(&embed_job()).await;
    assert!(matches!(result, Err(JobFailure::Retry(_))), "{result:?}");
}

/// With no embedder the job is a no-op, and the context still assembles with a
/// text-only search.
#[tokio::test]
async fn no_embedder_is_a_noop_and_search_still_works() {
    let tb = Testbed::new();
    let dentist = tb.seed(ItemKind::Task, "Call the dentist").await;
    let handler = EmbedItems::new(tb.deps());
    handler.run(&embed_job()).await.expect("the job succeeds");
    assert!(
        tb.store
            .needs_embedding("fake-mini", 10)
            .await
            .unwrap()
            .len()
            == 1,
        "nothing was embedded"
    );

    let id = tb
        .save_enriched_capture("remember the dentist appointment")
        .await;
    let capture = tb.load(id).await;
    let ctx = context::assemble(&tb.deps(), &capture).await.unwrap();
    assert!(
        ctx.items.iter().any(|item| item.id == dentist),
        "the text search found the item: {:?}",
        ctx.items
    );
}

/// With an embedder, the quick-pass search query carries a vector: through the
/// in-memory ranking, a semantically close item with no shared words appears in the
/// numbered items (a text-only search would find nothing).
#[tokio::test]
async fn quick_pass_search_carries_a_query_vector() {
    let tb = Testbed::new();
    let zork = tb.seed(ItemKind::Note, "Zork").await;
    // A vector close to what `ConstantEmbedder` returns for any text, stored directly.
    tb.store
        .set_embedding(zork, "const", "Zork\n", &[0.9, 0.1])
        .await
        .unwrap();
    let deps = deps_with(&tb, Some(Arc::new(ConstantEmbedder)));
    let id = tb.save_enriched_capture("pick up groceries").await;
    let capture = tb.load(id).await;
    let ctx = context::assemble(&deps, &capture).await.unwrap();
    assert!(
        ctx.items.iter().any(|item| item.id == zork),
        "the vector search found the unrelated item: {:?}",
        ctx.items
    );
}

/// An embedder error during the quick pass does not fail the filing — the search
/// falls back to words and the capture is filed.
#[tokio::test]
async fn a_broken_embedder_does_not_break_filing() {
    let tb = Testbed::new();
    tb.models.answer_json(Role::QuickPass, chitchat_reply());
    let deps = deps_with(&tb, Some(Arc::new(BrokenEmbedder)));
    let id = tb.save_enriched_capture("remind me about the bike").await;
    let outcome = QuickPass::new(deps).file(id).await.unwrap();
    assert_eq!(tb.load(id).await.status, CaptureStatus::Filed);
    assert!(outcome.run.is_none(), "chitchat files nothing");
}

/// A `Sensitive` capture's quick pass makes no embed call — its
/// text must not reach the embeddings endpoint — while a `Normal` one does.
#[tokio::test]
async fn a_sensitive_capture_is_never_embedded() {
    let tb = Testbed::new();
    tb.models.answer_json(Role::QuickPass, chitchat_reply());
    tb.models.answer_json(Role::QuickPass, chitchat_reply());
    let embedder = Arc::new(FakeEmbedder::new());
    let deps = deps_with(&tb, Some(embedder.clone()));

    let private = tb
        .save_capture_with("my private diagnosis", Sensitivity::Sensitive)
        .await;
    QuickPass::new(deps.clone()).file(private).await.unwrap();
    assert!(
        embedder.calls().is_empty(),
        "no embed call for a Sensitive capture: {:?}",
        embedder.calls()
    );

    let public = tb.save_enriched_capture("buy milk tomorrow").await;
    QuickPass::new(deps).file(public).await.unwrap();
    assert_eq!(
        embedder.calls().len(),
        1,
        "the Normal capture embeds its query"
    );
}

/// The lease used when claiming jobs in tests.
const LEASE: SignedDuration = SignedDuration::from_mins(10);

/// A filing reply that creates one task, so the run is applied.
fn task_reply() -> serde_json::Value {
    FilingReply::new("capture")
        .item(FilingItem::new("task", "Call Ivan about the bike"))
        .build()
}

/// Processing a capture enqueues one `embed` job; two captures still leave one
/// pending job (the unique key drops the second enqueue while the first is unfinished).
#[tokio::test]
async fn processing_captures_enqueues_one_embed_job() {
    let tb = Testbed::new();
    tb.models.answer_json(Role::QuickPass, task_reply());
    tb.models.answer_json(Role::QuickPass, task_reply());
    let handler = ProcessCapture::new(tb.deps(), None);

    let first = tb
        .save_enriched_capture("remind me to call Ivan about the bike")
        .await;
    handler.run(&process_job(first, 1, 3)).await.unwrap();
    let second = tb
        .save_enriched_capture("also remind me to call Maria about the car")
        .await;
    handler.run(&process_job(second, 1, 3)).await.unwrap();

    // Exactly one embed job is pending: it claims once, and after completing it there
    // is nothing else (the second capture's enqueue was dropped by the unique key).
    let job = tb
        .store
        .claim(&[JobKind::embed()], tb.clock.now(), LEASE)
        .await
        .unwrap()
        .expect("an embed job was queued");
    assert_eq!(job.max_attempts, 3);
    tb.store.complete(job.id, tb.clock.now()).await.unwrap();
    assert!(
        tb.store
            .claim(&[JobKind::embed()], tb.clock.now(), LEASE)
            .await
            .unwrap()
            .is_none(),
        "two captures still leave one pending embed job"
    );
}
