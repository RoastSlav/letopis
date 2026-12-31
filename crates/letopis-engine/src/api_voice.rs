//! What the desktop voice helper does: send one voice recording into the
//! owner's app chat conversation, and follow what happens to it. The API crate parses
//! requests and shapes JSON; the rules (the limits, the trusted rule, the `In` row)
//! live here. The recording becomes an ordinary `App` capture, so the transcript, the
//! receipt and the answer also appear on the chat page.

use crate::api_writes::{WriteError, check_key};
use crate::deps::Deps;
use crate::error::EngineError;
use crate::intake::{Incoming, Intake, Upload};
use letopis_core::capture::{CaptureSource, CaptureStatus};
use letopis_core::chat::ChannelRef;
use letopis_core::ids::CaptureId;
use letopis_core::item::Sensitivity;
use letopis_core::ports::{AppDirection, NewAppMessage};
use serde_json::json;
use sha2::{Digest, Sha256};
use thiserror::Error;

/// The most bytes one voice recording may hold (12 MiB). The router limit is the
/// transport limit; this repeats it for non-HTTP callers.
pub const MAX_AUDIO_BYTES: usize = 12 * 1024 * 1024;

/// The most seconds one voice recording may last.
pub const MAX_DURATION_SECS: f64 = 600.0;

/// The most out-rows one status read lists.
const MAX_MESSAGES: usize = 20;

/// The most rows one outbox read fetches: the port's cap, enough for [`MAX_MESSAGES`].
const OUTBOX_READ: u32 = 500;

/// The user's one conversation, where every voice capture lands.
const OWNER_CHANNEL: &str = "app:owner";

/// The row a voice capture puts in the conversation. A voice capture has no chat
/// `message`, so no reaction is settled on a chat row; this row shows it in order
/// instead.
const VOICE_ROW_TEXT: &str = "(voice message)";

