//! The mentions step: one small model call that lists the things a message
//! names, before the quick pass. The result is only data — mention texts — used to
//! resolve stored items per mention. The step never fails the filing: on any error it
//! falls back to no mentions.

use crate::deps::Deps;
use crate::error::EngineError;
use crate::prompt;
use letopis_core::item::Sensitivity;
use letopis_core::model::{ModelRequest, Role};
use serde::Deserialize;

/// The mentions prompt (one file, included at build time).
const TEMPLATE: &str = include_str!("../prompts/mentions.md");

/// The mentions prompt template, as included: the hub fingerprints it.
#[must_use]
pub fn prompt_template() -> &'static str {
    TEMPLATE
}

/// At most this many mentions are kept, even if the model returns more.
const MAX_MENTIONS: usize = 8;
/// Longest mention text kept; longer text is dropped (it is not a name).
const MAX_TEXT_CHARS: usize = 120;

/// The JSON shape the mentions step answers with.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
struct MentionsJson {
    /// The things the message names.
    mentions: Vec<MentionJson>,
}

/// One mention: only its text (no category).
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
struct MentionJson {
    /// The name or short phrase as the message wrote it.
    text: String,
}

/// The mention texts the model read from `message`, or an empty list when the step
/// fails. The call uses the mentions role and carries `sensitivity`. Any failure
/// is logged and never stops the filing.
pub async fn extract(deps: &Deps, message: &str, sensitivity: Sensitivity) -> Vec<String> {
    match extract_result(deps, message, sensitivity).await {
        Ok(mentions) => mentions,
        Err(err) => {
            tracing::warn!(error = %err, "the mentions step failed; filing continues without it");
            Vec::new()
        }
    }
}

/// Like [`extract`], but returns the error so callers and tests can tell a failure
/// from an empty answer.
///
/// # Errors
///
/// [`EngineError::Invalid`] when the prompt has no separator, or
/// [`EngineError::Model`] when the model call fails or the reply is not valid JSON.
pub async fn extract_result(
    deps: &Deps,
    message: &str,
    sensitivity: Sensitivity,
) -> Result<Vec<String>, EngineError> {
    let (system, user) = render_prompt(message)?;
    let response = deps
        .models
        .complete(ModelRequest {
            role: Role::Mentions,
            system,
            user,
            images: Vec::new(),
            json: true,
            reasoning: false,
            sensitivity,
        })
        .await?;
    parse_mentions(&response.text)
}

/// Parses the model's JSON reply into mention texts: trimmed, non-empty, deduped
/// (case-insensitively), capped at [`MAX_MENTIONS`].
///
/// # Errors
///
/// [`EngineError::Invalid`] when the reply is not valid JSON in the expected shape.
pub fn parse_mentions(reply: &str) -> Result<Vec<String>, EngineError> {
    let parsed: MentionsJson = serde_json::from_str(reply)
        .map_err(|err| EngineError::Invalid(format!("the mentions reply was not valid: {err}")))?;
    let mut out = Vec::new();
    let mut seen = std::collections::BTreeSet::new();
    for mention in parsed.mentions {
        let text = mention.text.trim();
        if text.is_empty() || text.chars().count() > MAX_TEXT_CHARS {
            continue;
        }
        let key = text.to_lowercase();
        if !seen.insert(key) {
            continue;
        }
        out.push(text.to_string());
        if out.len() >= MAX_MENTIONS {
            break;
        }
    }
    Ok(out)
}

/// The system and user parts of the mentions prompt, filled with the message.
fn render_prompt(message: &str) -> Result<(String, String), EngineError> {
    prompt::render_split(TEMPLATE, &[("message", message.to_string())], "mentions")
}

/// At most this many resolved items are kept per mention.
const TOP_HITS: usize = 3;
/// How many search hits to inspect per mention before filtering.
const SEARCH_LIMIT: u32 = 10;
/// Closed items older than this are not shown for a mention.
const CLOSED_DAYS: i64 = 30;

