//! Expectations: checks a sim step makes of the store and the recorded chat at a
//! point in the script. They never stop the run: each result — pass or fail, with
//! what was found — goes to the log and the scorecard.

use std::str::FromStr;

use jiff::Timestamp;
use letopis_core::item::{ItemKind, ItemStatus};
use serde::Serialize;

use letopis_engine::deps::Deps;

use crate::recording_chat::{Event, Kind, RecordingChat};

/// One expectation as the script writes it.
#[derive(Debug, Clone, PartialEq)]
pub enum Expectation {
    /// Items whose title contains `text` (case-insensitive), of `kind`, in `status`,
    /// in the project whose title contains `project`. `count` is how many must match:
    /// absent means at least one, `0` means none, any other number means exactly that
    /// many.
    Item {
        /// The title text to look for.
        text: String,
        /// The item kind, when given.
        kind: Option<ItemKind>,
        /// The item status, when given.
        status: Option<ItemStatus>,
        /// The parent project's title text, when given.
        project: Option<String>,
        /// How many items must match.
        count: Option<u32>,
    },
    /// Any recorded outbound text since `since` contains `text` (case-insensitive).
    Said {
        /// The text to look for.
        text: String,
        /// When to look from; absent means since the previous expectation.
        since: Option<Timestamp>,
    },
    /// No recorded outbound text since `since` contains `text` (case-insensitive).
    NotSaid {
        /// The text to look for.
        text: String,
        /// When to look from; absent means since the previous expectation.
        since: Option<Timestamp>,
    },
}

impl Expectation {
    /// The expectation's own `since`, when it carries one.
    #[must_use]
    pub fn since(&self) -> Option<Timestamp> {
        match self {
            Self::Item { .. } => None,
            Self::Said { since, .. } | Self::NotSaid { since, .. } => *since,
        }
    }

    /// What the expectation checks, for the log line.
    #[must_use]
    pub fn describe(&self) -> String {
        match self {
            Self::Item { text, .. } => format!("items matching {text:?}"),
            Self::Said { text, .. } => format!("said {text:?}"),
            Self::NotSaid { text, .. } => format!("not said {text:?}"),
        }
    }
}

/// What an expectation found: whether it held and what was seen.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ExpectOutcome {
    /// Whether it held.
    pub passed: bool,
    /// What was found: the count and the matches, or why it failed.
    pub found: String,
}

/// One expectation's result, as the run records it.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ExpectResult {
    /// The step's number, 1-based.
    pub step: usize,
    /// What was checked.
    pub what: String,
    /// Whether it held.
    pub passed: bool,
    /// What was found.
    pub found: String,
}

/// Evaluates one expectation against the store and the chat log. Never fails: a
/// store error comes back as a failed expectation naming it.
pub async fn evaluate(
    expect: &Expectation,
    deps: &Deps,
    chat: &RecordingChat,
    since: Timestamp,
) -> ExpectOutcome {
    match expect {
        Expectation::Item {
            text,
            kind,
            status,
            project,
            count,
        } => check_item(text, *kind, *status, project.as_deref(), *count, deps).await,
        Expectation::Said { text, .. } => check_said(text, since, chat, true),
        Expectation::NotSaid { text, .. } => check_said(text, since, chat, false),
    }
}

/// The item form: live-or-closed items whose title contains the text, narrowed by
/// kind, status and project; the count decides how many must match.
async fn check_item(
    text: &str,
    kind: Option<ItemKind>,
    status: Option<ItemStatus>,
    project: Option<&str>,
    count: Option<u32>,
    deps: &Deps,
) -> ExpectOutcome {
    let query = letopis_core::ports::ItemQuery {
        include_closed: true,
        limit: 0,
        ..Default::default()
    };
    let items = match deps.store.list_items(&query).await {
        Ok(items) => items,
        Err(e) => {
            return ExpectOutcome {
                passed: false,
                found: format!("the store could not be read: {e}"),
            };
        }
    };
    let needle = text.to_lowercase();
    let project_needle = project.map(str::to_lowercase);
    let project_id = project_needle.as_deref().and_then(|needle| {
        items
            .iter()
            .find(|item| {
                item.kind == ItemKind::Project && item.title.to_lowercase().contains(needle)
            })
            .map(|item| item.id)
    });
    let mut titles: Vec<String> = Vec::new();
    for item in &items {
        if !item.title.to_lowercase().contains(&needle) {
            continue;
        }
        if kind.is_some_and(|kind| item.kind != kind) {
            continue;
        }
        if status.is_some_and(|status| item.status != status) {
            continue;
        }
        if project_needle.is_some() {
            // The item must be in the named project: when no project matches the
            // name, nothing matches at all.
            match project_id {
                Some(id) if item.project == Some(id) => {}
                _ => continue,
            }
        }
        titles.push(item.title.clone());
    }
    let expected = match count {
        None => 1,
        Some(0) => 0,
        Some(count) => count as usize,
    };
    let passed = match count {
        // Absent: at least one. Zero: none. Any other number: exactly that many.
        None => !titles.is_empty(),
        Some(0) => titles.is_empty(),
        Some(count) => titles.len() == count as usize,
    };
    let found = format!(
        "{} item(s) match {text:?} (want {expected}): {}",
        titles.len(),
        titles.join(", ")
    );
    ExpectOutcome { passed, found }
}

/// The said / not_said form: outbound texts since `since` that contain the text.
fn check_said(text: &str, since: Timestamp, chat: &RecordingChat, want: bool) -> ExpectOutcome {
    let needle = text.to_lowercase();
    let mut hits: Vec<u64> = Vec::new();
    for event in chat.events() {
        if !matches!(event.kind, Kind::Send | Kind::Respond | Kind::Edit) {
            continue;
        }
        if event.text.is_empty() || !event.text.to_lowercase().contains(&needle) {
            continue;
        }
        let Some(at) = event_time(&event) else {
            continue;
        };
        if at < since {
            continue;
        }
        hits.push(event.n);
    }
    let passed = if want {
        !hits.is_empty()
    } else {
        hits.is_empty()
    };
    let found = if hits.is_empty() {
        format!("no outbound text contains {text:?} since {since}")
    } else {
        let numbers: Vec<String> = hits.iter().map(|n| format!("#{n}")).collect();
        format!(
            "{} message(s) contain {text:?}: {}",
            hits.len(),
            numbers.join(", ")
        )
    };
    ExpectOutcome { passed, found }
}

/// An event's time, parsed from its log line; `None` when it is not a time.
fn event_time(event: &Event) -> Option<Timestamp> {
    Timestamp::from_str(&event.at).ok()
}
