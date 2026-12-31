//! The hub as the web sees it: the [`AdminPort`] over the engine's
//! [`StatusReader`] and the settings admin, which reads the config file fresh on every
//! read. It is extended through `with_*` builder methods, never by changing
//! [`HubAdmin::new`].

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::Arc;

use async_trait::async_trait;
use letopis_config::ConfigError;
use letopis_core::admin::{
    AdminReply, ClientView, NewClientToken, PluginPreview, PluginView, ProviderView, SecretName,
    SectionView, SettingsChangeDiff, SettingsChangeView, SettingsDone,
};
use letopis_core::api_client::Scope;
use letopis_core::error::StoreError;
use letopis_core::ports::{
    AdminError, AdminPort, ApiClientRepo, Clock, Models, PluginApprovalRepo,
};
use letopis_core::status::StatusView;
use letopis_engine::status::StatusReader;
use serde_json::{Map, Value};

use crate::error::HubError;
use crate::settings_admin::HubSettingsAdmin;
use crate::settings_ops::{SettingsCtx, SettingsStore};

/// Maps a hub result to an admin reply: [`AdminReply::Done`] for the value,
/// [`AdminReply::Refused`] for what the configuration refuses — a literal in a secret
/// field gets the path-only refusal text, never the value — and [`AdminError`] for a
/// store or IO failure. Every later mutating port method uses it and adds its own
/// variants to the match.
///
/// The client refusals answer the inner text without the variant's
/// prefix: [`HubError::Client`] alone ("no live client named x"), a
/// [`StoreError::Conflict`] or [`StoreError::NotFound`] alone ("a client named X
/// already exists"), and a [`StoreError::Invalid`] as its `DomainError` text
/// ("invalid client name: …"); [`StoreError::Backend`] stays an [`AdminError`].
pub(crate) fn reply_or_fail<T>(result: Result<T, HubError>) -> Result<AdminReply<T>, AdminError> {
    match result {
        Ok(value) => Ok(AdminReply::Done(value)),
        Err(HubError::Config(ConfigError::LiteralSecret { path })) => {
            Ok(AdminReply::Refused(format!(
                "{path} is a secret field and takes a reference, not a value; set the secret on the server with letopis secret set <name>, then enter secret:<name>"
            )))
        }
        Err(HubError::Client(message)) => Ok(AdminReply::Refused(message)),
        Err(HubError::Database(StoreError::Conflict(message) | StoreError::NotFound(message))) => {
            Ok(AdminReply::Refused(message))
        }
        Err(HubError::Database(StoreError::Invalid(error))) => {
            Ok(AdminReply::Refused(error.to_string()))
        }
        Err(
            err @ (HubError::Settings(_)
            | HubError::Config(_)
            | HubError::Secret(_)
            | HubError::Plugin(_)),
        ) => Ok(AdminReply::Refused(err.to_string())),
        Err(err) => Err(AdminError(err.to_string())),
    }
}

/// Who the change log names for a plugin switch made from the web:
/// the same name the settings page's writes carry.
const BY_WEB: &str = "web";

/// The hub's read side for the web admin pages.
pub struct HubAdmin {
    settings: Arc<HubSettingsAdmin>,
    status: StatusReader,
    models: Option<Arc<dyn Models>>,
    clients: Option<Arc<dyn ApiClientRepo>>,
    clock: Option<Arc<dyn Clock>>,
    plugins: Option<PluginParts>,
    /// The monthly soft budget in USD, as [`new`](HubAdmin::new) takes it.
    budget_monthly_usd: f64,
    /// The sections the hub loaded at start, as
    /// [`with_loaded_sections`](Self::with_loaded_sections) wires them;
    /// `None` for a hub that loaded none — the count answers an error then.
    loaded_sections: Option<Map<String, Value>>,
}

/// The parts the secrets and plugins pages read through: the hub's own
/// store (settings, secrets, kv), its plugin approvals, the config file the
/// `plugins.dir` lives in and the process env — together a [`SettingsCtx`] over
/// the current file text, the same context the command line's plugin commands
/// run over. The master key is not part of it: neither page opens a secret.
struct PluginParts {
    store: Arc<dyn SettingsStore>,
    approvals: Arc<dyn PluginApprovalRepo>,
    config_path: PathBuf,
    env: BTreeMap<String, String>,
    clock: Arc<dyn Clock>,
}

