//! The settings commands: list, get, set, unset, import, history, undo, apply. Each
//! returns the finished text, so the command line and the Discord command print the
//! same words. Every write takes `by`, the name logged with the change.

use std::collections::BTreeMap;

use letopis_config::{Provider, ResolveMode, check_overlay, layered_table, load_layered};
use letopis_core::ports::{Clock, KvStore, SecretRepo, SettingsRepo};
use letopis_core::settings::SettingsChange;
use serde_json::{Map, Value};
use toml::Table;
use uuid::Uuid;

use crate::error::HubError;
use crate::secret_box::MasterKey;
use crate::settings::{open_all, overlay_table};
use crate::settings_path::{parse_path, parse_value, remove_in, set_in};

/// The kv key the running hub watches: its value is when a restart was asked for.
pub const RESTART_REQUESTED_KEY: &str = "settings:restart_requested";

/// A store the settings commands work through.
pub trait SettingsStore: SettingsRepo + SecretRepo + KvStore {}
impl<T: SettingsRepo + SecretRepo + KvStore + ?Sized> SettingsStore for T {}

/// What the commands read and write through.
pub struct SettingsCtx<'a> {
    /// The store.
    pub store: &'a dyn SettingsStore,
    /// The config file's text.
    pub file_text: &'a str,
    /// The process environment (its `LETOPIS_*` overrides apply).
    pub env: &'a BTreeMap<String, String>,
    /// The master key, when the bootstrap names one.
    pub key: Option<&'a MasterKey>,
    /// The time.
    pub clock: &'a dyn Clock,
}

/// How many characters of a change id the history shows.
const SHORT_ID: usize = 8;

pub(crate) fn short(id: Uuid) -> String {
    let hex = id.simple().to_string();
    hex[hex.len() - SHORT_ID..].to_string()
}

pub(crate) fn file_table(ctx: &SettingsCtx<'_>) -> Result<Table, HubError> {
    Ok(layered_table(
        ctx.file_text,
        &Table::new(),
        &BTreeMap::new(),
    )?)
}

pub(crate) async fn stored(ctx: &SettingsCtx<'_>) -> Result<Map<String, Value>, HubError> {
    Ok(ctx.store.settings_all().await?.into_iter().collect())
}

/// Checks the whole configuration with `sections` as the stored overlay, leniently: a
/// reference the CLI machine cannot resolve is a placeholder, not an error.
pub(crate) async fn validate(
    ctx: &SettingsCtx<'_>,
    sections: &Map<String, Value>,
) -> Result<(), HubError> {
    let overlay = overlay_table(sections)?;
    check_overlay(&overlay)?;
    let secrets = open_all(ctx.store, ctx.key).await?;
    load_layered(
        ctx.file_text,
        &overlay,
        ctx.env,
        &secrets,
        ResolveMode::Lenient,
    )?;
    Ok(())
}

/// The effective `trusted` of every provider with `sections` as the stored overlay.
pub(crate) async fn effective_trust(
    ctx: &SettingsCtx<'_>,
    sections: &Map<String, Value>,
) -> Result<BTreeMap<String, bool>, HubError> {
    let overlay = overlay_table(sections)?;
    check_overlay(&overlay)?;
    let secrets = open_all(ctx.store, ctx.key).await?;
    let config = load_layered(
        ctx.file_text,
        &overlay,
        ctx.env,
        &secrets,
        ResolveMode::Lenient,
    )?;
    Ok(config
        .providers
        .iter()
        .map(|(name, provider)| {
            let trusted = match provider {
                Provider::OpenAi { trusted, .. } | Provider::Codex { trusted, .. } => *trusted,
            };
            (name.clone(), trusted)
        })
        .collect())
}

