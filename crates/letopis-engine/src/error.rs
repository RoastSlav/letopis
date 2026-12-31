//! The errors the engine services return.

use letopis_core::error::{ChatError, FileError, ModelError, StoreError};
use thiserror::Error;

/// Anything that can go wrong in an engine service.
#[derive(Debug, Error)]
pub enum EngineError {
    /// The input broke a rule of the service (an empty capture, a payload without an id…).
    #[error("invalid: {0}")]
    Invalid(String),
    /// A store port failed.
    #[error(transparent)]
    Store(#[from] StoreError),
    /// The file store failed.
    #[error(transparent)]
    File(#[from] FileError),
    /// A model call failed.
    #[error(transparent)]
    Model(#[from] ModelError),
    /// The chat gateway failed (the morning message — the job retries it).
    #[error(transparent)]
    Chat(#[from] ChatError),
}
