//! Word fixes: when the quick pass learns `heard → right`, every live item and
//! every recent transcript is rewritten literally by code in one logged, undoable run.
//! The original raw text of a capture is never changed.

use crate::deps::Deps;
use crate::error::EngineError;
use jiff::SignedDuration;
use letopis_core::capture::{Capture, Enrichment};
use letopis_core::change::{ChangeOp, ChangeSet, ItemPatch, RunKind};
use letopis_core::ids::RunId;
use letopis_core::ports::ItemQuery;
use letopis_core::prefs::VocabularyEntry;

/// Transcripts are fixed for captures said within this window.
const TRANSCRIPT_WINDOW: SignedDuration = SignedDuration::from_hours(24 * 90);
/// At most this many recent captures are checked for transcripts.
const CAPTURE_LIMIT: u32 = 500;
/// Shortest `heard` a word fix may have; below this a fix is trivial ("an → Ann").
const MIN_HEARD_CHARS: usize = 3;
/// A fix is refused when `heard` appears in at least this many scanned transcripts
/// **and** in at least [`COMMON_MIN_PERCENT`] percent of them: the user's own data
/// then says the word is theirs, not a mishearing ("the → The" would rewrite the
/// store's history). No word list: the frequency comes from the transcripts.
const COMMON_MIN_HITS: usize = 5;
/// The share of scanned transcripts a `heard` must appear in to be refused too.
const COMMON_MIN_PERCENT: usize = 20;

/// Whether a word fix is trivial and must be refused: `heard` shorter than
/// [`MIN_HEARD_CHARS`], or when the heard and right forms are the same words
/// (Unicode case-folded, punctuation dropped). Word fixes come from model
/// output, and a trivial one would rewrite every live item and transcript.
#[must_use]
pub fn is_trivial(heard: &str, right: &str) -> bool {
    heard.chars().count() < MIN_HEARD_CHARS || tokens_of(heard) == tokens_of(right)
}

/// Whether `heard` occurs in `text` as whole tokens (case-insensitive): one token
/// occurs anywhere, several occur contiguously and in order — a multi-word `heard`
/// is a phrase.
#[must_use]
pub fn contains_heard(text: &str, heard: &str) -> bool {
    contains_tokens(text, &heard_tokens(heard))
}

/// The tokens of `heard`: case-folded and split on non-alphanumeric characters —
/// the way transcripts are tokenized for the frequency check, in any language.
fn heard_tokens(heard: &str) -> Vec<String> {
    tokens_of(heard)
}

/// The case-folded whole tokens of `text`: split on non-alphanumeric characters,
/// empty pieces dropped (a Cyrillic word folds like any other).
#[must_use]
pub fn tokens_of(text: &str) -> Vec<String> {
    text.split(|c: char| !c.is_alphanumeric())
        .filter(|token| !token.is_empty())
        .map(|token| token.to_lowercase())
        .collect()
}

/// Whether `text` contains `tokens` as whole tokens: a single token occurs anywhere,
/// several occur contiguously and in order — a multi-word `heard` is a phrase
/// ("kubernetes house" is not "the house of the kubernetes"). A `heard` with no tokens never
/// matches: nothing of it was "heard".
fn contains_tokens(text: &str, tokens: &[String]) -> bool {
    if tokens.is_empty() {
        return false;
    }
    let present = tokens_of(text);
    if tokens.len() == 1 {
        return present.iter().any(|token| token == &tokens[0]);
    }
    present.windows(tokens.len()).any(|window| window == tokens)
}

/// Whether `heard` is common in these captures' transcripts: present as whole
/// tokens in at least [`COMMON_MIN_HITS`] of them **and** in at least
/// [`COMMON_MIN_PERCENT`] percent of the scanned ones.
#[must_use]
pub fn is_common_in(captures: &[Capture], heard: &str) -> bool {
    let tokens = heard_tokens(heard);
    let scanned: Vec<&str> = captures
        .iter()
        .filter_map(|capture| capture.enrichment.transcript.as_deref())
        .collect();
    if scanned.is_empty() {
        return false;
    }
    let hits = scanned
        .iter()
        .filter(|t| contains_tokens(t, &tokens))
        .count();
    hits >= COMMON_MIN_HITS && hits.saturating_mul(100) >= scanned.len() * COMMON_MIN_PERCENT
}

