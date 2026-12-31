//! Filing an assistant session: what the user told the assistant app becomes
//! knowledge in batches. When a session has been quiet for a while, or the app says it ended,
//! the user's unfiled messages go through the normal capture pipeline as one capture (or a
//! few), with the session's turns as the conversation context. The assistant's own lines are
//! never filed as the user's words.

use async_trait::async_trait;
use jiff::{SignedDuration, Timestamp};
use letopis_core::capture::CaptureSource;
use letopis_core::ids::{CaptureId, TurnId};
use letopis_core::item::Sensitivity;
use letopis_core::job::{Job, JobKind, NewJob};
use letopis_core::turn::Speaker;

use crate::api_writes::{MAX_TEXT_CHARS, WriteError, check_session};
use crate::deps::Deps;
use crate::error::EngineError;
use crate::intake::{Incoming, Intake};
use crate::worker::{JobFailure, JobHandler};

/// Unique-key prefix of the job queued after an owner turn (waits for quiet).
const IDLE_PREFIX: &str = "session:";
/// Unique-key prefix of the job queued when the app says the session ended (files at once).
const END_PREFIX: &str = "session-end:";
/// How many times a `file_session` job may try before the queue gives up.
const MAX_ATTEMPTS: u32 = 5;
/// The size of one page of turns a session filing reads at a time.
const TURN_LIMIT: u32 = 500;

/// The conversation channel of an app's session: `api:{client}:{session}`.
#[must_use]
pub fn session_channel(client: &str, session: &str) -> String {
    format!("api:{client}:{session}")
}

/// Deletes the note of which session turns a capture came from: once its filing is done, or
/// once it can never be filed.
pub(crate) async fn forget_source_turns(
    deps: &Deps,
    capture: CaptureId,
) -> Result<(), EngineError> {
    deps.store
        .kv_delete(&letopis_core::capture::source_turns_key(capture))
        .await?;
    Ok(())
}

/// The key-value entry holding how far a session is filed.
fn watermark_key(channel: &str) -> String {
    format!("api:session:{channel}")
}

async fn enqueue(
    deps: &Deps,
    channel: &str,
    key: String,
    run_at: Timestamp,
) -> Result<bool, EngineError> {
    let queued = deps
        .store
        .enqueue(NewJob {
            kind: JobKind::file_session(),
            payload: serde_json::json!({ "channel": channel }),
            run_at,
            unique_key: Some(key),
            max_attempts: MAX_ATTEMPTS,
        })
        .await?;
    Ok(queued.is_some())
}

/// Queues the filing of a session for `idle` from now; a no-op while one is queued (the
/// handler waits again when the session was not yet quiet then). `true` when a job was queued.
///
/// # Errors
///
/// [`EngineError`] when the store fails.
pub async fn schedule_filing(
    deps: &Deps,
    channel: &str,
    idle: SignedDuration,
) -> Result<bool, EngineError> {
    let at = deps
        .clock
        .now()
        .checked_add(idle)
        .unwrap_or(deps.clock.now());
    enqueue(deps, channel, format!("{IDLE_PREFIX}{channel}"), at).await
}

/// Queues the filing of a session now, whatever its quiet time. `true` when a job was queued.
///
/// # Errors
///
/// [`WriteError::Invalid`] for a bad session; [`WriteError::Engine`] when the store fails.
pub async fn end_session(deps: &Deps, client: &str, session: &str) -> Result<bool, WriteError> {
    check_session(session)?;
    let channel = session_channel(client, session);
    Ok(enqueue(
        deps,
        &channel,
        format!("{END_PREFIX}{channel}"),
        deps.clock.now(),
    )
    .await?)
}

/// Runs `file_session` jobs.
pub struct FileSession {
    deps: Deps,
    idle: SignedDuration,
}

impl FileSession {
    /// A handler over `deps` that waits until a session has been quiet for `idle`.
    pub fn new(deps: Deps, idle: SignedDuration) -> Self {
        Self { deps, idle }
    }

