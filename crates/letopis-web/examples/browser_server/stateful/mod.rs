//! The stateful admin port: the browser server's one
//! window into the hub's internals, wrapping the support's [`FakeAdmin`] so
//! every mutator changes what the reads return — the settings sections and
//! their history and diffs, the pending count, the clients, the providers and
//! the plugins — so a change stands on the reloaded page the way the real
//! hub's would. Reads the mutators never touch (status, the monthly budget,
//! the secret and plugin names, the plugin preview) stay with the fake.

use std::collections::BTreeSet;
use std::sync::Arc;

use async_trait::async_trait;
use letopis_core::admin::{
    AdminReply, ClientView, DiffLine, NewClientToken, PluginPreview, PluginView, ProviderView,
    SecretName, SectionView, SettingsChangeDiff, SettingsChangeView, SettingsDone,
};
use letopis_core::api_client::Scope;
use letopis_core::ports::{AdminError, AdminPort, Clock};
use letopis_core::status::StatusView;
use letopis_testkit::FakeClock;

use crate::support::FakeAdmin;

mod clients;
mod plugins;
mod providers;
mod refuse;
mod settings;

/// The stateful port: the fake's canned reads as its starting state, and the
/// state every mutator moves.
pub struct Stateful {
    inner: Arc<FakeAdmin>,
    clock: Arc<FakeClock>,
    settings: settings::Settings,
    clients: clients::Clients,
    providers: providers::Providers,
    plugins: plugins::Plugins,
    refuse: refuse::Refuse,
}

impl Stateful {
    /// New over the fake, seeded from its canned answers: the sections, the
    /// history and diffs, the clients, the providers and the plugins the fake
    /// holds are the state the writes start from.
    pub async fn new(inner: Arc<FakeAdmin>, clock: Arc<FakeClock>) -> Stateful {
        let sections = inner.sections().await.unwrap_or_default();
        let history = inner.settings_history(u32::MAX).await.unwrap_or_default();
        let diffs = inner.settings_diffs(u32::MAX).await.unwrap_or_default();
        let clients = inner.clients().await.unwrap_or_default();
        let providers = inner.providers().await.unwrap_or_default();
        let plugins = inner.plugins().await.unwrap_or_default();
        let providers = providers::Providers::new(providers);
        // The trust guard's before side (a): the flags the running
        // hub started with, over the written keys.
        let start = providers.start_flags();
        Stateful {
            inner,
            clock,
            settings: settings::Settings::new(sections, history, diffs, start),
            clients: clients::Clients::new(clients),
            providers,
            plugins: plugins::Plugins::new(plugins),
            refuse: refuse::Refuse::new(),
        }
    }

    /// The pending count the `/__pending/{n}` route drives (switch).
    pub fn set_pending(&self, result: Result<usize, AdminError>) {
        self.settings.set_pending(result);
    }

    /// Arm `action` for the `/__refuse/{action}` route: the
    /// next call of that action refuses with the canned words, once.
    pub fn arm_refusal(&self, action: &str) {
        self.refuse.arm(action);
    }

    /// The effective trust of one provider: the written
    /// `providers.<name>.trusted` key when it stands, the running list's flag
    /// otherwise — the way the real `effective_trust` reads the stored overlay
    /// over the running config.
    fn effective_trusted(&self, name: &str) -> bool {
        self.settings.trusted_value(name).unwrap_or_else(|| {
            self.providers
                .list()
                .iter()
                .find(|entry| entry.name == name)
                .is_some_and(|entry| entry.trusted)
        })
    }
}

