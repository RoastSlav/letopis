//! The web-facing side of the settings admin (reads, writes,
//! undo and diffs, apply, providers and trust): every method reads
//! the config file fresh, logs `by = "web"` and answers as an [`AdminReply`]
//! through [`reply_or_fail`](crate::admin::reply_or_fail). A refusal — a bad
//! path, a failed validation, a literal in a secret field, the trust guard — is
//! an ordinary reply; only a store or IO failure is `Err`.

use std::collections::BTreeSet;
use std::str::FromStr;

use letopis_core::admin::{
    AdminReply, ProviderView, SectionView, SettingsChangeDiff, SettingsChangeView, SettingsDone,
};
use letopis_core::api_client::Scope;
use letopis_core::ports::{AdminError, Models};
use serde_json::{Map, Value};

use crate::error::HubError;
use crate::settings::overlay_table;
use crate::settings_admin::HubSettingsAdmin;
use crate::settings_diff;
use crate::settings_ops::{self, SettingsCtx, Surface};
use crate::settings_path::{parse_path, parse_value, remove_in, set_in};
use crate::settings_view::mask_secrets;

/// Who the change log names for a change made from the web.
const BY_WEB: &str = "web";
/// The refusal for a change that would switch a plugin's `enabled` (decisions.md 2026-12-20): plugins are switched on or off on the
/// plugins page, never from the general settings editor.
const PLUGIN_PAGE: &str = "Plugins are switched on or off on the plugins page.";

impl HubSettingsAdmin {
    /// The settings sections as data: the file read fresh, the store's sections
    /// as the overlay.
    ///
    /// # Errors
    ///
    /// As [`letopis_hub::settings_ops::sections`]; a file that cannot be read is a
    /// [`HubError::Settings`].
    pub async fn sections_view(&self) -> Result<Vec<SectionView>, HubError> {
        self.with_ctx_value(|ctx| Box::pin(async move { settings_ops::sections(&ctx).await }))
            .await
    }

    /// The settings change log as data: newest first, at most `limit`.
    ///
    /// # Errors
    ///
    /// As [`letopis_hub::settings_ops::history_view`]; a file that cannot be read is a
    /// [`HubError::Settings`].
    pub async fn history_view(&self, limit: u32) -> Result<Vec<SettingsChangeView>, HubError> {
        self.with_ctx_value(move |ctx| {
            Box::pin(async move { settings_ops::history_view(&ctx, limit).await })
        })
        .await
    }

    /// Writes one settings value from the web, logged `by = "web"`, answered
    /// as an [`AdminReply`] through [`reply_or_fail`](crate::admin::reply_or_fail). A
    /// change that would switch a plugin's `enabled` is refused before writing
    /// ([`plugin_page_refusal`]). A `Done` carries the [`SettingsDone`] of the write:
    /// its words and the change log row's id.
    ///
    /// # Errors
    ///
    /// As [`letopis_hub::settings_ops::set`]; a file that cannot be read is a
    /// [`HubError::Settings`].
    pub async fn set_value(
        &self,
        path: &str,
        raw: &str,
    ) -> Result<AdminReply<SettingsDone>, AdminError> {
        let (path, raw) = (path.to_string(), raw.to_string());
        let result = self
            .with_ctx_value(move |ctx| {
                Box::pin(async move {
                    plugin_page_refusal(&ctx, &path, Some(&raw)).await?;
                    let (text, id) =
                        settings_ops::set_with_id(&ctx, &path, &raw, BY_WEB, Surface::Web).await?;
                    Ok(SettingsDone {
                        text,
                        change: Some(id),
                    })
                })
            })
            .await;
        crate::admin::reply_or_fail(result)
    }

    /// Removes one stored settings value from the web, logged `by = "web"`,
    /// answered as an [`AdminReply`] through [`reply_or_fail`](crate::admin::reply_or_fail).
    /// A removal that would change a plugin's `enabled` is refused before writing
    /// ([`plugin_page_refusal`]). A `Done` carries the [`SettingsDone`] of the write:
    /// its words and the change log row's id, `None` when nothing was written.
    ///
    /// # Errors
    ///
    /// As [`letopis_hub::settings_ops::unset`]; a file that cannot be read is a
    /// [`HubError::Settings`].
    pub async fn unset_value(&self, path: &str) -> Result<AdminReply<SettingsDone>, AdminError> {
        let path = path.to_string();
        let result = self
            .with_ctx_value(move |ctx| {
                Box::pin(async move {
                    plugin_page_refusal(&ctx, &path, None).await?;
                    let (text, change) =
                        settings_ops::unset_with_id(&ctx, &path, BY_WEB, Surface::Web).await?;
                    Ok(SettingsDone { text, change })
                })
            })
            .await;
        crate::admin::reply_or_fail(result)
    }

