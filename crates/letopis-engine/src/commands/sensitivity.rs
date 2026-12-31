//! `/sensitivity`: the sensitive items numbered, and one lowered through
//! the confirm button's press. The list is the query itself — items marked
//! `Sensitive`, not removed, newest first, no limit — and `<n>` reads the number
//! again when it arrives, so the question names the item that is at `n` now and
//! the button holds the item, never the number. No model calls here.

use super::{MORE_LINE_RESERVE, REPLY_LIMIT, Reply, text};
use crate::deps::Deps;
use crate::error::EngineError;
use crate::item_edit::{EditOutcome, ItemEdit, edit_item_as};
use crate::text::cap_line;
use letopis_core::change::UndoTarget;
use letopis_core::chat::{Button, ButtonAction, Command};
use letopis_core::ids::ItemId;
use letopis_core::item::{Item, ItemStatus, Sensitivity};
use letopis_core::ports::ItemQuery;

/// The header of the list.
const HEADER: &str = "sensitive items:";
/// The footer of the list.
const FOOTER: &str = "/sensitivity <n> normal lowers one.";
/// The most characters of a title one list line or question shows.
const TITLE_CAP: usize = 60;
/// The reason the chat's lowering carries in the change log.
const LOWER_REASON: &str = "lowered from chat";
/// The confirm button's label.
const CONFIRM_LABEL: &str = "Yes, make it normal";
/// The undo button's label.
const UNDO_LABEL: &str = "Undo";
/// The hint for a number without the `normal` level.
const HOWTO: &str = "To make one normal: /sensitivity <n> normal";

/// Runs one `/sensitivity` command: the list, or the confirm question for `n`
/// when `level` is `normal` (any ASCII case). A number with a missing or other
/// level gets the hint; a level without a number lists.
///
/// # Errors
///
/// [`EngineError::Store`] when a store read fails.
pub(super) async fn run(deps: &Deps, cmd: &Command) -> Result<Reply, EngineError> {
    let option = |name: &str| {
        cmd.options
            .iter()
            .find(|(n, _)| n == name)
            .map(|(_, v)| v.as_str())
    };
    let Some(n) = option("n") else {
        return list(deps).await;
    };
    let Some(level) = option("level") else {
        return Ok(text(HOWTO));
    };
    if !level.eq_ignore_ascii_case("normal") {
        return Ok(text(HOWTO));
    }
    confirm(deps, n).await
}

/// The sensitive items as a numbered list, newest first, cut to the platform's
/// limit with the "…and N more" line; none → "Nothing is marked sensitive.".
async fn list(deps: &Deps) -> Result<Reply, EngineError> {
    let items = sensitive_items(deps).await?;
    if items.is_empty() {
        return Ok(text("Nothing is marked sensitive."));
    }
    let mut lines = vec![HEADER.to_string()];
    let mut used = HEADER.chars().count();
    // The footer and the "…and N more" line that may end the list stay in
    // reserve, so the whole reply fits one message.
    let reserved = FOOTER.chars().count() + MORE_LINE_RESERVE.chars().count() + 2;
    let mut shown = 0;
    for (i, item) in items.iter().enumerate() {
        let line = format!(
            "{}. {} \"{}\"",
            i + 1,
            item.kind.as_str(),
            cap_line(&item.title, TITLE_CAP)
        );
        // Stop before the reply would pass the platform's limit.
        if used + line.chars().count() + 1 + reserved > REPLY_LIMIT {
            break;
        }
        used += line.chars().count() + 1;
        lines.push(line);
        shown += 1;
    }
    if shown < items.len() {
        lines.push(format!("…and {} more", items.len() - shown));
    }
    lines.push(FOOTER.to_string());
    Ok(text(lines.join("\n")))
}

/// The items marked `Sensitive`, not removed, newest first: the one query the
/// list and `<n>` share, so the number means the same item.
async fn sensitive_items(deps: &Deps) -> Result<Vec<Item>, EngineError> {
    deps.store
        .list_items(&ItemQuery {
            sensitivity: Some(Sensitivity::Sensitive),
            include_closed: true,
            without_removed: true,
            ..ItemQuery::default()
        })
        .await
        .map_err(EngineError::Store)
}

/// The confirm question for the item at `n` of the list: its title, and the
/// button holding the item and its `updated_at` in microseconds.
async fn confirm(deps: &Deps, n: &str) -> Result<Reply, EngineError> {
    let items = sensitive_items(deps).await?;
    let Some(item) = n
        .parse::<usize>()
        .ok()
        .filter(|i| *i >= 1)
        .and_then(|i| items.get(i - 1))
    else {
        return Ok(text(format!("There is no sensitive item number {n}.")));
    };
    Ok(Reply {
        text: format!(
            "Make \"{}\" normal? Models and apps you have not trusted could then see it.",
            cap_line(&item.title, TITLE_CAP)
        ),
        buttons: vec![Button {
            label: CONFIRM_LABEL.to_string(),
            action: ButtonAction::LowerSensitivity {
                item: item.id,
                seen: item.updated_at.as_microsecond(),
            },
        }],
    })
}

/// The confirm button's press: lowers the item's sensitivity to
/// `Normal` as one logged, undoable user run — unless it is gone, already normal
/// or moved since the question. The base is the loaded `updated_at`, never a
/// timestamp rebuilt from `seen` (the memory store keeps nanoseconds, so that
/// would always conflict).
///
/// # Errors
///
/// [`EngineError::Store`] when a store read or write fails;
/// [`EngineError::Invalid`] when the item is gone between the read and the edit.
pub async fn lower_sensitivity(deps: &Deps, item: ItemId, seen: i64) -> Result<Reply, EngineError> {
    let found = deps
        .store
        .item(item)
        .await
        .map_err(EngineError::Store)?
        .filter(|item| item.status != ItemStatus::Removed);
    let Some(found) = found else {
        return Ok(text("That item is gone."));
    };
    if found.sensitivity != Sensitivity::Sensitive {
        return Ok(text(quoted(&found.title, "is already normal.")));
    }
    if found.updated_at.as_microsecond() != seen {
        return Ok(text(quoted(
            &found.title,
            "changed since I asked. Run /sensitivity again.",
        )));
    }
    match edit_item_as(
        deps,
        item,
        found.updated_at,
        ItemEdit {
            sensitivity: Some(Sensitivity::Normal),
            ..ItemEdit::default()
        },
        LOWER_REASON,
    )
    .await
    {
        Ok(EditOutcome::Saved { run, .. }) => Ok(Reply {
            text: quoted(&found.title, "is now normal."),
            buttons: vec![Button {
                label: UNDO_LABEL.to_string(),
                action: ButtonAction::Undo(UndoTarget::Run(run.run)),
            }],
        }),
        // Nothing differs: the item is normal already, like the check above.
        Ok(EditOutcome::Unchanged) => Ok(text(quoted(&found.title, "is already normal."))),
        // The item moved between the read and the edit: the question may have
        // been answered after a change that added private text.
        Ok(EditOutcome::Conflict(_)) => Ok(text(quoted(
            &found.title,
            "changed since I asked. Run /sensitivity again.",
        ))),
        Err(error) => Err(error),
    }
}

/// `"<title>" <tail>`, the title capped like the list's lines.
fn quoted(title: &str, tail: &str) -> String {
    format!("\"{}\" {tail}", cap_line(title, TITLE_CAP))
}