impl HubAdmin {
    /// An admin over the settings admin, the status reader and the monthly
    /// soft budget in USD: the applied
    /// configuration's `[budget] monthly_usd` — the same value the engine's
    /// [`BudgetGuard`](letopis_engine::budget::BudgetGuard) is built from, so
    /// the default of $20 is already in it when the configuration holds no
    /// key. Required, never wired later: a forgetful caller would make the
    /// live page say "Could not read the budget."
    #[must_use]
    pub fn new(
        settings: Arc<HubSettingsAdmin>,
        status: StatusReader,
        monthly_budget_usd: f64,
    ) -> Self {
        Self {
            settings,
            status,
            models: None,
            clients: None,
            clock: None,
            plugins: None,
            budget_monthly_usd: monthly_budget_usd,
            loaded_sections: None,
        }
    }

    /// The sections the hub loaded at start, for
    /// [`pending_settings_changes`](AdminPort::pending_settings_changes): the map [`Loaded`](crate::settings::Loaded) built the
    /// configuration from — the stored overlay, or the last good one when the
    /// fallback ran. A hub that never wires it answers the count with an
    /// error, and the page shows no bar; a hub built from a plain Config has
    /// an empty map — every stored leaf counts against it.
    #[must_use]
    pub fn with_loaded_sections(mut self, sections: Map<String, Value>) -> Self {
        self.loaded_sections = Some(sections);
        self
    }

    /// The models port for [`providers`](AdminPort::providers): the
    /// live provider state the trust page merges with the settings.
    #[must_use]
    pub fn with_models(mut self, models: Arc<dyn Models>) -> Self {
        self.models = Some(models);
        self
    }

    /// The client store and clock for the six client methods: the hub's own [`ApiClientRepo`] and its clock — `clients.rs`
    /// logs its own lines, so no `by` passes through here.
    #[must_use]
    pub fn with_clients(mut self, clients: Arc<dyn ApiClientRepo>, clock: Arc<dyn Clock>) -> Self {
        self.clients = Some(clients);
        self.clock = Some(clock);
        self
    }

    /// The store and the approvals for [`secret_names`](AdminPort::secret_names)
    /// and [`plugins`](AdminPort::plugins): the hub's own store (it
    /// is the settings store, the secret repo and the kv store at once), its
    /// plugin approvals, the config file `plugins.dir` lives in and the clock —
    /// the parts a [`SettingsCtx`] is built over, the context the command line's
    /// plugin commands run over. The serve wiring passes `Arc::new(hub.store.clone())`
    /// for both store roles, as for the clients.
    #[must_use]
    pub fn with_plugins(
        mut self,
        store: Arc<dyn SettingsStore>,
        approvals: Arc<dyn PluginApprovalRepo>,
        config_path: PathBuf,
        clock: Arc<dyn Clock>,
    ) -> Self {
        self.plugins = Some(PluginParts {
            store,
            approvals,
            config_path,
            env: std::env::vars().collect(),
            clock,
        });
        self
    }

    /// The wired plugin parts, or the admin error for an unwired hub.
    fn plugin_parts(&self) -> Result<&PluginParts, AdminError> {
        self.plugins
            .as_ref()
            .ok_or_else(|| AdminError("the hub has no plugins store wired".to_string()))
    }

    /// The config file's fresh text, for the plugin actions: a file
    /// that cannot be read is the admin error, never a refusal.
    fn plugin_file_text(&self) -> Result<String, AdminError> {
        let parts = self.plugin_parts()?;
        std::fs::read_to_string(&parts.config_path)
            .map_err(|_| AdminError("cannot read the config file".to_string()))
    }

    /// The [`SettingsCtx`] over the wired plugin parts and `file_text`: the
    /// store, the env and the clock, the same context the command line's
    /// plugin commands run over. The master key is not part of it: no action
    /// opens a secret.
    fn plugin_ctx<'a>(&'a self, file_text: &'a str) -> Result<SettingsCtx<'a>, AdminError> {
        let parts = self.plugin_parts()?;
        Ok(SettingsCtx {
            store: &*parts.store,
            file_text,
            env: &parts.env,
            key: None,
            clock: &*parts.clock,
        })
    }

    /// The wired client store and clock, or the admin error for an unwired hub.
    fn client_parts(&self) -> Result<(&dyn ApiClientRepo, &dyn Clock), AdminError> {
        match (&self.clients, &self.clock) {
            (Some(clients), Some(clock)) => Ok((clients.as_ref(), clock.as_ref())),
            _ => Err(AdminError("the hub has no clients store wired".to_string())),
        }
    }
}