/// The scan the word-fix checks share: the captures said in the last 90 days, at
/// most [`CAPTURE_LIMIT`] of them, newest first. The learn step loads it lazily, at
/// most once per message, only when a fix passed the cheap checks;
/// [`apply_word_fix`] loads its own, one per fix, because it rewrites transcripts.
///
/// # Errors
///
/// [`EngineError::Store`] when reading the captures fails.
pub async fn recent_scan(deps: &Deps) -> Result<Vec<Capture>, EngineError> {
    let now = deps.clock.now();
    let since = now.saturating_sub(TRANSCRIPT_WINDOW).unwrap_or(now);
    let captures = deps.store.recent_captures(since, CAPTURE_LIMIT).await?;
    Ok(captures)
}

/// Whether `heard` occurs, as whole tokens, in the transcript of a capture said before
/// `capture` (another capture, said at or before it) in the scan [`recent_scan`]
/// returns. The capture's own transcript never counts: a word fix is the user
/// correcting an earlier message, not the model's guess about this one.
#[must_use]
pub fn heard_before(captures: &[Capture], capture: &Capture, heard: &str) -> bool {
    captures.iter().any(|earlier| {
        earlier.id != capture.id
            && earlier.input.said_at <= capture.input.said_at
            && earlier
                .enrichment
                .transcript
                .as_deref()
                .is_some_and(|t| contains_heard(t, heard))
    })
}

/// What one word fix changed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WordFixReport {
    /// Items whose title or body was rewritten.
    pub items: usize,
    /// Captures whose transcript was rewritten.
    pub transcripts: usize,
    /// The applied run, `None` when nothing changed.
    pub run: Option<RunId>,
}

/// Applies one word fix everywhere: every live item whose title or body contains `heard`
/// as a whole word (case-insensitive) is rewritten in one `WordFix` run, which is logged
/// and undoable; the transcripts of captures said in the last 90 days are fixed too
/// (the raw text never changes). `None` when nothing matched: no run is applied.
/// A trivial fix ([`is_trivial`]) or a fix whose `heard` is common in the user's own
/// transcripts ([`is_common_in`], checked on the scan below) is refused with a warning and
/// changes nothing (defence in depth; the learn step refuses them before storing too).
///
/// A word fix never raises an item's sensitivity: it
/// replaces a misheard spelling where it already stands — only the spelling changes —
/// so every item keeps the level it already carries.
///
/// # Errors
///
/// [`EngineError::Store`] when reading items or captures or writing the run fails.
pub async fn apply_word_fix(
    deps: &Deps,
    heard: &str,
    right: &str,
) -> Result<WordFixReport, EngineError> {
    // The user's words never go into a log line — only their character counts.
    if is_trivial(heard, right) {
        tracing::warn!(
            heard_chars = heard.chars().count(),
            right_chars = right.chars().count(),
            "refused a trivial word fix"
        );
        return Ok(WordFixReport {
            items: 0,
            transcripts: 0,
            run: None,
        });
    }
    let now = deps.clock.now();
    // The scan the frequency check and the transcript fixes share: the last 90 days,
    // at most [`CAPTURE_LIMIT`] captures. One load per fix — this rewrites transcripts.
    let captures = recent_scan(deps).await?;
    if is_common_in(&captures, heard) {
        tracing::warn!(
            heard_chars = heard.chars().count(),
            right_chars = right.chars().count(),
            "refused a word fix: the word is common in the user's transcripts"
        );
        return Ok(WordFixReport {
            items: 0,
            transcripts: 0,
            run: None,
        });
    }
    let entry = VocabularyEntry {
        heard: heard.to_string(),
        right: right.to_string(),
    };
    let items = deps
        .store
        .list_items(&ItemQuery {
            include_closed: false,
            ..ItemQuery::default()
        })
        .await?;
    let reason = format!("word fix: {heard} → {right}");
    let mut set = ChangeSet::new(RunKind::WordFix, None);
    for item in &items {
        let mut patch = ItemPatch::default();
        if let Some(title) = entry.apply(&item.title) {
            patch.title = Some(title);
        }
        if let Some(body) = entry.apply(&item.body) {
            patch.body = Some(body);
        }
        if !patch.is_empty() {
            set.ops.push(ChangeOp::Update {
                id: item.id,
                patch,
                reason: reason.clone(),
            });
        }
    }
    let items_changed = set.ops.len();
    let run = if set.ops.is_empty() {
        None
    } else {
        Some(deps.store.apply(set, now).await?.run)
    };

    let mut transcripts = 0;
    for capture in &captures {
        let Some(transcript) = capture.enrichment.transcript.as_deref() else {
            continue;
        };
        let Some(fixed) = entry.apply(transcript) else {
            continue;
        };
        let mut enrichment: Enrichment = capture.enrichment.clone();
        enrichment.transcript = Some(fixed);
        deps.store.set_enrichment(capture.id, &enrichment).await?;
        transcripts += 1;
    }

    Ok(WordFixReport {
        items: items_changed,
        transcripts,
        run,
    })
}