/// Refuses a change after which some provider is trusted that was not before: a
/// provider becomes trusted only through the trust command, which asks for confirmation. A new
/// provider counts only when its stored `trusted` is explicitly true, so adding a local one
/// keeps working. `before` and `after` are the stored sections either side of the change.
///
/// When the stored state before cannot be read, the file alone is the baseline, so
/// removing an overlay `trusted = false` over a file-trusted provider restores trust with
/// no confirmation. A provider trusted only in the overlay then counts as newly trusted,
/// so repairs are refused until it is untrusted. When neither the stored state nor the
/// file loads, the change is refused instead of compared against nothing.
///
/// The refusal names the way to trust on the caller's `surface`: the web's answer points at the AI connections page; the command line's
/// and the chat's words stay byte for byte.
pub(crate) async fn guard_trust(
    ctx: &SettingsCtx<'_>,
    before: &Map<String, Value>,
    after: &Map<String, Value>,
    surface: Surface,
) -> Result<(), HubError> {
    let after_trust = effective_trust(ctx, after).await?;
    // When the stored state before cannot be read, the file alone is the baseline, so a
    // repair still passes while trust beyond the file's still needs the trust command. If the
    // file alone does not load either, trust cannot be compared and the change is refused.
    let before_trust = match effective_trust(ctx, before).await {
        Ok(map) => map,
        Err(_) => effective_trust(ctx, &Map::new()).await.map_err(|err| {
            HubError::Settings(format!(
                "cannot check trust: neither the stored settings nor the config file load ({err}); fix the file first"
            ))
        })?,
    };
    for (name, trusted) in after_trust {
        let explicit = after
            .get("providers")
            .and_then(|p| p.get(&name))
            .and_then(|p| p.get("trusted"))
            == Some(&Value::Bool(true));
        let newly = match before_trust.get(&name) {
            Some(was) => trusted && !was,
            None => explicit,
        };
        if newly {
            let words = match surface {
                Surface::Web => format!(
                    "that would make {name} trusted with sensitive data: trust it on the AI connections page"
                ),
                Surface::Cli => format!(
                    "that would make {name} trusted with sensitive data: use 'letopis trust {name}' (or /trust in Discord)"
                ),
            };
            return Err(HubError::Settings(words));
        }
    }
    Ok(())
}

/// Validates the stored sections with `section` replaced by `value` (`None` removes it), and
/// writes it. `guarded` also refuses a change that newly trusts a provider; the refusal's
/// wording follows `surface`.
pub(crate) async fn write(
    ctx: &SettingsCtx<'_>,
    section: &str,
    value: Option<Value>,
    by: &str,
    guarded: bool,
    surface: Surface,
) -> Result<SettingsChange, HubError> {
    let before = stored(ctx).await?;
    let mut all = before.clone();
    match &value {
        Some(v) => all.insert(section.to_string(), v.clone()),
        None => all.remove(section),
    };
    validate(ctx, &all).await?;
    if guarded {
        guard_trust(ctx, &before, &all, surface).await?;
    }
    Ok(ctx
        .store
        .set_section(section, value, by, ctx.clock.now())
        .await?)
}

/// Which surface a written message is for:
/// the command line and the chat say the command's text and end a change with
/// the apply command; the web says what happened — `Saved`, `Removed the saved
/// value of`, `Undone` — ends it with the restart sentence and never names a
/// command or a change id. The CLI's and the chat's texts stay byte for byte.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Surface {
    /// The command line and the chat.
    Cli,
    /// The web UI.
    Web,
}

/// The tail of a write's text:
/// one place decides by the section's name and the surface. The `collector`
/// section is read by the collector on its own run, so neither surface asks
/// for a restart. The command line and chat end every other change with the
/// apply command; the web ends it with the restart sentence — the command is
/// the CLI's, never the user's on the web.
pub(crate) fn apply_tail(section: &str, surface: Surface) -> &'static str {
    if section == "collector" {
        ". The collector picks this up on its next run."
    } else if surface == Surface::Web {
        ". It takes effect after a restart."
    } else {
        "; run 'letopis settings apply' to use it"
    }
}

