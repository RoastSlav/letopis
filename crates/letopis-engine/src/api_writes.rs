//! What the HTTP API writes: the user's words and an assistant app's own notes, sent
//! into the normal capture pipeline. The API crate parses requests and shapes JSON; the rules
//! (limits, idempotency, which source a write gets) live here.

use letopis_core::capture::CaptureSource;
use letopis_core::ids::CaptureId;
use letopis_core::item::Sensitivity;
use thiserror::Error;

pub mod turns;

use crate::deps::Deps;
use crate::error::EngineError;
use crate::intake::{Incoming, Intake};

/// The longest text a write may carry, in characters (after trimming).
pub const MAX_TEXT_CHARS: usize = 8000;
/// The longest idempotency key, in characters.
pub const MAX_KEY_CHARS: usize = 200;
/// The longest session name, in characters.
pub const MAX_SESSION_CHARS: usize = 100;

/// Why a write was not accepted.
#[derive(Debug, Error)]
pub enum WriteError {
    /// The request broke a rule; the text says which, for the client.
    #[error("{0}")]
    Invalid(String),
    /// Saving failed on our side.
    #[error(transparent)]
    Engine(#[from] EngineError),
}

/// One write: text from an assistant app, saved as a capture.
#[derive(Debug, Clone)]
pub struct ApiWrite {
    /// The calling client's name (part of the idempotency key and the conversation).
    pub client: String,
    /// The text, kept exactly as sent.
    pub text: String,
    /// The client's idempotency key: the same key twice saves one capture.
    pub key: String,
    /// The conversation the text belongs to, when the client names one.
    pub session: Option<String>,
    /// [`CaptureSource::Api`] (the user's words) or [`CaptureSource::ApiNote`] (the app's own
    /// note about the user).
    pub source: CaptureSource,
}

/// What a write did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WriteOutcome {
    /// A new capture was saved and queued.
    Saved(CaptureId),
    /// The key was already used: nothing was saved, this is the capture it made.
    Duplicate(CaptureId),
}

/// Checks a text: 1 to [`MAX_TEXT_CHARS`] characters once trimmed.
///
/// # Errors
///
/// [`WriteError::Invalid`] when it is empty or too long.
pub fn check_text(name: &str, text: &str) -> Result<(), WriteError> {
    let chars = text.trim().chars().count();
    if chars == 0 || chars > MAX_TEXT_CHARS {
        return Err(WriteError::Invalid(format!(
            "{name} must be 1 to {MAX_TEXT_CHARS} characters"
        )));
    }
    Ok(())
}

/// Checks an idempotency key: 1 to [`MAX_KEY_CHARS`] characters.
///
/// # Errors
///
/// [`WriteError::Invalid`] when it is empty or too long.
pub fn check_key(key: &str) -> Result<(), WriteError> {
    let chars = key.chars().count();
    if chars == 0 || chars > MAX_KEY_CHARS {
        return Err(WriteError::Invalid(format!(
            "key must be 1 to {MAX_KEY_CHARS} characters"
        )));
    }
    Ok(())
}

/// Checks a session name: 1 to [`MAX_SESSION_CHARS`] characters of `A-Za-z0-9._:-`.
///
/// # Errors
///
/// [`WriteError::Invalid`] when it is empty, too long or has another character.
pub fn check_session(session: &str) -> Result<(), WriteError> {
    let chars = session.chars().count();
    let allowed = |c: char| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | ':' | '-');
    if chars == 0 || chars > MAX_SESSION_CHARS || !session.chars().all(allowed) {
        return Err(WriteError::Invalid(format!(
            "session must be 1 to {MAX_SESSION_CHARS} characters of A-Z a-z 0-9 . _ : -"
        )));
    }
    Ok(())
}

/// The key-value entry that remembers which capture a client's key made. The source is part of
/// it, so the user's words and an app's notes never share a key space.
fn kv_key(write: &ApiWrite) -> String {
    let kind = match write.source {
        CaptureSource::ApiNote => "note",
        _ => "capture",
    };
    format!("api:{kind}:{}:{}", write.client, write.key)
}

/// Serialises the check-then-save of one idempotency key inside this process.
static KEY_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// Saves the write as a capture and queues it for processing, once per `(client, key)`.
/// The capture is `Normal` sensitivity with no uploads; with a session its `channel` is
/// `api:{client}:{session}` (the conversation, so the filing reads that session's turns), and
/// without one it has none. Nothing is ever sent back to an API capture (see
/// `Capture::reply_channel`).
///
/// # Errors
///
/// [`WriteError::Invalid`] for a text, key or session that breaks its limits;
/// [`WriteError::Engine`] when the store fails.
pub async fn write_capture(deps: &Deps, write: ApiWrite) -> Result<WriteOutcome, WriteError> {
    check_text("text", &write.text)?;
    check_key(&write.key)?;
    if let Some(session) = &write.session {
        check_session(session)?;
    }
    let key = kv_key(&write);
    let _guard = KEY_LOCK.lock().await;
    let known = deps.store.kv_get(&key).await.map_err(EngineError::from)?;
    if let Some(id) = known
        .as_ref()
        .and_then(|v| v.get("capture"))
        .and_then(|v| serde_json::from_value::<CaptureId>(v.clone()).ok())
    {
        return Ok(WriteOutcome::Duplicate(id));
    }
    let channel = write
        .session
        .as_ref()
        .map(|session| format!("api:{}:{session}", write.client));
    let capture = Intake::new(deps.clone())
        .take(Incoming {
            source: write.source,
            text: write.text,
            uploads: Vec::new(),
            channel,
            sensitivity: Sensitivity::Normal,
            message: None,
            source_turns: Vec::new(),
        })
        .await?;
    deps.store
        .kv_set(&key, &serde_json::json!({ "capture": capture.id }))
        .await
        .map_err(EngineError::from)?;
    Ok(WriteOutcome::Saved(capture.id))
}