    /// Undoes one logged change from the web: the command line's
    /// [`settings_ops::undo`] over the change id, logged `by = "web"`, answered
    /// as an [`AdminReply`] through [`reply_or_fail`](crate::admin::reply_or_fail).
    /// The lookup refusals — a short, unknown or ambiguous id — and the trust
    /// guard's and the "section changed since" refusals are ordinary replies.
    ///
    /// # Errors
    ///
    /// As [`letopis_hub::settings_ops::undo`]; a file that cannot be read is a
    /// [`HubError::Settings`].
    pub async fn undo_value(&self, change: &str) -> Result<AdminReply<String>, AdminError> {
        let change = change.to_string();
        let result = self
            .with_ctx_value(move |ctx| {
                Box::pin(
                    async move { settings_ops::undo(&ctx, &change, BY_WEB, Surface::Web).await },
                )
            })
            .await;
        crate::admin::reply_or_fail(result)
    }

    /// Whether undoing `change` would switch a plugin's `enabled`:
    /// the change resolved like [`undo_value`], then
    /// [`settings_diff::change_needs_stepup`] — any line whose path is
    /// `plugins.<name>.enabled` (a path-shape check, no word list) answers
    /// [`AdminReply::Done`]`(true)`, and a change whose diff cannot be built
    /// (a null no TOML conversion accepts)
    /// fails closed the same way. The web guards that undo with a fresh
    /// step-up; every other undo stays free.
    ///
    /// # Errors
    ///
    /// As [`letopis_hub::settings_ops::undo`]; a file that cannot be read is a
    /// [`HubError::Settings`].
    pub async fn undo_needs_stepup_value(
        &self,
        change: &str,
    ) -> Result<AdminReply<bool>, AdminError> {
        let change = change.to_string();
        let result = self
            .with_ctx_value(move |ctx| {
                Box::pin(async move {
                    let found = crate::settings_log::change_for(&ctx, &change).await?;
                    Ok(settings_diff::change_needs_stepup(&found))
                })
            })
            .await;
        crate::admin::reply_or_fail(result)
    }

    /// Asks the running hub to restart and load the new settings from the web: the command line's [`settings_ops::apply`] — the restart flag
    /// the watcher polls — answered as an [`AdminReply`] through
    /// [`reply_or_fail`](crate::admin::reply_or_fail). The apply takes no `by`:
    /// it writes no change log entry.
    ///
    /// # Errors
    ///
    /// As [`letopis_hub::settings_ops::apply`]; a file that cannot be read is a
    /// [`HubError::Settings`].
    pub async fn apply_value(&self) -> Result<AdminReply<String>, AdminError> {
        let result = self
            .with_ctx_value(|ctx| Box::pin(async move { settings_ops::apply(&ctx).await }))
            .await;
        crate::admin::reply_or_fail(result)
    }

    /// The change log's newest `limit` changes with their masked diff lines: the same changes, in the same order as [`history_view`], each
    /// with the diff of its stored `before`/`after` — a literal in a secret field
    /// is `<literal hidden>` on both sides, so it shows no line.
    ///
    /// # Errors
    ///
    /// As [`letopis_hub::settings_ops::history_view`]; a file that cannot be read
    /// is a [`HubError::Settings`].
    pub async fn diffs_view(&self, limit: u32) -> Result<Vec<SettingsChangeDiff>, HubError> {
        self.with_ctx_value(move |ctx| {
            Box::pin(async move {
                let changes = ctx.store.settings_history(limit).await?;
                Ok(changes.iter().map(settings_diff::change_diff).collect())
            })
        })
        .await
    }

    /// How many settings leaves wait for a restart: the stored
    /// sections against `loaded`, the sections the hub built its configuration
    /// from at start — [`settings_diff::pending_count`] counts the differing
    /// leaves without the `collector` section; only the number answers. The
    /// store alone answers the read: no config file is
    /// read, so a file that cannot be read never hides the number.
    ///
    /// # Errors
    ///
    /// As [`letopis_hub::settings_ops::sections`]; a store failure is the
    /// error.
    pub async fn pending_count(&self, loaded: &Map<String, Value>) -> Result<usize, HubError> {
        let now: Map<String, Value> = self
            .store
            .settings_all()
            .await
            .map(|rows| rows.into_iter().collect())?;
        settings_diff::pending_count(loaded, &now)
    }