#[async_trait]
impl AdminPort for HubAdmin {
    /// The view for the web's status page: the sources
    /// answer their web lines — the settings line names the restart, never the
    /// apply command, which is the chat's.
    async fn status(&self) -> Result<StatusView, AdminError> {
        self.status
            .read_web()
            .await
            .map_err(|err| AdminError(err.to_string()))
    }

    async fn monthly_budget_usd(&self) -> Result<f64, AdminError> {
        Ok(self.budget_monthly_usd)
    }

    async fn sections(&self) -> Result<Vec<SectionView>, AdminError> {
        self.settings
            .sections_view()
            .await
            .map_err(|err| AdminError(err.to_string()))
    }

    async fn settings_history(&self, limit: u32) -> Result<Vec<SettingsChangeView>, AdminError> {
        self.settings
            .history_view(limit)
            .await
            .map_err(|err| AdminError(err.to_string()))
    }

    async fn set_setting(
        &self,
        path: &str,
        raw: &str,
    ) -> Result<AdminReply<SettingsDone>, AdminError> {
        self.settings.set_value(path, raw).await
    }

    async fn unset_setting(&self, path: &str) -> Result<AdminReply<SettingsDone>, AdminError> {
        self.settings.unset_value(path).await
    }

    async fn settings_diffs(&self, limit: u32) -> Result<Vec<SettingsChangeDiff>, AdminError> {
        self.settings
            .diffs_view(limit)
            .await
            .map_err(|err| AdminError(err.to_string()))
    }

    async fn undo_setting(&self, change: &str) -> Result<AdminReply<String>, AdminError> {
        self.settings.undo_value(change).await
    }

    async fn undo_needs_stepup(&self, change: &str) -> Result<AdminReply<bool>, AdminError> {
        self.settings.undo_needs_stepup_value(change).await
    }

    async fn apply_settings(&self) -> Result<AdminReply<String>, AdminError> {
        self.settings.apply_value().await
    }

    async fn pending_settings_changes(&self) -> Result<usize, AdminError> {
        let Some(loaded) = &self.loaded_sections else {
            return Err(AdminError(
                "the hub has no loaded settings wired".to_string(),
            ));
        };
        self.settings
            .pending_count(loaded)
            .await
            .map_err(|err| AdminError(err.to_string()))
    }

    async fn providers(&self) -> Result<Vec<ProviderView>, AdminError> {
        let Some(models) = &self.models else {
            return Err(AdminError("the hub has no models port wired".to_string()));
        };
        self.settings
            .providers_view(models.as_ref())
            .await
            .map_err(|err| AdminError(err.to_string()))
    }

    async fn trust_provider(
        &self,
        name: &str,
        confirmed: bool,
    ) -> Result<AdminReply<String>, AdminError> {
        self.settings.trust_value(name, confirmed).await
    }

    async fn untrust_provider(&self, name: &str) -> Result<AdminReply<String>, AdminError> {
        self.settings.untrust_value(name).await
    }

    async fn clients(&self) -> Result<Vec<ClientView>, AdminError> {
        let (store, _clock) = self.client_parts()?;
        let mut views: Vec<ClientView> = crate::clients::list_clients(store)
            .await
            .map_err(|err| AdminError(err.to_string()))?
            .into_iter()
            .map(|summary| ClientView {
                name: summary.client.name,
                trusted: summary.client.trusted,
                scopes: summary.client.scopes,
                created_at: summary.client.created_at,
                revoked_at: summary.client.revoked_at,
                last_call: summary.last_call,
            })
            .collect();
        // Newest first: the store lists oldest first.
        views.sort_by_key(|view| std::cmp::Reverse(view.created_at));
        Ok(views)
    }

    async fn add_client(
        &self,
        name: &str,
        trusted: bool,
        scopes: &BTreeSet<Scope>,
    ) -> Result<AdminReply<NewClientToken>, AdminError> {
        let (store, clock) = self.client_parts()?;
        match crate::clients::add_client(store, clock, name, trusted, scopes).await {
            Ok(token) => Ok(AdminReply::Done(NewClientToken::new(name, token))),
            Err(err) => reply_or_fail::<NewClientToken>(Err(err)),
        }
    }

    async fn revoke_client(&self, name: &str) -> Result<AdminReply<String>, AdminError> {
        let (store, clock) = self.client_parts()?;
        match crate::clients::revoke_client(store, clock, name).await {
            Ok(true) => Ok(AdminReply::Done(format!("revoked {name}"))),
            Ok(false) => Ok(AdminReply::Refused(format!(
                "nothing revoked: no live client named {name}"
            ))),
            Err(err) => reply_or_fail::<String>(Err(err)),
        }
    }

