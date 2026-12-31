//! The admin port: the web UI's one window into the hub's internals. The hub
//! implements it over the code `letopis settings` runs; the web never reaches the hub's
//! internals and never calls `/v1`.

use async_trait::async_trait;

use crate::admin::{
    AdminReply, ClientView, NewClientToken, PluginPreview, PluginView, ProviderView, SecretName,
    SectionView, SettingsChangeDiff, SettingsChangeView, SettingsDone,
};
use crate::api_client::Scope;
use crate::status::StatusView;
use std::collections::BTreeSet;

/// An admin read failed (a store or config-file failure); the text is for the user.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct AdminError(pub String);

/// The hub's read side for the web admin pages: status, the settings sections as the user
/// sees them, and the settings change log. No value that could be a secret passes through.
#[async_trait]
pub trait AdminPort: Send + Sync {
    /// The `/status` facts as data (the engine's `StatusReader`'s view).
    async fn status(&self) -> Result<StatusView, AdminError>;
    /// The monthly soft budget in USD that is in force: the
    /// configuration's `[budget] monthly_usd` with the default applied — the
    /// usage page's "This month" line reads it. A configuration failure is
    /// `Err`.
    async fn monthly_budget_usd(&self) -> Result<f64, AdminError>;
    /// Every settings section, sorted by name, with its keys.
    async fn sections(&self) -> Result<Vec<SectionView>, AdminError>;
    /// The settings change log, newest first, at most `limit` entries.
    async fn settings_history(&self, limit: u32) -> Result<Vec<SettingsChangeView>, AdminError>;
    /// Writes one settings value: `path` is the dotted path, `raw` the text
    /// the page sends. A refusal — a bad path, a failed validation, a literal in a
    /// secret field, the trust guard — is [`AdminReply::Refused`]; only a store or IO
    /// failure is `Err`. A [`AdminReply::Done`] carries the [`SettingsDone`] of the
    /// write: its words and the change log row it logged.
    async fn set_setting(
        &self,
        path: &str,
        raw: &str,
    ) -> Result<AdminReply<SettingsDone>, AdminError>;
    /// Removes one stored settings value: `path` is the dotted path. As
    /// [`set_setting`](Self::set_setting): a refusal is [`AdminReply::Refused`], a
    /// store failure is `Err`. An unset that wrote nothing (the key is not stored)
    /// answers `Done` with [`SettingsDone::change`] `None`.
    async fn unset_setting(&self, path: &str) -> Result<AdminReply<SettingsDone>, AdminError>;
    /// The change log's newest `limit` changes with their diff lines:
    /// the same changes, in the same order as [`settings_history`](Self::settings_history),
    /// each with the diff of its stored `before`/`after` built in the hub with
    /// secrets masked — a change with no diff entry shows no lines.
    async fn settings_diffs(&self, limit: u32) -> Result<Vec<SettingsChangeDiff>, AdminError>;
    /// Undoes one logged change: `change` is the full 32-hex id or a
    /// suffix of at least 6 hex characters (dashes ignored). As
    /// [`set_setting`](Self::set_setting): a refusal is [`AdminReply::Refused`], a
    /// store failure is `Err`.
    async fn undo_setting(&self, change: &str) -> Result<AdminReply<String>, AdminError>;
    /// Whether undoing `change` would switch a plugin's `enabled`: the
    /// same id rules as [`undo_setting`](Self::undo_setting); `Done(true)` when the
    /// change's diff has any leaf whose path is `plugins.<name>.enabled` (a
    /// path-shape check), which the web then guards with a fresh step-up. The
    /// lookup refusals — a short, unknown or ambiguous id — are
    /// [`AdminReply::Refused`].
    async fn undo_needs_stepup(&self, change: &str) -> Result<AdminReply<bool>, AdminError>;
    /// How many settings changes wait for a restart: the number of
    /// differing leaves between the sections the running hub loaded at start
    /// and the sections stored now, without the `collector` section (it needs
    /// no restart). Only the number leaves the hub — no value passes through.
    /// A hub that never wired its loaded sections answers an `Err`: the page
    /// shows no bar then, and never fails for it. A hub built from a plain
    /// Config has an empty map: every stored leaf counts against it.
    async fn pending_settings_changes(&self) -> Result<usize, AdminError>;
    /// Asks the running hub to restart and load the new settings: the
    /// hub's restart flag is set, the watcher notices it within about 10 seconds and
    /// ends `serve` — the hub first finishes its running jobs, for at most 10 minutes;
    /// a job still running then is cancelled and retried after its lease.
    /// As [`set_setting`](Self::set_setting): a refusal is [`AdminReply::Refused`],
    /// a store failure is `Err`.
    async fn apply_settings(&self) -> Result<AdminReply<String>, AdminError>;
    /// Every configured provider with its live state, trust and settings fields: the models port's `status()` merged by name with the effective
    /// `providers.<name>` settings — `local`, `host` (the base URL's host, userinfo
    /// dropped) and `model`. A provider in the settings but not in the status is
    /// not listed. No value that could be a secret passes through.
    async fn providers(&self) -> Result<Vec<ProviderView>, AdminError>;
    /// Marks a provider trusted with sensitive data, logged
    /// `by = "web"` and reversed by [`untrust_provider`](Self::untrust_provider).
    /// `confirmed == false` is a [`AdminReply::Refused`] ("trusting needs
    /// confirmation") and writes nothing; with `true` the change goes through, and
    /// an already-trusted provider is a [`AdminReply::Done`]. An unknown provider
    /// is a refusal. A store failure is `Err`.
    async fn trust_provider(
        &self,
        name: &str,
        confirmed: bool,
    ) -> Result<AdminReply<String>, AdminError>;
    /// Marks a provider not trusted: sensitive requests no longer reach
    /// it. No confirmation; logged `by = "web"`. As
    /// [`trust_provider`](Self::trust_provider): an unknown provider is a refusal,
    /// a store failure is `Err`.
    async fn untrust_provider(&self, name: &str) -> Result<AdminReply<String>, AdminError>;
    /// Every API client, revoked ones included, newest first: name,
    /// trusted flag, scopes, created, revoked and the time of the latest call.
    /// No token passes through.
    async fn clients(&self) -> Result<Vec<ClientView>, AdminError>;
    /// Adds a client and answers its token exactly once: the store
    /// keeps only its hash, and [`NewClientToken`] prints it redacted. A bad
    /// name, a taken name and no scopes are [`AdminReply::Refused`]; a store
    /// failure is `Err`.
    async fn add_client(
        &self,
        name: &str,
        trusted: bool,
        scopes: &BTreeSet<Scope>,
    ) -> Result<AdminReply<NewClientToken>, AdminError>;
    /// Revokes the live client of this name: `Done("revoked <name>")`;
    /// unknown or already revoked is `Refused("nothing revoked: no live client
    /// named <name>")`. A store failure is `Err`.
    async fn revoke_client(&self, name: &str) -> Result<AdminReply<String>, AdminError>;
    /// Adds and removes scopes of the live client of this name and
    /// answers the scopes it now holds; an unknown or revoked client and an empty
    /// result are refusals. A store failure is `Err`.
    async fn change_client_scopes(
        &self,
        name: &str,
        add: &[Scope],
        remove: &[Scope],
    ) -> Result<AdminReply<BTreeSet<Scope>>, AdminError>;
    /// Sets whether the live client of this name is trusted; the
    /// answer says whether it changed or was already so. Unknown or revoked is
    /// a refusal. A store failure is `Err`.
    async fn set_client_trusted(
        &self,
        name: &str,
        trusted: bool,
    ) -> Result<AdminReply<String>, AdminError>;
    /// The names of the usable plugins: `plugins.dir`'s entries that
    /// parse as a `plugin:<name>` scope, sorted; an unset or unreadable dir is
    /// an empty list, not an error.
    async fn plugin_names(&self) -> Result<Vec<String>, AdminError>;
    /// Every stored secret as name and dates, sorted by name as the
    /// store lists them: the secrets page's rows. No value, nonce or ciphertext
    /// passes through — [`SecretName`] has no field for them.
    async fn secret_names(&self) -> Result<Vec<SecretName>, AdminError>;
    /// Every plugin in `plugins.dir` as data: the plugins page's
    /// blocks — approval state, declared secrets with whether each is stored,
    /// network hosts, jobs with their last runs, and the `problem` text of a
    /// directory that is not a usable plugin. An unset `plugins.dir` is an empty
    /// list, not an error.
    async fn plugins(&self) -> Result<Vec<PluginView>, AdminError>;
    /// One plugin's declared contents and its digest as data: the
    /// review page's fields — name, version, description, program path,
    /// sensitive flag, secrets, network, jobs, tools, commands and the digest.
    /// A plugin that is not usable (or whose program cannot be read) is an
    /// [`AdminReply::Refused`] carrying the hub's reason; a config or store
    /// failure is `Err`.
    async fn plugin_preview(&self, name: &str) -> Result<AdminReply<PluginPreview>, AdminError>;
    /// Stores `digest` as the approval of `name`: exactly the digest
    /// the user was shown, never one recomputed at write time. The hub
    /// re-reads the plugin and refuses when its files no longer hash to
    /// `digest` ("the plugin's files changed since you reviewed them; review
    /// it again") and stores nothing; an unusable plugin is a refusal with the
    /// hub's reason. The approval is logged (the digest, not the manifest) and
    /// takes effect after [`apply_settings`](Self::apply_settings). A store
    /// failure is `Err`.
    async fn plugin_approve(
        &self,
        name: &str,
        digest: &str,
    ) -> Result<AdminReply<String>, AdminError>;
    /// Writes `plugins.<name>.enabled` true|false: a logged,
    /// undoable settings change (`by = "web"`), takes effect after
    /// [`apply_settings`](Self::apply_settings). Enabling needs a usable
    /// plugin in `plugins.dir`; disabling only narrows what runs and needs
    /// none. As [`set_setting`](Self::set_setting): a refusal is
    /// [`AdminReply::Refused`], a store failure is `Err`; a `Done` carries the
    /// [`SettingsDone`] of the write.
    async fn plugin_set_enabled(
        &self,
        name: &str,
        enabled: bool,
    ) -> Result<AdminReply<SettingsDone>, AdminError>;
}