    /// Every provider as the trust page shows it: the models port's
    /// `status()` (up, trusted, detail) merged by name with the effective
    /// `providers.<name>` table after masking — `local` (false when the setting
    /// is absent), `model` and `host` (the base URL's host, userinfo dropped). A
    /// provider in the settings but not in the status is not listed; `api_key`
    /// and `binary` are never read.
    ///
    /// # Errors
    ///
    /// As [`letopis_hub::settings_ops::sections`]; a file that cannot be read is a
    /// [`HubError::Settings`].
    pub async fn providers_view(&self, models: &dyn Models) -> Result<Vec<ProviderView>, HubError> {
        // The statuses need no settings context: take them first, own them, and
        // the closure below captures only owned data.
        let statuses = models.status().await;
        self.with_ctx_value(move |ctx| {
            Box::pin(async move {
                let table = providers_table(&ctx).await?;
                let providers = table.get("providers").and_then(|p| p.as_table());
                let mut out = Vec::new();
                for status in statuses {
                    let fields = providers
                        .and_then(|p| p.get(&status.name))
                        .and_then(|p| p.as_table());
                    out.push(ProviderView {
                        name: status.name,
                        up: status.up,
                        trusted: status.trusted,
                        detail: status.detail,
                        local: fields
                            .and_then(|t| t.get("local"))
                            .and_then(|v| v.as_bool())
                            .unwrap_or(false),
                        model: fields
                            .and_then(|t| t.get("model"))
                            .and_then(|v| v.as_str())
                            .map(str::to_string),
                        host: fields
                            .and_then(|t| t.get("base_url"))
                            .and_then(|v| v.as_str())
                            .and_then(host_of),
                    });
                }
                Ok(out)
            })
        })
        .await
    }

    /// Trusts a provider from the web through
    /// [`settings_trust::trust_by`], logged `by = "web"`, answered as an
    /// [`AdminReply`] through [`reply_or_fail`](crate::admin::reply_or_fail).
    /// `confirmed == false` is a refusal that writes nothing — the web never
    /// shows the CLI's warning text as success. An already-trusted provider is a
    /// [`AdminReply::Done`]; the rerun hint is unused on the web.
    ///
    /// # Errors
    ///
    /// As [`letopis_hub::settings_ops::set`]; a file that cannot be read is a
    /// [`HubError::Settings`].
    pub async fn trust_value(
        &self,
        name: &str,
        confirmed: bool,
    ) -> Result<AdminReply<String>, AdminError> {
        if !confirmed {
            return Ok(AdminReply::Refused(
                "trusting needs confirmation".to_string(),
            ));
        }
        let name = name.to_string();
        let result = self
            .with_ctx_value(move |ctx| {
                Box::pin(async move {
                    crate::settings_trust::trust_by(&ctx, &name, true, "", BY_WEB, Surface::Web)
                        .await
                })
            })
            .await;
        crate::admin::reply_or_fail(result)
    }

    /// Marks a provider not trusted from the web through
    /// [`settings_trust::untrust_by`], logged `by = "web"`, answered as an
    /// [`AdminReply`] through [`reply_or_fail`](crate::admin::reply_or_fail). No
    /// confirmation; an unknown provider is a refusal.
    ///
    /// # Errors
    ///
    /// As [`letopis_hub::settings_ops::set`]; a file that cannot be read is a
    /// [`HubError::Settings`].
    pub async fn untrust_value(&self, name: &str) -> Result<AdminReply<String>, AdminError> {
        let name = name.to_string();
        let result = self
            .with_ctx_value(move |ctx| {
                Box::pin(async move {
                    crate::settings_trust::untrust_by(&ctx, &name, BY_WEB, Surface::Web).await
                })
            })
            .await;
        crate::admin::reply_or_fail(result)
    }

    /// The names of the usable plugins for the clients page: the
    /// `plugins.dir` entries [`discover_all`](crate::plugins::discover_all) finds
    /// and that parse as a `plugin:<name>` scope, sorted by name. An unset or
    /// unreadable dir is an empty list, not an error.
    ///
    /// # Errors
    ///
    /// A config file that cannot be read is a [`HubError::Settings`].
    pub async fn plugin_names_view(&self) -> Result<Vec<String>, HubError> {
        self.with_ctx_value(|ctx| {
            Box::pin(async move {
                let Ok(root) = crate::plugins::admin::plugins_dir(&ctx) else {
                    return Ok(Vec::new());
                };
                let mut names: Vec<String> = crate::plugins::discover_all(&root)
                    .into_iter()
                    .filter_map(Result::ok)
                    .map(|found| found.name)
                    .filter(|name| Scope::from_str(&format!("plugin:{name}")).is_ok())
                    .collect();
                names.sort();
                Ok(names)
            })
        })
        .await
    }
}

/// The effective settings table (file, then stored sections, then env), with
/// every secret literal masked before any value is read.
async fn providers_table(ctx: &SettingsCtx<'_>) -> Result<toml::Table, HubError> {
    let overlay = crate::settings::overlay_table(&settings_ops::stored(ctx).await?)?;
    let mut table = letopis_config::layered_table(ctx.file_text, &overlay, ctx.env)?;
    mask_secrets(&mut table);
    Ok(table)
}