/// A mention resolved to stored items.
#[derive(Debug, Clone, PartialEq)]
pub struct ResolvedMention {
    /// The mention text as the model wrote it.
    pub text: String,
    /// The top matching stored items (at most 3), best first.
    pub items: Vec<letopis_core::item::Item>,
}

/// Resolves each mention to the top stored items it may mean: recall search over
/// everything, plus a name/alias match for people. Keeps live items and items closed in
/// the last [`CLOSED_DAYS`] days. At most [`TOP_HITS`] items per mention.
///
/// # Errors
///
/// [`EngineError::Store`] when a search or read fails.
pub async fn resolve_all(
    deps: &Deps,
    mentions: &[String],
    sensitivity: Sensitivity,
    now: jiff::Timestamp,
) -> Result<Vec<ResolvedMention>, EngineError> {
    if mentions.is_empty() {
        return Ok(Vec::new());
    }
    let people: Vec<letopis_core::item::Item> = deps
        .store
        .list_items(&letopis_core::ports::ItemQuery {
            kinds: vec![letopis_core::item::ItemKind::Person],
            include_closed: true,
            ..letopis_core::ports::ItemQuery::default()
        })
        .await?
        .into_iter()
        .filter(|p| p.status != letopis_core::item::ItemStatus::Removed)
        .collect();
    let mut out = Vec::with_capacity(mentions.len());
    for mention in mentions {
        let items = resolve_one(deps, mention, &people, sensitivity, now).await?;
        out.push(ResolvedMention {
            text: mention.clone(),
            items,
        });
    }
    Ok(out)
}

async fn resolve_one(
    deps: &Deps,
    mention: &str,
    people: &[letopis_core::item::Item],
    sensitivity: Sensitivity,
    now: jiff::Timestamp,
) -> Result<Vec<letopis_core::item::Item>, EngineError> {
    let cutoff = now
        .checked_sub(jiff::SignedDuration::from_hours(CLOSED_DAYS * 24))
        .unwrap_or(now);
    let embedding = crate::embed::query_vector(deps, mention, sensitivity).await;
    let hits = crate::recall::search(
        deps,
        &letopis_core::ports::SearchQuery {
            text: mention.to_string(),
            embedding,
            include_closed: true,
            limit: SEARCH_LIMIT,
            ..letopis_core::ports::SearchQuery::default()
        },
        sensitivity,
    )
    .await?;
    let ids: Vec<letopis_core::ids::ItemId> = hits.iter().map(|h| h.item).collect();
    let items = deps.store.items_by_id(&ids).await?;
    // Keep recall order.
    let by_id: std::collections::BTreeMap<letopis_core::ids::ItemId, letopis_core::item::Item> =
        items.iter().cloned().map(|i| (i.id, i)).collect();
    let mut ordered: Vec<letopis_core::item::Item> = Vec::new();
    for hit in &hits {
        if let Some(item) = by_id.get(&hit.item)
            && keep_item(item, cutoff)
        {
            ordered.push(item.clone());
        }
    }
    // Alias/name index for people: include a matched person even if search missed it.
    let folded = letopis_core::aliases::fold(mention);
    let mut name_matches: Vec<letopis_core::item::Item> = Vec::new();
    for person in people {
        let title_match = letopis_core::aliases::fold(&person.title) == folded;
        let alias_match = person
            .aliases
            .iter()
            .any(|a| letopis_core::aliases::fold(a) == folded);
        if (title_match || alias_match) && keep_item(person, cutoff) {
            name_matches.push(person.clone());
        }
    }
    // A single unambiguous name/alias match goes first; otherwise append.
    if name_matches.len() == 1 {
        let item = name_matches.remove(0);
        if !ordered.iter().any(|i| i.id == item.id) {
            ordered.insert(0, item);
        }
    } else {
        for item in name_matches {
            if !ordered.iter().any(|i| i.id == item.id) {
                ordered.push(item);
            }
        }
    }
    ordered.truncate(TOP_HITS);
    Ok(ordered)
}

fn keep_item(item: &letopis_core::item::Item, cutoff: jiff::Timestamp) -> bool {
    if item.status == letopis_core::item::ItemStatus::Removed {
        return false;
    }
    item.status.is_live() || item.updated_at >= cutoff
}
