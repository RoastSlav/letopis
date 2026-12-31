//! The answering port: a question asked in a capture, answered by the answers module.

use crate::error::EngineError;
use async_trait::async_trait;
use letopis_core::capture::Capture;

/// An answer with the images attached to it (the port carries the
/// images [`Bayun::answer_full`](letopis_engine::answer::Bayun::answer_full) chose, so
/// the reply can send them) and the typed lines the answer is made of (stored, estimate, idea —
/// the chat adapters render estimates and ideas differently).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Answer {
    /// The answer text.
    pub text: String,
    /// The images to attach, by SHA-256, in the order they were chosen.
    pub images: Vec<String>,
    /// The answer's lines with what each is, tags stripped.
    pub lines: Vec<letopis_core::chat::AnswerLine>,
    /// What the answer was given and done with, in order: the rendered user
    /// prompt as sent, one entry per tool call (`tool <name> <args JSON>` and
    /// the first 2000 chars of its result), and whether the answer was forced.
    /// Filled by [`Bayun::answer_full`](letopis_engine::answer::Bayun::answer_full)
    /// always — it is cheap; `letopis ask --show-context` prints it, and nothing
    /// else reads it.
    pub trace: Vec<String>,
}

/// Answers a question asked in a capture. The answers module implements it.
#[async_trait]
pub trait Answering: Send + Sync {
    /// The answer to `question`, which was asked in `capture` (transcript, images and
    /// everything else the capture carries is available here), with the images to attach.
    ///
    /// # Errors
    ///
    /// [`EngineError::Model`] when no model could answer, [`EngineError::Store`] or
    /// [`EngineError::Invalid`] when the answer could not be built.
    async fn answer(&self, capture: &Capture, question: &str) -> Result<Answer, EngineError>;
}