#[async_trait]
impl AdminPort for Stateful {
    async fn status(&self) -> Result<StatusView, AdminError> {
        self.inner.status().await
    }
    async fn monthly_budget_usd(&self) -> Result<f64, AdminError> {
        self.inner.monthly_budget_usd().await
    }
    async fn sections(&self) -> Result<Vec<SectionView>, AdminError> {
        Ok(self.settings.sections())
    }
    async fn settings_history(&self, limit: u32) -> Result<Vec<SettingsChangeView>, AdminError> {
        Ok(self.settings.history(limit))
    }
    async fn set_setting(
        &self,
        path: &str,
        raw: &str,
    ) -> Result<AdminReply<SettingsDone>, AdminError> {
        if let Some(text) = self.refuse.take("set_setting") {
            return Ok(AdminReply::Refused(text));
        }
        self.settings.set(path, raw, self.clock.now())
    }
    async fn unset_setting(&self, path: &str) -> Result<AdminReply<SettingsDone>, AdminError> {
        if let Some(text) = self.refuse.take("unset_setting") {
            return Ok(AdminReply::Refused(text));
        }
        self.settings.unset(path, self.clock.now())
    }
    async fn settings_diffs(&self, limit: u32) -> Result<Vec<SettingsChangeDiff>, AdminError> {
        Ok(self.settings.diffs(limit))
    }
    async fn undo_setting(&self, change: &str) -> Result<AdminReply<String>, AdminError> {
        if let Some(text) = self.refuse.take("undo_setting") {
            return Ok(AdminReply::Refused(text));
        }
        let found = match self.settings.find_change(change) {
            Ok(found) => found,
            Err(text) => return Ok(AdminReply::Refused(text)),
        };
        let Some(id) = found else {
            return Ok(AdminReply::Refused(format!(
                "settings: no change ends with {change}"
            )));
        };
        let Some(record) = self.settings.record(id) else {
            return Ok(AdminReply::Refused(
                "settings: nothing to undo for this change".into(),
            ));
        };
        // The real undo's guard: the section must stand
        // as the change left it, else the newer change goes first.
        let stands = match &record.plugin {
            Some(flag) => self.plugins.enabled_flag(&flag.name) == Some(flag.after),
            None => self.settings.section_keys(&record.section) == record.after,
        };
        if !stands {
            return Ok(AdminReply::Refused(
                "settings: section changed since; undo the newer change first".into(),
            ));
        }
        // The real undo's trust guard (b): the restore
        // refuses before anything is written when it would newly trust.
        if let Some(text) = self.settings.guard_restore(&record) {
            return Ok(AdminReply::Refused(text));
        }
        let mut lines = Vec::new();
        for step in record.steps.clone() {
            match step {
                settings::UndoStep::Key { path, old } => {
                    lines.extend(self.settings.restore_key(&path, old));
                }
                settings::UndoStep::PluginEnabled { name, old } => {
                    let path = format!("plugins.{name}.enabled");
                    if let Some(current) = self.plugins.enabled_flag(&name)
                        && current != old
                    {
                        let _ = self.plugins.set_enabled_flag(&name, old);
                        lines.push(DiffLine::Changed {
                            path,
                            from: current.to_string(),
                            to: old.to_string(),
                        });
                    }
                }
            }
        }
        let redo = self.settings.redo_steps(&record);
        self.settings
            .log_undo(id, &record, redo, lines, self.clock.now());
        Ok(AdminReply::Done(format!(
            "Undone{}",
            settings::tail(&record.section),
        )))
    }
    async fn undo_needs_stepup(&self, change: &str) -> Result<AdminReply<bool>, AdminError> {
        let found = match self.settings.find_change(change) {
            Ok(found) => found,
            Err(text) => return Ok(AdminReply::Refused(text)),
        };
        let Some(id) = found else {
            return Ok(AdminReply::Refused(format!(
                "settings: no change ends with {change}"
            )));
        };
        let full = id.to_string();
        let needs = self
            .settings
            .diffs(u32::MAX)
            .iter()
            .find(|diff| diff.id == full)
            .is_some_and(|diff| {
                diff.lines
                    .iter()
                    .any(|line| plugin_enabled_path(line_path(line)))
            });
        Ok(AdminReply::Done(needs))
    }
    async fn apply_settings(&self) -> Result<AdminReply<String>, AdminError> {
        if let Some(text) = self.refuse.take("apply_settings") {
            return Ok(AdminReply::Refused(text));
        }
        let reply = self.settings.apply();
        // The restart: the trust writes reach the
        // running providers list only now, the way the real port reads the
        // running router after the restart.
        self.providers.apply_trust(&self.settings.sections());
        Ok(reply)
    }
    async fn pending_settings_changes(&self) -> Result<usize, AdminError> {
        self.settings.pending()
    }
    async fn providers(&self) -> Result<Vec<ProviderView>, AdminError> {
        Ok(self.providers.list())
    }
    async fn trust_provider(
        &self,
        name: &str,
        confirmed: bool,
    ) -> Result<AdminReply<String>, AdminError> {
        if let Some(text) = self.refuse.take("trust_provider") {
            return Ok(AdminReply::Refused(text));
        }
        // The real port's order: confirmation first,
        // then the known-provider check, then the already-trusted answer; the
        // write is a settings write, and the card's flag flips at the apply.
        if !confirmed {
            return Ok(AdminReply::Refused("trusting needs confirmation".into()));
        }
        if !self.providers.knows(name) {
            return Ok(AdminReply::Refused(format!(
                "settings: no provider named {name}"
            )));
        }
        if self.effective_trusted(name) {
            return Ok(AdminReply::Done(format!("{name} is already trusted")));
        }
        self.settings.set_trust(name, true, self.clock.now())
    }
    async fn untrust_provider(&self, name: &str) -> Result<AdminReply<String>, AdminError> {
        if let Some(text) = self.refuse.take("untrust_provider") {
            return Ok(AdminReply::Refused(text));
        }
        if !self.providers.knows(name) {
            return Ok(AdminReply::Refused(format!(
                "settings: no provider named {name}"
            )));
        }
        if !self.effective_trusted(name) {
            return Ok(AdminReply::Done(format!("{name} is already not trusted")));
        }
        self.settings.set_trust(name, false, self.clock.now())
    }
    async fn clients(&self) -> Result<Vec<ClientView>, AdminError> {
        Ok(self.clients.list())
    }
    async fn add_client(
        &self,
        name: &str,
        trusted: bool,
        scopes: &BTreeSet<Scope>,
    ) -> Result<AdminReply<NewClientToken>, AdminError> {
        if let Some(text) = self.refuse.take("add_client") {
            return Ok(AdminReply::Refused(text));
        }
        self.clients.add(name, trusted, scopes, self.clock.now())
    }
    async fn revoke_client(&self, name: &str) -> Result<AdminReply<String>, AdminError> {
        if let Some(text) = self.refuse.take("revoke_client") {
            return Ok(AdminReply::Refused(text));
        }
        self.clients.revoke(name, self.clock.now())
    }
    async fn change_client_scopes(
        &self,
        name: &str,
        add: &[Scope],
        remove: &[Scope],
    ) -> Result<AdminReply<BTreeSet<Scope>>, AdminError> {
        if let Some(text) = self.refuse.take("change_client_scopes") {
            return Ok(AdminReply::Refused(text));
        }
        self.clients.scopes(name, add, remove)
    }
    async fn set_client_trusted(
        &self,
        name: &str,
        trusted: bool,
    ) -> Result<AdminReply<String>, AdminError> {
        if let Some(text) = self.refuse.take("set_client_trusted") {
            return Ok(AdminReply::Refused(text));
        }
        self.clients.trust(name, trusted)
    }
    async fn plugin_names(&self) -> Result<Vec<String>, AdminError> {
        self.inner.plugin_names().await
    }
    async fn secret_names(&self) -> Result<Vec<SecretName>, AdminError> {
        self.inner.secret_names().await
    }
    async fn plugins(&self) -> Result<Vec<PluginView>, AdminError> {
        Ok(self.plugins.list())
    }
    async fn plugin_preview(&self, name: &str) -> Result<AdminReply<PluginPreview>, AdminError> {
        let reply = self.inner.plugin_preview(name).await?;
        if let AdminReply::Done(preview) = &reply {
            self.plugins.remember_preview(name, &preview.digest);
        }
        Ok(reply)
    }
    async fn plugin_approve(
        &self,
        name: &str,
        digest: &str,
    ) -> Result<AdminReply<String>, AdminError> {
        if let Some(text) = self.refuse.take("plugin_approve") {
            return Ok(AdminReply::Refused(text));
        }
        self.plugins.approve(name, digest)
    }
    async fn plugin_set_enabled(
        &self,
        name: &str,
        enabled: bool,
    ) -> Result<AdminReply<SettingsDone>, AdminError> {
        if let Some(text) = self.refuse.take("plugin_set_enabled") {
            return Ok(AdminReply::Refused(text));
        }
        let old = match self.plugins.set_enabled_flag(name, enabled) {
            Ok(old) => old,
            Err(text) => return Ok(AdminReply::Refused(text)),
        };
        Ok(AdminReply::Done(self.settings.log_plugin_enabled(
            name,
            old,
            enabled,
            self.clock.now(),
        )))
    }
}

/// Whether a diff line's path is a plugin's `enabled` leaf: `plugins.<name>.
/// enabled`, three segments at least (shape check).
fn plugin_enabled_path(path: &str) -> bool {
    let parts: Vec<&str> = path.split('.').collect();
    parts.len() >= 3 && parts[0] == "plugins" && parts.last() == Some(&"enabled")
}

/// One diff line's path.
fn line_path(line: &DiffLine) -> &str {
    match line {
        DiffLine::Added { path, .. } | DiffLine::Removed { path, .. } => path,
        DiffLine::Changed { path, .. } => path,
    }
}

#[cfg(test)]
mod tests;
#[cfg(test)]
mod tests_fixes;
#[cfg(test)]
mod tests_hidden;
#[cfg(test)]
mod tests_trust;
#[cfg(test)]
mod tests_undo;
#[cfg(test)]
mod tests_words;
