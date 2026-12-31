//! The `embed` job: items with no vector, or one older than their last update,
//! embedded in batches through the [`Embedder`] port. With no embedder configured the job
//! is a no-op, and [`query_vector`] keeps searches working text-only.

use crate::deps::Deps;
use crate::worker::{JobFailure, JobHandler};
use async_trait::async_trait;
use letopis_core::item::Sensitivity;
use letopis_core::job::Job;
use letopis_core::ports::Embedder;

/// Texts embedded per model call.
const BATCH: usize = 32;
/// Batches per job run, so one run never holds the worker forever.
const MAX_BATCHES: usize = 20;

/// Computes the missing or stale item vectors, in batches of [`BATCH`], at most
/// [`MAX_BATCHES`] batches per run. A store or embedder failure is retried; with no
/// embedder configured the job finishes at once.
pub struct EmbedItems {
    deps: Deps,
    batch: usize,
}

impl EmbedItems {
    /// A handler over `deps`, embedding [`BATCH`] texts per call.
    pub fn new(deps: Deps) -> Self {
        Self { deps, batch: BATCH }
    }

    /// One batch: asks for the items that need a vector, embeds their texts and stores
    /// the vectors. Returns whether the batch was full (a short one means "done").
    async fn batch(
        &self,
        embedder: &dyn Embedder,
        model: &str,
    ) -> Result<(bool, usize), JobFailure> {
        let needed = self
            .deps
            .store
            .needs_embedding(model, self.batch as u32)
            .await
            .map_err(|e| JobFailure::Retry(e.to_string()))?;
        if needed.is_empty() {
            return Ok((false, 0));
        }
        let texts: Vec<String> = needed.iter().map(|(_, text)| text.clone()).collect();
        let vectors = embedder
            .embed(&texts)
            .await
            .map_err(|e| JobFailure::Retry(e.to_string()))?;
        if vectors.len() != texts.len() {
            return Err(JobFailure::Retry(format!(
                "the embedder returned {} vectors for {} texts",
                vectors.len(),
                texts.len()
            )));
        }
        for ((id, text), vector) in needed.iter().zip(&vectors) {
            self.deps
                .store
                .set_embedding(*id, model, text, vector)
                .await
                .map_err(|e| JobFailure::Retry(e.to_string()))?;
        }
        Ok((texts.len() >= self.batch, texts.len()))
    }
}

#[async_trait]
impl JobHandler for EmbedItems {
    async fn run(&self, _job: &Job) -> Result<(), JobFailure> {
        let Some(embedder) = &self.deps.embedder else {
            return Ok(()); // no embeddings configured: nothing to do.
        };
        let model = embedder.model().to_string();
        let mut embedded = 0;
        for _ in 0..MAX_BATCHES {
            let (full, count) = self.batch(embedder.as_ref(), &model).await?;
            embedded += count;
            if !full {
                break;
            }
        }
        if embedded > 0 {
            tracing::info!(embedded, model, "embed job stored vectors");
        }
        Ok(())
    }
}

/// The query vector for a search on `text`: `None` when the request is `Sensitive` (its
/// text must not reach the embeddings endpoint), with no embedder configured, **or on
/// any error** — a search never fails because embeddings are down, it just falls back to
/// words.
pub async fn query_vector(deps: &Deps, text: &str, sensitivity: Sensitivity) -> Option<Vec<f32>> {
    if sensitivity == Sensitivity::Sensitive {
        return None;
    }
    let embedder = deps.embedder.as_ref()?;
    match embedder.embed(&[text.to_string()]).await {
        Ok(mut vectors) => vectors.pop(),
        Err(e) => {
            tracing::warn!(error = %e, "could not embed the search query; searching by text only");
            None
        }
    }
}
