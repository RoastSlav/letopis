//! The user's plugin commands: `list`, `approve`, `enable`, `disable`. Each returns
//! the finished text, so the command line prints it as it is. They need the stored settings
//! and approvals only, never a running hub.

use std::fmt::Write as _;
use std::path::PathBuf;

use jiff::Timestamp;
use letopis_config::layered_table;
use letopis_core::admin::{JobRun, PluginApprovalState, PluginJobView, PluginView};
use letopis_core::ports::PluginApprovalRepo;
use serde_json::Value;
use toml::Table;
use uuid::Uuid;

pub use super::approve::{approve, approve_shown, approve_web, preview};

use super::approve::approval_digest;
use super::discover::{Found, discover_all, find_plugin};
use super::job::last_job_key;
use crate::error::HubError;
use crate::settings_ops::{self, SettingsCtx, Surface, stored};

/// The name logged with a change made here.
const BY: &str = "cli";

/// `plugins.dir` from the config file (a bootstrap key: never stored in the database).
pub(crate) fn plugins_dir(ctx: &SettingsCtx<'_>) -> Result<PathBuf, HubError> {
    plugins_dir_opt(ctx)?
        .ok_or_else(|| HubError::Plugin("plugins.dir is not set in the config file".into()))
}

/// `plugins.dir` as `None` when the key is unset — the plugins page's empty
/// list. A config that does not parse is an error either way,
/// never an empty list.
fn plugins_dir_opt(ctx: &SettingsCtx<'_>) -> Result<Option<PathBuf>, HubError> {
    let table = layered_table(ctx.file_text, &Table::new(), ctx.env)?;
    Ok(table
        .get("plugins")
        .and_then(|p| p.get("dir"))
        .and_then(|d| d.as_str())
        .map(PathBuf::from))
}

/// Whether `[plugins.<name>] enabled` is true: the stored value first, then the file's.
pub(crate) async fn is_enabled(ctx: &SettingsCtx<'_>, name: &str) -> Result<bool, HubError> {
    if let Some(v) = stored(ctx)
        .await?
        .get("plugins")
        .and_then(|p| p.get(name))
        .and_then(|p| p.get("enabled"))
        .and_then(Value::as_bool)
    {
        return Ok(v);
    }
    let file = layered_table(ctx.file_text, &Table::new(), ctx.env)?;
    Ok(file
        .get("plugins")
        .and_then(|p| p.get(name))
        .and_then(|p| p.get("enabled"))
        .and_then(toml::Value::as_bool)
        .unwrap_or(false))
}

/// `Approved`, `NotApproved`, `Changed` or `Unreadable(kind)`, from the stored
/// hash and the digest of the files on disk now.
async fn approval_state(
    approvals: &dyn PluginApprovalRepo,
    found: &Found,
) -> Result<PluginApprovalState, HubError> {
    let Some(approval) = approvals.plugin_approval(&found.name).await? else {
        return Ok(PluginApprovalState::NotApproved);
    };
    Ok(match approval_digest(found).await {
        Ok(hash) if hash == approval.sha256 => PluginApprovalState::Approved,
        Ok(_) => PluginApprovalState::Changed,
        Err(e) => PluginApprovalState::Unreadable(e.kind().to_string()),
    })
}

/// The approval state as the command line's label text — the words `list`
/// printed before the split into state and text.
fn approval_text(state: &PluginApprovalState) -> String {
    match state {
        PluginApprovalState::Approved => "approved".into(),
        PluginApprovalState::NotApproved => "not approved".into(),
        PluginApprovalState::Changed => "changed since approval".into(),
        PluginApprovalState::Unreadable(kind) => format!("cannot read the program: {kind}"),
    }
}

pub(crate) fn or_none(items: &[String]) -> String {
    if items.is_empty() {
        "none".into()
    } else {
        items.join(", ")
    }
}

