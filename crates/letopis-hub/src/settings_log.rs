//! The settings change log: `history` and `undo`.

use jiff::Timestamp;
use letopis_core::admin::{ChangeKind, SettingsChangeView};
use letopis_core::error::StoreError;
use letopis_core::settings::SettingsChange;

use crate::error::HubError;
use crate::settings_ops::{SettingsCtx, Surface, guard_trust, short, stored, validate};

/// The fewest characters of an id `undo` accepts.
const MIN_PREFIX: usize = 6;

fn when(at: Timestamp) -> String {
    at.strftime("%Y-%m-%d %H:%M:%SZ").to_string()
}

/// `letopis settings history [--limit N]`, newest first.
///
/// # Errors
///
/// [`HubError::Database`] on store failure.
pub async fn history(ctx: &SettingsCtx<'_>, limit: u32) -> Result<String, HubError> {
    let changes = ctx.store.settings_history(limit).await?;
    if changes.is_empty() {
        return Ok("no settings changes\n".to_string());
    }
    Ok(changes
        .iter()
        .map(|c| {
            let what = match (c.undoes, &c.after) {
                (Some(id), _) => format!("undo of {}", short(id)),
                (None, None) => "unset".to_string(),
                (None, Some(_)) => "set".to_string(),
            };
            format!(
                "{}  {}  {}  {}  {what}\n",
                short(c.id),
                when(c.at),
                c.by,
                c.section
            )
        })
        .collect())
}

/// `letopis settings history` as data: the change log, newest first, as the
/// store returns it. No `before`/`after` JSON: a section can hold a pasted secret, so the
/// view shows who changed which section, nothing more.
///
/// # Errors
///
/// [`HubError::Database`] on store failure.
pub async fn history_view(
    ctx: &SettingsCtx<'_>,
    limit: u32,
) -> Result<Vec<SettingsChangeView>, HubError> {
    let changes = ctx.store.settings_history(limit).await?;
    Ok(changes.iter().map(view_of).collect())
}

/// One logged change as the web shows it.
fn view_of(c: &SettingsChange) -> SettingsChangeView {
    let kind = match (c.undoes, &c.after) {
        (Some(id), _) => ChangeKind::UndoOf {
            short_id: short(id),
        },
        (None, None) => ChangeKind::Unset,
        (None, Some(_)) => ChangeKind::Set,
    };
    SettingsChangeView {
        id: c.id.simple().to_string(),
        short_id: short(c.id),
        at: c.at,
        by: c.by.clone(),
        section: c.section.clone(),
        kind,
    }
}

/// The one change whose id ends with `suffix` (lowercase hex).
fn pick_change<'a>(
    all: &'a [SettingsChange],
    suffix: &str,
) -> Result<&'a SettingsChange, HubError> {
    let hits: Vec<&SettingsChange> = all
        .iter()
        .filter(|c| c.id.simple().to_string().ends_with(suffix))
        .collect();
    match hits.as_slice() {
        [] => Err(HubError::Settings(format!("no change ends with {suffix}"))),
        [one] => Ok(one),
        many => {
            let ids: Vec<String> = many.iter().map(|c| short(c.id)).collect();
            Err(HubError::Settings(format!(
                "{suffix} matches several changes: {}",
                ids.join(", ")
            )))
        }
    }
}

/// The one change whose id ends with `suffix` (lowercase hex, at least
/// [`MIN_PREFIX`] characters, dashes ignored): the lookup [`undo`] does, without
/// undoing anything — the web's step-up question resolves the change
/// the same way undo resolves it.
///
/// # Errors
///
/// [`HubError::Settings`] for a short, unknown or ambiguous suffix;
/// [`HubError::Database`] on store failure.
pub(crate) async fn change_for(
    ctx: &SettingsCtx<'_>,
    suffix: &str,
) -> Result<SettingsChange, HubError> {
    let suffix = normalize_suffix(suffix);
    if suffix.len() < MIN_PREFIX {
        return Err(HubError::Settings(format!(
            "give at least {MIN_PREFIX} characters of the change id"
        )));
    }
    let all = ctx.store.settings_history(u32::MAX).await?;
    pick_change(&all, &suffix).cloned()
}

/// The id as [`undo`] reads it: trimmed, dashes dropped, lowercased.
fn normalize_suffix(suffix: &str) -> String {
    suffix
        .trim()
        .chars()
        .filter(|c| *c != '-')
        .collect::<String>()
        .to_ascii_lowercase()
}

/// `letopis settings undo <id-suffix>`: the unique change whose id ends with `suffix`
/// (at least 6 characters) is undone, after the restored state validates. The
/// surface picks the message: the command
/// line and the chat say `undid … (change …)` and end with the apply command,
/// byte for byte; the web says `Undone` and ends with the section's restart
/// sentence, never the command or an id.
///
/// # Errors
///
/// [`HubError::Settings`] for a short, unknown or ambiguous suffix, a refused restored state,
/// or a section changed since.
pub async fn undo(
    ctx: &SettingsCtx<'_>,
    suffix: &str,
    by: &str,
    surface: Surface,
) -> Result<String, HubError> {
    let change = change_for(ctx, suffix).await?;
    let before_all = stored(ctx).await?;
    let mut sections = before_all.clone();
    if sections.get(&change.section) != change.after.as_ref() {
        return Err(HubError::Settings(
            "section changed since; undo the newer change first".to_string(),
        ));
    }
    match &change.before {
        Some(v) => sections.insert(change.section.clone(), v.clone()),
        None => sections.remove(&change.section),
    };
    validate(ctx, &sections).await?;
    guard_trust(ctx, &before_all, &sections, surface).await?;
    match ctx.store.undo_setting(change.id, by, ctx.clock.now()).await {
        Ok(done) => Ok(match surface {
            // The web's word says what happened, never the ids.
            Surface::Web => format!("Undone{}", undo_tail(&change.section, Surface::Web)),
            Surface::Cli => format!(
                "undid {} (change {}){}",
                short(change.id),
                short(done.id),
                undo_tail(&change.section, Surface::Cli)
            ),
        }),
        Err(StoreError::Conflict(_)) => Err(HubError::Settings(
            "section changed since; undo the newer change first".to_string(),
        )),
        Err(other) => Err(other.into()),
    }
}

/// The tail of an undo's text: the command line and
/// the chat end with the apply command as they always did; the web ends with
/// the section's restart sentence ([`apply_tail`](crate::settings_ops::
/// apply_tail)).
fn undo_tail(section: &str, surface: Surface) -> &'static str {
    match surface {
        Surface::Cli => "; run 'letopis settings apply' to use it",
        Surface::Web => crate::settings_ops::apply_tail(section, Surface::Web),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use uuid::Uuid;

    fn change(id: u128) -> SettingsChange {
        SettingsChange {
            id: Uuid::from_u128(id),
            section: "s".into(),
            before: None,
            after: None,
            at: Timestamp::UNIX_EPOCH,
            by: "t".into(),
            undoes: None,
        }
    }

    #[test]
    fn a_suffix_picks_one_change_or_says_why_not() {
        let all = [
            change(0x1111_abcdef),
            change(0x2222_abcdef),
            change(0x3333_999999),
        ];
        assert_eq!(pick_change(&all, "999999").unwrap().id, all[2].id);
        assert!(pick_change(&all, "000000").is_err());
        let message = pick_change(&all, "abcdef").unwrap_err().to_string();
        assert!(message.contains("several"), "{message}");
        assert!(
            message.contains("11abcdef") && message.contains("22abcdef"),
            "{message}"
        );
        assert_eq!(short(all[0].id), "11abcdef");
    }
}