    async fn file(&self, job: &Job) -> Result<(), JobFailure> {
        let retry = |e: &dyn std::fmt::Display| JobFailure::Retry(e.to_string());
        let channel = job
            .payload
            .get("channel")
            .and_then(|v| v.as_str())
            .ok_or_else(|| JobFailure::GiveUp("the payload has no channel".to_string()))?;
        let key = watermark_key(channel);
        let filed_until = match self.deps.store.kv_get(&key).await.map_err(|e| retry(&e))? {
            None => Timestamp::UNIX_EPOCH,
            Some(value) => value
                .get("filed_until")
                .and_then(|v| v.as_str())
                .and_then(|v| v.parse().ok())
                .ok_or_else(|| JobFailure::GiveUp(format!("{key} holds no filed_until time")))?,
        };
        // The newest turn past the watermark: where the backlog ends and what
        // the quiet-time check waits for. Nothing past it: nothing to do.
        let newest = self
            .deps
            .store
            .recent_turns(channel, filed_until, 1)
            .await
            .map_err(|e| retry(&e))?
            .last()
            .map(|turn| turn.at)
            .filter(|at| *at > filed_until);
        let Some(newest) = newest else {
            return Ok(());
        };
        let ending = job
            .unique_key
            .as_deref()
            .is_some_and(|k| k.starts_with(END_PREFIX));
        if !ending {
            let quiet_at = newest.checked_add(self.idle).unwrap_or(newest);
            if quiet_at > self.deps.clock.now() {
                return Err(JobFailure::Wait(quiet_at));
            }
        }
        // File from the oldest: a page of at most TURN_LIMIT turns at a time,
        // the watermark contract kept — only turns strictly after the mark are
        // filed. The mark moves past every page and after every chunk taken,
        // unless the next chunk starts on the same turn time (a tie the mark
        // must not cut). A backlog longer than one page is never cut; a chunk
        // that fails retries after the last mark that moved: nothing lost.
        // The mark never goes back: every page lies strictly after it.
        let mut mark = filed_until;
        loop {
            let page: Vec<_> = self
                .deps
                .store
                .turns_after(channel, mark, TURN_LIMIT)
                .await
                .map_err(|e| retry(&e))?
                .into_iter()
                .filter(|turn| turn.at <= newest)
                .collect();
            let Some(last) = page.last() else {
                break; // nothing past the mark within the backlog
            };
            let owner: Vec<_> = page
                .iter()
                .filter(|turn| turn.speaker == Speaker::User)
                .collect();
            let intake = Intake::new(self.deps.clone());
            let page_chunks = chunks(
                owner
                    .iter()
                    .map(|turn| (turn.text.as_str(), turn.at, turn.id, turn.sensitivity)),
            );
            for (index, chunk) in page_chunks.iter().enumerate() {
                intake
                    .take(Incoming {
                        source: CaptureSource::Api,
                        text: chunk.text.clone(),
                        uploads: Vec::new(),
                        channel: Some(channel.to_string()),
                        sensitivity: chunk.sensitivity,
                        message: None,
                        source_turns: chunk.turns.clone(),
                    })
                    .await
                    .map_err(|e| retry(&e))?;
                // The mark moves after a chunk only when the next chunk of the
                // page starts later than this chunk's last turn: a turn tied
                // with it would be skipped by a retry that starts at the mark.
                // A retry may then file this chunk again; twice is better than
                // never.
                if page_chunks
                    .get(index + 1)
                    .is_none_or(|next| next.first_at > chunk.last_at)
                {
                    self.mark(&key, chunk.last_at)
                        .await
                        .map_err(|e| retry(&e))?;
                }
            }
            // A page of only assistant turns still moves the mark past them.
            self.mark(&key, last.at).await.map_err(|e| retry(&e))?;
            if last.at >= newest {
                break;
            }
            mark = last.at;
        }
        if ending {
            return Ok(());
        }
        // This job still holds its unique key, so the enqueue an owner turn made while it ran
        // was a no-op: look for turns that landed since, and wait for them. This is the last
        // store call; a turn landing in the few ms before `complete()` is healed by the next
        // owner turn's enqueue.
        let later = self
            .deps
            .store
            .recent_turns(channel, newest, TURN_LIMIT)
            .await
            .map_err(|e| retry(&e))?;
        match later
            .iter()
            .filter(|turn| turn.at > newest)
            .map(|turn| turn.at)
            .max()
        {
            Some(at) => Err(JobFailure::Wait(at.checked_add(self.idle).unwrap_or(at))),
            None => Ok(()),
        }
    }

    /// Records that the session is filed up to `at`.
    async fn mark(&self, key: &str, at: Timestamp) -> Result<(), EngineError> {
        let value = serde_json::json!({ "filed_until": at.to_string() });
        Ok(self.deps.store.kv_set(key, &value).await?)
    }
}

/// One capture's worth of owner messages.
struct Chunk {
    text: String,
    /// When the first message in it was said.
    first_at: Timestamp,
    /// When the last message in it was said.
    last_at: Timestamp,
    /// The turns it joins.
    turns: Vec<TurnId>,
    /// The strictest sensitivity of those turns: the capture made from them goes out at it.
    sensitivity: Sensitivity,
}

/// Joins the messages with a blank line, in order, into chunks of at most
/// [`MAX_TEXT_CHARS`] characters, split between messages; one longer message is cut.
fn chunks<'a>(
    messages: impl Iterator<Item = (&'a str, Timestamp, TurnId, Sensitivity)>,
) -> Vec<Chunk> {
    let mut out: Vec<Chunk> = Vec::new();
    let mut size = 0;
    for (text, at, id, level) in messages {
        let text: String = text.trim().chars().take(MAX_TEXT_CHARS).collect();
        let len = text.chars().count();
        if len == 0 {
            continue;
        }
        match out.last_mut() {
            Some(chunk) if size + 2 + len <= MAX_TEXT_CHARS => {
                chunk.text.push_str("\n\n");
                chunk.text.push_str(&text);
                chunk.last_at = at;
                chunk.turns.push(id);
                chunk.sensitivity = chunk.sensitivity.stricter(level);
                size += 2 + len;
            }
            _ => {
                out.push(Chunk {
                    text,
                    first_at: at,
                    last_at: at,
                    turns: vec![id],
                    sensitivity: level,
                });
                size = len;
            }
        }
    }
    out
}

#[async_trait]
impl JobHandler for FileSession {
    /// Files the session's unfiled owner messages once it has been quiet for the idle time
    /// (or at once for a `session-end:` job); waits when it is not yet quiet.
    async fn run(&self, job: &Job) -> Result<(), JobFailure> {
        self.file(job).await
    }
}
