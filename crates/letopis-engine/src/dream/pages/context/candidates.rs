//! The page proposal candidates: a cluster of open items sharing a scope, or a
//! question the user keeps asking.

use crate::deps::Deps;
use crate::error::EngineError;
use jiff::SignedDuration;
use letopis_core::chat::{API_CHANNEL_PREFIX, CLI_CHANNEL, EVAL_CHANNEL};
use letopis_core::ids::ItemId;
use letopis_core::item::{Item, ItemKind, Sensitivity, Topic};
use letopis_core::pages::{MAX_QUESTION_CHARS, PageScope};
use letopis_core::ports::ItemQuery;
use letopis_core::turn::{Speaker, Turn};
use std::collections::BTreeMap;

/// A cluster that earns a page proposal: this many open items sharing a scope.
/// Person clusters are covered by the person rule in the signals phase.
const CLUSTER_MIN_ITEMS: usize = 4;
/// A repeated question: the same normalized question asked this many times.
const REPEAT_MIN: usize = 2;
/// The window repeated questions are counted in: 30 days.
const REPEAT_WINDOW: SignedDuration = SignedDuration::from_hours(24 * 30);

/// One page proposal candidate: the scope the page would answer over, the items it would
/// cover (the proposal's evidence), and the scope in plain words for the prompt.
#[derive(Debug, Clone)]
pub struct Candidate {
    /// The scope.
    pub scope: PageScope,
    /// The items the page would cover, newest first.
    pub items: Vec<Item>,
    /// The scope in plain words for the prompt ("waiting on money", "the topic home-lab").
    pub label: String,
    /// The strictest sensitivity of what the candidate rests on: its items, or for a
    /// repeated question the turns it was asked in.
    pub sensitivity: Sensitivity,
}

/// The cluster candidates: groups of at least [`CLUSTER_MIN_ITEMS`] open items sharing a
/// waiting-on condition, a topic or a project. Person groups are the person rule's, not
/// proposed here.
///
/// # Errors
///
/// [`EngineError::Store`] with any store failure while reading.
pub async fn cluster_candidates(deps: &Deps) -> Result<Vec<Candidate>, EngineError> {
    let open = deps
        .store
        .list_items(&ItemQuery {
            limit: 0,
            ..ItemQuery::default()
        })
        .await?;
    let mut candidates = Vec::new();
    // Waiting-on clusters.
    let mut by_waiting: BTreeMap<String, Vec<Item>> = BTreeMap::new();
    for item in &open {
        if let Some(waiting) = item.waiting_on.as_deref().map(str::trim)
            && !waiting.is_empty()
        {
            by_waiting
                .entry(waiting.to_string())
                .or_default()
                .push(item.clone());
        }
    }
    for (value, items) in by_waiting {
        if items.len() >= CLUSTER_MIN_ITEMS {
            candidates.push(Candidate {
                scope: PageScope::WaitingOn {
                    value: value.clone(),
                },
                sensitivity: crate::context::sensitivity_of(&items),
                items,
                label: format!("waiting on {value}"),
            });
        }
    }
    // Topic clusters.
    let mut by_topic: BTreeMap<String, Vec<Item>> = BTreeMap::new();
    for item in &open {
        for topic in &item.topics {
            by_topic
                .entry(topic.as_str().to_string())
                .or_default()
                .push(item.clone());
        }
    }
    for (name, items) in by_topic {
        if items.len() >= CLUSTER_MIN_ITEMS {
            let Ok(topic) = Topic::parse(&name) else {
                continue;
            };
            candidates.push(Candidate {
                scope: PageScope::Topic { topic },
                sensitivity: crate::context::sensitivity_of(&items),
                items,
                label: format!("the topic {name}"),
            });
        }
    }
    // Project clusters: the project's own title labels the candidate, so the
    // candidate takes the project's level too — the phrasing request holds its name.
    // The open items carry the open projects; a project that is not among them (a
    // closed one) is read in one batched read beside them, and an id with no row
    // takes no title and no level: the label is "a project".
    let mut projects: BTreeMap<ItemId, (String, Sensitivity)> = open
        .iter()
        .filter(|item| item.kind == ItemKind::Project)
        .map(|item| (item.id, (item.title.clone(), item.sensitivity)))
        .collect();
    let mut by_project: BTreeMap<ItemId, Vec<Item>> = BTreeMap::new();
    for item in &open {
        if let Some(project) = item.project {
            by_project.entry(project).or_default().push(item.clone());
        }
    }
    let unread: Vec<ItemId> = by_project
        .keys()
        .filter(|project| !projects.contains_key(project))
        .copied()
        .collect();
    for item in deps.store.items_by_id(&unread).await? {
        projects.insert(item.id, (item.title.clone(), item.sensitivity));
    }
    for (project, items) in by_project {
        if items.len() < CLUSTER_MIN_ITEMS {
            continue;
        }
        let (title, level) = match projects.get(&project) {
            Some((title, level)) => (Some(title.as_str()), *level),
            None => (None, Sensitivity::Normal),
        };
        let label = match title {
            Some(title) => format!("the project {title}"),
            None => "a project".to_string(),
        };
        candidates.push(Candidate {
            scope: PageScope::Project { item: project },
            sensitivity: crate::context::sensitivity_of(&items).stricter(level),
            items,
            label,
        });
    }
    Ok(candidates)
}

