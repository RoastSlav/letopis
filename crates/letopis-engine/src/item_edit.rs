//! The user's hand edit of one item: the web editor saves exactly what a plan
//! op or a button press is — one logged, undoable [`RunKind::User`] change set over one
//! [`ChangeOp::Update`], applied through [`ApplyPlan::apply_set`], so the vault export and
//! the embed job are queued too. The edit refuses a base the item has moved past (the
//! editor shows the current item and tries again), makes the item [`Provenance::Confirmed`]
//! so the filing model never rewrites the user's words, and lets the user move
//! sensitivity either way — copies already embedded or exported are never recalled.

use crate::apply_plan::ApplyPlan;
use crate::deps::Deps;
use crate::error::EngineError;
use jiff::Timestamp;
use jiff::civil::{Date, Time};
use letopis_core::change::{AppliedRun, ChangeOp, ChangeSet, ItemPatch, RunKind};
use letopis_core::ids::ItemId;
use letopis_core::item::{Item, ItemStatus, MAX_TOPICS, Provenance, Sensitivity, Topic};

/// The reason every owner edit carries: one line, plain words, like every other op.
pub const EDIT_REASON: &str = "edited in the web editor";
/// The longest body the editor accepts, in characters.
pub const MAX_BODY_CHARS: usize = 20_000;

/// Serialises the read, the base comparison and the apply of owner edits inside this
/// process (same pattern as `crate::api_writes::KEY_LOCK`), so two editors posting the
/// same base give one [`EditOutcome::Saved`] and one [`EditOutcome::Conflict`].
static EDIT_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// What the user changed in the editor; `None` leaves a field alone. For the optional
/// fields, `Some(None)` clears it. Kind, project, person, aliases and links are not
/// editable here.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ItemEdit {
    /// New title (trimmed; a blank one is refused by the field rules).
    pub title: Option<String>,
    /// New body: `\r\n` and lone `\r` become `\n`, the rest is kept byte for byte.
    pub body: Option<String>,
    /// New status, valid for the kind.
    pub status: Option<ItemStatus>,
    /// New or cleared anchor date.
    pub due: Option<Option<Date>>,
    /// New or cleared time of day of the anchor.
    pub due_time: Option<Option<Time>>,
    /// New or cleared condition (trimmed; blank clears).
    pub waiting_on: Option<Option<String>>,
    /// New or cleared link (trimmed; blank clears).
    pub url: Option<Option<String>>,
    /// New or cleared price (trimmed; blank clears).
    pub price: Option<Option<String>>,
    /// Replacement topics, already parsed with [`parse_topics`](crate::item_edit::parse_topics).
    pub topics: Option<Vec<Topic>>,
    /// New sensitivity, either direction — the user decides.
    pub sensitivity: Option<Sensitivity>,
}

/// What an edit did.
#[derive(Debug, Clone, PartialEq)]
pub enum EditOutcome {
    /// Saved as one user run: the run and its plain-words lines.
    Saved {
        /// The applied run — one `/undo` takes the whole edit back.
        run: AppliedRun,
        /// The plain-words lines, one per op.
        lines: Vec<String>,
    },
    /// Nothing differs from the stored item: no run, no jobs.
    Unchanged,
    /// The item moved since the editor opened: the stored item as it is now, so the
    /// editor can show what changed and let the user edit again.
    Conflict(Box<Item>),
}

