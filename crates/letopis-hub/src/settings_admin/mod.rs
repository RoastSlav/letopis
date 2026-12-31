//! The settings admin for chat: [`SettingsAdmin`] over the same functions the
//! command line uses, so both print the same words. Writes are logged with `by = "discord"`.
//! No secret value passes through here: a literal in a secret field is refused.
//! The web-facing methods live in [`web`].

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;

use async_trait::async_trait;
use letopis_config::ConfigError;
use letopis_core::ports::{Clock, SettingsAdmin, SettingsAdminError};
use toml::Table;

use crate::error::HubError;
use crate::secret_box::MasterKey;
use crate::settings_ops::{self, SettingsCtx, SettingsStore, Surface};

pub mod web;

/// Who the change log names for a change made from chat.
const BY: &str = "discord";
/// One ephemeral Discord reply holds 2,000 characters; stay under it.
const REPLY_CAP: usize = 1_900;

/// The settings commands for chat, over the store, the config file and the master key.
pub struct HubSettingsAdmin {
    store: Arc<dyn SettingsStore>,
    config_path: PathBuf,
    env: BTreeMap<String, String>,
    key: Option<MasterKey>,
    clock: Arc<dyn Clock>,
}

impl HubSettingsAdmin {
    /// An admin over `store`; the config file at `config_path` is read on every command.
    pub fn new(
        store: Arc<dyn SettingsStore>,
        config_path: PathBuf,
        env: BTreeMap<String, String>,
        key: Option<MasterKey>,
        clock: Arc<dyn Clock>,
    ) -> Self {
        Self {
            store,
            config_path,
            env,
            key,
            clock,
        }
    }

    /// An admin for the running hub: the file at `config_path`, the process environment and
    /// the master key the file's bootstrap names, over `store`, with the clock in UTC.
    ///
    /// # Errors
    ///
    /// [`HubError::Config`] when the file cannot be read or its bootstrap is wrong;
    /// [`HubError::Secret`] when the master key cannot be read.
    pub fn from_config_file(
        store: Arc<dyn SettingsStore>,
        config_path: PathBuf,
    ) -> Result<Self, HubError> {
        let text = std::fs::read_to_string(&config_path).map_err(|err| ConfigError::Read {
            path: config_path.display().to_string(),
            message: err.to_string(),
        })?;
        let env: BTreeMap<String, String> = std::env::vars().collect();
        let bootstrap = letopis_config::load_bootstrap_str(&text, &env)?;
        let key = bootstrap
            .master_key
            .as_ref()
            .map(MasterKey::from_secret)
            .transpose()?;
        Ok(Self::new(
            store,
            config_path,
            env,
            key,
            Arc::new(settings_ops::utc_clock()),
        ))
    }

    /// Runs `f` with a context over the current file text, returning its value. A file
    /// that cannot be read is an error that never names the path's contents.
    async fn with_ctx_value<T, F>(&self, f: F) -> Result<T, HubError>
    where
        F: for<'a> FnOnce(
            SettingsCtx<'a>,
        ) -> std::pin::Pin<
            Box<dyn std::future::Future<Output = Result<T, HubError>> + Send + 'a>,
        >,
    {
        let file_text = std::fs::read_to_string(&self.config_path)
            .map_err(|_| HubError::Settings("cannot read the config file".to_string()))?;
        let ctx = SettingsCtx {
            store: &*self.store,
            file_text: &file_text,
            env: &self.env,
            key: self.key.as_ref(),
            clock: &*self.clock,
        };
        f(ctx).await
    }

    /// Runs `f` with a context over the current file text, replying like the command line.
    async fn with_ctx<F>(&self, f: F) -> Result<String, SettingsAdminError>
    where
        F: for<'a> FnOnce(
            SettingsCtx<'a>,
        ) -> std::pin::Pin<
            Box<dyn std::future::Future<Output = Result<String, HubError>> + Send + 'a>,
        >,
    {
        reply(self.with_ctx_value(f).await)
    }
}

/// A refused command is an ordinary reply; only a store failure is an error.
fn reply(result: Result<String, HubError>) -> Result<String, SettingsAdminError> {
    let text = match result {
        Ok(text) => text,
        Err(HubError::Config(ConfigError::LiteralSecret { path })) => format!(
            "refused: {path} is a secret field and takes a reference, not a value.\nsecrets are set on the server: letopis secret set <name>, then set the field to secret:<name>\nthe value was typed into Discord: delete that message"
        ),
        Err(err @ (HubError::Settings(_) | HubError::Config(_) | HubError::Secret(_))) => {
            format!("refused: {err}")
        }
        Err(err) => return Err(SettingsAdminError(err.to_string())),
    };
    Ok(cap(text))
}

fn cap(text: String) -> String {
    if text.chars().count() <= REPLY_CAP {
        return text;
    }
    let mut cut: String = text.chars().take(REPLY_CAP - 20).collect();
    cut.push_str("\n… (cut)");
    cut
}

/// The section names with how many keys each holds.
fn sizes(toml_text: &str) -> String {
    let Ok(table) = toml_text.parse::<Table>() else {
        return toml_text.to_string();
    };
    let mut out = String::from("sections (show <section> for one):\n");
    for (name, value) in &table {
        let n = value.as_table().map_or(1, Table::len);
        out.push_str(&format!("{name}: {n} keys\n"));
    }
    out
}

#[async_trait]
impl SettingsAdmin for HubSettingsAdmin {
    async fn show(&self, section: Option<&str>) -> Result<String, SettingsAdminError> {
        let section = section.map(str::to_string);
        self.with_ctx(move |ctx| {
            Box::pin(async move {
                let text = settings_ops::get(&ctx, section.as_deref()).await?;
                Ok(if section.is_some() {
                    text
                } else {
                    sizes(&text)
                })
            })
        })
        .await
    }

    async fn set(&self, path: &str, value: &str) -> Result<String, SettingsAdminError> {
        let (path, value) = (path.to_string(), value.to_string());
        self.with_ctx(move |ctx| {
            Box::pin(async move { settings_ops::set(&ctx, &path, &value, BY).await })
        })
        .await
    }

    async fn history(&self, limit: u32) -> Result<String, SettingsAdminError> {
        self.with_ctx(move |ctx| Box::pin(async move { settings_ops::history(&ctx, limit).await }))
            .await
    }

    async fn undo(&self, id: &str) -> Result<String, SettingsAdminError> {
        let id = id.to_string();
        self.with_ctx(move |ctx| {
            Box::pin(async move { settings_ops::undo(&ctx, &id, BY, Surface::Cli).await })
        })
        .await
    }

    async fn apply(&self) -> Result<String, SettingsAdminError> {
        self.with_ctx(|ctx| Box::pin(async move { settings_ops::apply(&ctx).await }))
            .await
    }

    async fn trust(&self, provider: &str, confirmed: bool) -> Result<String, SettingsAdminError> {
        let provider = provider.to_string();
        self.with_ctx(move |ctx| {
            Box::pin(async move {
                let rerun = "Run /trust again with confirm:true to confirm.";
                // The chat's own name in the log: the
                // command line's wrappers log "cli", so a trust made here names
                // the chat. The reply's text and tail stay as they were.
                settings_ops::trust_by(&ctx, &provider, confirmed, rerun, BY, Surface::Cli).await
            })
        })
        .await
    }

    async fn untrust(&self, provider: &str) -> Result<String, SettingsAdminError> {
        let provider = provider.to_string();
        self.with_ctx(move |ctx| {
            Box::pin(
                async move { settings_ops::untrust_by(&ctx, &provider, BY, Surface::Cli).await },
            )
        })
        .await
    }
}