/// `letopis plugin list`: every plugin in `plugins.dir` with its version, whether it is
/// enabled, its approval, its declared secrets (stored or not), the hosts it talks to and its
/// jobs with their last run.
///
/// # Errors
///
/// [`HubError::Plugin`] when `plugins.dir` is not set; [`HubError::Database`] on store failure.
pub async fn list(
    ctx: &SettingsCtx<'_>,
    approvals: &dyn PluginApprovalRepo,
) -> Result<String, HubError> {
    let root = plugins_dir(ctx)?;
    let found = discover_all(&root);
    if found.is_empty() {
        return Ok(format!("no plugins in {}\n", root.display()));
    }
    let secrets: Vec<String> = ctx
        .store
        .secrets()
        .await?
        .into_iter()
        .map(|s| s.name)
        .collect();
    let mut out = String::new();
    for entry in found {
        let plugin = match entry {
            Ok(plugin) => plugin,
            Err(skipped) => {
                let _ = writeln!(out, "{}: skipped: {}", skipped.name, skipped.reason);
                continue;
            }
        };
        let m = &plugin.manifest;
        let enabled = if is_enabled(ctx, &plugin.name).await? {
            "enabled"
        } else {
            "disabled"
        };
        let _ = writeln!(
            out,
            "{} {}  {enabled}  {}",
            plugin.name,
            m.version,
            approval_text(&approval_state(approvals, &plugin).await?)
        );
        let marked: Vec<String> = m
            .secrets
            .iter()
            .map(|s| format!("{s} {}", if secrets.contains(s) { "✓" } else { "✗" }))
            .collect();
        let _ = writeln!(out, "  secrets: {}", or_none(&marked));
        let _ = writeln!(out, "  network: {}", or_none(&m.network));
        for job in &m.jobs {
            let last = match ctx
                .store
                .kv_get(&last_job_key(&plugin.name, &job.name))
                .await?
            {
                Some(v) => last_run_text(&v),
                None => "never run".into(),
            };
            let _ = writeln!(
                out,
                "  job {} every {} min: {last}",
                job.name, job.every_minutes
            );
        }
    }
    Ok(out)
}

/// Every plugin in `plugins.dir` as the plugins page shows it: the
/// same facts as [`list`], as data — name, version, enabled, approval state,
/// declared secrets in manifest order with whether each is stored, the network
/// hosts, and each job with its last run as a [`JobRun`] (`None` = never run or
/// the stored time does not parse) — and, for a
/// directory that is not a usable plugin, a `problem` entry instead, carrying
/// the stored `enabled` as it is: an enabled plugin that has become unusable
/// still shows its Disable button. Only an
/// unset `plugins.dir` is an empty list; any other config
/// failure is returned and the page answers its 500.
///
/// # Errors
///
/// [`HubError::Config`] when the config does not parse; [`HubError::Database`]
/// on store failure.
pub async fn views(
    ctx: &SettingsCtx<'_>,
    approvals: &dyn PluginApprovalRepo,
) -> Result<Vec<PluginView>, HubError> {
    let Some(root) = plugins_dir_opt(ctx)? else {
        return Ok(Vec::new());
    };
    let found = discover_all(&root);
    if found.is_empty() {
        return Ok(Vec::new());
    }
    let secrets: Vec<String> = ctx
        .store
        .secrets()
        .await?
        .into_iter()
        .map(|s| s.name)
        .collect();
    let mut out = Vec::new();
    for entry in found {
        match entry {
            Err(skipped) => {
                // The stored `enabled` as it is: a plugin that has become
                // unusable can still be enabled, and the page must offer its
                // Disable button — disabling
                // only narrows what runs.
                let enabled = is_enabled(ctx, &skipped.name).await?;
                out.push(PluginView {
                    name: skipped.name,
                    version: None,
                    enabled,
                    approval: PluginApprovalState::NotApproved,
                    secrets: Vec::new(),
                    network: Vec::new(),
                    jobs: Vec::new(),
                    problem: Some(format!("skipped: {}", skipped.reason)),
                });
            }
            Ok(plugin) => {
                let m = &plugin.manifest;
                let mut jobs = Vec::new();
                for job in &m.jobs {
                    let last = ctx
                        .store
                        .kv_get(&last_job_key(&plugin.name, &job.name))
                        .await?
                        .as_ref()
                        .and_then(last_run);
                    jobs.push(PluginJobView {
                        name: job.name.clone(),
                        every_minutes: job.every_minutes,
                        last,
                    });
                }
                out.push(PluginView {
                    name: plugin.name.clone(),
                    version: Some(m.version.clone()),
                    enabled: is_enabled(ctx, &plugin.name).await?,
                    approval: approval_state(approvals, &plugin).await?,
                    secrets: m
                        .secrets
                        .iter()
                        .map(|s| (s.clone(), secrets.contains(s)))
                        .collect(),
                    network: m.network.clone(),
                    jobs,
                    problem: None,
                });
            }
        }
    }
    Ok(out)
}