/// Saves the user's edit of one item as one logged, undoable user run, with
/// `reason` as the change log's reason (the chat's lowering passes its
/// own words; the web editor passes [`EDIT_REASON`]).
///
/// The read, the base comparison and the apply happen under one process-wide lock, so two
/// editors posting the same base give one [`EditOutcome::Saved`] and one
/// [`EditOutcome::Conflict`]. An edit equal to the stored values is
/// [`EditOutcome::Unchanged`]: no run, no jobs. The item is not removed and the base
/// matches, or nothing is written.
///
/// # Errors
///
/// [`EngineError::Invalid`] when the item is unknown or removed, or a field breaks a rule
/// (a blank or over-long title, an over-cap body, a status the kind refuses, a time of
/// day without a date); [`EngineError::Store`] when the store fails.
pub async fn edit_item_as(
    deps: &Deps,
    id: ItemId,
    base_updated_at: Timestamp,
    edit: ItemEdit,
    reason: &str,
) -> Result<EditOutcome, EngineError> {
    let _guard = EDIT_LOCK.lock().await;
    let item = deps
        .store
        .item(id)
        .await
        .map_err(EngineError::Store)?
        .ok_or_else(|| EngineError::Invalid(format!("no item {id}")))?;
    if item.status == ItemStatus::Removed {
        return Err(EngineError::Invalid("that item is removed".to_string()));
    }
    if item.updated_at != base_updated_at {
        return Ok(EditOutcome::Conflict(Box::new(item)));
    }
    let patch = diff(&item, edit)?;
    if patch.is_empty() {
        return Ok(EditOutcome::Unchanged);
    }
    let changed = field_names(&patch);
    let set = ChangeSet {
        run: RunKind::User,
        capture: None,
        ops: vec![ChangeOp::Update {
            id,
            patch,
            reason: reason.to_string(),
        }],
        role: None,
        model: None,
    };
    let applied = ApplyPlan::new(deps.clone())
        .apply_set(set)
        .await
        .map_err(strip_op_prefix)?;
    // The item id and the names of the changed fields, never their
    // values — titles, bodies and topics stay out of the log.
    tracing::info!(item = %id, fields = ?changed, "the owner edited an item");
    Ok(EditOutcome::Saved {
        run: applied.run,
        lines: applied.lines,
    })
}

/// Saves the user's edit of one item as one logged, undoable user run.
///
/// The read, the base comparison and the apply happen under one process-wide lock, so two
/// editors posting the same base give one [`EditOutcome::Saved`] and one
/// [`EditOutcome::Conflict`]. An edit equal to the stored values is
/// [`EditOutcome::Unchanged`]: no run, no jobs. The item is not removed and the base
/// matches, or nothing is written.
///
/// # Errors
///
/// [`EngineError::Invalid`] when the item is unknown or removed, or a field breaks a rule
/// (a blank or over-long title, an over-cap body, a status the kind refuses, a time of
/// day without a date); [`EngineError::Store`] when the store fails.
pub async fn edit_item(
    deps: &Deps,
    id: ItemId,
    base_updated_at: Timestamp,
    edit: ItemEdit,
) -> Result<EditOutcome, EngineError> {
    edit_item_as(deps, id, base_updated_at, edit, EDIT_REASON).await
}

/// Parses the editor's comma-separated topic text: split on `,`, [`Topic::parse`] every
/// non-blank part, drop duplicates keeping order. More than [`MAX_TOPICS`] topics is
/// refused; an empty string is no topics at all.
///
/// # Errors
///
/// [`EngineError::Invalid`] with `at most 3 topics`, or with the [`Topic::parse`] message
/// when a part has no letters.
pub fn parse_topics(raw: &str) -> Result<Vec<Topic>, EngineError> {
    let mut topics: Vec<Topic> = Vec::new();
    for part in raw.split(',') {
        let part = part.trim();
        if part.is_empty() {
            continue;
        }
        let topic = Topic::parse(part).map_err(|e| EngineError::Invalid(e.to_string()))?;
        if !topics.contains(&topic) {
            topics.push(topic);
        }
    }
    if topics.len() > MAX_TOPICS {
        return Err(EngineError::Invalid(format!("at most {MAX_TOPICS} topics")));
    }
    Ok(topics)
}