    async fn change_client_scopes(
        &self,
        name: &str,
        add: &[Scope],
        remove: &[Scope],
    ) -> Result<AdminReply<BTreeSet<Scope>>, AdminError> {
        let (store, _clock) = self.client_parts()?;
        match crate::clients::change_scopes(store, name, add, remove).await {
            Ok(scopes) => Ok(AdminReply::Done(scopes)),
            Err(err) => reply_or_fail::<BTreeSet<Scope>>(Err(err)),
        }
    }

    async fn set_client_trusted(
        &self,
        name: &str,
        trusted: bool,
    ) -> Result<AdminReply<String>, AdminError> {
        let (store, _clock) = self.client_parts()?;
        match crate::clients::set_trusted(store, name, trusted).await {
            Ok(true) => Ok(AdminReply::Done(format!(
                "{name} is {} trusted",
                if trusted { "now" } else { "no longer" }
            ))),
            Ok(false) => Ok(AdminReply::Done(format!(
                "{name} is already {}trusted",
                if trusted { "" } else { "not " }
            ))),
            Err(err) => reply_or_fail::<String>(Err(err)),
        }
    }

    async fn plugin_names(&self) -> Result<Vec<String>, AdminError> {
        self.settings
            .plugin_names_view()
            .await
            .map_err(|err| AdminError(err.to_string()))
    }

    async fn secret_names(&self) -> Result<Vec<SecretName>, AdminError> {
        let parts = self.plugin_parts()?;
        // The sealed rows lose their nonce and ciphertext here: `SecretName`
        // has no field for them, so no value can reach the web.
        let secrets = parts
            .store
            .secrets()
            .await
            .map_err(|err| AdminError(err.to_string()))?;
        Ok(secrets
            .into_iter()
            .map(|secret| SecretName {
                name: secret.name,
                created_at: secret.created_at,
                updated_at: secret.updated_at,
            })
            .collect())
    }

    async fn plugins(&self) -> Result<Vec<PluginView>, AdminError> {
        let parts = self.plugin_parts()?;
        // The same context the command line's plugin commands run over: the
        // file read fresh, the store and the approvals, the env. No master key:
        // the views read no secret value.
        let file_text = std::fs::read_to_string(&parts.config_path)
            .map_err(|_| AdminError("cannot read the config file".to_string()))?;
        let ctx = SettingsCtx {
            store: &*parts.store,
            file_text: &file_text,
            env: &parts.env,
            key: None,
            clock: &*parts.clock,
        };
        crate::plugins::admin::views(&ctx, parts.approvals.as_ref())
            .await
            .map_err(|err| AdminError(err.to_string()))
    }

    async fn plugin_preview(&self, name: &str) -> Result<AdminReply<PluginPreview>, AdminError> {
        let file_text = self.plugin_file_text()?;
        let ctx = self.plugin_ctx(&file_text)?;
        reply_or_fail(crate::plugins::admin::preview(&ctx, name).await)
    }

    async fn plugin_approve(
        &self,
        name: &str,
        digest: &str,
    ) -> Result<AdminReply<String>, AdminError> {
        let file_text = self.plugin_file_text()?;
        let ctx = self.plugin_ctx(&file_text)?;
        let parts = self.plugin_parts()?;
        match crate::plugins::admin::approve_web(&ctx, parts.approvals.as_ref(), name, digest).await
        {
            Ok(text) => {
                // The approval is not a settings change, so this is its one
                // log line: the name and the hash, never the
                // manifest text.
                tracing::info!(plugin = %name, %digest, "plugin approved from the web");
                Ok(AdminReply::Done(text))
            }
            Err(err) => reply_or_fail::<String>(Err(err)),
        }
    }

    async fn plugin_set_enabled(
        &self,
        name: &str,
        enabled: bool,
    ) -> Result<AdminReply<SettingsDone>, AdminError> {
        let file_text = self.plugin_file_text()?;
        let ctx = self.plugin_ctx(&file_text)?;
        let result = crate::plugins::admin::set_enabled_by_with_id(
            &ctx,
            name,
            enabled,
            BY_WEB,
            crate::settings_ops::Surface::Web,
        )
        .await;
        reply_or_fail(result.map(|(text, id)| SettingsDone {
            text,
            change: Some(id),
        }))
    }
}