/// `letopis settings set <path> <value>`.
///
/// # Errors
///
/// [`HubError::Settings`] / [`HubError::Config`] when the path or the resulting configuration
/// is refused; nothing is written then.
pub async fn set(
    ctx: &SettingsCtx<'_>,
    path: &str,
    raw: &str,
    by: &str,
) -> Result<String, HubError> {
    set_with(ctx, path, raw, by, true).await
}

/// [`set`], with the trust guard optional: only the trust command passes `false`.
pub(crate) async fn set_with(
    ctx: &SettingsCtx<'_>,
    path: &str,
    raw: &str,
    by: &str,
    guarded: bool,
) -> Result<String, HubError> {
    let (section, keys) = parse_path(path)?;
    if keys.is_empty() {
        return Err(HubError::Settings(format!(
            "{path} is a whole section: set a key inside it, like {path}.key"
        )));
    }
    let (text, _change) =
        set_keys_with_change(ctx, &section, &keys, raw, by, guarded, Surface::Cli).await?;
    Ok(text)
}

/// [`set`], and the change log row's id: the web's Undo posts
/// that id. The surface picks the
/// message: the web says `Saved {path}`, the command line `set {path} (change
/// …)`, and each keeps its own tail. The trust guard applies as in [`set`].
///
/// # Errors
///
/// As [`set`].
pub async fn set_with_id(
    ctx: &SettingsCtx<'_>,
    path: &str,
    raw: &str,
    by: &str,
    surface: Surface,
) -> Result<(String, Uuid), HubError> {
    let (section, keys) = parse_path(path)?;
    if keys.is_empty() {
        return Err(HubError::Settings(format!(
            "{path} is a whole section: set a key inside it, like {path}.key"
        )));
    }
    let (text, change) = set_keys_with_change(ctx, &section, &keys, raw, by, true, surface).await?;
    Ok((text, change.id))
}

/// [`set_with`] with the keys already split out: the trust commands pass
/// a provider name that may itself hold a dot, which a path string cannot
/// express — the dotted syntax would split it. The printed path quotes a segment
/// that holds a dot, so `providers."q.small".trusted` reads back unambiguously.
/// Everything else is what [`set_with`] does: the same `set_in`, the same
/// validation (secret literals refused), the same guard flag, the same log row.
/// The message's surface picks its
/// wording: the web `Saved {path}`, the command line `set {path} (change …)`.
///
/// # Errors
///
/// As [`set_with`].
pub(crate) async fn set_keys(
    ctx: &SettingsCtx<'_>,
    section: &str,
    keys: &[String],
    raw: &str,
    by: &str,
    guarded: bool,
    surface: Surface,
) -> Result<String, HubError> {
    Ok(
        set_keys_with_change(ctx, section, keys, raw, by, guarded, surface)
            .await?
            .0,
    )
}

/// [`set_keys`], and the change log row it wrote: the web's
/// Undo posts that row's id. Everything else is what [`set_keys`] does.
///
/// # Errors
///
/// As [`set_keys`].
pub(crate) async fn set_keys_with_change(
    ctx: &SettingsCtx<'_>,
    section: &str,
    keys: &[String],
    raw: &str,
    by: &str,
    guarded: bool,
    surface: Surface,
) -> Result<(String, SettingsChange), HubError> {
    let mut body = match stored(ctx).await?.remove(section) {
        Some(Value::Object(map)) => map,
        _ => Map::new(),
    };
    set_in(&mut body, keys, parse_value(raw))?;
    let change = write(
        ctx,
        section,
        Some(Value::Object(body)),
        by,
        guarded,
        surface,
    )
    .await?;
    let path = quoted_path(section, keys);
    // The web's words say what happened, never the change id;
    // the command line's stay byte for byte.
    let text = match surface {
        Surface::Web => format!("Saved {path}{}", apply_tail(section, surface)),
        Surface::Cli => format!(
            "set {path} (change {}){}",
            short(change.id),
            apply_tail(section, surface)
        ),
    };
    Ok((text, change))
}