/// The repeated-question candidates: a question the user asked at least [`REPEAT_MIN`]
/// times, verbatim after normalization, in the last [`REPEAT_WINDOW`]. The normalization
/// is code's (lowercase, one spacing, no trailing punctuation) — no word list; the model
/// phrases the page's question from it.
///
/// # Errors
///
/// [`EngineError::Store`] when the turn read fails.
pub async fn repeated_question_candidates(deps: &Deps) -> Result<Vec<Candidate>, EngineError> {
    if deps.home.is_empty() {
        return Ok(Vec::new());
    }
    let now = deps.clock.now();
    let Some(since) = now.checked_sub(REPEAT_WINDOW).ok() else {
        return Ok(Vec::new());
    };
    let turns = deps
        .store
        .recent_turns_excluding(
            &[API_CHANNEL_PREFIX],
            &[EVAL_CHANNEL, CLI_CHANNEL],
            since,
            500,
        )
        .await?;
    let mut asked: BTreeMap<String, Vec<Turn>> = BTreeMap::new();
    for turn in turns {
        if turn.speaker == Speaker::User {
            asked
                .entry(normalize_question(&turn.text))
                .or_default()
                .push(turn);
        }
    }
    let mut candidates = Vec::new();
    for turns in asked.into_values() {
        if turns.len() < REPEAT_MIN {
            continue;
        }
        // The question as the user asked it most recently.
        let text = turns
            .last()
            .map(|turn| turn.text.trim().to_string())
            .unwrap_or_default();
        if text.is_empty() || text.chars().count() > MAX_QUESTION_CHARS {
            continue;
        }
        candidates.push(Candidate {
            scope: PageScope::Query { text: text.clone() },
            items: Vec::new(),
            sensitivity: crate::context::turns::sensitivity_of_turns(&turns),
            label: format!("asked {} times: {text}", turns.len()),
        });
    }
    Ok(candidates)
}

/// The question text normalized for the repeat count: lowercase, one spacing, no trailing
/// punctuation. Code's normalization — never a word list.
#[must_use]
fn normalize_question(text: &str) -> String {
    let mut out = String::new();
    let mut space = false;
    for ch in text.chars() {
        if ch.is_whitespace() {
            space = !out.is_empty();
            continue;
        }
        if space {
            out.push(' ');
        }
        space = false;
        out.push(ch.to_lowercase().next().unwrap_or(ch));
    }
    while out.ends_with(['?', '.', '!']) {
        out.pop();
    }
    out
}