/// `ok 2026-12-19 12:05Z` or `failed...`, from a stored `{at, ok, summary}`.
/// The command line's own text — the pages read [`last_run`] and format the
/// time themselves.
fn last_run_text(value: &Value) -> String {
    let at = value
        .get("at")
        .and_then(|a| serde_json::from_value::<Timestamp>(a.clone()).ok())
        .map(|t| t.strftime("%Y-%m-%d %H:%MZ").to_string())
        .unwrap_or_default();
    let ok = if value.get("ok").and_then(Value::as_bool) == Some(true) {
        "ok"
    } else {
        "failed"
    };
    format!("last {ok} {at}")
}

/// The stored `{at, ok, summary}` as a [`JobRun`]: the outcome and the time.
/// `None` when `at` does not parse — the pages show no run they cannot place
/// in the user's time.
fn last_run(value: &Value) -> Option<JobRun> {
    let at = value
        .get("at")
        .and_then(|a| serde_json::from_value::<Timestamp>(a.clone()).ok())?;
    Some(JobRun {
        ok: value.get("ok").and_then(Value::as_bool) == Some(true),
        at,
    })
}

/// `letopis plugin enable|disable <name>`: `settings set plugins.<name>.enabled true|false`.
/// Enabling needs a usable plugin in `plugins.dir`.
///
/// # Errors
///
/// [`HubError::Plugin`] when enabling a plugin that is not usable; the settings errors
/// otherwise.
pub async fn set_enabled(
    ctx: &SettingsCtx<'_>,
    name: &str,
    enabled: bool,
) -> Result<String, HubError> {
    set_enabled_by(ctx, name, enabled, BY).await
}

/// As [`set_enabled`], logged with `by`: the command line's [`set_enabled`]
/// ends the text with the apply command ([`Surface::Cli`]); the web calls
/// [`set_enabled_by_with_id`] directly with [`Surface::Web`]. The change is the
/// same logged, undoable settings change either way.
///
/// # Errors
///
/// As [`set_enabled`].
pub async fn set_enabled_by(
    ctx: &SettingsCtx<'_>,
    name: &str,
    enabled: bool,
    by: &str,
) -> Result<String, HubError> {
    Ok(set_enabled_by_with_id(ctx, name, enabled, by, Surface::Cli)
        .await?
        .0)
}

/// [`set_enabled_by`], and the change log row's id: the web's
/// Undo posts that id. The surface picks the text's
/// tail: the command line ends with the apply command, the web with the
/// restart sentence.
///
/// # Errors
///
/// As [`set_enabled`].
pub async fn set_enabled_by_with_id(
    ctx: &SettingsCtx<'_>,
    name: &str,
    enabled: bool,
    by: &str,
    surface: Surface,
) -> Result<(String, Uuid), HubError> {
    if enabled {
        let root = plugins_dir(ctx)?;
        find_plugin(&root, name)
            .map_err(|reason| HubError::Plugin(format!("`{name}`: {reason}")))?;
    }
    settings_ops::set_with_id(
        ctx,
        &format!("plugins.{name}.enabled"),
        &enabled.to_string(),
        by,
        surface,
    )
    .await
}