/// The path for a printed message: every segment goes through
/// [`quoted_segment`], so a dotted provider name reads back unambiguously.
fn quoted_path(section: &str, keys: &[String]) -> String {
    let mut out = section.to_string();
    for key in keys {
        out.push('.');
        out.push_str(&quoted_segment(key));
    }
    out
}

/// A segment for a printed path: a segment that holds a dot is quoted, with a
/// quote or a backslash inside escaped as in TOML, so the path reads back
/// unambiguously; every other segment prints as it is. The
/// settings diff (the history page) flattens its leaf paths through the same
/// function — one rule, one place.
pub(crate) fn quoted_segment(key: &str) -> String {
    if !key.contains('.') {
        return key.to_string();
    }
    let mut out = String::with_capacity(key.len() + 3);
    out.push('"');
    for c in key.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            _ => out.push(c),
        }
    }
    out.push('"');
    out
}

/// `letopis settings unset <path>`.
///
/// # Errors
///
/// As [`set`].
pub async fn unset(ctx: &SettingsCtx<'_>, path: &str, by: &str) -> Result<String, HubError> {
    Ok(unset_with_id(ctx, path, by, Surface::Cli).await?.0)
}

/// [`unset`], and the change log row's id when one was written:
/// `None` when nothing was written — the key is only in the file or not stored.
/// The web's Undo posts the id when there is one. The surface picks the message: the web says `Removed the saved
/// value of {path}`, the command line `unset {path} (change …)`.
///
/// # Errors
///
/// As [`set`].
pub async fn unset_with_id(
    ctx: &SettingsCtx<'_>,
    path: &str,
    by: &str,
    surface: Surface,
) -> Result<(String, Option<Uuid>), HubError> {
    let (section, keys) = parse_path(path)?;
    if keys.is_empty() {
        return Err(HubError::Settings(format!(
            "{path} is a whole section: unset the keys inside it"
        )));
    }
    let mut body = match stored(ctx).await?.remove(&section) {
        Some(Value::Object(map)) => map,
        _ => Map::new(),
    };
    if !remove_in(&mut body, &keys) {
        let in_file = keys
            .iter()
            .try_fold(file_table(ctx)?.get(&section), |node, key| {
                node.and_then(|n| n.as_table()).map(|t| t.get(key))
            })
            .flatten()
            .is_some();
        return Ok((
            if in_file {
                format!("{path} is only in the file; nothing to unset")
            } else {
                format!("{path} is not stored; nothing to unset")
            },
            None,
        ));
    }
    let value = (!body.is_empty()).then_some(Value::Object(body));
    let change = write(ctx, &section, value, by, true, surface).await?;
    // As [`set_keys_with_change`]: the web's words say what happened, never the
    // change id.
    let text = match surface {
        Surface::Web => format!(
            "Removed the saved value of {path}{}",
            apply_tail(&section, surface)
        ),
        Surface::Cli => format!(
            "unset {path} (change {}){}",
            short(change.id),
            apply_tail(&section, surface)
        ),
    };
    Ok((text, Some(change.id)))
}

/// `letopis settings apply`: asks the running hub to restart and load the settings.
///
/// # Errors
///
/// [`HubError::Database`] on store failure.
pub async fn apply(ctx: &SettingsCtx<'_>) -> Result<String, HubError> {
    let now = ctx.clock.now().to_string();
    ctx.store
        .kv_set(RESTART_REQUESTED_KEY, &Value::String(now))
        .await?;
    Ok("restart requested; the running hub restarts within ~10 s, or once its running jobs finish (at most 10 minutes)\n".to_string())
}

/// The clock the command line uses: real time, printed in UTC.
pub fn utc_clock() -> crate::clock::SystemClock {
    crate::clock::SystemClock::new(jiff::tz::TimeZone::UTC)
}

pub use crate::settings_import::import;
pub use crate::settings_log::{history, history_view, undo};
pub use crate::settings_trust::{trust, trust_by, untrust, untrust_by};
pub use crate::settings_view::{get, list, sections};