/// The host of a base URL: the text after `://` up to the first `/`, `?` or `#`
/// (a query or fragment is not part of the
/// authority), with any `user@` dropped — the last `@` of that authority;
/// `None` when there is no `://` or no host left.
fn host_of(base_url: &str) -> Option<String> {
    let (_, rest) = base_url.split_once("://")?;
    let authority = rest
        .split('/')
        .next()?
        .split('?')
        .next()?
        .split('#')
        .next()?;
    let host = authority
        .rsplit_once('@')
        .map_or(authority, |(_, host)| host);
    (!host.is_empty()).then(|| host.to_string())
}

/// The plugins-page rule (decisions.md 2026-12-20): plugins
/// are switched on or off on the plugins page, never from the general settings
/// editor. Works out what the change **would produce** — [`merged_after`], the
/// same `parse_path`, `parse_value` and `set_in`/`remove_in` the write uses — and
/// compares the **effective** `enabled` per plugin before vs after: a plugin the
/// config file enables counts even when the store does not know it, so writing a
/// table that keeps it enabled is accepted. A change — switched on, switched off,
/// appearing enabled, or losing its `enabled` through an unset of the key or of
/// its table — is refused before anything is written or logged. A structural
/// comparison, not a word list; the web's own path-shape check is only a fast
/// early refusal, the hub is the authority.
async fn plugin_page_refusal(
    ctx: &SettingsCtx<'_>,
    path: &str,
    raw: Option<&str>,
) -> Result<(), HubError> {
    let before = enabled_plugins(ctx, &settings_ops::stored(ctx).await?).await?;
    let after = enabled_plugins(ctx, &merged_after(ctx, path, raw).await?).await?;
    if before != after {
        return Err(HubError::Settings(PLUGIN_PAGE.to_string()));
    }
    Ok(())
}

/// What the stored sections would be after this change, without writing
/// anything: the same `parse_path`, `parse_value` and `set_in`/`remove_in`, and
/// the same empty-section removal the write uses (`set` inserts the section,
/// `unset` removes it when nothing is left).
async fn merged_after(
    ctx: &SettingsCtx<'_>,
    path: &str,
    raw: Option<&str>,
) -> Result<Map<String, Value>, HubError> {
    let (section, keys) = parse_path(path)?;
    let mut all = settings_ops::stored(ctx).await?;
    let mut body = match all.remove(&section) {
        Some(Value::Object(map)) => map,
        _ => Map::new(),
    };
    let value = match raw {
        Some(raw) => {
            set_in(&mut body, &keys, parse_value(raw))?;
            Some(Value::Object(body))
        }
        None => {
            remove_in(&mut body, &keys);
            (!body.is_empty()).then_some(Value::Object(body))
        }
    };
    match value {
        Some(value) => all.insert(section, value),
        None => all.remove(&section),
    };
    Ok(all)
}

/// The plugin names whose **effective** `enabled` is the boolean `true`:
/// the stored sections as the overlay, through `overlay_table` and
/// `layered_table` over the config file and the env — a plugin the file enables
/// counts even when the store does not know it; a missing value is not enabled.
/// An `overlay_table` or `layered_table` error is returned as it is; a
/// non-boolean `enabled` is not `true`, so it passes this guard and the write's
/// own validation refuses it. A structural read of the layered `plugins` table,
/// no word list.
async fn enabled_plugins(
    ctx: &SettingsCtx<'_>,
    sections: &Map<String, Value>,
) -> Result<BTreeSet<String>, HubError> {
    let overlay = overlay_table(sections)?;
    let table = letopis_config::layered_table(ctx.file_text, &overlay, ctx.env)?;
    let mut out = BTreeSet::new();
    if let Some(plugins) = table.get("plugins").and_then(|p| p.as_table()) {
        for (name, plugin) in plugins {
            if plugin.get("enabled").and_then(|v| v.as_bool()) == Some(true) {
                out.insert(name.clone());
            }
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::host_of;

    /// `host_of` gives `None` when there is no scheme or no host
    /// left (userinfo only), and the host with its port for `http://u@h:1?q` —
    /// no userinfo or an empty host reaches the page.
    #[test]
    fn host_of_edges() {
        assert_eq!(host_of("localhost:9/v1"), None);
        assert_eq!(host_of("http://"), None);
        assert_eq!(host_of("http:///v1"), None);
        assert_eq!(host_of("http://user@/v1"), None);
        assert_eq!(host_of("http://u@h:1?q"), Some("h:1".to_string()));
    }
}