/// The patch the edit stands for: every field normalized, every field equal to the stored
/// value dropped, and — when the edit touches anything beyond sensitivity and the item is
/// not already confirmed — the provenance set to `Confirmed` (the filing model never
/// rewrites the user's words; a sensitivity-only edit leaves it alone, like the plan op).
fn diff(item: &Item, edit: ItemEdit) -> Result<ItemPatch, EngineError> {
    let mut patch = ItemPatch::default();
    if let Some(title) = edit.title {
        let title = title.trim().to_string();
        if title != item.title {
            patch.title = Some(title);
        }
    }
    if let Some(body) = edit.body {
        let body = normalize_body(&body);
        if body != item.body {
            if body.chars().count() > MAX_BODY_CHARS {
                return Err(EngineError::Invalid(format!(
                    "the body is longer than {MAX_BODY_CHARS} characters"
                )));
            }
            patch.body = Some(body);
        }
    }
    if let Some(status) = edit.status
        && status != item.status
    {
        patch.status = Some(status);
    }
    if let Some(due) = edit.due
        && due != item.due
    {
        patch.due = Some(due);
    }
    if let Some(due_time) = edit.due_time
        && due_time != item.due_time
    {
        patch.due_time = Some(due_time);
    }
    if let Some(waiting) = edit.waiting_on {
        let cleared = trimmed_optional(waiting);
        if cleared != item.waiting_on {
            patch.waiting_on = Some(cleared);
        }
    }
    if let Some(url) = edit.url {
        let cleared = trimmed_optional(url);
        if cleared != item.url {
            patch.url = Some(cleared);
        }
    }
    if let Some(price) = edit.price {
        let cleared = trimmed_optional(price);
        if cleared != item.price {
            patch.price = Some(cleared);
        }
    }
    if let Some(topics) = edit.topics
        && topics != item.topics
    {
        patch.topics = Some(topics);
    }
    if let Some(sensitivity) = edit.sensitivity
        && sensitivity != item.sensitivity
    {
        patch.sensitivity = Some(sensitivity);
    }
    let beyond_sensitivity = patch.title.is_some()
        || patch.body.is_some()
        || patch.status.is_some()
        || patch.due.is_some()
        || patch.due_time.is_some()
        || patch.waiting_on.is_some()
        || patch.url.is_some()
        || patch.price.is_some()
        || patch.topics.is_some();
    if beyond_sensitivity && item.provenance != Provenance::Confirmed {
        patch.provenance = Some(Provenance::Confirmed);
    }
    Ok(patch)
}

/// `validate::check` words its errors `op <n>: <why>`; the editor shows the user
/// `<why>` only, so the leading `op 0: ` comes off.
fn strip_op_prefix(error: EngineError) -> EngineError {
    match error {
        EngineError::Invalid(text) => {
            EngineError::Invalid(text.strip_prefix("op 0: ").unwrap_or(&text).to_string())
        }
        other => other,
    }
}

/// Browsers send CRLF: `\r\n` and lone `\r` become `\n`; the body is otherwise kept
/// byte for byte.
fn normalize_body(body: &str) -> String {
    body.replace("\r\n", "\n").replace('\r', "\n")
}

/// An optional text field trimmed; an empty result clears the field.
fn trimmed_optional(raw: Option<String>) -> Option<String> {
    raw.map(|text| text.trim().to_string())
        .filter(|text| !text.is_empty())
}

/// The names of the fields the patch changes, for the log — never their values.
fn field_names(patch: &ItemPatch) -> Vec<&'static str> {
    let mut names: Vec<&'static str> = Vec::new();
    if patch.title.is_some() {
        names.push("title");
    }
    if patch.body.is_some() {
        names.push("body");
    }
    if patch.status.is_some() {
        names.push("status");
    }
    if patch.due.is_some() {
        names.push("due");
    }
    if patch.due_time.is_some() {
        names.push("due_time");
    }
    if patch.waiting_on.is_some() {
        names.push("waiting_on");
    }
    if patch.url.is_some() {
        names.push("url");
    }
    if patch.price.is_some() {
        names.push("price");
    }
    if patch.topics.is_some() {
        names.push("topics");
    }
    if patch.sensitivity.is_some() {
        names.push("sensitivity");
    }
    if patch.provenance.is_some() {
        names.push("provenance");
    }
    names
}