/// Why a voice call was refused.
#[derive(Debug, Error)]
pub enum VoiceError {
    /// The request broke a rule; the text says which, for the client.
    #[error("{0}")]
    Invalid(String),
    /// Saving failed on our side.
    #[error(transparent)]
    Engine(#[from] EngineError),
}

/// One out-row of the user's chat, as the helper reads it: its seq and its text.
#[derive(Debug, Clone, PartialEq)]
pub struct VoiceMessage {
    /// The row's seq.
    pub seq: i64,
    /// The row's text.
    pub text: String,
}

/// Where a voice capture stands, as the helper reads it.
#[derive(Debug, Clone, PartialEq)]
pub struct VoiceStatus {
    /// The capture's status.
    pub status: CaptureStatus,
    /// The transcript, once the job has transcribed it; `None` before that, and for
    /// an untrusted client always.
    pub transcript: Option<String>,
    /// The user's chat's out-rows since `after` and from the capture's own time on,
    /// oldest first; empty for an untrusted client.
    pub messages: Vec<VoiceMessage>,
    /// The highest seq kept, or `after` when none was (an untrusted client always
    /// gets `after`).
    pub seq: i64,
}

/// The file name a voice recording is stored under: `voice-desk.<ext>`, the ext from
/// the mime subtype's parameters cut and letters and digits kept, else `bin`.
fn voice_file_name(mime: &str) -> String {
    let after_slash = mime.split_once('/').map_or("", |(_, rest)| rest);
    let before_param = after_slash
        .split_once(';')
        .map_or(after_slash, |(head, _)| head);
    let ext: String = before_param
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .collect();
    format!("voice-desk.{}", if ext.is_empty() { "bin" } else { &ext })
}

/// Checks a recording: not empty, at most [`MAX_AUDIO_BYTES`], and the duration (when
/// given) a finite number from 0 to [`MAX_DURATION_SECS`].
///
/// # Errors
///
/// [`VoiceError::Invalid`] when a rule is broken.
fn check_recording(bytes: &[u8], duration_secs: Option<f64>) -> Result<(), VoiceError> {
    if bytes.is_empty() {
        return Err(VoiceError::Invalid("the recording is empty".into()));
    }
    if bytes.len() > MAX_AUDIO_BYTES {
        return Err(VoiceError::Invalid(format!(
            "the recording is over {} MiB",
            MAX_AUDIO_BYTES / (1024 * 1024)
        )));
    }
    if let Some(seconds) = duration_secs
        && !(0.0..=MAX_DURATION_SECS).contains(&seconds)
    {
        return Err(VoiceError::Invalid(format!(
            "duration must be 0 to {} seconds",
            MAX_DURATION_SECS as u32
        )));
    }
    Ok(())
}

/// Saves one voice recording as an `App` capture in the user's conversation and
/// queues it for processing. Returns the capture's id and the conversation's highest
/// `seq` **before** the capture was taken, so the caller can poll from it and sees
/// everything that follows.
///
/// A voice capture has no chat `message`, so after the capture the user's `In` row
/// `(voice message)` goes into the conversation; a failure to add it is logged, not
/// answered (the capture is already saved).
///
/// # Errors
///
/// [`VoiceError::Invalid`] for an empty or over-limit recording or a bad duration;
/// [`VoiceError::Engine`] when the store fails.
pub async fn send(
    deps: &Deps,
    client_name: &str,
    bytes: &[u8],
    mime: &str,
    duration_secs: Option<f64>,
) -> Result<(CaptureId, i64), VoiceError> {
    check_recording(bytes, duration_secs)?;
    save(deps, client_name, bytes, mime, duration_secs).await
}

/// [`send`] with the optional idempotency key: with one, the
/// check-then-save runs under a lock and the `(capture, after)` pair with the
/// audio's sha256 is kept in kv under `api:voice:<client>:<key>`; a known key
/// whose entry holds this sum answers the stored pair — no second capture, no
/// second `In` row. A known key with other audio is a new recording: saved,
/// answered with its own pair, the entry replaced. Without one, [`send`]'s path
/// exactly.
///
/// # Errors
///
/// [`VoiceError::Invalid`] for an empty or over-limit recording, a bad duration, or a
/// key [`check_key`] refuses (1 to 200 characters); [`VoiceError::Engine`] when the
/// store fails.
pub async fn send_keyed(
    deps: &Deps,
    client_name: &str,
    bytes: &[u8],
    mime: &str,
    duration_secs: Option<f64>,
    key: Option<&str>,
) -> Result<(CaptureId, i64), VoiceError> {
    check_recording(bytes, duration_secs)?;
    let Some(key) = key else {
        return save(deps, client_name, bytes, mime, duration_secs).await;
    };
    check_key(key).map_err(key_error)?;
    let sha = audio_sha256(bytes);
    let kv_key = voice_kv_key(client_name, key);
    let _guard = KEY_LOCK.lock().await;
    if let Some(pair) = known(deps, &kv_key, &sha).await? {
        return Ok(pair);
    }
    let (id, after) = save(deps, client_name, bytes, mime, duration_secs).await?;
    // A failed entry write never turns the answer into a 500: the capture and its
    // row are saved, and a 500 would have the helper send the recording again.
    // The warn carries the client and the capture id only.
    if deps
        .store
        .kv_set(
            &kv_key,
            &json!({ "capture": id, "after": after, "sha": sha }),
        )
        .await
        .is_err()
    {
        tracing::warn!(
            client = %client_name,
            capture = %id,
            "voice: the key entry was not stored"
        );
    }
    Ok((id, after))
}

/// The save itself: the capture and its job, then the `In` row. The callers check
/// the recording (and the key) first.
async fn save(
    deps: &Deps,
    client_name: &str,
    bytes: &[u8],
    mime: &str,
    duration_secs: Option<f64>,
) -> Result<(CaptureId, i64), VoiceError> {
    let after = deps
        .store
        .app_max_seq(OWNER_CHANNEL)
        .await
        .map_err(|e| VoiceError::Engine(e.into()))?;
    let capture = Intake::new(deps.clone())
        .take(Incoming {
            source: CaptureSource::App,
            text: String::new(),
            uploads: vec![Upload {
                bytes: bytes.to_vec(),
                mime: mime.to_string(),
                name: Some(voice_file_name(mime)),
                duration_secs,
            }],
            channel: Some(OWNER_CHANNEL.to_string()),
            sensitivity: Sensitivity::Normal,
            message: None,
            source_turns: Vec::new(),
        })
        .await?;
    let row = NewAppMessage {
        channel: ChannelRef::app("owner"),
        direction: AppDirection::In,
        text: VOICE_ROW_TEXT.to_string(),
        buttons: Vec::new(),
        lines: Vec::new(),
        images: Vec::new(),
        reply_to: None,
    };
    if let Err(e) = deps.store.add_app_message(row, deps.clock.now()).await {
        tracing::warn!(
            client = %client_name,
            capture = %capture.id,
            error = %e,
            "voice: the In row was not stored"
        );
    }
    Ok((capture.id, after))
}

/// The kv entry that remembers one voice key: `api:voice:<client>:<key>`, holding
/// the `{capture, after}` pair the send answered.
fn voice_kv_key(client_name: &str, key: &str) -> String {
    format!("api:voice:{client_name}:{key}")
}

/// Serialises the check-then-save of one voice key inside this process, as the
/// writes' own lock does for their key space.
static KEY_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// The sha256 of the audio in hex: the sum the key's kv entry holds, so a known
/// key with other audio is a new recording, not the stored pair.
fn audio_sha256(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

/// The pair a key's kv entry holds for audio with this sum, `None` when there is
/// none, it cannot be read, it holds no sum, or its sum is another recording's —
/// each of those counts as unknown, and the entry is saved over on the next send.
async fn known(
    deps: &Deps,
    kv_key: &str,
    sha: &str,
) -> Result<Option<(CaptureId, i64)>, VoiceError> {
    let value = match deps.store.kv_get(kv_key).await {
        Ok(Some(value)) => value,
        Ok(None) => return Ok(None),
        Err(e) => return Err(VoiceError::Engine(e.into())),
    };
    let Some(capture) = value
        .get("capture")
        .and_then(|v| serde_json::from_value::<CaptureId>(v.clone()).ok())
    else {
        return Ok(None);
    };
    let Some(after) = value
        .get("after")
        .and_then(|v| serde_json::from_value::<i64>(v.clone()).ok())
    else {
        return Ok(None);
    };
    let Some(sum) = value.get("sha").and_then(|v| v.as_str()) else {
        return Ok(None);
    };
    if sum != sha {
        return Ok(None);
    }
    Ok(Some((capture, after)))
}

/// A refused key rule, in the voice error's words.
fn key_error(e: WriteError) -> VoiceError {
    match e {
        WriteError::Invalid(text) => VoiceError::Invalid(text),
        WriteError::Engine(e) => VoiceError::Engine(e),
    }
}

/// Where one voice capture stands, and the user's chat's out-rows since `after` that
/// are from the capture's own time on. `None` when the capture is unknown or is not
/// an `App` capture — a `voice` client cannot probe other captures.
///
/// Sensitivity: `transcript` and `messages` are filled only for a trusted
/// client; an untrusted one gets the status, `None` and `[]`, and `seq = after`.
///
/// # Errors
///
/// [`VoiceError::Engine`] when the store fails.
pub async fn status(
    deps: &Deps,
    id: CaptureId,
    after: i64,
    trusted: bool,
) -> Result<Option<VoiceStatus>, VoiceError> {
    let capture = match deps.store.capture(id).await {
        Ok(Some(capture)) if capture.input.source == CaptureSource::App => capture,
        Ok(_) => return Ok(None),
        Err(e) => return Err(VoiceError::Engine(e.into())),
    };
    let mut answer = VoiceStatus {
        status: capture.status,
        transcript: None,
        messages: Vec::new(),
        seq: after,
    };
    if !trusted {
        return Ok(Some(answer));
    }
    answer.transcript = capture.enrichment.transcript.clone();
    // Only rows from the capture's own time on: with `after = 0` a trusted voice
    // client must not read the user's whole recent chat. The rows are oldest first; the first 20 that qualify are kept.
    let rows = deps
        .store
        .app_messages_after(OWNER_CHANNEL, after, OUTBOX_READ)
        .await
        .map_err(|e| VoiceError::Engine(e.into()))?;
    let kept: Vec<_> = rows
        .into_iter()
        .filter(|row| row.direction == AppDirection::Out && row.at >= capture.saved_at)
        .take(MAX_MESSAGES)
        .collect();
    answer.seq = kept.last().map_or(after, |row| row.seq);
    answer.messages = kept
        .into_iter()
        .map(|row| VoiceMessage {
            seq: row.seq,
            text: row.text,
        })
        .collect();
    Ok(Some(answer))
}
